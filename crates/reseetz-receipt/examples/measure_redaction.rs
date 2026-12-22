//! Times `redact::apply` on one shape of capture (docs/benchmarks.md, "Applying a redaction list"), and says
//! how large the text views are that erk has to read. For the memory, run the built example under
//! `/usr/bin/time -l`.
//!
//! `cargo run --release -p reseetz-receipt --example measure_redaction -- SHAPE [FOUND]`
//!
//! `FOUND` tokens are found in one more part in front. `small` is one short message, `large` is 64 MiB of
//! nested tool results in 64 parts, and the others are 32 MiB in one part, each made to be slow.

use reseetz_receipt::redact::{Opening, RedactError, View, apply, part_source, text_view};
use reseetz_receipt::{Body, Capture, PART_KIND_TOOL_RESULT, Part, SPLIT_MESSAGES, commitment};
use std::time::Instant;

const MIB: usize = 1 << 20;

/// A made-up token, spread over the alphabet so that tokens do not share long pieces.
fn token(n: usize) -> String {
    let mut x = n as u64 + 1;
    let mut letter = || {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        char::from(b"abcdefghijklmnopqrstuvwxyz012345"[(x >> 59) as usize])
    };
    format!("ghp_{}", (0..36).map(|_| letter()).collect::<String>())
}

/// `text` as the two events of a stream.
fn two_events(text: &str) -> String {
    let (a, b) = text.split_at(text.len() / 2);
    let event = |t: &str| format!("data: {{\"index\":0,\"text\":{}}}\n", serde_json::to_string(t).expect("a string"));
    event(a) + &event(b)
}

fn contents(shape: &str) -> Vec<String> {
    let log = |bytes: usize| {
        let mut text = String::from(r#"{"content":"{\"out\":\""#);
        let mut n = 0u32;
        while text.len() < bytes {
            n += 1;
            text.push_str(&format!(r#"src/lib.rs:{n}: warning: unused variable `value_{n}`\\n   --> \\\"here\\\"\\n"#));
        }
        text + r#"\"}","type":"tool_result"}"#
    };
    let filled = |unit: &str| unit.repeat(31 * MIB / unit.len());
    match shape {
        "small" => vec![log(2048)],
        "large" => vec![log(MIB); 64],
        "quotes" => vec![filled("\"")],
        "backslashes" => vec![filled("\\")],
        "short-pieces" => vec![filled("\"abcd01234567")],
        "short-lines" => vec![filled("data: \"a\":\"b\"\n")],
        "nested" => vec![(0..8).fold(filled("a b "), |text, _| serde_json::to_string(&text).expect("a string"))],
        "nested-streams" => vec![(0..8).fold(filled("a b "), |text, _| two_events(&text))],
        other => panic!("no shape {other}"),
    }
}

#[expect(clippy::disallowed_methods, reason = "a measurement of real time")]
fn main() {
    let mut args = std::env::args().skip(1);
    let shape = args.next().unwrap_or_else(|| "large".into());
    let found: usize = args.next().map_or(0, |n| n.parse().expect("a number of tokens"));
    let mut contents = contents(&shape);
    if found > 0 {
        let tokens: Vec<String> = (0..found).map(token).collect();
        contents.insert(0, format!(r#"{{"content":"{}"}}"#, tokens.join(r"\n")));
    }
    let salt = [1; 32];
    let of = |i: usize, c: &str| Part {
        kind: PART_KIND_TOOL_RESULT,
        commitment: commitment(PART_KIND_TOOL_RESULT, i as u64, &salt, c.as_bytes()),
    };
    let parts: Vec<Part> = contents.iter().enumerate().map(|(i, c)| of(i, c)).collect();
    let capture = Capture { method: "POST".into(), path: "/v1/messages".into(), status: 200, started_ns: 0, elapsed_ns: 0, flags: 0 };
    let body = Body { capture, split: SPLIT_MESSAGES, parts, chain: None };
    let (mut list, mut viewed) = (Vec::new(), 0);
    for (i, (part, content)) in body.parts.iter().zip(&contents).enumerate() {
        for view in [View::Raw, View::Text] {
            let text = if view == View::Raw { content.clone() } else { text_view(content).unwrap_or_default() };
            viewed += if view == View::Raw { 0 } else { text.len() };
            let spans: Vec<String> = text
                .match_indices("ghp_")
                .map(|(at, _)| format!(r#"{{"kind":"github-pat","placeholder":"[ERK:github-pat]","start":{at},"end":{}}}"#, at + 40))
                .collect();
            let source = part_source(i, &part.commitment, view);
            list.push(format!(r#"{{"version":1,"source":"{source}","findings":[{}],"count":{}}}"#, spans.join(","), spans.len()));
        }
    }
    let list = list.join("\n");
    let openings: Vec<Opening> = contents.iter().map(|c| Opening { salt, content: c.as_bytes() }).collect();
    let bytes: usize = contents.iter().map(String::len).sum();
    let mut runs: Vec<_> = (0..5)
        .map(|_| {
            let started = Instant::now();
            // One part with a text view that is too long refuses the whole list, and costs the time until then.
            let hidden = apply(&body, &openings, &list).map(|redacted| redacted.hidden().len());
            assert!(matches!(hidden, Err(RedactError::ContentTooLarge(_))) || hidden == Ok(usize::from(found > 0)), "{hidden:?}");
            started.elapsed()
        })
        .collect();
    runs.sort_unstable();
    println!(
        "{shape}, {found} found: {bytes} bytes, text views {viewed} ({:.2} x); median {:.3?} of 5 ({:.3?} to {:.3?})",
        viewed as f64 / bytes as f64,
        runs[2],
        runs[0],
        runs[4]
    );
}
