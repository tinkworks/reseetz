//! A redaction list from erk: no input panics, and whatever applies also verifies.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reseetz_receipt::redact::{Opening, View, apply, part_source, path_source};
use reseetz_receipt::{Body, Capture, PART_KIND_MESSAGE, PART_KIND_RESPONSE_BLOCK, Part, SALT_LEN, SPLIT_MESSAGES, commitment};

const CONTENTS: [&[u8]; 2] = [b"{\"content\":\"\xc3\xa9t\xc3\xa9 secret\",\"role\":\"user\"}", b"{\"text\":\"ok\",\"type\":\"text\"}"];
const KINDS: [u64; 2] = [PART_KIND_MESSAGE, PART_KIND_RESPONSE_BLOCK];

fuzz_target!(|input: &[u8]| {
    let parts: Vec<Part> = (0..2)
        .map(|i| Part { kind: KINDS[i], commitment: commitment(KINDS[i], i as u64, &[i as u8; SALT_LEN], CONTENTS[i]) })
        .collect();
    let body = Body {
        capture: Capture { method: "POST".into(), path: "/v1/messages".into(), status: 200, started_ns: 0, elapsed_ns: 0, flags: 0 },
        split: SPLIT_MESSAGES,
        parts,
        chain: None,
    };
    let openings: Vec<Opening> = (0..2).map(|i| Opening { salt: [i as u8; SALT_LEN], content: CONTENTS[i] }).collect();
    // The fuzzer rarely guesses a commitment, so also aim a list at the right sources.
    let list = String::from_utf8_lossy(input).into_owned();
    let aimed = list
        .replace("%p", &path_source(&body.capture.path))
        .replace("%0r", &part_source(0, &body.parts[0].commitment, View::Raw))
        .replace("%0t", &part_source(0, &body.parts[0].commitment, View::Text))
        .replace("%1r", &part_source(1, &body.parts[1].commitment, View::Raw))
        .replace("%1t", &part_source(1, &body.parts[1].commitment, View::Text));
    for list in [&list, &aimed] {
        if let Ok(redacted) = apply(&body, &openings, list) {
            assert!(redacted.verify(&body).is_ok(), "a list that applies must verify");
        }
    }
});
