//! TLS tunneling, stunnel/ghostunnel style, with optional HTTP/2 multiplexing.
//!
//! ```text
//!  app ──tcp──▶ [client: listen 127.0.0.1:5432] ══tls══▶ [server: listen :8443] ──tcp──▶ upstream
//! ```
//!
//! Two wire modes share one server listener, picked per connection by ALPN:
//!
//! - **raw** (no ALPN): one TLS connection per forwarded TCP connection, relayed to the server's
//!   fixed upstream (or the upstream of the SNI route the client named).
//! - **h2** (ALPN `h2`): one TLS connection carries many streams. Each stream is an HTTP/2
//!   extended CONNECT (RFC 8441) naming its own `host:port` target (see [`target`]); the server
//!   dials it only if its [`Allowlist`] allows it.
//!
//! [`run_server`] terminates TLS (optionally requiring client certificates in every mode) and can
//! pick the certificate and upstream by SNI ([`Route`]). [`run_client`] / [`run_forward`] accept
//! plaintext locally and forward through a [`Connector`], which multiplexes when it can and falls
//! back to raw mode when the server doesn't speak h2 or extended CONNECT. Both stop accepting when
//! `shutdown` resolves and let open connections drain; [`Stats`] counts connections, streams and
//! bytes, and can feed the `reseetz_tunnel_*` Prometheus families.

pub mod allow;
mod client;
mod io;
mod server;
pub mod target;

pub use allow::{Allowlist, Denied, Rule};
pub use client::{ClientOptions, Connector, ConnectorOptions, ForwardOptions, Mode, run_client, run_forward};
pub use io::{BoxStream, IdleTracker, Stream, pipe};
pub use server::{Route, ServerOptions, run_server};

use reseetz_telemetry::metrics::{DirectionLabels, Metrics, TunnelLabels};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;

/// Counters for one side of a tunnel. With [`Stats::with_metrics`], every update also goes to the
/// `reseetz_tunnel_*` families, labeled with the side.
#[derive(Default)]
pub struct Stats {
    /// Connections accepted: local TCP on the client, TLS on the server.
    pub accepted: AtomicU64,
    pub active: AtomicU64,
    pub failed: AtomicU64,
    /// Bytes from the accepting side towards the far side.
    pub bytes_up: AtomicU64,
    /// Bytes from the far side back to the accepting side.
    pub bytes_down: AtomicU64,
    /// Multiplexed streams opened (h2 mode).
    pub streams: AtomicU64,
    /// Streams refused by the allowlist.
    pub denied: AtomicU64,
    /// Streams closed by the idle timeout.
    pub idle_closed: AtomicU64,
    metrics: Option<(Arc<Metrics>, String)>,
}

impl std::fmt::Debug for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stats").field("snapshot", &self.snapshot()).finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatsSnapshot {
    pub accepted: u64,
    pub active: u64,
    pub failed: u64,
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub streams: u64,
    pub denied: u64,
    pub idle_closed: u64,
}

impl Stats {
    /// Stats that also record into `metrics` with `side` = `server` or `client`.
    pub fn with_metrics(metrics: Arc<Metrics>, side: &str) -> Self {
        Stats { metrics: Some((metrics, side.to_string())), ..Default::default() }
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        StatsSnapshot {
            accepted: self.accepted.load(Ordering::Relaxed),
            active: self.active.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            bytes_up: self.bytes_up.load(Ordering::Relaxed),
            bytes_down: self.bytes_down.load(Ordering::Relaxed),
            streams: self.streams.load(Ordering::Relaxed),
            denied: self.denied.load(Ordering::Relaxed),
            idle_closed: self.idle_closed.load(Ordering::Relaxed),
        }
    }

    fn labels(&self) -> Option<(&Metrics, TunnelLabels)> {
        self.metrics.as_ref().map(|(m, side)| (&**m, TunnelLabels { side: side.clone() }))
    }

    fn record_accept(&self) {
        self.accepted.fetch_add(1, Ordering::Relaxed);
        self.active.fetch_add(1, Ordering::Relaxed);
        if let Some((m, l)) = self.labels() {
            m.tunnel_connections.get_or_create(&l).inc();
            m.tunnel_active.get_or_create(&l).inc();
        }
    }

    fn record_close(&self) {
        self.active.fetch_sub(1, Ordering::Relaxed);
        if let Some((m, l)) = self.labels() {
            m.tunnel_active.get_or_create(&l).dec();
        }
    }

    fn record_failure(&self) {
        self.failed.fetch_add(1, Ordering::Relaxed);
        if let Some((m, l)) = self.labels() {
            m.tunnel_failures.get_or_create(&l).inc();
        }
    }

    fn record_stream(&self) {
        self.streams.fetch_add(1, Ordering::Relaxed);
        if let Some((m, l)) = self.labels() {
            m.tunnel_streams.get_or_create(&l).inc();
        }
    }

    fn record_denied(&self) {
        self.denied.fetch_add(1, Ordering::Relaxed);
        if let Some((m, l)) = self.labels() {
            m.tunnel_denied.get_or_create(&l).inc();
        }
    }

    fn record_idle_close(&self) {
        self.idle_closed.fetch_add(1, Ordering::Relaxed);
        if let Some((m, l)) = self.labels() {
            m.tunnel_idle_closed.get_or_create(&l).inc();
        }
    }

    fn record_bytes(&self, up: u64, down: u64) {
        self.bytes_up.fetch_add(up, Ordering::Relaxed);
        self.bytes_down.fetch_add(down, Ordering::Relaxed);
        if let Some((m, side)) = &self.metrics {
            let dir = |d: &str| DirectionLabels { side: side.clone(), direction: d.into() };
            m.tunnel_bytes.get_or_create(&dir("up")).inc_by(up);
            m.tunnel_bytes.get_or_create(&dir("down")).inc_by(down);
        }
    }
}

fn host_of(addr: &str) -> &str {
    match addr.rsplit_once(':') {
        Some((host, _)) => host.trim_start_matches('[').trim_end_matches(']'),
        None => addr,
    }
}

/// Counts a connection closed when dropped, so one aborted at the drain timeout is counted too.
struct Closed(Arc<Stats>);

impl Drop for Closed {
    fn drop(&mut self) {
        self.0.record_close();
    }
}

/// Accepts until `shutdown`, running `handle` per connection. `handle` gets a receiver that
/// flips to `true` when shutdown starts (multiplexed connections use it to send GOAWAY), then
/// connections get `drain` to finish before they're aborted.
async fn accept_loop<F, Fut>(
    listener: TcpListener,
    stats: Arc<Stats>,
    shutdown: impl Future<Output = ()>,
    drain: Duration,
    handle: F,
) -> std::io::Result<()>
where
    F: Fn(TcpStream, SocketAddr, Arc<Stats>, watch::Receiver<bool>) -> Fut,
    Fut: Future<Output = Result<(), String>> + Send + 'static,
{
    let mut shutdown = std::pin::pin!(shutdown);
    let (draining_tx, draining) = watch::channel(false);
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (tcp, peer) = match accepted {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(error = %e, "accept failed");
                        #[expect(clippy::disallowed_methods, reason = "nothing signals that a file descriptor is free again")]
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let _ = tcp.set_nodelay(true);
                stats.record_accept();
                let fut = handle(tcp, peer, stats.clone(), draining.clone());
                let closed = Closed(stats.clone());
                conns.spawn(async move {
                    if let Err(e) = fut.await {
                        closed.0.record_failure();
                        tracing::debug!(%peer, error = %e, "tunnel connection failed");
                    }
                    drop(closed);
                });
            }
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
            () = &mut shutdown => break,
        }
    }
    drop(listener);
    let _ = draining_tx.send(true);
    let drained = tokio::time::timeout(drain, async { while conns.join_next().await.is_some() {} }).await;
    if drained.is_err() {
        tracing::warn!(remaining = conns.len(), "drain timeout; closing tunnel connections");
        // Waits for the aborted tasks to be dropped, so each has counted itself closed on return.
        conns.shutdown().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::oneshot;
    use tokio_rustls::TlsConnector;

    async fn echo_upstream() -> SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = l.local_addr().expect("addr");
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                tokio::spawn(async move {
                    let (mut r, mut w) = s.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        addr
    }

    /// Waits for `cond` with a deadline by the clock, and fails the test by name when it runs out.
    async fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
        let r = reseetz_core::wait::until(&reseetz_core::clock::System, &io::TokioSleeper, what, reseetz_core::wait::Budget::TEST, || {
            cond().then_some(())
        });
        r.await.unwrap_or_else(|e| panic!("{e}"));
    }

    async fn wait_idle(stats: &[&Stats]) {
        wait_for("no open connections", || stats.iter().all(|s| s.snapshot().active == 0)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bytes_round_trip_through_client_and_server_with_mtls_in_both_modes() {
        let upstream = echo_upstream().await;
        let ss = reseetz_tls::self_signed(&["localhost".into()]).expect("cert");
        let server_tls = reseetz_tls::server_config_mtls(ss.identity.clone(), &ss.identity.certs, &[]).expect("server cfg");
        let client_tls = reseetz_tls::client_config(reseetz_tls::ClientOptions {
            trust: reseetz_tls::Trust::Custom(ss.identity.certs.clone()),
            identity: Some(ss.identity.clone()),
            alpn: vec![],
        })
        .expect("client cfg");

        let server_l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let server_addr = server_l.local_addr().expect("addr");
        let (stop_s, stop_s_rx) = oneshot::channel::<()>();
        let server_stats = Arc::new(Stats::default());
        let s = tokio::spawn(run_server(server_l, ServerOptions::forward(server_tls, upstream.to_string()), server_stats.clone(), async {
            let _ = stop_s_rx.await;
        }));

        for (mode, target) in [(Mode::Raw, None), (Mode::H2, Some(upstream.to_string()))] {
            let client_l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let client_addr = client_l.local_addr().expect("addr");
            let (stop_c, stop_c_rx) = oneshot::channel::<()>();
            let client_stats = Arc::new(Stats::default());
            let mut opts = ClientOptions::new(client_tls.clone(), server_addr.to_string());
            opts.server_name = Some("localhost".into());
            opts.mode = mode;
            opts.target = target;
            let c = tokio::spawn(run_client(client_l, opts, client_stats.clone(), async {
                let _ = stop_c_rx.await;
            }));

            let mut conn = TcpStream::connect(client_addr).await.expect("connect");
            conn.write_all(b"hello through tls").await.expect("write");
            let mut buf = [0u8; 17];
            conn.read_exact(&mut buf).await.expect("read");
            assert_eq!(&buf, b"hello through tls", "{mode:?}");
            drop(conn);

            wait_idle(&[&client_stats]).await;
            let _ = stop_c.send(());
            let _ = c.await;
            let cs = client_stats.snapshot();
            assert_eq!((cs.accepted, cs.failed, cs.bytes_up, cs.bytes_down), (1, 0, 17, 17), "{mode:?}");
            assert_eq!(cs.streams, u64::from(mode == Mode::H2), "{mode:?}");
        }
        let _ = stop_s.send(());
        let _ = s.await;
        let ss = server_stats.snapshot();
        assert_eq!((ss.accepted, ss.streams), (2, 1));
    }

    #[tokio::test]
    async fn server_rejects_clients_without_a_certificate() {
        let ss = reseetz_tls::self_signed(&["localhost".into()]).expect("cert");
        let server_tls = reseetz_tls::server_config_mtls(ss.identity.clone(), &ss.identity.certs, &[]).expect("server cfg");
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = l.local_addr().expect("addr");
        let stats = Arc::new(Stats::default());
        let (stop, stop_rx) = oneshot::channel::<()>();
        let mut opts = ServerOptions::forward(server_tls, "127.0.0.1:9");
        opts.drain_timeout = Duration::from_secs(1);
        let task = tokio::spawn(run_server(l, opts, stats.clone(), async {
            let _ = stop_rx.await;
        }));
        let cfg = reseetz_tls::client_config(reseetz_tls::ClientOptions {
            trust: reseetz_tls::Trust::Custom(ss.identity.certs.clone()),
            ..Default::default()
        })
        .expect("cfg");
        let tcp = TcpStream::connect(addr).await.expect("connect");
        let name = reseetz_tls::server_name("localhost").expect("name");
        let mut tls = TlsConnector::from(cfg).connect(name, tcp).await.expect("client side of handshake completes");
        // TLS 1.3: the server's rejection arrives on first read.
        let mut buf = [0u8; 1];
        let r = tls.read(&mut buf).await;
        assert!(r.is_err() || r.is_ok_and(|n| n == 0));
        wait_for("the rejected handshake to be counted", || stats.snapshot().failed >= 1).await;
        assert_eq!(stats.snapshot().failed, 1);
        let _ = stop.send(());
        let _ = task.await;
    }

    #[test]
    fn stats_feed_prometheus_families() {
        let m = Arc::new(Metrics::new("reseetz", "0.0.0"));
        let s = Stats::with_metrics(m.clone(), "server");
        s.record_accept();
        s.record_stream();
        s.record_stream();
        s.record_denied();
        s.record_bytes(5, 7);
        s.record_failure();
        s.record_idle_close();
        s.record_close();
        let text = m.render();
        for want in [
            r#"reseetz_tunnel_connections_total{side="server"} 1"#,
            r#"reseetz_tunnel_connections_active{side="server"} 0"#,
            r#"reseetz_tunnel_streams_total{side="server"} 2"#,
            r#"reseetz_tunnel_denied_total{side="server"} 1"#,
            r#"reseetz_tunnel_failures_total{side="server"} 1"#,
            r#"reseetz_tunnel_idle_closed_total{side="server"} 1"#,
            r#"reseetz_tunnel_bytes_total{side="server",direction="up"} 5"#,
            r#"reseetz_tunnel_bytes_total{side="server",direction="down"} 7"#,
        ] {
            assert!(text.contains(want), "missing {want} in\n{text}");
        }
        assert_eq!(s.snapshot().streams, 2);
    }

    #[test]
    fn host_of_strips_port_and_brackets() {
        assert_eq!(host_of("example.com:443"), "example.com");
        assert_eq!(host_of("[::1]:8443"), "::1");
        assert_eq!(host_of("localhost"), "localhost");
    }

    // Found by the stream model (`sockets`) below: a connection still open at the drain timeout was aborted
    // before its task counted it closed, so `active` stayed above zero after shutdown.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connection_aborted_at_the_drain_timeout_is_counted_closed() {
        let upstream = echo_upstream().await;
        let ss = reseetz_tls::self_signed(&["localhost".into()]).expect("cert");
        let server_tls = reseetz_tls::server_config(ss.identity.clone(), &[]).expect("server cfg");
        let client_tls = reseetz_tls::client_config(reseetz_tls::ClientOptions {
            trust: reseetz_tls::Trust::Custom(ss.identity.certs.clone()),
            ..Default::default()
        })
        .expect("client cfg");
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = l.local_addr().expect("addr");
        let mut opts = ServerOptions::forward(server_tls, upstream.to_string());
        opts.drain_timeout = Duration::from_millis(1);
        let stats = Arc::new(Stats::default());
        let (stop, stop_rx) = oneshot::channel::<()>();
        let server = tokio::spawn(run_server(l, opts, stats.clone(), async {
            let _ = stop_rx.await;
        }));
        let connector = Connector::new(ConnectorOptions {
            tls: client_tls,
            remote: addr.to_string(),
            server_name: Some("localhost".into()),
            multiplex: true,
            connect_timeout: Duration::from_secs(30),
            keepalive: None,
        })
        .expect("connector");
        let (held, _) = connector.open(Some(&upstream.to_string())).await.expect("open");
        wait_for("the stream's connection to be counted", || stats.snapshot().streams == 1).await;
        let _ = stop.send(());
        server.await.expect("server task").expect("server");
        assert_eq!(stats.snapshot().active, 0);
        drop(held);
    }

    /// Model test for multiplexed streams (tear-pbt): random sequences of opens, bursts, echoes,
    /// graceful closes and resets on one HTTP/2 connection, against a real server and an echo
    /// upstream that counts its open connections. After every step the upstream holds exactly the
    /// streams the model says are open (none leaked, none dropped), each stream's bytes come back
    /// on that stream only, and after shutdown nothing is left open. Real sockets, so every wait is
    /// on the event, with wall time only as the cap (docs/timing-tests.md).
    ///
    /// Each case costs tens of milliseconds of real network, so this module is named `sockets`, not
    /// `model`: the nightly 50,000-run filter (`props model`) skips it, and the Properties workflow
    /// runs it at 1,000 (`make props` too).
    mod sockets {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        #[derive(Clone, Debug)]
        enum Act {
            Open,
            /// Several opens at once: concurrent requests on the shared connection.
            Burst(usize),
            /// Write a payload unique to this step and read it back.
            Echo(usize),
            /// Half-close (`END_STREAM`), then drop.
            Close(usize),
            /// Drop without closing (`RST_STREAM`).
            Reset(usize),
        }

        /// An echo server that counts the connections it has open.
        async fn counting_echo() -> (SocketAddr, Arc<AtomicU64>) {
            let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = l.local_addr().expect("addr");
            let open = Arc::new(AtomicU64::new(0));
            let count = open.clone();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = l.accept().await {
                    count.fetch_add(1, Ordering::SeqCst);
                    let count = count.clone();
                    tokio::spawn(async move {
                        let (mut r, mut w) = s.split();
                        let _ = tokio::io::copy(&mut r, &mut w).await;
                        drop(s);
                        count.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            });
            (addr, open)
        }

        fn acts() -> tear_pbt::gens::Gen<Vec<Act>> {
            let idx = || gens::usize_range(0..=7);
            let act = gens::frequency(vec![
                (4, gens::constant(Act::Open)),
                (1, gens::usize_range(2..=8).map(Act::Burst)),
                (3, idx().map(Act::Echo)),
                (2, idx().map(Act::Close)),
                (2, idx().map(Act::Reset)),
            ]);
            gens::vec(act, 0..=24)
        }

        async fn run(
            acts: Vec<Act>,
            server_tls: Arc<tokio_rustls::rustls::ServerConfig>,
            client_tls: Arc<tokio_rustls::rustls::ClientConfig>,
        ) {
            let (upstream, upstream_open) = counting_echo().await;
            let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let server_addr = l.local_addr().expect("addr");
            let mut opts = ServerOptions::forward(server_tls, upstream.to_string());
            // The drain is cut short on purpose: streams still open at shutdown must be aborted.
            opts.drain_timeout = Duration::from_millis(50);
            let stats = Arc::new(Stats::default());
            let (stop, stop_rx) = oneshot::channel::<()>();
            let server = tokio::spawn(run_server(l, opts, stats.clone(), async {
                let _ = stop_rx.await;
            }));
            let connector = Connector::new(ConnectorOptions {
                tls: client_tls,
                remote: server_addr.to_string(),
                server_name: Some("localhost".into()),
                multiplex: true,
                connect_timeout: Duration::from_secs(30),
                keepalive: None,
            })
            .expect("connector");
            let target = upstream.to_string();
            let mut streams: Vec<BoxStream> = Vec::new();
            for (step, act) in acts.iter().enumerate() {
                match *act {
                    Act::Open | Act::Burst(_) => {
                        let n = if let Act::Burst(n) = *act { n } else { 1 };
                        let mut opening = JoinSet::new();
                        for _ in 0..n {
                            let (connector, target) = (connector.clone(), target.clone());
                            opening.spawn(async move { connector.open(Some(&target)).await });
                        }
                        for r in opening.join_all().await {
                            let (s, multiplexed) = r.unwrap_or_else(|e| panic!("step {step} {act:?}: {e}"));
                            assert!(multiplexed, "step {step}: a stream on the shared connection");
                            streams.push(s);
                        }
                    }
                    Act::Echo(i) if !streams.is_empty() => {
                        let i = i % streams.len();
                        let payload = format!("step {step} stream {i}");
                        let s = &mut streams[i];
                        s.write_all(payload.as_bytes()).await.expect("write");
                        let mut back = vec![0; payload.len()];
                        s.read_exact(&mut back).await.expect("read");
                        assert_eq!(back, payload.as_bytes(), "step {step}: bytes come back on their own stream");
                    }
                    Act::Close(i) if !streams.is_empty() => {
                        let mut s = streams.swap_remove(i % streams.len());
                        s.shutdown().await.expect("half-close");
                        // The far side answers the half-close with its own end of stream.
                        let mut rest = Vec::new();
                        s.read_to_end(&mut rest).await.expect("read to end");
                        assert!(rest.is_empty(), "step {step}: nothing unread after a close");
                    }
                    Act::Reset(i) if !streams.is_empty() => drop(streams.swap_remove(i % streams.len())),
                    Act::Echo(_) | Act::Close(_) | Act::Reset(_) => {}
                }
                let want = u64::try_from(streams.len()).expect("len");
                wait_for(&format!("step {step} {act:?}: {want} upstream connections open"), || {
                    upstream_open.load(Ordering::SeqCst) == want
                })
                .await;
            }
            let _ = stop.send(());
            server.await.expect("server task").expect("server");
            wait_for("no upstream connection left after shutdown", || upstream_open.load(Ordering::SeqCst) == 0).await;
            let snap = stats.snapshot();
            assert_eq!(snap.active, 0, "no tunnel connection left after shutdown");
            let opened: usize = acts
                .iter()
                .map(|a| match a {
                    Act::Open => 1,
                    Act::Burst(n) => *n,
                    _ => 0,
                })
                .sum();
            assert_eq!(snap.streams, u64::try_from(opened).expect("count"), "every open counted once");
            drop(streams);
        }

        #[test]
        fn streams_open_and_close_without_leaks() {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
            let ss = reseetz_tls::self_signed(&["localhost".into()]).expect("cert");
            let server_tls = reseetz_tls::server_config(ss.identity.clone(), &[]).expect("server cfg");
            let client_tls = reseetz_tls::client_config(reseetz_tls::ClientOptions {
                trust: reseetz_tls::Trust::Custom(ss.identity.certs.clone()),
                ..Default::default()
            })
            .expect("client cfg");
            property(acts(), |cx, acts: Vec<Act>| {
                cx.collect(if acts.iter().any(|a| matches!(a, Act::Reset(_))) { "with resets" } else { "no resets" });
                rt.block_on(run(acts, server_tls.clone(), client_tls.clone()));
            })
            .runs(40)
            .check();
        }
    }
}
