use crate::proxy::ProxyApp;
use axum::Router;
use axum::extract::ConnectInfo;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use hyper_util::server::graceful::GracefulShutdown;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

pub struct ServeOptions {
    /// Serve TLS with this config (its ALPN list decides h2 vs http/1.1). `None` serves plaintext
    /// HTTP/1.1 plus h2c with prior knowledge.
    pub tls: Option<Arc<reseetz_tls::rustls::ServerConfig>>,
    /// How long in-flight connections get to finish after shutdown starts.
    pub shutdown_timeout: Duration,
    pub tls_handshake_timeout: Duration,
}

impl Default for ServeOptions {
    fn default() -> Self {
        ServeOptions { tls: None, shutdown_timeout: Duration::from_secs(10), tls_handshake_timeout: Duration::from_secs(10) }
    }
}

/// Serves `app` on `listener` until `shutdown` resolves, then drains connections for at most
/// `shutdown_timeout`.
pub async fn serve(listener: TcpListener, app: Router, opts: ServeOptions, shutdown: impl Future<Output = ()>) -> std::io::Result<()> {
    serve_with(listener, app, opts, HalfClose::Close, shutdown).await
}

/// What the HTTP/1 server does when an agent half-closes (stops sending, keeps reading).
#[derive(Clone, Copy)]
enum HalfClose {
    /// hyper's default: the connection ends, with any request in flight (the API server).
    Close,
    /// A request whose end has arrived is still served, and its response written; the connection
    /// closes after it (the proxy, #68). A body still short of its length then fails as cut.
    Serve,
}

async fn serve_with(
    listener: TcpListener,
    app: Router,
    opts: ServeOptions,
    half_close: HalfClose,
    shutdown: impl Future<Output = ()>,
) -> std::io::Result<()> {
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10))
        .half_close(matches!(half_close, HalfClose::Serve));
    // RFC 8441: lets `WebSocketUpgrade` accept WebSockets over HTTP/2.
    builder.http2().timer(hyper_util::rt::TokioTimer::new()).enable_connect_protocol();
    let acceptor = opts.tls.map(TlsAcceptor::from);
    let graceful = GracefulShutdown::new();
    let mut shutdown = std::pin::pin!(shutdown);

    loop {
        let (tcp, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(conn) => conn,
                Err(e) => {
                    // EMFILE and friends: back off instead of spinning.
                    tracing::warn!(error = %e, "accept failed");
                    #[expect(clippy::disallowed_methods, reason = "nothing signals that a file descriptor is free again")]
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
            () = &mut shutdown => break,
        };
        let _ = tcp.set_nodelay(true);
        let app = app.clone();
        let builder = builder.clone();
        let acceptor = acceptor.clone();
        let watcher = graceful.watcher();
        let handshake_timeout = opts.tls_handshake_timeout;
        tokio::spawn(async move {
            let svc = hyper::service::service_fn(move |mut req: hyper::Request<Incoming>| {
                req.extensions_mut().insert(ConnectInfo(peer));
                app.clone().oneshot(req)
            });
            let result = match acceptor {
                Some(acceptor) => match tokio::time::timeout(handshake_timeout, acceptor.accept(tcp)).await {
                    Ok(Ok(tls)) => watcher.watch(builder.serve_connection_with_upgrades(TokioIo::new(tls), svc).into_owned()).await,
                    Ok(Err(e)) => {
                        tracing::debug!(%peer, error = %e, "tls handshake failed");
                        return;
                    }
                    Err(_) => {
                        tracing::debug!(%peer, "tls handshake timed out");
                        return;
                    }
                },
                None => watcher.watch(builder.serve_connection_with_upgrades(TokioIo::new(tcp), svc).into_owned()).await,
            };
            if let Err(e) = result {
                tracing::debug!(%peer, error = %e, "connection ended with error");
            }
        });
    }

    drop(listener);
    if tokio::time::timeout(opts.shutdown_timeout, graceful.shutdown()).await.is_ok() {
        tracing::info!("all connections drained");
    } else {
        tracing::warn!("shutdown timeout; dropping remaining connections");
    }
    Ok(())
}

/// Why [`serve_proxy`] refused to start.
#[derive(Debug, thiserror::Error)]
#[error(
    "refusing plaintext http on {addr}, where the agent's API key would cross the network in the clear; \
     configure TLS or bind to a loopback address"
)]
pub struct PlaintextRefused {
    pub addr: SocketAddr,
}

impl From<PlaintextRefused> for std::io::Error {
    fn from(e: PlaintextRefused) -> Self {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, e)
    }
}

/// Plaintext is for loopback only (the listener's counterpart of `Upstream::new` refusing `http` to
/// another host). This checks the *bound* address, never a hostname: `localhost` is resolved
/// before binding, and an unspecified address (`0.0.0.0`, `[::]`) accepts connections from any
/// interface, so it is not loopback. An IPv4-mapped IPv6 address counts as the IPv4 address it maps.
pub fn check_plaintext_listener(addr: SocketAddr, tls: bool) -> Result<(), PlaintextRefused> {
    if tls || addr.ip().to_canonical().is_loopback() { Ok(()) } else { Err(PlaintextRefused { addr }) }
}

/// [`serve`] for the proxy: refuses to start when `opts` has no TLS and the listener is bound to a
/// non-loopback address, since an agent that reaches the proxy over a network would send its
/// `x-api-key` in the clear. [`proxy::router`](crate::proxy::router) returns a [`ProxyApp`], which
/// only this function accepts, so the proxy cannot be served any other way and the check has no
/// override. It looks at the bound address only: host-level forwarding the operator sets up (DNAT,
/// a relay) is outside it.
///
/// Its HTTP/1 server allows a half-close (#68): a request that has arrived whole is forwarded and
/// answered even when the agent stopped sending, or hung up, right after it. TCP does not tell a
/// hang-up with a FIN from a half-close, and the server stops reading once the request is in, so a
/// hang-up is noticed only when the answer is written. HTTP/2 and keep-alive are unchanged.
pub async fn serve_proxy(
    listener: TcpListener,
    app: ProxyApp,
    opts: ServeOptions,
    shutdown: impl Future<Output = ()>,
) -> std::io::Result<()> {
    check_plaintext_listener(listener.local_addr()?, opts.tls.is_some())?;
    serve_with(listener, app.0, opts, HalfClose::Serve, shutdown).await
}

/// Resolves on Ctrl-C or SIGTERM.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    fn tls() -> Arc<reseetz_tls::rustls::ServerConfig> {
        let ss = reseetz_tls::self_signed(&["localhost".into()]).expect("cert");
        reseetz_tls::server_config(ss.identity, &[reseetz_tls::ALPN_HTTP11]).expect("tls")
    }

    /// Runs `serve_proxy` on `bind`: the refusal if there is one, `Ok` once a started server is told to stop.
    async fn start(bind: &str, tls: Option<Arc<reseetz_tls::rustls::ServerConfig>>) -> std::io::Result<()> {
        let listener = TcpListener::bind(bind).await?;
        let (stop, rx) = oneshot::channel::<()>();
        let opts = ServeOptions { tls, ..ServeOptions::default() };
        let mut task = std::pin::pin!(serve_proxy(listener, ProxyApp(Router::new()), opts, async {
            let _ = rx.await;
        }));
        // A refusal is ready on the first poll; a started server is pending until told to stop.
        tokio::select! {
            biased;
            r = &mut task => return r,
            () = std::future::ready(()) => {}
        }
        let _ = stop.send(());
        task.await
    }

    #[tokio::test]
    async fn plaintext_on_a_non_loopback_address_is_refused() {
        for bind in ["0.0.0.0:0", "[::]:0"] {
            // Hosts without IPv6 cannot bind [::]; the address check covers it either way.
            let Ok(probe) = TcpListener::bind(bind).await else { continue };
            drop(probe);
            let err = start(bind, None).await.expect_err(bind);
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{bind}");
            let msg = err.to_string();
            let ip = bind.trim_end_matches(":0");
            assert!(msg.contains(ip) && msg.contains("TLS") && msg.contains("loopback"), "{bind}: {msg}");
        }
    }

    #[test]
    fn a_routable_address_is_refused_and_named() {
        let addr: SocketAddr = "10.0.0.5:8080".parse().expect("addr");
        let err = check_plaintext_listener(addr, false).expect_err("refused");
        assert!(err.to_string().contains("10.0.0.5:8080"), "{err}");
    }

    #[tokio::test]
    async fn plaintext_on_loopback_starts() {
        start("127.0.0.1:0", None).await.expect("ipv4 loopback");
        if TcpListener::bind("[::1]:0").await.is_ok() {
            start("[::1]:0", None).await.expect("ipv6 loopback");
        }
    }

    #[test]
    fn loopback_is_decided_on_the_address() {
        for ok in ["127.0.0.1:80", "127.9.9.9:80", "[::1]:80", "[::ffff:127.0.0.1]:80"] {
            check_plaintext_listener(ok.parse().expect("addr"), false).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for bad in ["0.0.0.0:80", "[::]:80", "10.0.0.5:80", "192.168.1.2:80", "[fe80::1]:80", "[::ffff:10.0.0.5]:80"] {
            assert!(check_plaintext_listener(bad.parse().expect("addr"), false).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn tls_on_a_non_loopback_address_starts() {
        start("0.0.0.0:0", Some(tls())).await.expect("0.0.0.0 with tls");
        check_plaintext_listener("[::]:80".parse().expect("addr"), true).expect("[::] with tls");
    }
}
