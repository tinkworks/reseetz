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
//! exchange the upstream never answered is not captured: no provider said anything.

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use reseetz_core::clock::{SharedClock, lock};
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

/// The captures taken so far, in the order their responses finished.
#[derive(Clone, Default)]
pub struct CaptureStore {
    inner: Arc<Mutex<Vec<Capture>>>,
}

impl CaptureStore {
    pub fn push(&self, capture: Capture) {
        lock(&self.inner).push(capture);
    }

    pub fn snapshot(&self) -> Vec<Capture> {
        lock(&self.inner).clone()
    }

    pub fn len(&self) -> usize {
        lock(&self.inner).len()
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.inner).is_empty()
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
                ex.capturer.store.push(capture);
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
