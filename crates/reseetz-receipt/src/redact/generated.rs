//! Generated captures with a made-up secret planted in them: nothing [`apply`] discloses may hold it.
//!
//! The secret stands in text that is wrapped in JSON to a depth of four, clipped at either end at each
//! depth (inside an escape and inside a character too), put after a stray quote, escaped, and split over the
//! events of a stream. A stand-in for erk finds it only where erk would, so a text view that shows it
//! wrongly fails here; `RESEETZ_ERK` names a real erk to use instead.

#![expect(clippy::arithmetic_side_effects, reason = "test code on short texts of its own")]

use std::fmt::Write as _;

use tear_pbt::prelude::*;
use tear_pbt::property;

use super::*;
use crate::{Capture, PART_KIND_MESSAGE, Part, SPLIT_MESSAGES};

/// Choices read off generated numbers; past their end every choice is the first one.
struct Choices(std::vec::IntoIter<u64>);

impl Choices {
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.0.next().unwrap_or(0) % u64::try_from(n.max(1)).expect("small")).expect("small")
    }

    fn yes(&mut self) -> bool {
        self.below(2) == 1
    }

    /// Letters and digits, never one over and over: that is no secret, and the contract does not look for it.
    fn word(&mut self, len: usize) -> String {
        const LETTERS: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        (0..len).map(|i| char::from(LETTERS[(self.below(LETTERS.len()) + i * 7) % LETTERS.len()])).collect()
    }

    /// What is left of `text` after its end was cut off, or its start with `start`. Half the cuts are within
    /// the 12 bytes next to the secret, where the escapes are that matter. A cut inside a character leaves
    /// U+FFFD, as tools that clip bytes do.
    fn clip(&mut self, text: &str, start: bool) -> String {
        let near = if self.yes() { text.len().min(12) } else { text.len() };
        let keep = self.below(near + 1);
        let bytes = text.as_bytes();
        let kept = if start { &bytes[bytes.len() - keep..] } else { &bytes[..keep] };
        String::from_utf8_lossy(kept).into_owned()
    }
}

/// A text with, in the middle, the secret and what has to stay beside it for erk to know it.
struct Text {
    before: String,
    core: String,
    after: String,
}

impl Text {
    fn whole(&self) -> String {
        format!("{}{}{}", self.before, self.core, self.after)
    }

    /// The text as a string inside a JSON object. With `unicode`, one character of the secret and all that is
    /// not ASCII become `\u` escapes.
    fn in_json(&self, unicode: bool) -> Text {
        let quoted = |s: &str| {
            let s = serde_json::to_string(s).expect("a string");
            s[1..s.len() - 1].chars().fold(String::new(), |mut out, c| {
                if unicode && !c.is_ascii() {
                    for unit in c.encode_utf16(&mut [0; 2]) {
                        write!(out, "\\u{unit:04x}").expect("writes");
                    }
                } else {
                    out.push(c);
                }
                out
            })
        };
        let mut core = quoted(&self.core);
        if unicode && let Some(at) = core.rfind(|c: char| c.is_ascii_alphanumeric()) {
            let escaped = format!("\\u{:04x}", u32::from(core.as_bytes()[at]));
            core.replace_range(at..=at, &escaped);
        }
        Text {
            before: format!(r#"{{"exit":0,"out":"{}"#, quoted(&self.before)),
            core,
            after: format!(r#"{}","cwd":"/tmp/é"}}"#, quoted(&self.after)),
        }
    }
}

fn wrapped(c: &mut Choices, mut text: Text) -> String {
    for depth in 0..=c.below(5) {
        if depth > 0 {
            let unicode = c.yes();
            text = text.in_json(unicode);
        }
        match c.below(4) {
            0 | 1 => text.before = c.clip(&text.before, true),
            2 => text.before = format!("5\" wide {}", text.before),
            _ => {}
        }
        if c.yes() {
            text.after = c.clip(&text.after, false);
        }
    }
    text.whole()
}

/// `text` as the events of a streamed answer, a few characters each.
fn stream(c: &mut Choices, text: &str) -> String {
    let kind = ["text", "partial_json"][c.below(2)];
    let end = ["\n", "\r\n"][c.below(2)];
    let mut out = format!(r#"data: {{"type":"content_block_start","index":0,"content_block":{{"text":""}}}}{end}{end}"#);
    let mut rest = text.chars().peekable();
    while rest.peek().is_some() {
        let some: String = rest.by_ref().take(c.below(12) + 1).collect();
        let event = serde_json::json!({"type": "content_block_delta", "index": 0, "delta": {"type": "d", kind: some}});
        write!(out, "event: content_block_delta{end}data: {event}{end}{end}").expect("writes");
    }
    out
}

/// A part's content that holds `text`: a message, a whole request body, a streamed answer, or the text itself.
fn content(c: &mut Choices, text: String) -> String {
    match c.below(5) {
        0 => serde_json::json!({"content": text, "role": "user"}).to_string(),
        1 => serde_json::json!({"messages": [{"content": [{"content": text, "type": "tool_result"}], "role": "user"}]}).to_string(),
        2 => stream(c, &text),
        3 => serde_json::json!({"content": stream(c, &text), "type": "tool_result"}).to_string(),
        _ => text,
    }
}

const ORDINARY: &str = r#"{"content":"fn main() {\n    println!(\"password: {}\", ask()); // 0123456789\n}","role":"user"}"#;

/// The made-up secret, and three parts: one that holds it where erk can know it, one that repeats a
/// piece of it with nothing around it that tells what it is, and one without it.
fn capture(c: &mut Choices) -> (String, Vec<String>) {
    let (secret, text) = if c.yes() {
        let secret = format!("Pw{}7", c.word(20));
        let before = ["db:\n", "é: 1\n"][c.below(2)].to_owned();
        (secret.clone(), Text { before, core: format!("password: {secret}"), after: "\n  host: a \\ b".into() })
    } else {
        let secret = format!("ghp_{}", c.word(36));
        let before = ["use ", "a\n", "a\t", "say \"", "é", "😀"][c.below(6)].to_owned();
        (secret.clone(), Text { before, core: secret, after: "\" now\nthen \\ go".into() })
    };
    let found = wrapped(c, text);
    let from = c.below(secret.len() - MIN_REPEAT_LEN + 1);
    let to = from + MIN_REPEAT_LEN + c.below(secret.len() - MIN_REPEAT_LEN - from + 1);
    let again = wrapped(c, Text { before: "... ".into(), core: secret[from..to].to_owned(), after: " ...".into() });
    let contents = vec![content(c, found), content(c, again), ORDINARY.to_owned()];
    (secret, contents)
}

/// Every reading of a part a person could make: as it is, with its escapes undone, and with the pieces of a
/// stream put together. Written apart from the code under test, and cruder.
fn readings(content: &str) -> Vec<String> {
    let json = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap_or_default();
    let inner = json(content)["content"].as_str().unwrap_or(content).to_owned();
    let events: Vec<_> = inner.lines().filter_map(|line| line.strip_prefix("data: ")).map(json).collect();
    let joined = events.iter().flat_map(|e| ["text", "partial_json"].map(|key| e["delta"][key].as_str().unwrap_or_default())).collect();
    let plain = |s: &String| {
        let mut s = s.clone();
        // Once for each level that may have escaped a digit of an escape.
        for _ in 0..5 {
            for code in 0x20u8..0x7f {
                s = s.replace(&format!("u{code:04x}"), &char::from(code).to_string());
            }
            s = s.replace('\\', "");
        }
        s
    };
    let as_is = [content.to_owned(), joined];
    as_is.iter().map(plain).chain(as_is.clone()).collect()
}

fn holds(content: &str, secret: &str) -> bool {
    let readings = readings(content);
    (0..=secret.len() - MIN_REPEAT_LEN).any(|at| readings.iter().any(|r| r.contains(&secret[at..at + MIN_REPEAT_LEN])))
}

/// The two rules of erk's that these secrets need: a token at a word's start, and a yaml password on a line
/// of its own, which ends where the word does. Real erk forgives more.
fn stand_in(text: &str) -> Vec<Range<usize>> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut spans = Vec::new();
    for (at, _) in text.match_indices("ghp_") {
        let len = text[at..].find(|c| !word(c)).unwrap_or(text.len() - at);
        if len == 40 && !text[..at].ends_with(word) {
            spans.push(at..at + len);
        }
    }
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        if let Some(value) = line.trim_start().strip_prefix("password: ") {
            let at = line_start + line.len() - value.len();
            let len = value.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(value.len());
            if len >= 8 {
                spans.push(at..at + len);
            }
        }
        line_start += line.len();
    }
    spans.sort_unstable_by_key(|s| s.start);
    spans
}

fn report(source: &str, text: &str, erk: Option<&(std::ffi::OsString, reseetz_testkit::Scratch)>) -> String {
    if let Some((erk, scratch)) = erk {
        return reseetz_testkit::erk_report(erk, scratch.path(), source, text);
    }
    let findings: Vec<String> =
        stand_in(text).iter().map(|s| format!(r#"{{"kind":"k","placeholder":"p","start":{},"end":{}}}"#, s.start, s.end)).collect();
    format!(r#"{{"version":1,"source":"{source}","findings":[{}],"count":{}}}"#, findings.join(","), findings.len())
}

/// Redacts a capture as docs/erk.md says and names what is wrong with the result. `scan_text` false is a
/// planted mistake: erk's findings in the text view are dropped.
fn wrong(
    secret: &str,
    contents: &[String],
    scan_text: bool,
    erk: Option<&(std::ffi::OsString, reseetz_testkit::Scratch)>,
) -> Option<String> {
    let salt = [9; SALT_LEN];
    let parts = (0u64..)
        .zip(contents)
        .map(|(i, c)| Part { kind: PART_KIND_MESSAGE, commitment: commitment(PART_KIND_MESSAGE, i, &salt, c.as_bytes()) });
    let capture = Capture { method: "POST".into(), path: "/v1/messages".into(), status: 200, started_ns: 0, elapsed_ns: 0, flags: 0 };
    let body = Body { capture, split: SPLIT_MESSAGES, parts: parts.collect(), chain: None };
    let openings: Vec<Opening> = contents.iter().map(|c| Opening { salt, content: c.as_bytes() }).collect();
    let mut list = Vec::new();
    for (i, (part, content)) in body.parts.iter().zip(contents).enumerate() {
        list.push(report(&part_source(i, &part.commitment, View::Raw), content, erk));
        let text = if scan_text { text_view(content).expect("a short text") } else { String::new() };
        list.push(report(&part_source(i, &part.commitment, View::Text), &text, erk));
    }
    let redacted = match apply(&body, &openings, &list.join("\n")) {
        Ok(redacted) => redacted,
        Err(error) => return Some(format!("refused: {error}")),
    };
    if redacted.verify(&body).is_err() {
        return Some("the redacted receipt does not verify".to_owned());
    }
    if redacted.hidden().contains(&2) {
        return Some("a part without the secret is hidden".to_owned());
    }
    redacted.parts.iter().find_map(|slot| match slot {
        Slot::Disclosed { index, .. } if holds(&contents[*index], secret) => {
            Some(format!("part {index} holds the secret: {}", contents[*index]))
        }
        _ => None,
    })
}

mod props {
    use super::*;

    #[test]
    fn no_disclosed_part_holds_a_planted_secret() {
        let erk = std::env::var_os("RESEETZ_ERK").map(|erk| (erk, reseetz_testkit::Scratch::new("erk-generated")));
        property(gens::vec(gens::u64_range(0..=u64::MAX), 0..=160), |_cx, tape: Vec<u64>| {
            let (secret, contents) = capture(&mut Choices(tape.into_iter()));
            prop_assert!(contents[..2].iter().all(|c| holds(c, &secret)), "the secret is planted: {contents:?}");
            let wrong = wrong(&secret, &contents, true, erk.as_ref());
            prop_assert!(wrong.is_none(), "{}", wrong.unwrap_or_default());
        })
        .check();
    }
}

/// The property above can fail: without the findings in the text view, secrets get through, and are seen.
#[test]
fn a_view_that_is_not_scanned_lets_planted_secrets_through() {
    let mut seed = 1u64;
    let mut next = || {
        // SplitMix64.
        seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let x = (seed ^ (seed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    };
    let leaks = (0..200)
        .filter(|_| {
            let tape: Vec<u64> = (0..160).map(|_| next()).collect();
            let (secret, contents) = capture(&mut Choices(tape.into_iter()));
            assert_eq!(wrong(&secret, &contents, true, None), None);
            wrong(&secret, &contents, false, None).is_some_and(|w| w.contains("holds the secret"))
        })
        .count();
    assert!(leaks > 50, "{leaks} of 200");
}
