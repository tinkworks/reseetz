//! The Messages proxy against a fake provider over TLS (#1): a recorded request and its streamed
//! response pass through byte for byte, and the response streams rather than arriving whole.

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Version};
use axum::response::Response;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::{TokioExecutor, TokioIo};
use reseetz_core::clock::Fake as FakeClock;
use reseetz_server::capture::{CaptureStore, Capturer};
use reseetz_server::proxy::{self, Upstream};
use reseetz_server::signing::ReceiptSigner;
use reseetz_server::{ServeOptions, serve, serve_proxy};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, oneshot};

const API_KEY: &str = "sk-ant-api03-test-key-not-real";

/// A recorded `POST /v1/messages` with `stream: true`, as an Anthropic SDK sends it.
const REQUEST_BODY: &str =
    r#"{"model":"claude-sonnet-4-5","max_tokens":1024,"stream":true,"messages":[{"role":"user","content":"Say hi."}]}"#;

/// Its recorded event stream, cut where the provider flushed.
const SSE_CHUNKS: [&str; 4] = [
    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: ping\ndata: {\"type\": \"ping\"}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi.\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":4}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
];

/// Response headers the fake provider sets on the stream.
const SSE_HEADERS: [(&str, &str); 4] = [
    ("content-type", "text/event-stream; charset=utf-8"),
    ("cache-control", "no-cache"),
    ("request-id", "req_011CTest"),
    ("anthropic-ratelimit-requests-remaining", "49"),
];

/// What the fake provider received.
#[derive(Clone, Debug)]
struct Seen {
    method: Method,
    version: Version,
    authority: Option<String>,
    path_and_query: String,
    headers: HeaderMap,
    body: Bytes,
}

#[derive(Clone, Default)]
struct Fake {
    seen: Arc<Mutex<Vec<Seen>>>,
    /// The stream holds its tail back until this is notified.
    release: Arc<Notify>,
    /// `/v1/silent` and `/v1/early-held` have read the request prefix ([`EARLY_PREFIX_LEN`]).
    prefix_read: Arc<Notify>,
    /// `/v1/silent` has the request head: the proxy sent it, so its body is being read.
    request_started: Arc<Notify>,
    /// `/v1/early-held` has read the rest of the request, to its end or a break.
    request_done: Arc<Notify>,
    /// `/v1/waiting` has dropped its handler: the connection or stream it was served on closed.
    dropped: Arc<Notify>,
}

/// Tells `Notify` the handler holding it is gone (finished or dropped by the server).
struct NotifyOnDrop(Arc<Notify>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

/// How much of a request the fake provider reads before it answers `/v1/early`.
const EARLY_PREFIX_LEN: usize = 200;

/// The first `n` bytes of `body` (fewer if it ends or fails first).
async fn read_prefix(body: &mut Body, n: usize) -> Bytes {
    let mut got = Vec::new();
    while got.len() < n {
        match body.frame().await {
            Some(Ok(frame)) => got.extend_from_slice(&frame.into_data().unwrap_or_default()),
            _ => break,
        }
    }
    Bytes::from(got)
}

/// Bytes `from..to` of the body the fake provider and the agent send when a test needs a large
/// one: not constant, so a reordered or shifted copy differs. Built by block: 32 MiB bytewise is
/// slow in a debug build.
fn pattern_range(from: usize, to: usize) -> Vec<u8> {
    const PERIOD: usize = 251;
    let block: Vec<u8> = (0..PERIOD).map(|i| u8::try_from(i).expect("below 251")).collect();
    let mut out = Vec::with_capacity(to - from);
    let mut at = from;
    while at < to {
        let start = at % PERIOD;
        let n = (PERIOD - start).min(to - at);
        out.extend_from_slice(block.get(start..start + n).expect("within the block"));
        at += n;
    }
    out
}

fn pattern(len: usize) -> Vec<u8> {
    pattern_range(0, len)
}

/// The first event at once; then, when `release` is notified, `end`: an error, or `None` for a
/// plain end of the body. Holding it back means the agent has the first event, and the proxy
/// has sent the response head, before the stream breaks.
fn held_then(release: Arc<Notify>, end: Option<std::io::Error>) -> Response {
    let stream = futures_util::stream::unfold((0, end), move |(i, end)| {
        let release = release.clone();
        async move {
            match i {
                0 => Some((Ok::<_, std::io::Error>(Bytes::from_static(SSE_CHUNKS[0].as_bytes())), (1, end))),
                1 => {
                    release.notified().await;
                    end.map(|e| (Err(e), (2, None)))
                }
                _ => None,
            }
        }
    });
    Response::new(Body::from_stream(stream))
}

/// `/v1/waiting` reads the whole request, never answers, and says when its handler is dropped: the
/// server drops it when the connection closes or the stream is reset.
async fn waiting(State(fake): State<Fake>, request: Request) -> Response {
    let _gone = NotifyOnDrop(fake.dropped.clone());
    request.into_body().collect().await.expect("request body");
    fake.prefix_read.notify_one();
    std::future::pending().await
}

async fn fake_provider(State(fake): State<Fake>, req: Request) -> Response {
    let (parts, mut request) = req.into_parts();
    let body = match parts.uri.path() {
        // `/v1/early` answers once it has a prefix of the request, while the rest is still coming.
        // It keeps the request open until released, so its answer ends before the request does.
        "/v1/early" => {
            let prefix = read_prefix(&mut request, EARLY_PREFIX_LEN).await;
            let release = fake.release.clone();
            tokio::spawn(async move {
                let _open = request;
                release.notified().await;
            });
            prefix
        }
        // `/v1/early-held` answers once it has the prefix, holding its stream open until released,
        // and keeps reading the request to its end or a break.
        "/v1/early-held" => {
            let prefix = read_prefix(&mut request, EARLY_PREFIX_LEN).await;
            fake.prefix_read.notify_one();
            let done = fake.request_done.clone();
            tokio::spawn(async move {
                read_prefix(&mut request, usize::MAX).await;
                done.notify_one();
            });
            prefix
        }
        // `/v1/silent` reads what it can, to the end or a break, and never answers.
        "/v1/silent" => {
            fake.request_started.notify_one();
            let mut got = read_prefix(&mut request, EARLY_PREFIX_LEN).await.to_vec();
            fake.prefix_read.notify_one();
            got.extend_from_slice(&read_prefix(&mut request, usize::MAX).await);
            Bytes::from(got)
        }
        _ => request.collect().await.expect("request body").to_bytes(),
    };
    let authority =
        parts.uri.authority().map(ToString::to_string).or_else(|| parts.headers.get("host").map(|h| h.to_str().expect("host").to_string()));
    let path_and_query = parts.uri.path_and_query().expect("path").to_string();
    fake.seen.lock().expect("lock").push(Seen {
        method: parts.method,
        version: parts.version,
        authority,
        path_and_query: path_and_query.clone(),
        headers: parts.headers,
        body,
    });
    if path_and_query == "/v1/silent" {
        std::future::pending::<()>().await;
    }
    let mut resp = match path_and_query.as_str() {
        "/v1/rate-limited" => {
            let mut r = Response::new(Body::from(r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#));
            *r.status_mut() = StatusCode::TOO_MANY_REQUESTS;
            r.headers_mut().insert("content-type", HeaderValue::from_static("application/json"));
            r.headers_mut().insert("retry-after", HeaderValue::from_static("7"));
            r
        }
        // A body of `len` pattern bytes, streamed in 1 MiB pieces.
        p if p.starts_with("/v1/big?len=") => {
            let len: usize = p.trim_start_matches("/v1/big?len=").parse().expect("len");
            let stream = futures_util::stream::unfold(0, move |at| async move {
                (at < len).then(|| {
                    let end = len.min(at + 1024 * 1024);
                    (Ok::<_, std::io::Error>(Bytes::from(pattern_range(at, end))), end)
                })
            });
            Response::new(Body::from_stream(stream))
        }
        // The first event, then (once released) the stream fails: the provider's side breaks.
        "/v1/cut" => held_then(fake.release.clone(), Some(std::io::Error::other("provider connection lost"))),
        // `content-length` promises more than the provider sends: after the first event (once
        // released) it ends the body early.
        "/v1/short" => {
            let mut r = held_then(fake.release.clone(), None);
            r.headers_mut().insert("content-length", HeaderValue::from(SSE_CHUNKS[0].len() + 100));
            r
        }
        "/v1/early" => Response::new(Body::from("early")),
        "/v1/early-held" => held_then(fake.release.clone(), None),
        "/v1/hop" => {
            let mut r = Response::new(Body::from("ok"));
            r.headers_mut().insert("connection", HeaderValue::from_static("x-hop"));
            r.headers_mut().insert("x-hop", HeaderValue::from_static("1"));
            r.headers_mut().insert("x-kept", HeaderValue::from_static("1"));
            r
        }
        _ => {
            let release = fake.release.clone();
            let stream = futures_util::stream::unfold(0, move |i| {
                let release = release.clone();
                async move {
                    let chunk = *SSE_CHUNKS.get(i)?;
                    if i == 1 {
                        release.notified().await;
                    }
                    Some((Ok::<_, std::io::Error>(Bytes::from_static(chunk.as_bytes())), i + 1))
                }
            });
            let mut r = Response::new(Body::from_stream(stream));
            for (k, v) in SSE_HEADERS {
                r.headers_mut().insert(k, HeaderValue::from_static(v));
            }
            r
        }
    };
    resp.headers_mut().insert("x-fake", HeaderValue::from_static("provider"));
    resp
}

/// Runs `app` until the returned sender is dropped.
async fn spawn(app: Router, tls: Option<Arc<reseetz_tls::rustls::ServerConfig>>) -> (SocketAddr, oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (tx, rx) = oneshot::channel::<()>();
    let opts = ServeOptions { tls, ..ServeOptions::default() };
    tokio::spawn(serve(listener, app, opts, async {
        let _ = rx.await;
    }));
    (addr, tx)
}

/// Runs the proxy `app` on loopback until the returned sender is dropped.
async fn spawn_proxy(app: proxy::ProxyApp, tls: Option<Arc<reseetz_tls::rustls::ServerConfig>>) -> (SocketAddr, oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (tx, rx) = oneshot::channel::<()>();
    let opts = ServeOptions { tls, ..ServeOptions::default() };
    tokio::spawn(serve_proxy(listener, app, opts, async {
        let _ = rx.await;
    }));
    (addr, tx)
}

struct Harness {
    fake: Fake,
    proxy: SocketAddr,
    upstream: SocketAddr,
    /// What `proxy` forwards to, for a second listener on it.
    up: Upstream,
    _stop: [oneshot::Sender<()>; 2],
}

/// A fake provider over TLS offering `alpn`, and the proxy in front of it.
async fn harness(alpn: &[&[u8]]) -> Harness {
    harness_with(alpn, None).await
}

async fn harness_with(alpn: &[&[u8]], capturer: Option<Capturer>) -> Harness {
    let ss = reseetz_tls::self_signed(&["127.0.0.1".into()]).expect("cert");
    let certs = ss.identity.certs.clone();
    let fake = Fake::default();
    let app = Router::new().route("/v1/waiting", axum::routing::post(waiting)).fallback(fake_provider).with_state(fake.clone());
    let (upstream, stop_upstream) = spawn(app, Some(reseetz_tls::server_config(ss.identity, alpn).expect("tls"))).await;
    let trust = reseetz_tls::ClientOptions { trust: reseetz_tls::Trust::Custom(certs), ..Default::default() };
    let mut up = Upstream::new(&format!("https://{upstream}"), trust).expect("upstream");
    if let Some(c) = capturer {
        up = up.with_capture(c);
    }
    let (proxy, stop_proxy) = spawn_proxy(proxy::router(up.clone()), None).await;
    Harness { fake, proxy, upstream, up, _stop: [stop_upstream, stop_proxy] }
}

/// The agent's side: one request to the proxy over HTTP/1.1 or h2c, with the response streaming.
async fn agent(proxy: SocketAddr, h2: bool, req: http::Request<Full<Bytes>>) -> http::Response<hyper::body::Incoming> {
    agent_on(TokioIo::new(TcpStream::connect(proxy).await.expect("connect")), h2, req).await
}

/// [`agent`] on a connection that is already open.
async fn agent_on<S>(io: TokioIo<S>, h2: bool, req: http::Request<Full<Bytes>>) -> http::Response<hyper::body::Incoming>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    if h2 {
        let (mut send, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), io).await.expect("h2 handshake");
        tokio::spawn(conn);
        send.send_request(req).await.expect("send")
    } else {
        let (mut send, conn) = hyper::client::conn::http1::handshake(io).await.expect("h1 handshake");
        tokio::spawn(conn);
        send.send_request(req).await.expect("send")
    }
}

fn messages_request(proxy: SocketAddr, h2: bool) -> http::Request<Full<Bytes>> {
    // HTTP/2 carries the authority in the URI; HTTP/1.1 in `Host`.
    let mut b = if h2 {
        http::Request::post(format!("http://{proxy}/v1/messages?beta=true"))
    } else {
        http::Request::post("/v1/messages?beta=true").header("host", proxy.to_string())
    };
    b = b
        .header("content-type", "application/json")
        .header("content-length", REQUEST_BODY.len())
        .header("accept", "application/json")
        .header("x-api-key", API_KEY)
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "prompt-caching-2024-07-31")
        .header("user-agent", "Anthropic/Python 0.40.0")
        .header("x-stainless-retry-count", "0");
    b.body(Full::new(Bytes::from_static(REQUEST_BODY.as_bytes()))).expect("request")
}

fn without(headers: &HeaderMap, drop: &[&str]) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<_> =
        headers.iter().filter(|(k, _)| !drop.contains(&k.as_str())).map(|(k, v)| (k.to_string(), v.as_bytes().to_vec())).collect();
    v.sort();
    v
}

async fn recorded_stream_passes_through(h2_agent: bool) {
    let h = harness(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11]).await;
    let req = messages_request(h.proxy, h2_agent);
    let sent_headers = req.headers().clone();
    let resp = agent(h.proxy, h2_agent, req).await;

    // The request reached the provider unchanged, over HTTP/2 like the real API.
    let seen = h.fake.seen.lock().expect("lock").clone();
    assert_eq!(seen.len(), 1);
    let seen = &seen[0];
    assert_eq!(seen.method, Method::POST);
    assert_eq!(seen.version, Version::HTTP_2);
    assert_eq!(seen.path_and_query, "/v1/messages?beta=true");
    assert_eq!(seen.authority.as_deref(), Some(h.upstream.to_string().as_str()));
    assert_eq!(without(&seen.headers, &["host"]), without(&sent_headers, &["host"]));
    assert_eq!(seen.body, REQUEST_BODY.as_bytes());

    // The response headers came back as the provider sent them.
    assert_eq!(resp.status(), StatusCode::OK);
    for (k, v) in SSE_HEADERS.iter().chain(&[("x-fake", "provider")]) {
        assert_eq!(resp.headers().get(*k).map(HeaderValue::as_bytes), Some(v.as_bytes()), "{k}");
    }
    let expected: Vec<&str> = SSE_HEADERS.iter().map(|(k, _)| *k).chain(["x-fake", "date"]).collect();
    for k in resp.headers().keys() {
        assert!(expected.contains(&k.as_str()) || k == "transfer-encoding", "unexpected header {k}");
    }

    // The first event arrives while the provider still holds the rest back: no buffering.
    let mut body = resp.into_body();
    let first = tokio::time::timeout(Duration::from_secs(10), body.frame()).await.expect("first event streamed before the response ended");
    let mut got = first.expect("frame").expect("frame ok").into_data().expect("data").to_vec();
    assert_eq!(got, SSE_CHUNKS[0].as_bytes());
    h.fake.release.notify_one();
    got.extend_from_slice(&body.collect().await.expect("rest").to_bytes());
    assert_eq!(got, SSE_CHUNKS.concat().as_bytes());
}

#[tokio::test]
async fn recorded_stream_passes_through_byte_for_byte_over_http1() {
    recorded_stream_passes_through(false).await;
}

#[tokio::test]
async fn recorded_stream_passes_through_byte_for_byte_over_h2c() {
    recorded_stream_passes_through(true).await;
}

/// `serve_proxy` with TLS of its own (an embedding program's `ServeOptions::tls`): the agent's ALPN list
/// picks HTTP/2 or HTTP/1.1, the request reaches the provider either way, and a client that doesn't
/// trust the certificate is not served.
#[tokio::test]
async fn a_tls_listener_negotiates_h2_by_alpn_and_falls_back_to_http1() {
    let h = harness(&[reseetz_tls::ALPN_H2]).await;
    let ss = reseetz_tls::self_signed(&["127.0.0.1".into()]).expect("cert");
    let trust = reseetz_tls::Trust::Custom(ss.identity.certs.clone());
    let tls = reseetz_tls::server_config(ss.identity, &[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11]).expect("tls");
    let (proxy, _stop) = spawn_proxy(proxy::router(h.up.clone()), Some(tls)).await;

    let connect = async |trust: reseetz_tls::Trust, alpn: &[&[u8]]| {
        let alpn = alpn.iter().map(|p| p.to_vec()).collect();
        let cfg = reseetz_tls::client_config(reseetz_tls::ClientOptions { trust, alpn, identity: None }).expect("client tls");
        reseetz_client::Stream::connect("127.0.0.1", proxy.port(), Some(cfg)).await
    };
    for (alpn, h2) in [(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11][..], true), (&[reseetz_tls::ALPN_HTTP11][..], false)] {
        let stream = connect(trust.clone(), alpn).await.expect("handshake");
        assert_eq!(stream.is_h2(), h2, "{alpn:?}");
        h.fake.release.notify_one();
        let resp = agent_on(TokioIo::new(stream), h2, messages_request(proxy, h2)).await;
        assert_eq!(resp.status(), StatusCode::OK, "h2: {h2}");
        let body = resp.into_body().collect().await.expect("body").to_bytes();
        assert_eq!(body, SSE_CHUNKS.concat().as_bytes(), "h2: {h2}");
    }
    assert_eq!(h.fake.seen.lock().expect("seen").len(), 2);

    let refused = connect(reseetz_tls::Trust::WebPki, &[reseetz_tls::ALPN_H2]).await;
    assert!(matches!(refused, Err(reseetz_client::Error::Io(_))), "an untrusted certificate is refused");
}

#[tokio::test]
async fn error_status_headers_and_body_pass_through() {
    let h = harness(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11]).await;
    let req = http::Request::post("/v1/rate-limited").header("host", "localhost").body(Full::new(Bytes::new())).expect("request");
    let resp = agent(h.proxy, false, req).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(resp.headers()["retry-after"], "7");
    assert_eq!(resp.headers()["content-type"], "application/json");
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(body, r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#.as_bytes());
}

#[tokio::test]
async fn hop_by_hop_headers_stop_at_the_proxy_both_ways() {
    // HTTP/1.1 upstream: HTTP/2 forbids connection-specific headers on the wire anyway.
    let h = harness(&[reseetz_tls::ALPN_HTTP11]).await;
    let req = http::Request::get("/v1/hop")
        .header("host", "localhost")
        .header("connection", "x-agent-hop")
        .header("x-agent-hop", "1")
        .header("proxy-authorization", "Basic eDp5")
        .header("x-api-key", API_KEY)
        .body(Full::new(Bytes::new()))
        .expect("request");
    let resp = agent(h.proxy, false, req).await;

    let seen = h.fake.seen.lock().expect("lock")[0].clone();
    assert_eq!(seen.version, Version::HTTP_11);
    for k in ["connection", "x-agent-hop", "proxy-authorization"] {
        assert!(!seen.headers.contains_key(k), "{k} reached the provider");
    }
    assert_eq!(seen.headers["x-api-key"], API_KEY);
    assert_eq!(seen.headers["host"], h.upstream.to_string().as_str());

    assert_eq!(resp.headers()["x-kept"], "1");
    assert!(!resp.headers().contains_key("x-hop"), "x-hop reached the agent");
    assert_eq!(resp.into_body().collect().await.expect("body").to_bytes(), "ok".as_bytes());
}

#[tokio::test]
async fn unreachable_upstream_is_a_bad_gateway_in_the_anthropic_error_shape() {
    let gone = TcpListener::bind("127.0.0.1:0").await.expect("bind").local_addr().expect("addr");
    let up = Upstream::new(&format!("https://{gone}"), reseetz_tls::ClientOptions::default()).expect("upstream");
    let (proxy, _stop) = spawn_proxy(proxy::router(up), None).await;
    let req = http::Request::post("/v1/messages")
        .header("host", "localhost")
        .header("x-api-key", API_KEY)
        .body(Full::new(Bytes::new()))
        .expect("request");
    let resp = agent(proxy, false, req).await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["type"], "error");
    assert_eq!(json["error"]["type"], "api_error");
    assert!(!String::from_utf8_lossy(&body).contains(API_KEY));
}

/// Sends `head` raw over HTTP/1.1 to the proxy, so a request line `hyper`'s client would not
/// build (absolute-form, `//host`) reaches it as written. Returns the response.
async fn raw(proxy: SocketAddr, head: &str) -> String {
    raw_bytes(proxy, head.as_bytes(), Agent::ReadToClose).await
}

/// What a raw agent does once it has sent its bytes.
#[derive(Clone, Copy)]
enum Agent {
    /// Reads the response until the proxy closes the connection.
    ReadToClose,
    /// Half-closes (sends nothing more), then reads until the proxy closes.
    StopSending,
    /// Keeps sending open and reads until the response ends with these bytes.
    ReadUntil(&'static [u8]),
    /// Closes the connection at once and reads nothing.
    HangUp,
}

/// Sends `bytes` raw over HTTP/1.1 to the proxy, then does what `then` says. Returns the response.
async fn raw_bytes(proxy: SocketAddr, bytes: &[u8], then: Agent) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = TcpStream::connect(proxy).await.expect("connect");
    s.write_all(bytes).await.expect("write");
    match then {
        Agent::StopSending => s.shutdown().await.expect("half-close"),
        Agent::HangUp => return String::new(),
        Agent::ReadToClose | Agent::ReadUntil(_) => {}
    }
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    // `connection: close` ends the response; the cap only guards a hang.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match s.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
            if let Agent::ReadUntil(end) = then
                && out.ends_with(end)
            {
                break;
            }
        }
    })
    .await
    .expect("response");
    String::from_utf8_lossy(&out).into_owned()
}

/// A request that tries to steer the proxy elsewhere still goes to the configured upstream.
async fn steering_stays_on_upstream(request_line: &str, extra: &str, want_path: &str) {
    let h = harness(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11]).await;
    let head = format!("{request_line}\r\n{extra}x-api-key: {API_KEY}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    // The fake streams its reply and holds the tail until released; let it run to the end.
    h.fake.release.notify_one();
    let resp = raw(h.proxy, &head).await;
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    let seen = h.fake.seen.lock().expect("lock").clone();
    assert_eq!(seen.len(), 1, "request did not reach the configured upstream");
    assert_eq!(seen[0].authority.as_deref(), Some(h.upstream.to_string().as_str()));
    assert_eq!(seen[0].path_and_query, want_path);
}

#[tokio::test]
async fn an_absolute_form_uri_to_another_host_still_goes_to_the_upstream() {
    steering_stays_on_upstream("POST http://evil.example/v1/messages HTTP/1.1", "host: evil.example\r\n", "/v1/messages").await;
}

#[tokio::test]
async fn a_host_header_naming_another_host_is_ignored() {
    steering_stays_on_upstream("POST /v1/messages HTTP/1.1", "host: evil.example:443\r\n", "/v1/messages").await;
}

#[tokio::test]
async fn a_double_slash_path_is_a_path_not_a_host() {
    steering_stays_on_upstream("POST //evil.example/v1/messages HTTP/1.1", "host: localhost\r\n", "//evil.example/v1/messages").await;
}

#[tokio::test]
async fn an_at_sign_in_the_path_is_a_path_not_userinfo() {
    steering_stays_on_upstream("POST /@evil.example/v1/messages HTTP/1.1", "host: localhost\r\n", "/@evil.example/v1/messages").await;
}

#[tokio::test]
async fn a_silent_upstream_is_a_bad_gateway_within_the_handshake_timeout() {
    // Accepts TCP and never answers the TLS handshake, as a drop-everything middlebox might.
    let silent = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = silent.local_addr().expect("addr");
    let _held = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = silent.accept().await {
            held.push(s);
        }
    });
    let timeouts = reseetz_client::Timeouts { connect: Duration::from_secs(5), handshake: Duration::from_millis(300) };
    let up = Upstream::with_timeouts(&format!("https://{addr}"), reseetz_tls::ClientOptions::default(), timeouts).expect("upstream");
    let (proxy, _stop) = spawn_proxy(proxy::router(up), None).await;
    let req = http::Request::post("/v1/messages").header("host", "localhost").body(Full::new(Bytes::new())).expect("request");
    let resp =
        tokio::time::timeout(Duration::from_secs(8), agent(proxy, false, req)).await.expect("502 arrives long before the OS gives up");
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
}

thread_local! {
    /// Where the log lines emitted on this thread go; `None` outside a test that reads them.
    static SINK: std::cell::RefCell<Option<Arc<Mutex<Vec<u8>>>>> = const { std::cell::RefCell::new(None) };
}

/// Routes each log line to the buffer of the test running on the emitting thread. `#[tokio::test]`
/// runs the whole exchange on its test thread, so a line lands in that test's buffer and no other's.
#[derive(Clone, Copy)]
struct LogRouter;

impl std::io::Write for LogRouter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        SINK.with(|s| {
            if let Some(sink) = &*s.borrow() {
                sink.lock().expect("lock").extend_from_slice(buf);
            }
        });
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogRouter {
    type Writer = LogRouter;
    fn make_writer(&'a self) -> LogRouter {
        *self
    }
}

/// Starts collecting this thread's log lines, and returns the buffer they go to.
///
/// The subscriber is installed once, globally, not per test with `set_default`: a thread-local
/// subscriber races with the callsite interest cache when other tests in this binary hit the same
/// callsites at the same time, and the line was then dropped (#44).
fn collect_logs() -> Arc<Mutex<Vec<u8>>> {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let subscriber = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_ansi(false).with_writer(LogRouter).finish();
        tracing::subscriber::set_global_default(subscriber).expect("no other global subscriber in this test binary");
    });
    let sink = Arc::new(Mutex::new(Vec::new()));
    SINK.with(|s| *s.borrow_mut() = Some(sink.clone()));
    sink
}

fn capturing(clock: &FakeClock) -> (CaptureStore, Capturer) {
    let store = CaptureStore::default();
    (store.clone(), Capturer::new(store, Arc::new(clock.clone())))
}

#[tokio::test]
async fn a_capture_holds_the_exchange_and_never_the_key() {
    let log = collect_logs();
    let (store, capturer) = capturing(&FakeClock::default());
    let h = harness_with(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
    // Every way a credential travels: the two key headers, a proxy credential, a cookie, a query.
    let req = http::Request::post(format!("/v1/messages?beta=true&key={API_KEY}"))
        .header("host", h.proxy.to_string())
        .header("content-length", REQUEST_BODY.len())
        .header("x-api-key", API_KEY)
        .header("authorization", format!("Bearer {API_KEY}"))
        .header("proxy-authorization", format!("Basic {API_KEY}"))
        .header("cookie", format!("session={API_KEY}"))
        .body(Full::new(Bytes::from_static(REQUEST_BODY.as_bytes())))
        .expect("request");
    h.fake.release.notify_one();
    let resp = agent(h.proxy, false, req).await;
    let got = resp.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(got, SSE_CHUNKS.concat().as_bytes());

    let captures = store.take().captures;
    assert_eq!(captures.len(), 1);
    let c = &captures[0];
    assert_eq!((c.method.as_str(), c.path.as_str(), c.status), ("POST", "/v1/messages", 200));
    assert_eq!(c.request_body, REQUEST_BODY.as_bytes());
    assert_eq!(c.response_body, SSE_CHUNKS.concat().as_bytes());
    assert!(!c.truncated);

    // No field, however it is rendered, and no log line carries the key.
    let fields = [c.method.as_bytes(), c.path.as_bytes(), &c.request_body, &c.response_body, format!("{c:?}").as_bytes()].concat();
    assert!(!String::from_utf8_lossy(&fields).contains(API_KEY));
    let logs = String::from_utf8(log.lock().expect("lock").clone()).expect("utf8 log");
    assert!(logs.contains("exchange captured"), "the capture logged nothing, so this proves little: {logs}");
    assert!(!logs.contains(API_KEY), "{logs}");
    // The provider still received the key: capture changed nothing in flight.
    assert_eq!(h.fake.seen.lock().expect("lock")[0].headers["x-api-key"], API_KEY);
}

#[tokio::test]
async fn a_refused_exchange_is_not_logged_as_captured() {
    let log = collect_logs();
    let store =
        CaptureStore::with_limits(reseetz_server::capture::Limits { max_captures: 0, max_bytes: reseetz_server::capture::MIN_MAX_BYTES })
            .expect("limits");
    let capturer = Capturer::new(store.clone(), Arc::new(FakeClock::default()));
    let h = harness_with(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
    h.fake.release.notify_one();
    let resp = agent(h.proxy, false, messages_request(h.proxy, false)).await;
    let got = resp.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(got, SSE_CHUNKS.concat().as_bytes(), "a refusal never touches the exchange");
    let t = store.take();
    assert_eq!((t.captures.len(), t.refused_after), (0, 1));
    let logs = String::from_utf8(log.lock().expect("lock").clone()).expect("utf8 log");
    assert!(logs.contains("exchange not captured"), "{logs}");
    assert!(!logs.contains("exchange captured"), "{logs}");
}

/// A signer on a seed keypair writing receipts into `dir`; returns it and the public key.
fn test_signer(dir: &Path, seed: u8) -> (Arc<ReceiptSigner>, [u8; reseetz_receipt::SIGNER_LEN]) {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    let pair = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("32-byte seed");
    let mut public = [0u8; reseetz_receipt::SIGNER_LEN];
    public.copy_from_slice(pair.public_key().as_ref());
    (Arc::new(ReceiptSigner::new(pair, public, dir.to_path_buf())), public)
}

/// The files in `dir`, sorted (empty until the signer makes it).
fn receipt_dir_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(read) => read.map(|e| e.expect("entry").path()).collect(),
        Err(_) => Vec::new(),
    };
    files.sort();
    files
}

/// The one receipt in `dir`, waited for: signing happens as the response ends, on the proxy's
/// task, so the agent's finished body does not by itself prove the file landed yet.
async fn only_receipt(dir: &Path) -> PathBuf {
    reseetz_core::wait::until(
        &reseetz_core::clock::System,
        &reseetz_client::TokioSleeper,
        "the receipt to be written",
        reseetz_core::wait::Budget::TEST,
        || receipt_dir_files(dir).iter().find(|p| p.extension().is_some_and(|e| e == "receipt")).cloned(),
    )
    .await
    .expect("receipt written")
}

fn salt_at(salts: &[u8], index: usize) -> [u8; reseetz_receipt::SALT_LEN] {
    let start = index * reseetz_receipt::SALT_LEN;
    let mut salt = [0u8; reseetz_receipt::SALT_LEN];
    salt.copy_from_slice(salts.get(start..start + reseetz_receipt::SALT_LEN).expect("enough salt bytes"));
    salt
}

#[tokio::test]
async fn an_exchange_through_the_proxy_is_signed_at_capture_time() {
    let scratch = reseetz_testkit::Scratch::new("proxy-signed");
    let dir = scratch.path().join("receipts");
    let (signer, public) = test_signer(&dir, 11);
    let store = CaptureStore::default();
    let capturer = Capturer::new(store.clone(), Arc::new(FakeClock::default())).with_signer(signer);
    let h = harness_with(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
    h.fake.release.notify_one();
    let resp = agent(h.proxy, false, messages_request(h.proxy, false)).await;
    let got = resp.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(got, SSE_CHUNKS.concat().as_bytes(), "signing changed what the agent saw");

    let receipt_path = only_receipt(&dir).await;
    let files = receipt_dir_files(&dir);
    assert_eq!(files.len(), 2, "exactly one receipt and its salts sidecar: {files:?}");
    assert!(files.iter().any(|p| p.as_os_str().to_string_lossy().ends_with(".receipt.salts")), "{files:?}");

    // The store still holds the capture, unchanged.
    let captures = store.take().captures;
    assert_eq!(captures.len(), 1);
    let c = &captures[0];
    assert_eq!((c.method.as_str(), c.path.as_str(), c.status), ("POST", "/v1/messages", 200));
    assert_eq!(c.request_body, REQUEST_BODY.as_bytes());
    assert_eq!(c.response_body, SSE_CHUNKS.concat().as_bytes());

    // The receipt parses, names the key, and this Messages exchange cut into a v3 receipt:
    // the user message and the response text block are separate parts.
    let receipt_bytes = std::fs::read(&receipt_path).expect("receipt file");
    let receipt = reseetz_receipt::Receipt::parse(&receipt_bytes).expect("receipt verifies");
    assert_eq!(receipt.signer, public);
    assert_eq!(receipt.version, reseetz_receipt::VERSION_V3);
    assert_eq!(receipt.body.split, reseetz_receipt::SPLIT_MESSAGES);
    assert_eq!(
        receipt.body.parts.iter().map(|p| p.kind).collect::<Vec<_>>(),
        vec![reseetz_receipt::PART_KIND_MESSAGE, reseetz_receipt::PART_KIND_RESPONSE_BLOCK]
    );
    let salts = std::fs::read(dir.join("00000000000000000000.receipt.salts")).expect("salts sidecar");
    assert_eq!(salts.len(), receipt.body.parts.len() * reseetz_receipt::SALT_LEN);
    let expected: [(usize, u64, &[u8]); 2] = [
        (0, reseetz_receipt::PART_KIND_MESSAGE, br#"{"content":"Say hi.","role":"user"}"#),
        (1, reseetz_receipt::PART_KIND_RESPONSE_BLOCK, br#"{"text":"Hi.","type":"text"}"#),
    ];
    for (index, kind, content) in expected {
        assert_eq!(receipt.check_disclosed(index, kind, &salt_at(&salts, index), content), Ok(()), "part {index}");
    }

    // Done when (#16): hiding one part (the message) still leaves the receipt verifying, and
    // changing the hidden part's content does not match its commitment.
    assert_eq!(
        receipt.check_disclosed(0, reseetz_receipt::PART_KIND_MESSAGE, &salt_at(&salts, 0), br#"{"content":"changed","role":"user"}"#),
        Err(reseetz_receipt::Error::CommitmentMismatch)
    );
    // A hidden part's content is not in the receipt: neither the message text nor the answer.
    let receipt_text = String::from_utf8_lossy(&receipt_bytes);
    assert!(!receipt_text.contains("Say hi."), "request content leaked into the receipt");
    assert!(!receipt_text.contains("Hi."), "response content leaked into the receipt");
    // ...and one changed byte of the receipt file fails it outright.
    for at in [0, receipt_bytes.len() / 2, receipt_bytes.len() - 1] {
        let mut changed = receipt_bytes.clone();
        changed[at] ^= 0x01;
        assert!(reseetz_receipt::Receipt::parse(&changed).is_err(), "receipt byte {at} flip was accepted");
    }
}

#[tokio::test]
async fn an_exchange_the_store_refuses_is_still_signed() {
    let scratch = reseetz_testkit::Scratch::new("proxy-signed-refused-store");
    let dir = scratch.path().join("receipts");
    let (signer, _public) = test_signer(&dir, 12);
    let store =
        CaptureStore::with_limits(reseetz_server::capture::Limits { max_captures: 0, max_bytes: reseetz_server::capture::MIN_MAX_BYTES })
            .expect("limits");
    let capturer = Capturer::new(store.clone(), Arc::new(FakeClock::default())).with_signer(signer.clone());
    let h = harness_with(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
    h.fake.release.notify_one();
    let resp = agent(h.proxy, false, messages_request(h.proxy, false)).await;
    let got = resp.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(got, SSE_CHUNKS.concat().as_bytes(), "the store refusal touched the exchange");

    let t = store.take();
    assert_eq!((t.captures.len(), t.refused_after), (0, 1), "the store refused the push");
    // Signing is independent of store acceptance: the receipt file is the durable record.
    let receipt_path = only_receipt(&dir).await;
    assert!(reseetz_receipt::Receipt::parse(&std::fs::read(receipt_path).expect("receipt file")).is_ok());
    assert_eq!(signer.refusals(), reseetz_server::signing::RefusalCounts::default());
}

#[tokio::test]
async fn capture_timing_comes_from_the_injected_clock() {
    let clock = FakeClock::at_unix(1_700_000_000);
    let (store, capturer) = capturing(&clock);
    let h = harness_with(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
    let resp = agent(h.proxy, false, messages_request(h.proxy, false)).await;
    let mut body = resp.into_body();
    let first = body.frame().await.expect("frame").expect("ok").into_data().expect("data");
    assert_eq!(first, SSE_CHUNKS[0].as_bytes());
    assert!(store.is_empty(), "stored before the response ended");
    // The provider holds its tail back; only the fake clock says how long that took.
    clock.advance(Duration::from_millis(2500));
    h.fake.release.notify_one();
    body.collect().await.expect("rest");
    let c = store.take().captures.remove(0);
    assert_eq!(c.started, Duration::from_secs(1_700_000_000));
    assert_eq!(c.elapsed, Duration::from_millis(2500));
}

#[tokio::test]
async fn an_error_response_is_captured_with_its_status() {
    let (store, capturer) = capturing(&FakeClock::default());
    let h = harness_with(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
    let req = http::Request::post("/v1/rate-limited").header("host", "localhost").body(Full::new(Bytes::new())).expect("request");
    agent(h.proxy, false, req).await.into_body().collect().await.expect("body");
    let c = store.take().captures.remove(0);
    assert_eq!((c.status, c.path.as_str()), (429, "/v1/rate-limited"));
    assert_eq!(c.request_body, b"");
    assert!(c.response_body.starts_with(br#"{"type":"error""#));
    assert!(!c.truncated);
}

#[tokio::test]
async fn an_unanswered_exchange_is_not_captured() {
    let gone = TcpListener::bind("127.0.0.1:0").await.expect("bind").local_addr().expect("addr");
    let (store, capturer) = capturing(&FakeClock::default());
    let up = Upstream::new(&format!("https://{gone}"), reseetz_tls::ClientOptions::default()).expect("upstream").with_capture(capturer);
    let (proxy, _stop) = spawn_proxy(proxy::router(up), None).await;
    let req = http::Request::post("/v1/messages").header("host", "localhost").body(Full::new(Bytes::new())).expect("request");
    assert_eq!(agent(proxy, false, req).await.status(), StatusCode::BAD_GATEWAY);
    // A whole body the upstream client never read is not a cut either, over either protocol.
    for h2_agent in [false, true] {
        assert_eq!(agent(proxy, h2_agent, messages_request(proxy, h2_agent)).await.status(), StatusCode::BAD_GATEWAY);
    }
    assert!(store.is_empty());
}

// A capture that cannot be trusted to be whole says so (`truncated`, #55), and capture never
// changes what the agent or the provider sees (the tee passes every byte through).

use reseetz_server::capture::{Capture, MAX_BODY_BYTES};

/// The one capture `store` holds once the exchange has been stored.
async fn only_capture(store: &CaptureStore) -> Capture {
    reseetz_core::wait::until(
        &reseetz_core::clock::System,
        &reseetz_client::TokioSleeper,
        "the capture to be stored",
        reseetz_core::wait::Budget::TEST,
        || (!store.is_empty()).then_some(()),
    )
    .await
    .expect("stored");
    let mut taken = store.take().captures;
    assert_eq!(taken.len(), 1);
    taken.remove(0)
}

fn post_with_body(proxy: SocketAddr, path: &str, body: Vec<u8>) -> http::Request<Full<Bytes>> {
    http::Request::post(path)
        .header("host", proxy.to_string())
        .header("content-length", body.len())
        .header("x-api-key", API_KEY)
        .body(Full::new(Bytes::from(body)))
        .expect("request")
}

/// Gets `/v1/big?len=len` with a request body of `request_len` pattern bytes through the proxy.
/// Returns the capture, the response the agent read and the request the provider saw.
async fn big_exchange(request_len: usize, response_len: usize) -> (Capture, Bytes, Bytes) {
    let (store, capturer) = capturing(&FakeClock::default());
    let h = harness_with(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
    let req = post_with_body(h.proxy, &format!("/v1/big?len={response_len}"), pattern(request_len));
    let got = agent(h.proxy, false, req).await.into_body().collect().await.expect("body").to_bytes();
    let seen = h.fake.seen.lock().expect("lock")[0].body.clone();
    (only_capture(&store).await, got, seen)
}

#[tokio::test]
async fn a_response_past_the_capture_limit_is_flagged_and_keeps_exactly_the_limit() {
    let (c, got, seen) = big_exchange(REQUEST_BODY.len(), MAX_BODY_BYTES + 1).await;
    assert!(c.truncated, "an oversize response was not flagged");
    assert_eq!(c.response_body.len(), MAX_BODY_BYTES);
    assert!(c.response_body == pattern(MAX_BODY_BYTES), "the kept prefix is not the first {MAX_BODY_BYTES} bytes");
    assert_eq!(c.request_body.len(), REQUEST_BODY.len(), "the request was whole: only the response overflowed");
    // The agent still got every byte, the provider the request.
    assert!(got == pattern(MAX_BODY_BYTES + 1), "capture changed the response the agent read");
    assert_eq!(seen.len(), REQUEST_BODY.len());
}

#[tokio::test]
async fn a_request_past_the_capture_limit_is_flagged_and_keeps_exactly_the_limit() {
    let (c, got, seen) = big_exchange(MAX_BODY_BYTES + 1, 5).await;
    assert!(c.truncated, "an oversize request was not flagged");
    assert_eq!(c.request_body.len(), MAX_BODY_BYTES);
    assert!(c.request_body == pattern(MAX_BODY_BYTES), "the kept prefix is not the first {MAX_BODY_BYTES} bytes");
    assert_eq!(c.response_body, pattern(5), "the response was whole: only the request overflowed");
    // The provider still got every byte, the agent the response.
    assert!(seen == pattern(MAX_BODY_BYTES + 1), "capture changed the request the provider saw");
    assert_eq!(got, pattern(5));
}

#[tokio::test]
async fn bodies_exactly_at_the_capture_limit_are_not_flagged() {
    let (c, got, seen) = big_exchange(MAX_BODY_BYTES, MAX_BODY_BYTES).await;
    assert!(!c.truncated, "a body that fits the limit was flagged");
    assert!(c.request_body == pattern(MAX_BODY_BYTES) && c.response_body == pattern(MAX_BODY_BYTES), "a body is missing bytes");
    assert!(got == pattern(MAX_BODY_BYTES) && seen == pattern(MAX_BODY_BYTES));
}

/// Reads the first event off `resp`, releases the provider's cut, and reads what is left until
/// the body fails or ends. Returns every data byte the agent got, and whether the body ended
/// cleanly.
async fn read_cut(resp: http::Response<hyper::body::Incoming>, release: &Notify) -> (Vec<u8>, bool) {
    let mut body = resp.into_body();
    let first = tokio::time::timeout(Duration::from_secs(30), body.frame()).await.expect("first event streamed");
    let mut got = first.expect("frame").expect("frame ok").into_data().expect("data").to_vec();
    release.notify_one();
    loop {
        match tokio::time::timeout(Duration::from_secs(30), body.frame()).await.expect("the response ends or fails") {
            Some(Ok(frame)) => got.extend_from_slice(&frame.into_data().unwrap_or_default()),
            Some(Err(_)) => return (got, false),
            None => return (got, true),
        }
    }
}

#[tokio::test]
async fn a_response_cut_mid_stream_is_flagged_and_keeps_what_passed() {
    let (store, capturer) = capturing(&FakeClock::default());
    let h = harness_with(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
    let req = post_with_body(h.proxy, "/v1/cut", REQUEST_BODY.as_bytes().to_vec());
    let resp = agent(h.proxy, false, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let (got, ended) = read_cut(resp, &h.fake.release).await;
    assert!(!ended, "the cut stream looked complete to the agent");
    assert_eq!(got, SSE_CHUNKS[0].as_bytes(), "the agent got the bytes sent before the cut");
    let c = only_capture(&store).await;
    assert!(c.truncated, "a response cut mid-stream was not flagged");
    assert_eq!(c.response_body, SSE_CHUNKS[0].as_bytes());
    assert_eq!(c.request_body, REQUEST_BODY.as_bytes());
    assert_eq!(h.fake.seen.lock().expect("lock")[0].body, REQUEST_BODY.as_bytes());
}

#[tokio::test]
async fn a_response_shorter_than_its_content_length_is_flagged() {
    let (store, capturer) = capturing(&FakeClock::default());
    // HTTP/1.1 upstream: its body length is the `content-length` the provider promised.
    let h = harness_with(&[reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
    let req = post_with_body(h.proxy, "/v1/short", REQUEST_BODY.as_bytes().to_vec());
    let resp = agent(h.proxy, false, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let (got, ended) = read_cut(resp, &h.fake.release).await;
    assert!(!ended, "the short body looked complete to the agent");
    assert_eq!(got, SSE_CHUNKS[0].as_bytes());
    let c = only_capture(&store).await;
    assert!(c.truncated, "a response shorter than its content-length was not flagged");
    assert_eq!(c.response_body, SSE_CHUNKS[0].as_bytes());
    assert_eq!(c.request_body, REQUEST_BODY.as_bytes());
}

#[tokio::test]
async fn a_request_cut_mid_body_is_flagged() {
    let (store, capturer) = capturing(&FakeClock::default());
    let h = harness_with(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
    // The agent promises 1000 bytes, sends the prefix the provider reads, and goes quiet: the
    // provider answers early, and the rest of the request never arrives.
    let prefix = letters(EARLY_PREFIX_LEN);
    let mut head =
        format!("POST /v1/early HTTP/1.1\r\nhost: localhost\r\nx-api-key: {API_KEY}\r\ncontent-length: 1000\r\nconnection: close\r\n\r\n")
            .into_bytes();
    head.extend_from_slice(&prefix);
    // The agent keeps its side open: the request is still arriving when the answer ends.
    let resp = raw_bytes(h.proxy, &head, Agent::ReadUntil(b"early")).await;
    assert!(resp.starts_with("HTTP/1.1 200") && resp.ends_with("early"), "{resp}");
    let c = only_capture(&store).await;
    assert!(c.truncated, "a request cut mid-body was not flagged");
    assert_eq!(c.response_body, b"early");
    // The answer came while the request was still arriving: the capture keeps what had passed (#58).
    assert!(c.request_body == prefix, "the capture lost the request prefix: {:?}", String::from_utf8_lossy(&c.request_body));
    // What the agent sent before the cut reached the provider unchanged.
    assert_eq!(h.fake.seen.lock().expect("lock")[0].body, Bytes::from(prefix));
    h.fake.release.notify_one();
}

/// `n` bytes of `a..z` repeated: a request prefix whose every byte is checked.
fn letters(n: usize) -> Vec<u8> {
    (0..n).map(|i| b'a' + u8::try_from(i % 26).expect("below 26")).collect()
}

/// The upstream protocols a cut is tested against: the proxy prefers HTTP/2 when the provider
/// offers it, so the first is an HTTP/2 upstream and the second an HTTP/1.1 one.
const UPSTREAMS: [(&str, &[&[u8]]); 2] =
    [("h2 upstream", &[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11]), ("http/1.1 upstream", &[reseetz_tls::ALPN_HTTP11])];

#[tokio::test]
async fn a_cut_request_the_provider_never_answers_is_captured_with_its_prefix() {
    // The agent promises 1000 bytes, sends 200 and stops sending (it still reads, and gets a 502)
    // or hangs up; the provider waits for the rest and never answers.
    for (_, alpn) in UPSTREAMS {
        for then in [Agent::StopSending, Agent::HangUp] {
            unanswered_cut_request(alpn, then).await;
        }
    }
}

#[tokio::test]
async fn a_request_cut_before_one_body_byte_arrived_is_captured_empty() {
    // The agent promises 1000 bytes, sends none, and cuts once the provider has the request head.
    // The upstream client has started reading the body by then, though every read returned nothing:
    // any read attempt counts, so the capture is an empty prefix, flagged cut, with no status.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for (up, alpn) in UPSTREAMS {
        for then in [Agent::StopSending, Agent::HangUp] {
            let what = format!("{up}, {}", if matches!(then, Agent::HangUp) { "hang up" } else { "stop sending" });
            let (store, capturer) = capturing(&FakeClock::default());
            let h = harness_with(alpn, Some(capturer)).await;
            let head = format!(
                "POST /v1/silent HTTP/1.1\r\nhost: localhost\r\nx-api-key: {API_KEY}\r\ncontent-length: 1000\r\nconnection: close\r\n\r\n"
            );
            let mut s = TcpStream::connect(h.proxy).await.expect("connect");
            s.write_all(head.as_bytes()).await.expect("write");
            h.fake.request_started.notified().await;
            if matches!(then, Agent::StopSending) {
                s.shutdown().await.expect("half-close");
                let mut resp = Vec::new();
                let read = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut resp)).await.expect("the proxy closes");
                let resp = String::from_utf8_lossy(&resp);
                assert!(read.is_err() || resp.starts_with("HTTP/1.1 502"), "{what}: {resp}");
            } else {
                drop(s);
            }
            assert_empty_cut(&only_capture(&store).await, &what);
        }
    }
}

#[tokio::test]
async fn an_h2_agent_cut_before_one_body_byte_arrived_is_captured_empty() {
    for (up, alpn, how) in UPSTREAMS.into_iter().flat_map(|(up, alpn)| H2_CUTS.map(|how| (up, alpn, how))) {
        let what = format!("{up}, {how:?}");
        let (store, capturer) = capturing(&FakeClock::default());
        let h = harness_with(alpn, Some(capturer)).await;
        let agent = H2Agent::sending(h.proxy, "/v1/silent", &[]).await;
        h.fake.request_started.notified().await;
        agent.cut(how);
        assert_empty_cut(&only_capture(&store).await, &what);
    }
}

/// The capture of a request cut before any byte of its body arrived, which the provider never answered.
fn assert_empty_cut(c: &Capture, what: &str) {
    assert!(c.truncated, "{what}: a request cut with no body byte was not flagged");
    assert_eq!((c.method.as_str(), c.path.as_str()), ("POST", "/v1/silent"), "{what}");
    assert_eq!(c.request_body, b"", "{what}: a prefix from no bytes");
    assert_eq!((c.status, c.response_body.as_slice()), (0, &b""[..]), "{what}: no provider said anything");
}

async fn unanswered_cut_request(alpn: &[&[u8]], then: Agent) {
    let (store, capturer) = capturing(&FakeClock::default());
    let h = harness_with(alpn, Some(capturer)).await;
    let prefix = letters(EARLY_PREFIX_LEN);
    let mut req =
        format!("POST /v1/silent HTTP/1.1\r\nhost: localhost\r\nx-api-key: {API_KEY}\r\ncontent-length: 1000\r\nconnection: close\r\n\r\n")
            .into_bytes();
    req.extend_from_slice(&prefix);
    let resp = raw_bytes(h.proxy, &req, then).await;
    if matches!(then, Agent::StopSending) {
        assert!(resp.starts_with("HTTP/1.1 502"), "{resp}");
    }
    let c = only_capture(&store).await;
    assert!(c.truncated, "an unanswered cut request was not flagged");
    assert_eq!((c.method.as_str(), c.path.as_str()), ("POST", "/v1/silent"));
    assert!(c.request_body == prefix, "not exactly the prefix received: {:?}", String::from_utf8_lossy(&c.request_body));
    assert_eq!((c.status, c.response_body.as_slice()), (0, &b""[..]), "no provider said anything");
    assert!(!String::from_utf8_lossy(format!("{c:?}").as_bytes()).contains(API_KEY));
}

#[tokio::test]
async fn a_complete_exchange_is_captured_unchanged() {
    for h2_agent in [false, true] {
        let (store, capturer) = capturing(&FakeClock::default());
        let h = harness_with(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11], Some(capturer)).await;
        h.fake.release.notify_one();
        let resp = agent(h.proxy, h2_agent, messages_request(h.proxy, h2_agent)).await;
        let got = resp.into_body().collect().await.expect("body").to_bytes();
        assert_eq!(got, SSE_CHUNKS.concat().as_bytes());
        let c = only_capture(&store).await;
        assert_eq!((c.method.as_str(), c.path.as_str(), c.status), ("POST", "/v1/messages", 200));
        assert_eq!(c.request_body, REQUEST_BODY.as_bytes(), "h2 agent: {h2_agent}");
        assert_eq!(c.response_body, SSE_CHUNKS.concat().as_bytes(), "h2 agent: {h2_agent}");
        assert!(!c.truncated, "a whole exchange was flagged (h2 agent: {h2_agent})");
    }
}

// An HTTP/2 agent in front of an HTTP/1.1 upstream (#58): when the agent goes away, the server
// drops `forward` first, and the upstream client then drops the request body without reading it
// to the error. The cut must still be captured.

/// How an HTTP/2 agent cuts its request short.
#[derive(Clone, Copy, Debug)]
enum H2Cut {
    /// Closes the TCP connection.
    HangUp,
    /// Resets the stream (its body fails, so the client sends `RST_STREAM`).
    Reset,
    /// Ends the stream (`END_STREAM`) short of the `content-length` it promised.
    ShortEnd,
}

const H2_CUTS: [H2Cut; 3] = [H2Cut::HangUp, H2Cut::Reset, H2Cut::ShortEnd];

type AgentFrame = Result<hyper::body::Frame<Bytes>, std::io::Error>;
type AgentBody = http_body_util::StreamBody<std::pin::Pin<Box<dyn futures_util::Stream<Item = AgentFrame> + Send>>>;
type AgentResponse = tokio::task::JoinHandle<hyper::Result<http::Response<hyper::body::Incoming>>>;

/// An h2c agent that has sent a request head promising 1000 bytes, and a prefix of its body.
struct H2Agent {
    body: tokio::sync::mpsc::Sender<AgentFrame>,
    response: AgentResponse,
    conn: tokio::task::JoinHandle<()>,
    _send: hyper::client::conn::http2::SendRequest<AgentBody>,
}

impl H2Agent {
    async fn sending(proxy: SocketAddr, path: &str, prefix: &[u8]) -> H2Agent {
        let io = TokioIo::new(TcpStream::connect(proxy).await.expect("connect"));
        let (mut send, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), io).await.expect("h2 handshake");
        let conn = tokio::spawn(async move {
            let _ = conn.await;
        });
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let frames = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|f| (f, rx)) });
        let req = http::Request::post(format!("http://{proxy}{path}"))
            .header("x-api-key", API_KEY)
            .header("content-length", 1000)
            .body(http_body_util::StreamBody::new(
                Box::pin(frames) as std::pin::Pin<Box<dyn futures_util::Stream<Item = AgentFrame> + Send>>
            ))
            .expect("request");
        let response = tokio::spawn(send.send_request(req));
        tx.send(Ok(hyper::body::Frame::data(Bytes::copy_from_slice(prefix)))).await.expect("prefix queued");
        H2Agent { body: tx, response, conn, _send: send }
    }

    /// The response head, once the proxy sends it.
    async fn response(&mut self) -> http::Response<hyper::body::Incoming> {
        let response = &mut self.response;
        tokio::time::timeout(Duration::from_secs(30), response).await.expect("head in time").expect("joined").expect("head")
    }

    fn cut(self, how: H2Cut) {
        match how {
            H2Cut::HangUp => self.conn.abort(),
            H2Cut::Reset => self.body.try_send(Err(std::io::Error::other("agent gave up"))).expect("room for the error"),
            H2Cut::ShortEnd => drop(self.body),
        }
    }
}

#[tokio::test]
async fn an_h2_agent_cut_before_the_upstream_answers_is_captured_with_its_prefix() {
    for (up, alpn, how) in UPSTREAMS.into_iter().flat_map(|(up, alpn)| H2_CUTS.map(|how| (up, alpn, how))) {
        let what = format!("{up}, {how:?}");
        let (store, capturer) = capturing(&FakeClock::default());
        let h = harness_with(alpn, Some(capturer)).await;
        let prefix = letters(EARLY_PREFIX_LEN);
        let agent = H2Agent::sending(h.proxy, "/v1/silent", &prefix).await;
        // The provider has the whole prefix, so the proxy passed it: the capture must hold exactly it.
        h.fake.prefix_read.notified().await;
        agent.cut(how);
        let c = only_capture(&store).await;
        assert!(c.truncated, "{what}: an unanswered cut request was not flagged");
        assert_eq!((c.method.as_str(), c.path.as_str()), ("POST", "/v1/silent"), "{what}");
        assert!(c.request_body == prefix, "{what}: not exactly the prefix received: {:?}", String::from_utf8_lossy(&c.request_body));
        assert_eq!((c.status, c.response_body.as_slice()), (0, &b""[..]), "{what}: no provider said anything");
    }
}

#[tokio::test]
async fn an_h2_agent_cut_after_the_response_starts_keeps_the_prefix_and_what_passed() {
    // The response has started (the agent has its first event) when the agent cuts the request:
    // the server drops the response body, and the upstream client the request body (an HTTP/1.1
    // upstream drops it without reading it to the error).
    for (up, alpn, how) in UPSTREAMS.into_iter().flat_map(|(up, alpn)| H2_CUTS.map(|how| (up, alpn, how))) {
        let what = format!("{up}, {how:?}");
        let (store, capturer) = capturing(&FakeClock::default());
        let h = harness_with(alpn, Some(capturer)).await;
        let prefix = letters(EARLY_PREFIX_LEN);
        let mut agent = H2Agent::sending(h.proxy, "/v1/early-held", &prefix).await;
        let resp = agent.response().await;
        assert_eq!(resp.status(), StatusCode::OK, "{what}");
        let mut resp_body = resp.into_body();
        let first = tokio::time::timeout(Duration::from_secs(30), resp_body.frame()).await.expect("first event streamed");
        assert_eq!(first.expect("frame").expect("ok").into_data().expect("data"), SSE_CHUNKS[0].as_bytes(), "{what}");
        assert!(store.is_empty(), "{what}: stored before the response ended");
        agent.cut(how);
        let c = only_capture(&store).await;
        assert!(c.truncated, "{what}: a request cut after the answer started was not flagged");
        assert!(c.request_body == prefix, "{what}: not exactly the prefix received: {:?}", String::from_utf8_lossy(&c.request_body));
        assert_eq!((c.status, c.response_body.as_slice()), (200, SSE_CHUNKS[0].as_bytes()), "{what}");
        h.fake.release.notify_one();
    }
}

#[tokio::test]
async fn an_http1_agent_cut_after_the_response_starts_keeps_the_prefix_and_the_answer() {
    // The agent reads the first event, then stops sending or hangs up. The provider sees the
    // request break before it is released, so the cut reaches the proxy while the response is
    // still open, and the answer ends after it.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for (up, alpn) in UPSTREAMS {
        for hang_up in [false, true] {
            let what = format!("{up}, hang up {hang_up}");
            let (store, capturer) = capturing(&FakeClock::default());
            let h = harness_with(alpn, Some(capturer)).await;
            let prefix = letters(EARLY_PREFIX_LEN);
            let mut req = format!(
                "POST /v1/early-held HTTP/1.1\r\nhost: localhost\r\nx-api-key: {API_KEY}\r\ncontent-length: 1000\r\nconnection: close\r\n\r\n"
            )
            .into_bytes();
            req.extend_from_slice(&prefix);
            let mut s = TcpStream::connect(h.proxy).await.expect("connect");
            s.write_all(&req).await.expect("write");
            let mut out = Vec::new();
            let mut buf = [0u8; 4096];
            tokio::time::timeout(Duration::from_secs(30), async {
                while !String::from_utf8_lossy(&out).contains(SSE_CHUNKS[0]) {
                    let n = s.read(&mut buf).await.expect("read");
                    assert_ne!(n, 0, "closed before the first event");
                    out.extend_from_slice(&buf[..n]);
                }
            })
            .await
            .expect("first event streamed");
            assert!(out.starts_with(b"HTTP/1.1 200"), "{what}");
            assert!(store.is_empty(), "{what}: stored before the response ended");
            if hang_up {
                drop(s);
            } else {
                s.shutdown().await.expect("half-close");
            }
            h.fake.request_done.notified().await;
            h.fake.release.notify_one();
            let c = only_capture(&store).await;
            assert!(c.truncated, "{what}: a request cut after the answer started was not flagged");
            assert!(c.request_body == prefix, "{what}: not exactly the prefix received: {:?}", String::from_utf8_lossy(&c.request_body));
            assert_eq!((c.status, c.response_body.as_slice()), (200, SSE_CHUNKS[0].as_bytes()), "{what}");
        }
    }
}

// A cut the upstream client never started reading (#61 review, findings A and B): the upstream
// connect or TLS handshake is still pending when the agent leaves, so nothing of the body passed
// and the capture could not tell a whole body from a cut one. Nothing is stored, as before #58.

/// How an upstream holds the proxy before the upstream client can read a byte of the request.
#[derive(Clone, Copy, Debug)]
enum Stall {
    /// TCP connect never completes: the listener's accept queue is full, so its SYNs are dropped.
    BlackHole,
    /// Accepts TCP and never answers the TLS handshake.
    SilentTls,
}

/// How long a proxy in front of a stalled upstream waits before it fails the request. Every test
/// that uses it settles the same whichever side moves first (the agent leaves, or this limit ends
/// the wait and the agent gets its 502): nothing is stored either way. The tests wait on events
/// (`proxy_waiting`, `settled`), so a slow host only turns the first into the second.
const STALL_LIMIT: Duration = Duration::from_millis(250);

/// A stalled upstream: its address, and what keeps it stalled until dropped.
struct Stalled {
    addr: SocketAddr,
    /// Notified for each connection a silent-TLS upstream accepts: the proxy is in its handshake.
    accepted: Arc<Notify>,
    _listener: Option<TcpListener>,
    _queued: Vec<TcpStream>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Stalled {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl Stalled {
    async fn new(how: Stall) -> Stalled {
        let accepted = Arc::new(Notify::new());
        match how {
            Stall::BlackHole => {
                // A listener that never accepts, with the smallest queue: fill it until a connect
                // stalls, so the proxy's connect stalls too. The probe wait only tells a stalled
                // connect from one under way; a slow connect read as stalled leaves the proxy in a
                // TLS handshake nobody answers, which stalls the upstream client all the same.
                let socket = tokio::net::TcpSocket::new_v4().expect("socket");
                socket.bind("127.0.0.1:0".parse().expect("addr")).expect("bind");
                let listener = socket.listen(1).expect("listen");
                let addr = listener.local_addr().expect("addr");
                let mut queued = Vec::new();
                loop {
                    assert!(queued.len() < 64, "the accept queue never filled");
                    match tokio::time::timeout(Duration::from_millis(200), TcpStream::connect(addr)).await {
                        Ok(stream) => queued.push(stream.expect("a connect into the queue")),
                        Err(_) => return Stalled { addr, accepted, _listener: Some(listener), _queued: queued, task: None },
                    }
                }
            }
            Stall::SilentTls => {
                let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
                let addr = listener.local_addr().expect("addr");
                let notify = accepted.clone();
                let task = tokio::spawn(async move {
                    let mut held = Vec::new();
                    while let Ok((s, _)) = listener.accept().await {
                        held.push(s);
                        notify.notify_one();
                    }
                });
                Stalled { addr, accepted, _listener: None, _queued: Vec::new(), task: Some(task) }
            }
        }
    }

    /// Returns once the proxy is waiting on this upstream: in its TLS handshake for a silent-TLS
    /// one. A black hole gives no sign, so for one this waits until `log` shows an exchange begun
    /// after `before` (see [`begun`]): `forward` then waits in the upstream client's connect.
    ///
    /// Before this, the agent must not leave. An HTTP/1 agent that half-closes or hangs up right
    /// after its whole request can have its request, body and EOF read in one go; the server then
    /// ends the connection ("connection closed before message completed") before it ever polls
    /// the handler, so no exchange begins, and none ends (#66).
    async fn proxy_waiting(&self, how: Stall, log: &Mutex<Vec<u8>>, before: usize) {
        match how {
            Stall::SilentTls => self.accepted.notified().await,
            Stall::BlackHole => reseetz_core::wait::until(
                &reseetz_core::clock::System,
                &reseetz_client::TokioSleeper,
                "the exchange to begin",
                reseetz_core::wait::Budget::TEST,
                || (begun(log) > before).then_some(()),
            )
            .await
            .expect("the proxy began the exchange"),
        }
    }

    /// A capturing proxy in front of this upstream. Its limits end the wait soon, so an agent that
    /// stays gets its 502 and the exchange is settled either way.
    async fn proxy(&self, capturer: Capturer) -> (SocketAddr, oneshot::Sender<()>) {
        let timeouts = reseetz_client::Timeouts { connect: STALL_LIMIT, handshake: STALL_LIMIT };
        let up = Upstream::with_timeouts(&format!("https://{}", self.addr), reseetz_tls::ClientOptions::default(), timeouts)
            .expect("upstream")
            .with_capture(capturer);
        spawn_proxy(proxy::router(up), None).await
    }
}

/// The log lines that say an exchange began: `forward` ran and holds it.
fn begun(log: &Mutex<Vec<u8>>) -> usize {
    String::from_utf8_lossy(&log.lock().expect("lock")).matches("exchange begun").count()
}

/// The log lines that say an exchange ended unanswered: the agent went away (`forward` dropped)
/// or the upstream request failed (the 502). Each is logged on this thread as the exchange and
/// its request body are dropped in one go, so once it appears, anything they would store is stored.
fn unanswered(log: &Mutex<Vec<u8>>) -> usize {
    let log = String::from_utf8_lossy(&log.lock().expect("lock")).into_owned();
    log.matches("exchange abandoned").count() + log.matches("upstream request failed").count()
}

async fn settled(log: &Mutex<Vec<u8>>, before: usize) {
    reseetz_core::wait::until(
        &reseetz_core::clock::System,
        &reseetz_client::TokioSleeper,
        "the exchange to end unanswered",
        reseetz_core::wait::Budget::TEST,
        || (unanswered(log) > before).then_some(()),
    )
    .await
    .expect("the exchange ended unanswered");
}

#[tokio::test]
async fn an_http1_agent_that_leaves_before_the_upstream_reads_its_body_is_not_captured() {
    // The agent sends its whole body (finding A: it was stored as cut) or 200 of 1000 bytes
    // (finding B), then hangs up or half-closes. Either the server drops `forward`, or the upstream
    // request fails and the agent gets a 502; nothing is stored.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let log = collect_logs();
    // Filling a black hole's accept queue takes a probe wait, so one serves every case; a silent-TLS
    // upstream tells each case apart by the connection it accepts, so each gets its own.
    let black_hole = Stalled::new(Stall::BlackHole).await;
    for how in [Stall::BlackHole, Stall::SilentTls] {
        for sent in [1000, EARLY_PREFIX_LEN] {
            for hang_up in [true, false] {
                let what = format!("{how:?}, sent {sent} of 1000, hang up {hang_up}");
                let (store, capturer) = capturing(&FakeClock::default());
                let silent_tls;
                let stalled = match how {
                    Stall::BlackHole => &black_hole,
                    Stall::SilentTls => {
                        silent_tls = Stalled::new(how).await;
                        &silent_tls
                    }
                };
                let (proxy, _stop) = stalled.proxy(capturer).await;
                let mut req = format!(
                    "POST /v1/messages HTTP/1.1\r\nhost: localhost\r\nx-api-key: {API_KEY}\r\ncontent-length: 1000\r\nconnection: close\r\n\r\n"
                )
                .into_bytes();
                req.extend_from_slice(&letters(sent));
                let (before, begun_before) = (unanswered(&log), begun(&log));
                let mut s = TcpStream::connect(proxy).await.expect("connect");
                s.write_all(&req).await.expect("write");
                stalled.proxy_waiting(how, &log, begun_before).await;
                if hang_up {
                    drop(s);
                } else {
                    s.shutdown().await.expect("half-close");
                    let mut resp = Vec::new();
                    let read = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut resp)).await.expect("the proxy closes");
                    let resp = String::from_utf8_lossy(&resp);
                    assert!(read.is_err() || resp.is_empty() || resp.starts_with("HTTP/1.1 502"), "{what}: {resp}");
                }
                settled(&log, before).await;
                assert!(store.is_empty(), "{what}: stored a request the upstream never read: {:?}", store.take().captures);
            }
        }
    }
}

#[tokio::test]
async fn an_h2_agent_cut_before_the_upstream_reads_its_body_is_not_captured() {
    // Finding B: an HTTP/2 agent sends 200 of 1000 bytes while the upstream TLS handshake is
    // pending, then hangs up, resets its stream or ends it short.
    let log = collect_logs();
    for how in H2_CUTS {
        let what = format!("{how:?}");
        let (store, capturer) = capturing(&FakeClock::default());
        let stalled = Stalled::new(Stall::SilentTls).await;
        let (proxy, _stop) = stalled.proxy(capturer).await;
        let (before, begun_before) = (unanswered(&log), begun(&log));
        let agent = H2Agent::sending(proxy, "/v1/messages", &letters(EARLY_PREFIX_LEN)).await;
        stalled.proxy_waiting(Stall::SilentTls, &log, begun_before).await;
        agent.cut(how);
        settled(&log, before).await;
        assert!(store.is_empty(), "{what}: stored a request the upstream never read: {:?}", store.take().captures);
    }
}

// A hang-up while a request waits for its answer cancels the provider's request, and a half-close
// is read as a hang-up (#68). `half_close` stays off in `serve`: with it on, the server could not
// tell the two apart, and an agent that left would no longer cancel what it asked for.

/// How an agent ends its connection once its request is sent.
#[derive(Clone, Copy, Debug)]
enum Leave {
    /// Closes the connection cleanly (FIN).
    Fin,
    /// Closes it with a reset (RST), by dropping it with a zero linger.
    Rst,
}

/// Sets `stream` to send an RST, not a FIN, when dropped.
fn reset_on_drop(stream: &TcpStream) {
    #[expect(deprecated, reason = "a zero linger never blocks: the close is an RST")]
    stream.set_linger(Some(Duration::ZERO)).expect("linger");
}

/// Waits until the provider has dropped its `/v1/waiting` handler: it saw the connection or stream close.
async fn provider_saw_close(fake: &Fake, what: &str) {
    tokio::time::timeout(Duration::from_secs(30), fake.dropped.notified())
        .await
        .unwrap_or_else(|_| panic!("{what}: the provider never saw a close"));
}

fn waiting_request(len: usize) -> Vec<u8> {
    let mut req =
        format!("POST /v1/waiting HTTP/1.1\r\nhost: localhost\r\nx-api-key: {API_KEY}\r\ncontent-length: {len}\r\n\r\n").into_bytes();
    req.extend_from_slice(&letters(len));
    req
}

#[tokio::test]
async fn an_http1_agent_that_hangs_up_while_its_request_waits_cancels_the_provider_request() {
    use tokio::io::AsyncWriteExt;
    let log = collect_logs();
    for (up, alpn) in UPSTREAMS {
        for leave in [Leave::Fin, Leave::Rst] {
            let what = format!("{up}, {leave:?}");
            let (store, capturer) = capturing(&FakeClock::default());
            let h = harness_with(alpn, Some(capturer)).await;
            let before = unanswered(&log);
            let mut s = TcpStream::connect(h.proxy).await.expect("connect");
            s.write_all(&waiting_request(200)).await.expect("write");
            // The provider has the whole request and is waiting to answer it.
            h.fake.prefix_read.notified().await;
            if matches!(leave, Leave::Rst) {
                reset_on_drop(&s);
            }
            drop(s);
            provider_saw_close(&h.fake, &what).await;
            settled(&log, before).await;
            assert!(store.is_empty(), "{what}: stored an exchange nobody answered: {:?}", store.take().captures);
        }
    }
}

#[tokio::test]
async fn an_h2_agent_that_leaves_while_its_request_waits_cancels_the_provider_request() {
    // The agent closes its connection (FIN), or resets the stream (`RST_STREAM`), after the provider
    // has read the whole request. (hyper's client keeps the socket open for a stream in flight, so a
    // TCP reset cannot be sent from the client's side; the HTTP/1.1 test covers one.)
    let log = collect_logs();
    for (up, alpn) in UPSTREAMS {
        for fin in [true, false] {
            let what = format!("{up}, {}", if fin { "fin" } else { "stream reset" });
            let (store, capturer) = capturing(&FakeClock::default());
            let h = harness_with(alpn, Some(capturer)).await;
            let before = unanswered(&log);
            let tcp = TcpStream::connect(h.proxy).await.expect("connect");
            let std_tcp = tcp.into_std().expect("std");
            let closer = std_tcp.try_clone().expect("clone");
            let tcp = TcpStream::from_std(std_tcp).expect("tokio");
            let (mut send, conn) =
                hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tcp)).await.expect("h2 handshake");
            let conn = tokio::spawn(conn);
            let req = http::Request::post(format!("http://{}/v1/waiting", h.proxy))
                .header("x-api-key", API_KEY)
                .body(Full::new(Bytes::from(letters(200))))
                .expect("request");
            let response = tokio::spawn(send.send_request(req));
            // The provider has the whole request and is waiting to answer it.
            h.fake.prefix_read.notified().await;
            if fin {
                closer.shutdown(std::net::Shutdown::Both).expect("shutdown");
            } else {
                // Dropping the response future cancels the stream: the client sends `RST_STREAM`.
                response.abort();
                let _ = response.await;
            }
            provider_saw_close(&h.fake, &what).await;
            settled(&log, before).await;
            assert!(store.is_empty(), "{what}: stored an exchange nobody answered: {:?}", store.take().captures);
            drop((conn, send, closer));
        }
    }
}

#[tokio::test]
async fn an_http1_agent_that_half_closes_after_a_whole_request_gets_an_empty_reply_and_nothing_is_captured() {
    // With `half_close` on, this request would be forwarded and answered (#69, closed). It is off, so
    // the proxy reads the end of the agent's stream as a hang-up and closes without forwarding.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let log = collect_logs();
    for (up, alpn) in UPSTREAMS {
        let (store, capturer) = capturing(&FakeClock::default());
        let h = harness_with(alpn, Some(capturer)).await;
        h.fake.release.notify_one();
        let (before, begun_before) = (unanswered(&log), begun(&log));
        let mut s = TcpStream::connect(h.proxy).await.expect("connect");
        let req = format!(
            "POST /v1/messages HTTP/1.1\r\nhost: localhost\r\nx-api-key: {API_KEY}\r\ncontent-length: {}\r\n\r\n{REQUEST_BODY}",
            REQUEST_BODY.len()
        );
        // One write, then the half-close: the proxy can read the request and the end together.
        s.write_all(req.as_bytes()).await.expect("write");
        s.shutdown().await.expect("half-close");
        let mut reply = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut reply)).await.expect("the proxy closes");
        assert!(reply.is_empty(), "{up}: a reply to a half-closed request: {:?} ({read:?})", String::from_utf8_lossy(&reply));
        // The handler may have been polled once before the proxy read the end of the stream; if so it
        // is dropped at once (the upstream connection is not open yet). Wait for that, then look.
        if begun(&log) > begun_before {
            settled(&log, before).await;
        }
        assert!(h.fake.seen.lock().expect("lock").is_empty(), "{up}: the provider saw a half-closed request");
        assert!(store.is_empty(), "{up}: captured a half-closed request: {:?}", store.take().captures);
    }
}
