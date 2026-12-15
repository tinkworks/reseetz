//! One capture per exchange the Messages proxy handles (#2), kept in memory.
//!
//! A [`Capture`] is plain data (method, path, both bodies, status, timing) so signing (#4) can
//! take it as it is. It holds **no header**: the API key travels in `x-api-key` or
//! `Authorization`, cookies and `Proxy-Authorization` can carry credentials too, and a capture
//! that never stores a header cannot leak one. The query is dropped from the path for the same
//! reason (some APIs take a key there).
//!
//! Capture is a tee: bodies reach the agent and the provider frame by frame, unchanged and
//! unbuffered, and a copy is kept on the side. The capture is stored when the response body ends
//! or is dropped (the agent hung up), with timing read from the injected [`SharedClock`]. An
//! exchange the upstream never answered is not captured: no provider said anything. The store is
//! bounded ([`Limits`]) and is emptied by [`CaptureStore::take`].

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use reseetz_core::clock::{SharedClock, lock};
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

/// The most of one body a capture keeps. Past it the capture is marked [`Capture::truncated`]
/// rather than growing without bound; the bytes still pass through to their destination.
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

/// One request and the response it got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    /// `GET`, `POST`, ...
    pub method: String,
    /// The request path, without its query.
    pub path: String,
    pub request_body: Vec<u8>,
    pub response_body: Vec<u8>,
    pub status: u16,
    /// When the request arrived: wall time since the Unix epoch, from the injected clock.
    pub started: Duration,
    /// From the request's arrival to the end of the response body, on the clock's monotonic time.
    pub elapsed: Duration,
    /// `false` when both bodies are here in full; `true` when one hit [`MAX_BODY_BYTES`] or ended
    /// early (a hang-up, a body error).
    pub truncated: bool,
}

impl Capture {
    /// What this capture counts for against [`Limits::max_bytes`]: its bodies, method and path.
    pub fn size(&self) -> usize {
        self.request_body.len() + self.response_body.len() + self.method.len() + self.path.len()
    }
}

/// The most captures a [`CaptureStore::default`] holds before it refuses more.
pub const DEFAULT_MAX_CAPTURES: usize = 1024;

/// The most bytes (bodies, method and path) a [`CaptureStore::default`] holds before it refuses
/// more. One capture can hold up to twice [`MAX_BODY_BYTES`], so this fits a few full ones.
pub const DEFAULT_MAX_BYTES: usize = 256 * 1024 * 1024;

/// What a [`CaptureStore`] may hold: both limits apply, whichever is reached first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most captures held at once.
    pub max_captures: usize,
    /// The most bytes held at once, counted by [`Capture::size`].
    pub max_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_captures: DEFAULT_MAX_CAPTURES, max_bytes: DEFAULT_MAX_BYTES }
    }
}

#[derive(Default)]
struct Held {
    queue: VecDeque<Capture>,
    bytes: usize,
    /// Exchanges refused since the last [`CaptureStore::take`]. Non-zero closes the store (see
    /// [`CaptureStore`]); `take` resets it in the same locked step that empties the queue.
    refused: u64,
}

struct Shared {
    limits: Limits,
    held: Mutex<Held>,
}

/// What [`CaptureStore::take`] hands over: the held run and where the gap after it is.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[must_use = "refused_after says whether the run is complete"]
pub struct Taken {
    /// The held captures, oldest first: a contiguous run of exchanges.
    pub captures: Vec<Capture>,
    /// How many exchanges finished after the last capture in `captures` and were refused, before
    /// this take. They are missing from the stream right after the run and before whatever the
    /// *next* take returns, so a signer must not present `captures` as complete when this is
    /// non-zero. Every refusal is counted in exactly one take: the first one after it.
    pub refused_after: u64,
}

/// The captures taken so far and not yet [taken](CaptureStore::take), in the order their
/// responses finished. Memory is bounded by [`Limits`] (bodies are shrunk to their length when
/// stored, so the byte limit is real heap use, not half of it).
///
/// **When a capture does not fit, the store refuses it and keeps the old ones, and then refuses
/// everything until the next [`take`].** A receipt can only claim what was captured, so a silent
/// gap is the dangerous outcome. Refusing keeps what is held a contiguous run starting at the
/// first exchange not yet taken, and makes the gap visible: a batch is `[held run][gap of N]`,
/// where `N` is [`Taken::refused_after`], and the next batch starts after the gap. Staying closed
/// after the first refusal matters for the byte limit: a large capture can be refused while a
/// smaller one still fits, and storing that one would put the gap in the middle of the run. Dropping
/// the oldest instead would punch the hole at the front, where nothing marks it. The refusal never
/// touches the exchange itself: it still reaches the agent and the provider unchanged.
///
/// The lock is only held to move a capture in or out, never to copy a body: [`take`] swaps the
/// whole queue out in one step, so a response that finishes while a signer takes captures waits
/// for a pointer swap, not for a copy.
///
/// [`take`]: CaptureStore::take
#[derive(Clone)]
pub struct CaptureStore {
    inner: Arc<Shared>,
}

impl Default for CaptureStore {
    fn default() -> Self {
        Self::with_limits(Limits::default())
    }
}

impl CaptureStore {
    pub fn with_limits(limits: Limits) -> Self {
        CaptureStore { inner: Arc::new(Shared { limits, held: Mutex::default() }) }
    }

    pub fn limits(&self) -> Limits {
        self.inner.limits
    }

    /// Stores the capture, or refuses it when it would pass either limit (a capture larger than
    /// `max_bytes` is always refused) or the store is already refusing until the next
    /// [`take`](CaptureStore::take). Returns whether it was stored. A refusal is counted and
    /// logged with counts only: no method, path or body. The log has a line for the first refusal
    /// after each take and then one each time the count since that take doubles, so an outage
    /// logs a handful of lines however long it lasts and a later one is never silent.
    #[must_use = "false means the exchange was not captured"]
    pub fn push(&self, mut capture: Capture) -> bool {
        // Bodies grow by doubling; give back the spare capacity so `max_bytes` bounds real memory.
        capture.request_body.shrink_to_fit();
        capture.response_body.shrink_to_fit();
        let size = capture.size();
        let limits = self.inner.limits;
        let (refused, held_captures, held_bytes) = {
            let mut held = lock(&self.inner.held);
            let fits = held.refused == 0 && held.queue.len() < limits.max_captures && size <= limits.max_bytes.saturating_sub(held.bytes);
            if fits {
                held.bytes += size;
                held.queue.push_back(capture);
                return true;
            }
            held.refused = held.refused.saturating_add(1);
            (held.refused, held.queue.len(), held.bytes)
        };
        // `capture` drops here, outside the lock.
        if refused.is_power_of_two() {
            tracing::warn!(
                refused_since_take = refused,
                held_captures,
                held_bytes,
                max_captures = limits.max_captures,
                max_bytes = limits.max_bytes,
                "capture store full: exchange not recorded (logged at the first refusal after a take, then each time the count doubles)"
            );
        }
        false
    }

    /// Hands over every held capture, oldest first, with the number refused after them, and
    /// frees the store's room. The two come from one locked step, so a refusal is in exactly one
    /// batch's `refused_after`.
    pub fn take(&self) -> Taken {
        let (queue, refused_after) = {
            let mut held = lock(&self.inner.held);
            let refused_after = std::mem::take(&mut held.refused);
            held.bytes = 0;
            (std::mem::take(&mut held.queue), refused_after)
        };
        Taken { captures: queue.into(), refused_after }
    }

    pub fn len(&self) -> usize {
        lock(&self.inner.held).queue.len()
    }

    /// The bytes held now, counted by [`Capture::size`].
    pub fn bytes(&self) -> usize {
        lock(&self.inner.held).bytes
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Where captures go and which clock times them.
#[derive(Clone)]
pub struct Capturer {
    store: CaptureStore,
    clock: SharedClock,
}

impl Capturer {
    pub fn new(store: CaptureStore, clock: SharedClock) -> Self {
        Capturer { store, clock }
    }

    /// Starts an exchange: reads the clock now and keeps only the method and path.
    pub(crate) fn begin(&self, method: &http::Method, uri: &http::Uri) -> Exchange {
        Exchange {
            capturer: self.clone(),
            method: method.as_str().to_string(),
            path: uri.path().to_string(),
            started: self.clock.unix(),
            started_at: self.clock.now(),
            request: Arc::new(Mutex::new(Copy::default())),
        }
    }
}

/// A body copy: what has passed so far, and whether it ended cleanly or fit the cap.
#[derive(Default)]
struct Copy {
    bytes: Vec<u8>,
    ended: bool,
    overflowed: bool,
}

impl Copy {
    fn add(&mut self, data: &[u8]) {
        let room = MAX_BODY_BYTES.saturating_sub(self.bytes.len());
        if data.len() > room {
            self.overflowed = true;
        }
        self.bytes.extend_from_slice(data.get(..room.min(data.len())).unwrap_or_default());
    }
}

/// An exchange in progress.
pub(crate) struct Exchange {
    capturer: Capturer,
    method: String,
    path: String,
    started: Duration,
    started_at: Instant,
    request: Arc<Mutex<Copy>>,
}

impl Exchange {
    /// Tees the request body into the capture.
    pub(crate) fn request_body<B: Body>(&self, body: B) -> Tee<B> {
        Tee { inner: body, copy: Copy::default(), sink: Sink::Request(self.request.clone()), done: false }
    }

    /// Tees the response body; the capture is stored when it ends or is dropped.
    pub(crate) fn response_body<B: Body>(self, status: u16, body: B) -> Tee<B> {
        Tee { inner: body, copy: Copy::default(), sink: Sink::Response(Box::new((self, status))), done: false }
    }
}

enum Sink {
    Request(Arc<Mutex<Copy>>),
    Response(Box<(Exchange, u16)>),
}

/// A body that passes every frame through untouched and keeps a copy.
pub(crate) struct Tee<B: Body> {
    inner: B,
    copy: Copy,
    sink: Sink,
    done: bool,
}

impl<B: Body> Tee<B> {
    fn finish(&mut self, ended: bool) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        self.copy.ended = ended;
        let copy = std::mem::take(&mut self.copy);
        match &self.sink {
            Sink::Request(shared) => *lock(shared) = copy,
            Sink::Response(boxed) => {
                let (ex, status) = &**boxed;
                let request = std::mem::take(&mut *lock(&ex.request));
                let capture = Capture {
                    method: ex.method.clone(),
                    path: ex.path.clone(),
                    truncated: !(request.ended && copy.ended) || request.overflowed || copy.overflowed,
                    request_body: request.bytes,
                    response_body: copy.bytes,
                    status: *status,
                    started: ex.started,
                    elapsed: ex.capturer.clock.now().saturating_duration_since(ex.started_at),
                };
                tracing::debug!(method = %capture.method, path = %capture.path, status = capture.status, truncated = capture.truncated, "exchange captured");
                if !ex.capturer.store.push(capture) {
                    // The store counted and logged it; this only marks the exchange.
                    tracing::debug!(status = *status, "exchange not captured: store refusing");
                }
            }
        }
    }
}

impl<B: Body<Data = Bytes> + Unpin> Body for Tee<B> {
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, B::Error>>> {
        let this = &mut *self;
        let polled = Pin::new(&mut this.inner).poll_frame(cx);
        match &polled {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.copy.add(data);
                }
            }
            Poll::Ready(Some(Err(_))) => this.finish(false),
            Poll::Ready(None) => this.finish(true),
            Poll::Pending => {}
        }
        if this.inner.is_end_stream() {
            this.finish(true);
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl<B: Body> Drop for Tee<B> {
    fn drop(&mut self) {
        // A body hyper never polled to its end (an empty one) still counts as complete.
        self.finish(self.inner.is_end_stream());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn capture(n: u8, body: usize) -> Capture {
        Capture {
            method: "POST".into(),
            path: "/v1/messages".into(),
            request_body: vec![n; body],
            response_body: Vec::new(),
            status: 200,
            started: Duration::ZERO,
            elapsed: Duration::ZERO,
            truncated: false,
        }
    }

    const OVERHEAD: usize = "POST".len() + "/v1/messages".len();

    fn bodies(t: &Taken) -> Vec<u8> {
        t.captures.iter().map(|c| c.request_body[0]).collect()
    }

    #[test]
    fn the_count_limit_refuses_the_newest_and_keeps_the_oldest() {
        let store = CaptureStore::with_limits(Limits { max_captures: 3, max_bytes: usize::MAX });
        let stored: Vec<bool> = (0..10).map(|n| store.push(capture(n, 1))).collect();
        assert_eq!(stored, [true, true, true, false, false, false, false, false, false, false]);
        assert_eq!(store.len(), 3);
        let t = store.take();
        assert_eq!(bodies(&t), [0, 1, 2], "the held run starts at the first exchange");
        assert_eq!(t.refused_after, 7);
    }

    #[test]
    fn the_byte_limit_bounds_memory_however_large_the_captures() {
        let each = 100 + OVERHEAD;
        let store = CaptureStore::with_limits(Limits { max_captures: usize::MAX, max_bytes: each * 4 + 5 });
        for n in 0..50 {
            let _ = store.push(capture(n, 100));
            assert!(store.bytes() <= each * 4 + 5);
        }
        assert_eq!((store.len(), store.bytes()), (4, each * 4));
        assert_eq!(store.take().refused_after, 46);
    }

    #[test]
    fn a_capture_larger_than_the_byte_limit_is_always_refused() {
        let store = CaptureStore::with_limits(Limits { max_captures: 10, max_bytes: 50 });
        assert!(!store.push(capture(0, 51)));
        let t = store.take();
        assert_eq!((t.captures.len(), t.refused_after), (0, 1));
        assert!(store.push(capture(1, 10)));
    }

    #[test]
    fn once_refusing_the_store_stays_closed_so_the_gap_is_always_at_the_end() {
        // A big capture does not fit but a small one would: storing it would put the gap in the
        // middle of the run, where refused_after cannot place it.
        let store = CaptureStore::with_limits(Limits { max_captures: 10, max_bytes: 100 });
        assert!(store.push(capture(1, 10)));
        assert!(!store.push(capture(2, 90)));
        assert!(!store.push(capture(3, 1)), "closed until the next take");
        let t = store.take();
        assert_eq!((bodies(&t), t.refused_after), (vec![1], 2));
        assert!(store.push(capture(4, 1)));
    }

    #[test]
    fn take_returns_captures_in_order_and_frees_the_room() {
        let store = CaptureStore::with_limits(Limits { max_captures: 2, max_bytes: usize::MAX });
        assert!(store.push(capture(1, 1)));
        assert!(store.push(capture(2, 1)));
        assert!(!store.push(capture(3, 1)));
        let first = store.take();
        assert_eq!(bodies(&first), [1, 2]);
        assert_eq!(first.refused_after, 1);
        assert_eq!((store.is_empty(), store.bytes()), (true, 0));
        assert_eq!(store.take(), Taken::default());
        assert!(store.push(capture(4, 1)), "taking frees room");
        let next = store.take();
        assert_eq!((bodies(&next), next.refused_after), (vec![4], 0), "the gap belongs to the first batch only");
    }

    #[test]
    fn the_gap_is_reported_after_the_batch_it_follows() {
        // Fill, refuse k, take: the batch is [held run][gap of k]. Push more: the next batch
        // starts after the gap and has none of its own.
        let store = CaptureStore::with_limits(Limits { max_captures: 4, max_bytes: usize::MAX });
        for n in 0..4 {
            assert!(store.push(capture(n, 1)));
        }
        for n in 4..10 {
            assert!(!store.push(capture(n, 1)));
        }
        let t = store.take();
        assert_eq!((bodies(&t), t.refused_after), (vec![0, 1, 2, 3], 6));
        for n in 10..12 {
            assert!(store.push(capture(n, 1)));
        }
        let t = store.take();
        assert_eq!((bodies(&t), t.refused_after), (vec![10, 11], 0));
    }

    #[test]
    fn a_refusal_racing_a_take_is_counted_in_exactly_one_batch() {
        use std::sync::atomic::AtomicBool;
        use std::thread;
        const PUSHES: u64 = 20_000;
        let store = CaptureStore::with_limits(Limits { max_captures: 1, max_bytes: usize::MAX });
        let done = Arc::new(AtomicBool::new(false));
        let taker = {
            let (store, done) = (store.clone(), done.clone());
            thread::spawn(move || {
                let (mut stored, mut refused) = (0u64, 0u64);
                loop {
                    let finished = done.load(Ordering::SeqCst);
                    let t = store.take();
                    stored += t.captures.len() as u64;
                    refused += t.refused_after;
                    if finished {
                        return (stored, refused);
                    }
                    thread::yield_now();
                }
            })
        };
        let mut accepted = 0u64;
        for _ in 0..PUSHES {
            accepted += u64::from(store.push(capture(0, 1)));
        }
        done.store(true, Ordering::SeqCst);
        let (stored, refused) = taker.join().expect("taker finished");
        assert_eq!(stored, accepted, "every stored capture is handed over once");
        assert_eq!(refused, PUSHES - accepted, "every refusal is in exactly one batch");
    }

    #[test]
    fn stored_bodies_do_not_hold_spare_capacity() {
        // The limit counts len, so capacity must not exceed it: bodies built by doubling would
        // otherwise let real memory reach twice max_bytes.
        let mut c = capture(7, 10);
        c.request_body = {
            let mut v = Vec::with_capacity(4096);
            v.extend_from_slice(&[7; 10]);
            v
        };
        c.response_body = Vec::with_capacity(4096);
        c.response_body.extend_from_slice(b"ok");
        let store = CaptureStore::default();
        assert!(store.push(c));
        let t = store.take();
        let held = &t.captures[0];
        assert_eq!(held.request_body.capacity(), held.request_body.len());
        assert_eq!(held.response_body.capacity(), held.response_body.len());
    }

    #[test]
    fn defaults_are_documented_values() {
        let l = CaptureStore::default().limits();
        assert_eq!((l.max_captures, l.max_bytes), (1024, 256 * 1024 * 1024));
    }

    #[test]
    fn taking_does_not_block_exchanges_that_finish() {
        use std::sync::atomic::AtomicBool;
        use std::thread;
        // Large bodies make a copy under the lock expensive; the writers must still all finish
        // while a taker keeps draining, and every stored capture is seen exactly once.
        let store = CaptureStore::with_limits(Limits { max_captures: usize::MAX, max_bytes: usize::MAX });
        let done = Arc::new(AtomicBool::new(false));
        let taker = {
            let (store, done) = (store.clone(), done.clone());
            thread::spawn(move || {
                let mut got = Vec::new();
                loop {
                    let finished = done.load(Ordering::SeqCst);
                    got.extend(store.take().captures);
                    if finished {
                        return got;
                    }
                    thread::yield_now();
                }
            })
        };
        let writers: Vec<_> = (0..8u8)
            .map(|w| {
                let store = store.clone();
                thread::spawn(move || {
                    for i in 0..25u8 {
                        let mut c = capture(w, 256 * 1024);
                        c.request_body[0] = i;
                        assert!(store.push(c));
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().expect("writer finished");
        }
        done.store(true, Ordering::SeqCst);
        let got = taker.join().expect("taker finished");
        assert_eq!(got.len(), 8 * 25);
        assert!(store.is_empty());
        // Per writer, captures come out in the order that writer pushed them.
        for w in 0..8u8 {
            let seq: Vec<u8> = got.iter().filter(|c| c.request_body[1] == w).map(|c| c.request_body[0]).collect();
            assert_eq!(seq, (0..25).collect::<Vec<u8>>());
        }
    }
}
