//! Measures what signing each capture costs: per-exchange latency with and without a
//! [`ReceiptSigner`], and the size of the receipt it writes (#101, docs/benchmarks.md).
//!
//! Run with `cargo run --release -p reseetz-server --example measure_receipt`. Everything is
//! loopback and nothing outside a `reseetz_testkit::Scratch` is written. Each case sends
//! `EXCHANGES` HTTP/1.1 `POST /v1/messages` requests one at a time through an in-process
//! [`ProxyServer`] against a fake provider, after `WARMUP` requests, and prints the median, p90
//! and min/max round-trip in microseconds. The signed case also prints the median size of the
//! `.receipt` and `.receipt.salts` files. Numbers are only comparable on one host, in one run.

use axum::Router;
use axum::http::header;
use axum::response::IntoResponse;
use reseetz_core::clock::{Clock, System};
use reseetz_server::capture::{CaptureStore, Capturer};
use reseetz_server::proxy::Upstream;
use reseetz_server::signing::ReceiptSigner;
use reseetz_server::{ProxyServer, ServeOptions, serve};
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const EXCHANGES: usize = 200;
const WARMUP: usize = 20;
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

/// One exchange through the proxy, returning its round trip: the request fully written to the
/// response fully read (the provider answers in one piece).
async fn one_exchange(proxy: std::net::SocketAddr) -> Duration {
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
    let clock = System;
    let start = clock.now();
    let mut stream = TcpStream::connect(proxy).await.expect("connect proxy");
    stream.write_all(request.as_bytes()).await.expect("write request");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read response");
    let elapsed = clock.now().duration_since(start);
    assert!(response.windows(5).any(|w| w == b" 200 "), "no 200 in the response");
    elapsed
}

/// Sorted microseconds: median, p90 and the range.
fn summarize(mut samples: Vec<Duration>) -> (u64, u64, u64, u64) {
    samples.sort_unstable();
    let at = |q: f64| -> u64 {
        let n = samples.len();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "a percentile of small counts"
        )]
        let i = ((q * n as f64) as usize).min(n.saturating_sub(1));
        u64::try_from(samples[i].as_micros()).expect("microseconds fit")
    };
    (at(0.5), at(0.9), at(0.0), at(1.0))
}

fn median_size(dir: &std::path::Path, suffix: &str) -> u64 {
    let mut sizes: Vec<u64> = std::fs::read_dir(dir)
        .expect("read receipt dir")
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(suffix))
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .collect();
    sizes.sort_unstable();
    sizes.get(sizes.len() / 2).copied().unwrap_or(0)
}

async fn run_case(signer: Option<Arc<ReceiptSigner>>, receipts: &std::path::Path, label: &str) -> (u64, u64, u64, u64) {
    let provider = spawn_provider().await;
    let store = CaptureStore::default();
    let capturer = Capturer::new(store, Arc::new(reseetz_core::clock::System));
    let signer_is_some = signer.is_some();
    let capturer = match signer {
        Some(signer) => capturer.with_signer(signer),
        None => capturer,
    };
    let upstream =
        Upstream::new(&format!("http://{provider}"), reseetz_tls::ClientOptions::default()).expect("upstream").with_capture(capturer);
    let proxy = ProxyServer::bind(upstream, "127.0.0.1:0".parse().expect("addr"), ServeOptions::default()).await.expect("bind proxy");
    let addr = proxy.local_addr();
    for _ in 0..WARMUP {
        one_exchange(addr).await;
    }
    let mut samples = Vec::with_capacity(EXCHANGES);
    for _ in 0..EXCHANGES {
        samples.push(one_exchange(addr).await);
    }
    proxy.shutdown().await.expect("shutdown");
    let (median, p90, min, max) = summarize(samples);
    println!("{label}: median {median} us, p90 {p90} us, min {min} us, max {max} us over {EXCHANGES} exchanges");
    if signer_is_some {
        println!(
            "{label}: median receipt {} bytes, salts sidecar {} bytes",
            median_size(receipts, ".receipt"),
            median_size(receipts, ".receipt.salts")
        );
    }
    (median, p90, min, max)
}

#[tokio::main]
async fn main() {
    let scratch = reseetz_testkit::Scratch::new("measure-receipt");
    let receipts = scratch.path().join("receipts");
    let pair = Ed25519KeyPair::from_seed_unchecked(&[7u8; 32]).expect("32-byte seed");
    let mut public = [0u8; reseetz_receipt::SIGNER_LEN];
    public.copy_from_slice(pair.public_key().as_ref());

    let plain = run_case(None, &receipts, "plain").await;
    let signer = Arc::new(ReceiptSigner::new(pair, public, receipts.clone()));
    let signed = run_case(Some(signer), &receipts, "signed").await;
    println!("added: median {} us per exchange (signed {} vs plain {})", signed.0.saturating_sub(plain.0), signed.0, plain.0);
}
