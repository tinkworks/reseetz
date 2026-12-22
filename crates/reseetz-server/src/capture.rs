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
//! or is dropped (the agent hung up), with timing read from the injected [`SharedClock`]. The
//! request copy is kept as it arrives, so a provider that answers before the request ends leaves
//! a capture holding the prefix received by then.
//!
//! An exchange the upstream never answered is captured only when the agent cut its request
//! short after the upstream client had started reading the body: the request body failed (the
//! agent stopped sending, or hung up, before the length it promised), or the agent went away, so
//! the server dropped [`forward`](crate::proxy::forward) and the upstream client then dropped the
//! request body before its end without reading it to the error (an HTTP/2 agent in front of an
//! HTTP/1.1 upstream). The capture holds the prefix received, status [`NO_RESPONSE`] and no
//! response body, and is flagged truncated. A request body whose end passed is never counted as
//! cut, and neither is one the upstream client never read (its connection or TLS handshake was
//! still pending): it may have arrived whole, and nothing of it passed. One the agent sent whole
//! is not captured: no provider said anything, and the agent did nothing a capture could show.
//! Every exchange is stored at most once. The store is bounded ([`Limits`]) and is emptied by
//! [`CaptureStore::take`].

pub use crate::signing::ReceiptSigner;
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

/// [`Capture::status`] of an exchange no response came for: the agent cut its request short and
/// the upstream request failed. Not an HTTP status, so a receipt writer cannot mistake it for one.
pub const NO_RESPONSE: u16 = 0;

/// The words of the Messages API's routes, the only parts of a path that are logged.
const ROUTE_WORDS: &[&str] = &["batches", "cancel", "complete", "content", "count_tokens", "files", "messages", "models", "results", "v1"];

/// `path` for a log line or `Debug` output: each segment that is not a known route word is `*`. An agent
/// can put anything in a path, a key included, and nothing scans a log line.
fn shown_path(path: &str) -> String {
    let shown = |s: &str| if s.is_empty() || ROUTE_WORDS.contains(&s) { s.to_owned() } else { "*".to_owned() };
    path.split('/').map(shown).collect::<Vec<_>>().join("/")
}

/// `method` for a log line or `Debug` output: HTTP takes any token as a method.
fn shown_method(method: &str) -> &str {
    let known = ["CONNECT", "DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT", "TRACE"];
    if known.contains(&method) { method } else { "*" }
}

/// One request and the response it got. Its `Debug` output has the lengths of the bodies, not the bodies.
#[derive(Clone, PartialEq, Eq)]
pub struct Capture {
    /// `GET`, `POST`, ...
    pub method: String,
    /// The request path, without its query.
    pub path: String,
    pub request_body: Vec<u8>,
    pub response_body: Vec<u8>,
    /// The upstream response status, or [`NO_RESPONSE`] when none came.
    pub status: u16,
    /// When the request arrived: wall time since the Unix epoch, from the injected clock.
    pub started: Duration,
    /// From the request's arrival to the end of the response body, on the clock's monotonic time.
    pub elapsed: Duration,
    /// `false` when both bodies are here in full; `true` when one hit [`MAX_BODY_BYTES`] or ended
    /// early (a hang-up, a body error), or when no response came ([`NO_RESPONSE`]).
    pub truncated: bool,
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Capture")
            .field("method", &shown_method(&self.method))
            .field("path", &shown_path(&self.path))
            .field("request_len", &self.request_body.len())
            .field("response_len", &self.response_body.len())
            .field("status", &self.status)
            .field("started", &self.started)
            .field("elapsed", &self.elapsed)
            .field("truncated", &self.truncated)
            .finish()
    }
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

/// The least `max_bytes` a store accepts: two full bodies ([`MAX_BODY_BYTES`] each) plus
/// [`CAPTURE_OVERHEAD_ALLOWANCE`] for the method and path. A smaller limit could refuse one
/// large exchange, and a refusal closes the store until the next take, so a single oversize
/// response would stop all capture. [`CaptureStore::with_limits`] rejects anything below it.
pub const MIN_MAX_BYTES: usize = 2 * MAX_BODY_BYTES + CAPTURE_OVERHEAD_ALLOWANCE;

/// Room [`MIN_MAX_BYTES`] leaves for a capture's method and path (the request line).
pub const CAPTURE_OVERHEAD_ALLOWANCE: usize = 64 * 1024;

/// What a [`CaptureStore`] may hold: both limits apply, whichever is reached first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most captures held at once.
    pub max_captures: usize,
    /// The most bytes held at once, counted by [`Capture::size`]. At least [`MIN_MAX_BYTES`].
    pub max_bytes: usize,
}

/// [`CaptureStore::with_limits`] refused its limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "max_bytes {max_bytes} is below the minimum {MIN_MAX_BYTES} (two {MAX_BODY_BYTES}-byte bodies plus the request line): one large exchange would be refused and close the store until the next take"
)]
pub struct LimitsError {
    /// The rejected `max_bytes`.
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
    /// Every exchange ever refused by this store. Unlike `refused`, `take` never resets it: it
    /// is the monotonic sample a receipt signer diffs against its previous receipt's sample to
    /// record how many refusals fell between two receipts (docs/receipt.md, version 2).
    refused_total: u64,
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
        Self::unchecked(Limits::default())
    }
}

impl CaptureStore {
    /// A store holding at most `limits`. Fails when `max_bytes` is below [`MIN_MAX_BYTES`]: a
    /// capture can be that large, and refusing it closes the store until the next take.
    /// `max_captures` may be anything, `0` included (the store then refuses everything).
    pub fn with_limits(limits: Limits) -> Result<Self, LimitsError> {
        if limits.max_bytes < MIN_MAX_BYTES {
            return Err(LimitsError { max_bytes: limits.max_bytes });
        }
        Ok(Self::unchecked(limits))
    }

    fn unchecked(limits: Limits) -> Self {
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
        let size = capture.size();
        let limits = self.inner.limits;
        // `Capture::size` counts lengths, which shrinking does not change, so whether it fits is
        // known before any copy. Ask first (closed or too big: refuse without touching the
        // bodies, which can be 64 MiB), shrink outside the lock, then ask again under it.
        let fits = |held: &Held| {
            held.refused == 0 && held.queue.len() < limits.max_captures && size <= limits.max_bytes.saturating_sub(held.bytes)
        };
        let refusal = {
            let mut held = lock(&self.inner.held);
            if fits(&held) { None } else { Some(Self::refuse(&mut held)) }
        };
        let (refused, held_captures, held_bytes) = if let Some(r) = refusal {
            r
        } else {
            // Bodies grow by doubling; give back the spare capacity so `max_bytes` bounds real memory.
            capture.request_body.shrink_to_fit();
            capture.response_body.shrink_to_fit();
            let mut held = lock(&self.inner.held);
            if fits(&held) {
                held.bytes += size;
                held.queue.push_back(capture);
                return true;
            }
            Self::refuse(&mut held)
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

    /// Counts a refusal and returns it with what is held, for the log line. The monotonic
    /// total counts the same event; only the per-take count is reset by a take.
    fn refuse(held: &mut Held) -> (u64, usize, usize) {
        held.refused = held.refused.saturating_add(1);
        held.refused_total = held.refused_total.saturating_add(1);
        (held.refused, held.queue.len(), held.bytes)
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

    /// Every exchange this store has ever refused, across all takes. Monotonic: a take frees
    /// room and resets the per-take count, never this total. A receipt signer samples it
    /// before signing and records the difference from its previous sample as the gap between
    /// two receipts.
    pub fn refused_total(&self) -> u64 {
        lock(&self.inner.held).refused_total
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
    signer: Option<Arc<ReceiptSigner>>,
}

impl Capturer {
    /// A capturer with no signer: captures are stored in memory exactly as before, and nothing
    /// is written anywhere.
    pub fn new(store: CaptureStore, clock: SharedClock) -> Self {
        Capturer { store, clock, signer: None }
    }

    /// Also signs each completed capture into a receipt (see [`crate::signing`], #4). Signing
    /// happens at capture time, before and independent of whether the store accepts the
    /// capture, and never changes or fails the exchange.
    #[must_use]
    pub fn with_signer(mut self, signer: Arc<ReceiptSigner>) -> Self {
        self.signer = Some(signer);
        self
    }

    /// Starts an exchange: reads the clock now and keeps only the method and path.
    pub(crate) fn begin(&self, method: &http::Method, uri: &http::Uri) -> Exchange {
        tracing::trace!(method = shown_method(method.as_str()), path = shown_path(uri.path()), "exchange begun");
        Exchange {
            shared: Arc::new(ExchangeShared {
                capturer: self.clone(),
                method: method.as_str().to_string(),
                path: uri.path().to_string(),
                started: self.clock.unix(),
                started_at: self.clock.now(),
                progress: Mutex::default(),
            }),
            outcome: Outcome::Abandoned,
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

/// An exchange in progress. Dropped without [`Exchange::response_body`], it was never answered:
/// after [`Exchange::upstream_failed`] because the upstream request failed, otherwise because
/// `forward` was dropped (the agent went away) before an answer came.
pub(crate) struct Exchange {
    shared: Arc<ExchangeShared>,
    outcome: Outcome,
}

/// What became of an [`Exchange`] by the time it is dropped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// `forward` was dropped while it waited: the agent went away.
    Abandoned,
    /// The upstream request failed and `forward` returned the error.
    Failed,
    /// A response came; its body carries the exchange on.
    Answered,
}

/// What the request side, the response side and [`forward`](crate::proxy::forward) share.
struct ExchangeShared {
    capturer: Capturer,
    method: String,
    path: String,
    started: Duration,
    started_at: Instant,
    progress: Mutex<Progress>,
}

/// How far the exchange has got. Whoever completes it stores the one capture, under this lock.
#[derive(Default)]
struct Progress {
    /// The request body received so far, added frame by frame so an answer that comes before the
    /// request ends still finds its prefix.
    request: Copy,
    /// The request body ended with an error: the agent stopped sending before the end.
    request_cut: bool,
    /// The request body was dropped before its end, with no error seen, after the upstream client
    /// had started reading it (it stopped reading). A cut only when the exchange was also
    /// [`abandoned`](Progress::abandoned). A body dropped before the upstream client read it at all
    /// (the connection or its TLS handshake was still pending) is not: it may have arrived whole.
    request_dropped: bool,
    /// No response came: the upstream request failed, or `forward` was dropped before one did.
    unanswered: bool,
    /// `forward` was dropped before an answer or an upstream failure: the agent went away.
    abandoned: bool,
    /// The capture was handed to the store (stored or refused). Nothing is added or stored after.
    stored: bool,
}

impl Exchange {
    /// Tees the request body into the capture.
    pub(crate) fn request_body<B: Body>(&self, body: B) -> Tee<B> {
        Tee { inner: body, copy: Copy::default(), sink: Sink::Request(self.shared.clone()), read: false, done: false }
    }

    /// Tees the response body; the capture is stored when it ends or is dropped.
    pub(crate) fn response_body<B: Body>(mut self, status: u16, body: B) -> Tee<B> {
        self.outcome = Outcome::Answered;
        Tee { inner: body, copy: Copy::default(), sink: Sink::Response(Box::new((self, status))), read: false, done: false }
    }
}

impl Exchange {
    /// The upstream request failed: no response will come, and the agent did not go away. A
    /// request body the upstream client then drops before its end is not a cut.
    pub(crate) fn upstream_failed(mut self) {
        self.outcome = Outcome::Failed;
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        match self.outcome {
            Outcome::Answered => {}
            Outcome::Failed => self.shared.unanswered(false),
            Outcome::Abandoned => {
                let (method, path) = (shown_method(&self.shared.method), shown_path(&self.shared.path));
                tracing::debug!(method, path, "exchange abandoned: the agent went away");
                self.shared.unanswered(true);
            }
        }
    }
}

impl Progress {
    /// The agent cut its request short: its body failed, or was dropped before its end, after the
    /// upstream client had started reading it, and the agent went away. Either way the request
    /// side is finished.
    fn request_cut(&self) -> bool {
        self.request_cut || (self.request_dropped && self.abandoned)
    }
}

impl ExchangeShared {
    /// Request bytes as they pass, up to [`MAX_BODY_BYTES`]; none once the capture is stored.
    fn add_request(&self, data: &[u8]) {
        let mut p = lock(&self.progress);
        if !p.stored {
            p.request.add(data);
        }
    }

    /// The request body ended (`ended`), failed (`cut`), or was dropped before either; `read` when
    /// the upstream client had started reading it. A cut request that already went unanswered is
    /// stored now.
    fn request_finished(&self, ended: bool, cut: bool, read: bool) {
        let request = {
            let mut p = lock(&self.progress);
            p.request.ended = ended;
            p.request_cut |= cut;
            p.request_dropped |= read && !ended && !cut;
            if !(p.request_cut() && p.unanswered) || std::mem::replace(&mut p.stored, true) {
                return;
            }
            std::mem::take(&mut p.request)
        };
        self.store(None, request, Copy::default());
    }

    /// No response will come; `abandoned` when the agent went away. A cut request is stored now,
    /// or when its body finishes failing or is dropped. An unanswered request the agent sent whole
    /// is not captured: no provider said anything.
    fn unanswered(&self, abandoned: bool) {
        let request = {
            let mut p = lock(&self.progress);
            p.unanswered = true;
            p.abandoned |= abandoned;
            if !p.request_cut() || std::mem::replace(&mut p.stored, true) {
                return;
            }
            std::mem::take(&mut p.request)
        };
        self.store(None, request, Copy::default());
    }

    /// The response body ended or was dropped: stores it with the request received so far.
    fn answered(&self, status: u16, response: Copy) {
        let request = {
            let mut p = lock(&self.progress);
            if std::mem::replace(&mut p.stored, true) {
                return;
            }
            std::mem::take(&mut p.request)
        };
        self.store(Some(status), request, response);
    }

    /// The one way a capture reaches the store. `status` is `None` when no response came.
    fn store(&self, status: Option<u16>, request: Copy, response: Copy) {
        let capture = Capture {
            method: self.method.clone(),
            path: self.path.clone(),
            truncated: status.is_none() || !(request.ended && response.ended) || request.overflowed || response.overflowed,
            request_body: request.bytes,
            response_body: response.bytes,
            status: status.unwrap_or(NO_RESPONSE),
            started: self.started,
            elapsed: self.capturer.clock.now().saturating_duration_since(self.started_at),
        };
        let (truncated, status) = (capture.truncated, capture.status);
        if let Some(signer) = &self.capturer.signer {
            // Sign at capture time, before and independent of the store push below: the receipt
            // file is the durable record even when the store refuses this capture. A refusal is
            // counted and logged inside the signer; it never changes or fails the exchange.
            // The refused-total sample is taken immediately before signing (and so before this
            // capture's own push): a refusal caused by this push lands in the NEXT receipt's
            // refused field, by the snapshot semantics of docs/receipt.md (version 2).
            let refused_total = self.capturer.store.refused_total();
            let _ = signer.sign_capture(&capture, refused_total);
        }
        if self.capturer.store.push(capture) {
            // Method and path only: no header, body or query.
            tracing::debug!(method = shown_method(&self.method), path = shown_path(&self.path), status, truncated, "exchange captured");
        } else {
            // The store counted and logged it; this only marks the exchange.
            tracing::debug!(status, "exchange not captured: store refusing");
        }
    }
}

enum Sink {
    Request(Arc<ExchangeShared>),
    Response(Box<(Exchange, u16)>),
}

/// A body that passes every frame through untouched and keeps a copy.
pub(crate) struct Tee<B: Body> {
    inner: B,
    /// The response copy. The request copy lives in the exchange, so the response side sees it.
    copy: Copy,
    sink: Sink,
    /// `poll_frame` was called: the reader had started reading the body.
    read: bool,
    done: bool,
}

impl<B: Body> Tee<B> {
    fn add(&mut self, data: &[u8]) {
        match &self.sink {
            Sink::Request(shared) => shared.add_request(data),
            Sink::Response(_) => self.copy.add(data),
        }
    }

    /// The body ended (`ended`), failed (`failed`), or was dropped before either.
    fn finish(&mut self, ended: bool, failed: bool) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        match &self.sink {
            Sink::Request(shared) => shared.request_finished(ended, failed, self.read),
            Sink::Response(boxed) => {
                let (ex, status) = &**boxed;
                let mut copy = std::mem::take(&mut self.copy);
                copy.ended = ended;
                ex.shared.answered(*status, copy);
            }
        }
    }
}

impl<B: Body<Data = Bytes> + Unpin> Body for Tee<B> {
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, B::Error>>> {
        let this = &mut *self;
        this.read = true;
        let polled = Pin::new(&mut this.inner).poll_frame(cx);
        match &polled {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.add(data);
                }
            }
            Poll::Ready(Some(Err(_))) => this.finish(false, true),
            Poll::Ready(None) => this.finish(true, false),
            Poll::Pending => {}
        }
        if this.inner.is_end_stream() {
            this.finish(true, false);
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
        // A body whose end passed (an empty one too, even unpolled) counts as complete. Any other
        // is dropped short of its end: a cut if it had been read and the agent went away (see
        // `Progress::request_cut`).
        self.finish(self.inner.is_end_stream(), false);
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
        let store = CaptureStore::unchecked(Limits { max_captures: 3, max_bytes: usize::MAX });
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
        let store = CaptureStore::unchecked(Limits { max_captures: usize::MAX, max_bytes: each * 4 + 5 });
        for n in 0..50 {
            let _ = store.push(capture(n, 100));
            assert!(store.bytes() <= each * 4 + 5);
        }
        assert_eq!((store.len(), store.bytes()), (4, each * 4));
        assert_eq!(store.take().refused_after, 46);
    }

    #[test]
    fn a_capture_larger_than_the_byte_limit_is_always_refused() {
        let store = CaptureStore::unchecked(Limits { max_captures: 10, max_bytes: 50 });
        assert!(!store.push(capture(0, 51)));
        let t = store.take();
        assert_eq!((t.captures.len(), t.refused_after), (0, 1));
        assert!(store.push(capture(1, 10)));
    }

    #[test]
    fn once_refusing_the_store_stays_closed_so_the_gap_is_always_at_the_end() {
        // A big capture does not fit but a small one would: storing it would put the gap in the
        // middle of the run, where refused_after cannot place it.
        let store = CaptureStore::unchecked(Limits { max_captures: 10, max_bytes: 100 });
        assert!(store.push(capture(1, 10)));
        assert!(!store.push(capture(2, 90)));
        assert!(!store.push(capture(3, 1)), "closed until the next take");
        let t = store.take();
        assert_eq!((bodies(&t), t.refused_after), (vec![1], 2));
        assert!(store.push(capture(4, 1)));
    }

    #[test]
    fn take_returns_captures_in_order_and_frees_the_room() {
        let store = CaptureStore::unchecked(Limits { max_captures: 2, max_bytes: usize::MAX });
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
        let store = CaptureStore::unchecked(Limits { max_captures: 4, max_bytes: usize::MAX });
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

    /// One attempt: a pusher numbers its captures and records each outcome while a taker drains.
    /// Returns how many pushes were stored; panics when a refusal is lost, counted twice or
    /// counted in the wrong batch.
    fn race_once(pushes: u32) -> u32 {
        use std::sync::atomic::AtomicBool;
        use std::thread;
        let store = CaptureStore::unchecked(Limits { max_captures: 2, max_bytes: usize::MAX });
        let done = Arc::new(AtomicBool::new(false));
        let taker = {
            let (store, done) = (store.clone(), done.clone());
            thread::spawn(move || {
                // One entry per take: the sequence numbers it held and its refused_after.
                let mut batches: Vec<(Vec<u32>, u64)> = Vec::new();
                loop {
                    let finished = done.load(Ordering::SeqCst);
                    let t = store.take();
                    let seqs = t.captures.iter().map(|c| u32::from_le_bytes(c.request_body[..4].try_into().expect("4 bytes"))).collect();
                    batches.push((seqs, t.refused_after));
                    if finished {
                        return batches;
                    }
                    thread::yield_now();
                }
            })
        };
        let mut outcomes = Vec::new();
        for n in 0..pushes {
            let mut c = capture(0, 4);
            c.request_body = n.to_le_bytes().to_vec();
            outcomes.push(store.push(c));
            // Give the taker a turn even on one core.
            thread::yield_now();
        }
        done.store(true, Ordering::SeqCst);
        let batches = taker.join().expect("taker finished");

        // Walk the pushes in order. Each batch must be a run of stored pushes followed by exactly
        // `refused_after` refusals, and the next batch must begin right where it ended.
        let mut next = 0usize;
        for (seqs, refused_after) in &batches {
            let stored = seqs.len();
            let refused = usize::try_from(*refused_after).expect("fits");
            let end = next + stored + refused;
            assert!(end <= outcomes.len(), "a batch claims pushes that never happened");
            let expect_seqs: Vec<u32> = (next..next + stored).map(|n| u32::try_from(n).expect("fits")).collect();
            assert_eq!(seqs, &expect_seqs, "the held run is contiguous from the first push not yet taken");
            assert!(outcomes[next..next + stored].iter().all(|ok| *ok), "held captures were accepted");
            assert!(outcomes[next + stored..end].iter().all(|ok| !*ok), "this batch's refusals are the pushes right after its run");
            next = end;
        }
        assert_eq!(next, outcomes.len(), "every push is in exactly one batch");
        u32::try_from(outcomes.iter().filter(|ok| **ok).count()).expect("fits")
    }

    #[test]
    fn a_refusal_racing_a_take_is_counted_in_exactly_one_batch() {
        // Each attempt checks every refusal is in the batch whose take followed it. The check only
        // means something if pushes and takes interleaved, so retry (bounded) until they did:
        // with room for 2, more than 2 stored means a take reopened the store mid-run, and fewer
        // than PUSHES means pushes were refused while it was closed.
        const PUSHES: u32 = 2_000;
        const ATTEMPTS: usize = 50;
        for _ in 0..ATTEMPTS {
            let accepted = race_once(PUSHES);
            if accepted > 2 && accepted < PUSHES {
                return;
            }
        }
        panic!("pushes and takes never interleaved in {ATTEMPTS} attempts, so the race was not exercised");
    }

    #[test]
    fn max_bytes_below_one_full_capture_is_rejected() {
        let limits = |max_bytes| Limits { max_captures: 10, max_bytes };
        assert_eq!(CaptureStore::with_limits(limits(MIN_MAX_BYTES - 1)).err(), Some(LimitsError { max_bytes: MIN_MAX_BYTES - 1 }));
        assert!(CaptureStore::with_limits(limits(0)).is_err());
        let err = CaptureStore::with_limits(limits(1)).err().expect("rejected").to_string();
        assert!(err.contains("below the minimum"), "{err}");
        assert!(CaptureStore::with_limits(limits(MIN_MAX_BYTES)).is_ok());
        assert!(CaptureStore::with_limits(limits(usize::MAX)).is_ok());
        assert!(CaptureStore::with_limits(Limits { max_captures: 0, max_bytes: MIN_MAX_BYTES }).is_ok());
        const { assert!(DEFAULT_MAX_BYTES >= MIN_MAX_BYTES, "the default must itself be accepted") };
    }

    #[test]
    fn a_store_at_the_minimum_still_takes_the_largest_capture() {
        let store = CaptureStore::with_limits(Limits { max_captures: 1, max_bytes: MIN_MAX_BYTES }).expect("minimum accepted");
        let mut c = capture(1, MAX_BODY_BYTES);
        c.response_body = vec![2; MAX_BODY_BYTES];
        assert!(store.push(c), "one full-size exchange must not close the store");
        assert_eq!(store.take().refused_after, 0);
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

    /// A body of `chunks`, then an error when `fail` is set (the agent stopped sending).
    fn body(chunks: &[&[u8]], fail: bool) -> impl Body<Data = Bytes, Error = std::io::Error> + Unpin + use<> {
        let mut frames: Vec<Result<Frame<Bytes>, std::io::Error>> =
            chunks.iter().map(|c| Ok(Frame::data(Bytes::copy_from_slice(c)))).collect();
        if fail {
            frames.push(Err(std::io::Error::other("agent stopped sending")));
        }
        http_body_util::StreamBody::new(futures_util::stream::iter(frames))
    }

    /// Polls `body` to its end or first error.
    fn drain<B: Body<Data = Bytes> + Unpin>(body: &mut B) {
        use futures_util::FutureExt;
        use http_body_util::BodyExt;
        while let Some(frame) = body.frame().now_or_never().expect("ready") {
            if frame.is_err() {
                return;
            }
        }
    }

    fn exchange() -> (CaptureStore, Exchange) {
        let store = CaptureStore::default();
        let capturer = Capturer::new(store.clone(), Arc::new(reseetz_core::clock::Fake::default()));
        let ex = capturer.begin(&http::Method::POST, &"/v1/messages?key=x".parse().expect("uri"));
        (store, ex)
    }

    #[test]
    fn a_cut_request_never_answered_is_stored_once_whichever_side_finishes_first() {
        for request_first in [true, false] {
            let (store, ex) = exchange();
            let mut request = ex.request_body(body(&[b"ab", b"cd"], true));
            if request_first {
                drain(&mut request);
                drop(ex);
            } else {
                drop(ex);
                drain(&mut request);
            }
            drop(request);
            let t = store.take();
            assert_eq!(t.captures.len(), 1, "request first: {request_first}");
            let c = &t.captures[0];
            assert_eq!((c.request_body.as_slice(), c.status, c.truncated), (&b"abcd"[..], NO_RESPONSE, true));
            assert_eq!((c.path.as_str(), c.response_body.len()), ("/v1/messages", 0));
        }
    }

    /// Polls one frame of `body` and returns its data.
    fn first_frame<B: Body<Data = Bytes> + Unpin>(body: &mut B) -> Bytes
    where
        B::Error: std::fmt::Debug,
    {
        use futures_util::FutureExt;
        use http_body_util::BodyExt;
        body.frame().now_or_never().expect("ready").expect("frame").expect("ok").into_data().expect("data")
    }

    #[test]
    fn an_unanswered_request_the_agent_sent_whole_or_was_never_read_is_not_stored() {
        // Read to its end, then the upstream failed or the agent went away: whole either way.
        for abandoned in [true, false] {
            let (store, ex) = exchange();
            let mut request = ex.request_body(body(&[b"ab"], false));
            drain(&mut request);
            if abandoned {
                drop(ex);
            } else {
                ex.upstream_failed();
            }
            drop(request);
            assert!(store.is_empty(), "abandoned {abandoned}");
        }
        // The upstream failed before it read the body (or part of it), and the client dropped it:
        // the agent cut nothing.
        for read_some in [false, true] {
            let (store, ex) = exchange();
            let mut request = ex.request_body(body(&[b"ab", b"cd"], false));
            if read_some {
                assert_eq!(first_frame(&mut request), &b"ab"[..]);
            }
            ex.upstream_failed();
            drop(request);
            assert!(store.is_empty(), "read some {read_some}");
        }
    }

    #[test]
    fn a_request_dropped_short_after_the_agent_went_away_is_stored_once_as_cut() {
        // An HTTP/2 agent hangs up or resets: the server drops `forward` (the exchange is
        // abandoned), and an HTTP/1.1 upstream client drops the request body without reading it
        // to the error. Whichever is dropped first, the prefix is stored once.
        for request_first in [true, false] {
            let (store, ex) = exchange();
            let mut request = ex.request_body(body(&[b"ab", b"cd"], false));
            assert_eq!(first_frame(&mut request), &b"ab"[..]);
            if request_first {
                drop(request);
                drop(ex);
            } else {
                drop(ex);
                drop(request);
            }
            let t = store.take();
            assert_eq!(t.captures.len(), 1, "request first: {request_first}");
            let c = &t.captures[0];
            assert_eq!((c.request_body.as_slice(), c.status, c.truncated), (&b"ab"[..], NO_RESPONSE, true));
            assert_eq!(c.response_body.len(), 0);
        }
    }

    #[test]
    fn a_request_whose_end_passed_is_never_cut_by_its_drop() {
        // The last frame was read (the body says it is at its end) but `None` was never polled.
        let (store, ex) = exchange();
        let mut request = ex.request_body(http_body_util::Full::new(Bytes::from_static(b"abcd")));
        assert_eq!(first_frame(&mut request), &b"abcd"[..]);
        drop(ex);
        drop(request);
        assert!(store.is_empty());
    }

    #[test]
    fn a_request_the_upstream_never_read_is_not_cut_by_the_agent_going_away() {
        // The upstream connection or its TLS handshake is still pending when the agent leaves: the
        // body may have arrived whole, and nothing of it passed. Whichever is dropped first, nothing
        // is stored (#61 review, finding A).
        for request_first in [true, false] {
            let (store, ex) = exchange();
            let request = ex.request_body(body(&[b"ab", b"cd"], false));
            if request_first {
                drop(request);
                drop(ex);
            } else {
                drop(ex);
                drop(request);
            }
            assert!(store.is_empty(), "request first: {request_first}");
        }
    }

    #[test]
    fn a_request_dropped_short_after_the_response_started_keeps_its_prefix_with_the_answer() {
        let (store, ex) = exchange();
        let mut request = ex.request_body(body(&[b"ab", b"cd"], false));
        assert_eq!(first_frame(&mut request), &b"ab"[..]);
        let mut response = ex.response_body(200, body(&[b"first", b"rest"], false));
        assert_eq!(first_frame(&mut response), &b"first"[..]);
        drop(request);
        assert!(store.is_empty(), "stored before the response ended");
        drop(response);
        let t = store.take();
        assert_eq!(t.captures.len(), 1);
        let c = &t.captures[0];
        assert_eq!((c.request_body.as_slice(), c.response_body.as_slice()), (&b"ab"[..], &b"first"[..]));
        assert_eq!((c.status, c.truncated), (200, true));
    }

    #[test]
    fn an_answer_before_the_request_ends_keeps_its_prefix_and_a_later_cut_stores_nothing_more() {
        let (store, ex) = exchange();
        let mut request = ex.request_body(body(&[b"ab", b"cd"], true));
        {
            use futures_util::FutureExt;
            use http_body_util::BodyExt;
            let first = request.frame().now_or_never().expect("ready").expect("frame").expect("ok");
            assert_eq!(first.into_data().expect("data"), &b"ab"[..]);
        }
        let mut response = ex.response_body(200, body(&[b"early"], false));
        drain(&mut response);
        drop(response);
        // The rest of the request arrives and then breaks, after the capture was stored.
        drain(&mut request);
        drop(request);
        let t = store.take();
        assert_eq!(t.captures.len(), 1, "stored once");
        let c = &t.captures[0];
        assert_eq!((c.request_body.as_slice(), c.response_body.as_slice()), (&b"ab"[..], &b"early"[..]));
        assert_eq!((c.status, c.truncated), (200, true));
    }

    #[test]
    fn a_whole_exchange_is_stored_once_and_not_flagged() {
        let (store, ex) = exchange();
        let mut request = ex.request_body(body(&[b"ab", b"cd"], false));
        drain(&mut request);
        drop(request);
        let mut response = ex.response_body(200, body(&[b"ok"], false));
        drain(&mut response);
        drop(response);
        let t = store.take();
        assert_eq!(t.captures.len(), 1);
        let c = &t.captures[0];
        assert_eq!((c.request_body.as_slice(), c.response_body.as_slice(), c.truncated), (&b"abcd"[..], &b"ok"[..], false));
    }

    #[test]
    fn a_cut_request_keeps_at_most_the_body_cap() {
        let (store, ex) = exchange();
        let big = vec![7u8; MAX_BODY_BYTES + 1];
        let mut request = ex.request_body(body(&[&big], true));
        drain(&mut request);
        drop(ex);
        drop(request);
        let c = store.take().captures.remove(0);
        assert_eq!((c.request_body.len(), c.truncated), (MAX_BODY_BYTES, true));
    }

    #[test]
    fn a_capturer_without_a_signer_writes_no_receipts() {
        // No signer is today's behavior byte for byte: nothing is created anywhere.
        let scratch = reseetz_testkit::Scratch::new("capture-nosigner");
        let receipt_dir = scratch.path().join("receipts");
        let (store, ex) = exchange();
        let mut request = ex.request_body(body(&[b"ab"], false));
        drain(&mut request);
        drop(request);
        let mut response = ex.response_body(200, body(&[b"ok"], false));
        drain(&mut response);
        drop(response);
        assert_eq!(store.take().captures.len(), 1);
        assert!(!receipt_dir.exists(), "a signerless capturer created a receipt directory");
    }

    #[test]
    fn a_signed_exchange_writes_a_receipt_even_when_the_store_refuses_it() {
        use ring::signature::{Ed25519KeyPair, KeyPair as _};
        let scratch = reseetz_testkit::Scratch::new("capture-signed-refused");
        let dir = scratch.path().join("receipts");
        let pair = Ed25519KeyPair::from_seed_unchecked(&[9; 32]).expect("32-byte seed");
        let mut signer_pubkey = [0u8; reseetz_receipt::SIGNER_LEN];
        signer_pubkey.copy_from_slice(pair.public_key().as_ref());
        let signer = Arc::new(ReceiptSigner::new(pair, signer_pubkey, dir.clone()));
        // A store that refuses everything: the receipt file is still the durable record (#4).
        let store = CaptureStore::with_limits(Limits { max_captures: 0, max_bytes: MIN_MAX_BYTES }).expect("limits");
        let capturer = Capturer::new(store.clone(), Arc::new(reseetz_core::clock::Fake::default())).with_signer(signer);
        let ex = capturer.begin(&http::Method::POST, &"/v1/messages?key=x".parse().expect("uri"));
        let mut request = ex.request_body(body(&[b"ab", b"cd"], false));
        drain(&mut request);
        drop(request);
        let mut response = ex.response_body(200, body(&[b"ok"], false));
        drain(&mut response);
        drop(response);

        let t = store.take();
        assert_eq!((t.captures.len(), t.refused_after), (0, 1), "the store refused the push");
        let receipt_path = dir.join("00000000000000000000.receipt");
        let receipt = reseetz_receipt::Receipt::parse(&std::fs::read(&receipt_path).expect("receipt was written")).expect("parses");
        let salts = std::fs::read(dir.join("00000000000000000000.receipt.salts")).expect("salts sidecar");
        let mut req_salt = [0u8; reseetz_receipt::SALT_LEN];
        req_salt.copy_from_slice(&salts[..reseetz_receipt::SALT_LEN]);
        assert_eq!(receipt.check_disclosed(0, reseetz_receipt::PART_KIND_REQUEST_BODY, &req_salt, b"abcd"), Ok(()));
    }

    #[test]
    fn chained_receipts_record_store_refusals_between_them() {
        use ring::signature::{Ed25519KeyPair, KeyPair as _};
        let scratch = reseetz_testkit::Scratch::new("capture-chain");
        let dir = scratch.path().join("receipts");
        let pair = Ed25519KeyPair::from_seed_unchecked(&[9; 32]).expect("32-byte seed");
        let mut signer_pubkey = [0u8; reseetz_receipt::SIGNER_LEN];
        signer_pubkey.copy_from_slice(pair.public_key().as_ref());
        let signer = Arc::new(ReceiptSigner::new(pair, signer_pubkey, dir.clone()));
        // Room for exactly one capture: after the first exchange the store refuses until taken.
        let store = CaptureStore::with_limits(Limits { max_captures: 1, max_bytes: MIN_MAX_BYTES }).expect("limits");
        let capturer = Capturer::new(store.clone(), Arc::new(reseetz_core::clock::Fake::default())).with_signer(signer);
        let run_exchange = |capturer: &Capturer| {
            let ex = capturer.begin(&http::Method::POST, &"/v1/messages?key=x".parse().expect("uri"));
            let mut request = ex.request_body(body(&[b"ab", b"cd"], false));
            drain(&mut request);
            drop(request);
            let mut response = ex.response_body(200, body(&[b"ok"], false));
            drain(&mut response);
            drop(response);
        };
        let read_receipt = |seq: u64| {
            let path = dir.join(format!("{seq:020}.receipt"));
            reseetz_receipt::Receipt::parse(&std::fs::read(path).expect("receipt file")).expect("receipt parses")
        };

        // A: stored, signed seq 0 at genesis with no refusals recorded.
        run_exchange(&capturer);
        let a = read_receipt(0);
        assert_eq!(a.body.chain, Some(reseetz_receipt::ChainFields { seq: 0, prev: [0u8; reseetz_receipt::CHAIN_HASH_LEN], refused: 0 }));
        assert_eq!(store.len(), 1);

        // B: the store is full, so B's push is refused — but B is sampled and signed before
        // that push, so B's own receipt still records refused 0. The refusal lands in C's.
        run_exchange(&capturer);
        let b = read_receipt(1);
        assert_eq!(b.body.chain.map(|c| (c.seq, c.refused)), Some((1, 0)));
        assert_eq!(store.refused_total(), 1);

        // C: sampled after B's refusal, so C records gap 1 after seq 1; C's own push is
        // refused too, which lands in D's field.
        run_exchange(&capturer);
        let c = read_receipt(2);
        assert_eq!(c.body.chain.map(|ch| (ch.seq, ch.refused)), Some((2, 1)));
        assert_eq!(store.refused_total(), 2);

        // Taking reopens the store; the take also reports the same 2 refusals after A.
        let taken = store.take();
        assert_eq!((taken.captures.len(), taken.refused_after), (1, 2));

        // D: stored again, links to C, and records the one refusal since C's sample. The sum
        // of the refused fields is exactly the store's refusals before D.
        run_exchange(&capturer);
        let d = read_receipt(3);
        assert_eq!(d.body.chain.map(|ch| (ch.seq, ch.refused)), Some((3, 1)));
        assert_eq!(d.body.chain.expect("chained").prev, c.chain_hash());
        assert_eq!(store.len(), 1, "D was stored after the take reopened the store");

        let report = reseetz_receipt::verify_chain(&[a, b, c, d]);
        assert!(report.is_valid(), "{report:?}");
        assert_eq!(
            report.gaps,
            vec![
                reseetz_receipt::ChainGap { after_seq: Some(1), seq: 2, refused: 1 },
                reseetz_receipt::ChainGap { after_seq: Some(2), seq: 3, refused: 1 },
            ]
        );
        assert_eq!(report.total_refused, 2);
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
        let store = CaptureStore::unchecked(Limits { max_captures: usize::MAX, max_bytes: usize::MAX });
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
