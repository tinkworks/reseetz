//! Times `redact::apply` on a large capture with a full list (docs/benchmarks.md, B6): 64 MiB of tool
//! results in 64 parts, and 10,000 different tokens found in the first of them, or as many as the
//! first argument says.
//!
//! `cargo run --release -p reseetz-receipt --example measure_redaction`

use reseetz_receipt::redact::{MAX_VALUES, Opening, View, apply, part_source, path_source, text_view};
use reseetz_receipt::{Body, Capture, PART_KIND_TOOL_RESULT, Part, SPLIT_MESSAGES, commitment};
use std::time::Instant;

const PARTS: usize = 64;
const PART_BYTES: usize = 1 << 20;

fn token(n: usize) -> String {
    // Spread over the alphabet, so that the tokens do not share long pieces.
    let mut x = n as u64 + 1;
    let mut letter = || {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        char::from(b"abcdefghijklmnopqrstuvwxyz012345"[(x >> 59) as usize])
    };
    format!("ghp_{}", (0..36).map(|_| letter()).collect::<String>())
}

#[expect(clippy::disallowed_methods, reason = "a measurement of real time")]
fn main() {
    let values = std::env::args().nth(1).map_or(MAX_VALUES, |n| n.parse().expect("a number of values"));
    let tokens: Vec<String> = (0..values).map(token).collect();
    let mut contents = vec![format!(r#"{{"content":"{}"}}"#, tokens.join(r"\n"))];
    let mut n = 0u32;
    while contents.len() < PARTS {
        let mut text = String::from(r#"{"content":"{\"out\":\""#);
        while text.len() < PART_BYTES {
            n += 1;
            text.push_str(&format!(r#"src/lib.rs:{n}: warning: unused variable `value_{n}`\\n   --> \\\"here\\\"\\n"#));
        }
        text.push_str(r#"\"}","type":"tool_result"}"#);
        contents.push(text);
    }
    let salt = [1; 32];
    let parts: Vec<Part> = contents
        .iter()
        .enumerate()
        .map(|(i, c)| Part { kind: PART_KIND_TOOL_RESULT, commitment: commitment(PART_KIND_TOOL_RESULT, i as u64, &salt, c.as_bytes()) })
        .collect();
    let path = "/v1/messages";
    let capture = Capture { method: "POST".into(), path: path.into(), status: 200, started_ns: 0, elapsed_ns: 0, flags: 0 };
    let body = Body { capture, split: SPLIT_MESSAGES, parts, chain: None };
    let line = |source: String, findings: &[String]| {
        format!(r#"{{"version":1,"source":"{source}","findings":[{}],"count":{}}}"#, findings.join(","), findings.len())
    };
    let mut list = vec![line(path_source(path), &[])];
    for (i, (part, content)) in body.parts.iter().zip(&contents).enumerate() {
        for (view, text) in [(View::Raw, content.clone()), (View::Text, text_view(content))] {
            let found: Vec<String> = text
                .match_indices("ghp_")
                .take(if i == 0 { values } else { 0 })
                .map(|(at, _)| format!(r#"{{"kind":"github-pat","placeholder":"[ERK:github-pat]","start":{at},"end":{}}}"#, at + 40))
                .collect();
            list.push(line(part_source(i, &part.commitment, view), &found));
        }
    }
    let list = list.join("\n");
    let openings: Vec<Opening> = contents.iter().map(|c| Opening { salt, content: c.as_bytes() }).collect();
    let bytes: usize = contents.iter().map(String::len).sum();
    println!("{} parts, {} MiB, {values} found values, a list of {} KiB", contents.len(), bytes >> 20, list.len() >> 10);
    let mut runs = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        let hidden = apply(&body, &openings, &list).expect("applies").hidden();
        runs.push(started.elapsed().as_millis());
        assert_eq!(hidden, [0]);
    }
    println!("apply: {runs:?} ms");
    runs.sort_unstable();
    println!("median {} ms", runs[2]);
}
