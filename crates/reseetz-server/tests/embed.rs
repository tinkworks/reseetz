//! The embeddable `ProxyServer` API (#20): starts in-process on loopback, forwards byte for byte,
//! captures and shuts down, and refuses a plaintext non-loopback bind before spawning.

use axum::Router;
use axum::http::header;
use axum::response::IntoResponse;
use reseetz_server::ServeOptions;
use reseetz_server::capture::{CaptureStore, Capturer};
use reseetz_server::proxy::Upstream;
use reseetz_server::{ProxyServer, serve};
use std::sync::Arc;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const PROVIDER_BODY: &str = r#"{"id":"msg_1","type":"message","content":[{"type":"text","text":"Hi."}]}"#;
const REQUEST_BODY: &str = r#"{"messages":[{"role":"user","content":"Say hi."}]}"#;

async fn fake_provider() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], PROVIDER_BODY)
}

async fn spawn_provider() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind provider");
    let addr = listener.local_addr().expect("provider addr");
    let app = Router::new().fallback(fake_provider);
    tokio::spawn(serve(listener, app, ServeOptions::default(), std::future::pending::<()>()));
    addr
}

async fn post_messages(proxy: std::net::SocketAddr) -> String {
    let request = format!(
        "POST /v1/messages HTTP/1.1\r\n\
         host: {proxy}\r\n\
         x-api-key: sk-ant-test-not-real\r\n\
         content-type: application/json\r\n\
         content-length: {}\r\n\
         connection: close\r\n\
         \r\n\
         {REQUEST_BODY}",
        REQUEST_BODY.len()
    );
    let mut stream = TcpStream::connect(proxy).await.expect("connect proxy");
    stream.write_all(request.as_bytes()).await.expect("write request");
    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("read response");
    response
}

#[tokio::test]
async fn proxy_server_starts_in_process_forwards_and_shuts_down() {
    let provider = spawn_provider().await;
    let store = CaptureStore::default();
    let capturer = Capturer::new(store.clone(), Arc::new(reseetz_core::clock::System));
    let upstream =
        Upstream::new(&format!("http://{provider}"), reseetz_tls::ClientOptions::default()).expect("upstream").with_capture(capturer);
    let proxy = ProxyServer::bind(upstream, "127.0.0.1:0".parse().expect("addr"), ServeOptions::default()).await.expect("bind proxy");
    let addr = proxy.local_addr();
    assert!(addr.ip().is_loopback(), "{addr}");
    assert_ne!(addr.port(), 0, "{addr}");
    assert_eq!(proxy.base_url(), format!("http://{addr}"));

    let response = post_messages(addr).await;
    let status_line = response.lines().next().unwrap_or_default();
    assert!(status_line.contains(" 200"), "unexpected status line: {status_line:?}");
    assert!(response.contains(PROVIDER_BODY), "provider body missing: {response:?}");

    proxy.shutdown().await.expect("shutdown");
    let taken = store.take();
    assert_eq!(taken.captures.len(), 1);
    let capture = &taken.captures[0];
    assert_eq!((capture.method.as_str(), capture.path.as_str(), capture.status), ("POST", "/v1/messages", 200));
    assert_eq!(capture.request_body, REQUEST_BODY.as_bytes());
    assert_eq!(capture.response_body, PROVIDER_BODY.as_bytes());
    assert!(!capture.truncated);
}

#[tokio::test]
async fn bind_refuses_plaintext_on_a_non_loopback_address() {
    // Constructing an Upstream does not connect, so port 9 is never reached.
    let upstream = Upstream::new("http://127.0.0.1:9", reseetz_tls::ClientOptions::default()).expect("upstream");
    let err = ProxyServer::bind(upstream, "0.0.0.0:0".parse().expect("addr"), ServeOptions::default())
        .await
        .err()
        .expect("non-loopback plaintext bind must be refused");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{err}");
    let msg = err.to_string();
    assert!(msg.contains("refusing plaintext http"), "{msg}");
    assert!(msg.contains("0.0.0.0"), "{msg}");
}
