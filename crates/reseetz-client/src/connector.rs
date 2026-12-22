use crate::Error;
use crate::stream::{Conn, Stream, Timeouts, target};
use http::Uri;
use hyper_util::rt::TokioIo;
use reseetz_tls::rustls::ClientConfig;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

/// hyper's connector for [`Stream`]: TCP, then rustls for `https` URIs, reporting ALPN `h2` to the
/// pool. The proxy in `reseetz-server` builds its pooled `hyper_util` client on it.
#[derive(Clone)]
pub struct Connector {
    tls: Arc<ClientConfig>,
    timeouts: Timeouts,
}

impl Connector {
    /// A connector that trusts per `tls` and bounds connect and handshake by the default
    /// [`Timeouts`].
    pub fn new(tls: Arc<ClientConfig>) -> Self {
        Self::with_timeouts(tls, Timeouts::default())
    }

    /// Like [`Connector::new`], with the given limits.
    pub fn with_timeouts(tls: Arc<ClientConfig>, timeouts: Timeouts) -> Self {
        Connector { tls, timeouts }
    }
}

impl tower::Service<Uri> for Connector {
    type Response = Conn;
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<Conn, Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let tls = self.tls.clone();
        let timeouts = self.timeouts;
        Box::pin(async move {
            let (secure, host, port) = target(&uri, &["https"], &["http"])?;
            let stream = Stream::connect_with(&host, port, secure.then_some(tls), timeouts).await?;
            Ok(Conn(TokioIo::new(stream)))
        })
    }
}
