//! Proxy response cut (JSON and SSE assembly): no input panics, a response that cuts produces a
//! valid split-1 body, and a truncated capture never cuts.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reseetz_receipt::{Body, Capture, ChainFields, MAX_PARTS, Part, SPLIT_MESSAGES};
use reseetz_server::cut::cut_bodies;

const REQUEST: &[u8] = br#"{"messages":[{"role":"user","content":"hi"}]}"#;

fn assert_valid(parts: &[(u64, Vec<u8>)]) {
    assert!(!parts.is_empty() && parts.len() <= MAX_PARTS, "cut returned {} parts", parts.len());
    let body = Body {
        capture: Capture {
            method: "POST".into(),
            path: "/v1/messages".into(),
            status: 200,
            started_ns: 0,
            elapsed_ns: 0,
            flags: 0,
        },
        split: SPLIT_MESSAGES,
        parts: parts.iter().map(|(kind, _)| Part { kind: *kind, commitment: [0u8; 32] }).collect(),
        chain: Some(ChainFields { seq: 0, prev: [0u8; 32], refused: 0 }),
    };
    assert_eq!(body.validate(), Ok(()), "the cut produced kinds split 1 rejects");
}

fuzz_target!(|input: &[u8]| {
    if let Some(parts) = cut_bodies(REQUEST, input, false) {
        assert_valid(&parts);
    }
    assert!(cut_bodies(REQUEST, input, true).is_none(), "a truncated capture must not cut");
});
