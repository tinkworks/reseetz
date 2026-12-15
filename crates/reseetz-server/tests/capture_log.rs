//! The refusal log line carries counts only. This is its own test binary with a single test: a
//! tracing callsite first hit on another thread with no subscriber would otherwise race the
//! subscriber installed here.

use reseetz_server::capture::{Capture, CaptureStore, Limits};
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buf {
    type Writer = Buf;
    fn make_writer(&'a self) -> Buf {
        self.clone()
    }
}

#[test]
fn a_refusal_logs_counts_and_nothing_of_the_exchange() {
    let buf = Buf::default();
    let _g = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_ansi(false).with_writer(buf.clone()).finish(),
    );
    let store = CaptureStore::with_limits(Limits { max_captures: 0, max_bytes: 10 });
    let capture = Capture {
        method: "POST".into(),
        path: "/secret-path".into(),
        request_body: b"sk-ant-secret".to_vec(),
        response_body: b"reply-secret".to_vec(),
        status: 200,
        started: Duration::ZERO,
        elapsed: Duration::ZERO,
        truncated: false,
    };
    assert!(!store.push(capture));
    let logs = String::from_utf8(buf.0.lock().expect("lock").clone()).expect("utf8");
    assert!(logs.contains("capture store full"), "{logs}");
    assert!(!logs.contains("secret") && !logs.contains("POST"), "{logs}");
}
