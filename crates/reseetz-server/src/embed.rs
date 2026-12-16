//! Embedding the Messages proxy in another Rust program (#20).
//!
//! [`ProxyServer`] starts the pass-through proxy on a local listener inside the caller's tokio
//! runtime, so a program can put reseetz in the path of its own model calls without running a
//! separate `reseetz proxy` process. It wraps [`serve_proxy`] and therefore
//! keeps the same rules: plaintext HTTP is refused on a non-loopback listener unless
//! [`ServeOptions::tls`](crate::ServeOptions::tls) carries a TLS config, and shutdown drains
//! in-flight requests for at most
//! [`ServeOptions::shutdown_timeout`](crate::ServeOptions::shutdown_timeout).
//!
//! The caller wires the rest: an [`Upstream`] for the provider, and
//! optionally a [`Capturer`](crate::capture::Capturer) over a
//! [`CaptureStore`](crate::capture::CaptureStore) with a
//! [`ReceiptSigner`](crate::signing::ReceiptSigner) so exchanges are captured and signed as
//! receipts. An ancestor that only wants forwarding can build the `Upstream` directly without a
//! capturer. The full runnable wiring is in `crates/reseetz-server/examples/embed.rs`.
//!
//! ```text
//! let store = CaptureStore::default();
//! let capturer = Capturer::new(store.clone(), Arc::new(reseetz_core::clock::System))
//!     .with_signer(Arc::new(signer));
//! let upstream = Upstream::new("https://api.anthropic.com", ClientOptions::default())?
//!     .with_capture(capturer);
//! let proxy = ProxyServer::bind(upstream, "127.0.0.1:0".parse()?, ServeOptions::default()).await?;
//! let base_url = proxy.base_url();
//! // ... point the agent at `base_url` ...
//! proxy.shutdown().await?;
//! ```

use crate::proxy::{self, Upstream};
use crate::serve::{ServeOptions, check_plaintext_listener, serve_proxy};
use std::net::SocketAddr;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// A running Messages proxy bound to a local address.
///
/// Created with [`ProxyServer::bind`]. The listener is accepting connections as soon as `bind`
/// returns (the server task runs on the caller's runtime). Call [`ProxyServer::shutdown`] to
/// stop accepting, drain in-flight requests and observe the server's result; dropping the handle
/// also signals shutdown even if the future is never awaited (the task then detaches and drains
/// on its own).
pub struct ProxyServer {
    addr: SocketAddr,
    stop: watch::Sender<bool>,
    task: JoinHandle<std::io::Result<()>>,
}

impl ProxyServer {
    /// Binds `addr` and starts serving the proxy for `upstream` with `options` on the current
    /// tokio runtime.
    ///
    /// Port `0` picks a free port; read it back with [`ProxyServer::local_addr`] or
    /// [`ProxyServer::base_url`]. Plaintext HTTP is refused on a non-loopback address unless
    /// `options.tls` is set; the bound address is checked before the server task is spawned, so a
    /// refused bind returns an [`std::io::Error`] of kind [`std::io::ErrorKind::InvalidInput`]
    /// immediately and leaves the listener dropped.
    pub async fn bind(upstream: Upstream, addr: SocketAddr, options: ServeOptions) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr).await?;
        let local = listener.local_addr()?;
        // Check before spawning: a refused address must fail the call itself, not a detached task.
        check_plaintext_listener(local, options.tls.is_some())?;
        let (stop, mut rx) = watch::channel(false);
        let app = proxy::router(upstream);
        let task = tokio::spawn(serve_proxy(listener, app, options, async move {
            let _ = rx.wait_for(|stopped| *stopped).await;
        }));
        Ok(ProxyServer { addr: local, stop, task })
    }

    /// The local address the proxy is listening on.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// The plaintext base URL for the proxy, `http://<local_addr>`, with IPv6 addresses
    /// bracketed by [`SocketAddr`]'s formatting.
    ///
    /// This helper is the plaintext loopback URL. When the proxy was started with
    /// `ServeOptions::tls`, callers build the `https://` base URL their clients trust instead;
    /// this method still returns the `http://` form.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Stops accepting connections, drains in-flight requests for at most
    /// `ServeOptions::shutdown_timeout`, and returns the server's result.
    ///
    /// Signals the server task and awaits it. A panic inside the server task is reported as an
    /// [`std::io::Error`] with kind [`std::io::ErrorKind::Other`].
    pub async fn shutdown(mut self) -> std::io::Result<()> {
        self.stop.send_replace(true);
        (&mut self.task).await.map_err(|e| std::io::Error::other(format!("proxy server task failed: {e}")))?
    }
}

impl Drop for ProxyServer {
    fn drop(&mut self) {
        // Dropping the handle without awaiting `shutdown` still stops the server: the task keeps
        // running only long enough to drain in-flight connections, then finishes detached.
        self.stop.send_replace(true);
    }
}
