//! The refusal log line carries counts only. This is its own test binary with a single test: a
//! tracing callsite first hit on another thread with no subscriber would otherwise race the
//! subscriber installed here.

use reseetz_server::capture::{Capture, CaptureStore, Limits, MIN_MAX_BYTES};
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

fn lines(buf: &Buf) -> Vec<String> {
    let all = String::from_utf8(buf.0.lock().expect("lock").clone()).expect("utf8");
    all.lines().map(str::to_string).collect()
}

#[test]
fn a_refusal_logs_counts_and_nothing_of_the_exchange() {
    let buf = Buf::default();
    let _g = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_ansi(false).with_writer(buf.clone()).finish(),
    );
    let store = CaptureStore::with_limits(Limits { max_captures: 0, max_bytes: MIN_MAX_BYTES }).expect("limits");
    let capture = || Capture {
        method: "POST".into(),
        path: "/secret-path".into(),
        request_body: b"sk-ant-secret".to_vec(),
        response_body: b"reply-secret".to_vec(),
        status: 200,
        started: Duration::ZERO,
        elapsed: Duration::ZERO,
        truncated: false,
    };
    assert!(!store.push(capture()));
    let first = lines(&buf);
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].contains("capture store full"), "{first:?}");
    // Further refusals log at 2, 4, 8, ...: 3 more pushes (counts 2, 3, 4) add two lines.
    for _ in 0..3 {
        assert!(!store.push(capture()));
    }
    assert_eq!(lines(&buf).len(), 3);
    // A take starts a new outage, whose first refusal logs again however many came before.
    assert_eq!(store.take().refused_after, 4);
    assert!(!store.push(capture()));
    assert_eq!(lines(&buf).len(), 4);
    let logs = lines(&buf).join("\n");
    assert!(!logs.contains("secret") && !logs.contains("POST"), "{logs}");
}
