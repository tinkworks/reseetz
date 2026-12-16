//! Starts the reseetz Messages proxy in-process against a fake provider, sends one request
//! through it, and checks the capture and signed receipt it leaves behind.
//!
//! Run with `cargo run -p reseetz-server --example embed`. Everything is loopback and no host
//! files are read or written outside a `reseetz_testkit::Scratch` that is removed on drop.

use axum::Router;
use axum::http::header;
use axum::response::IntoResponse;
use reseetz_server::ProxyServer;
use reseetz_server::ServeOptions;
use reseetz_server::capture::{CaptureStore, Capturer};
use reseetz_server::proxy::Upstream;
use reseetz_server::serve;
use reseetz_server::signing::ReceiptSigner;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use std::sync::Arc;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const PROVIDER_BODY: &str = r#"{"id":"msg_1","type":"message","content":[{"type":"text","text":"Hi."}]}"#;
const REQUEST_BODY: &str = r#"{"messages":[{"role":"user","content":"Say hi."}]}"#;

async fn fake_provider() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], PROVIDER_BODY)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let scratch = reseetz_testkit::Scratch::new("embed-example");

    // A fake Messages provider on loopback.
    let provider_listener = TcpListener::bind("127.0.0.1:0").await?;
    let provider_addr = provider_listener.local_addr()?;
    let provider = Router::new().fallback(fake_provider);
    let _provider_task = tokio::spawn(serve(provider_listener, provider, ServeOptions::default(), std::future::pending::<()>()));

    // Capture into memory and sign each capture at capture time into receipts under Scratch.
    let store = CaptureStore::default();
    let pair = Ed25519KeyPair::from_seed_unchecked(&[7u8; 32]).expect("32-byte seed");
    let mut public_key = [0u8; reseetz_receipt::SIGNER_LEN];
    public_key.copy_from_slice(pair.public_key().as_ref());
    let receipts_dir = scratch.path().join("receipts");
    let signer = ReceiptSigner::new(pair, public_key, receipts_dir.clone());
    let capturer = Capturer::new(store.clone(), Arc::new(reseetz_core::clock::System)).with_signer(Arc::new(signer));
    let upstream = Upstream::new(&format!("http://{provider_addr}"), reseetz_tls::ClientOptions::default())?.with_capture(capturer);

    // Start the proxy in-process on a free loopback port.
    let proxy = ProxyServer::bind(upstream, "127.0.0.1:0".parse()?, ServeOptions::default()).await?;
    let addr = proxy.local_addr();
    let base_url = proxy.base_url();
    println!("proxy: {addr} ({base_url})");

    // Send one agent request to the proxy over HTTP/1.1.
    let request = format!(
        "POST /v1/messages HTTP/1.1\r\n\
         host: {addr}\r\n\
         x-api-key: sk-ant-test-not-real\r\n\
         content-type: application/json\r\n\
         content-length: {}\r\n\
         connection: close\r\n\
         \r\n\
         {REQUEST_BODY}",
        REQUEST_BODY.len()
    );
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(request.as_bytes()).await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    let status_line = response.lines().next().unwrap_or_default();
    assert!(status_line.contains(" 200"), "unexpected status line: {status_line:?}");
    assert!(response.contains(PROVIDER_BODY), "provider body missing from response: {response:?}");

    // Stop the proxy, then inspect the capture and the receipt it signed.
    proxy.shutdown().await?;
    let taken = store.take();
    assert_eq!(taken.captures.len(), 1, "expected one capture");
    let capture = &taken.captures[0];
    assert_eq!((capture.method.as_str(), capture.path.as_str(), capture.status), ("POST", "/v1/messages", 200));
    assert_eq!(capture.request_body, REQUEST_BODY.as_bytes());
    assert_eq!(capture.response_body, PROVIDER_BODY.as_bytes());
    println!(
        "capture: {} {} -> {} ({} request bytes, {} response bytes)",
        capture.method,
        capture.path,
        capture.status,
        capture.request_body.len(),
        capture.response_body.len()
    );

    let receipt_path = receipts_dir.join(format!("{:020}.receipt", 0));
    let receipt = reseetz_receipt::Receipt::parse(&std::fs::read(&receipt_path)?)?;
    assert_eq!(receipt.signer, public_key);
    assert!(reseetz_receipt::verify_chain(std::slice::from_ref(&receipt)).is_valid(), "receipt chain must verify");
    let relative = receipt_path.strip_prefix(scratch.path()).unwrap_or(&receipt_path);
    println!("receipt: {} (version {}, seq {}, verified)", relative.display(), receipt.version, receipt.body.chain.map_or(0, |c| c.seq));
    Ok(())
}
