//! Applying erk's redaction list to a capture (docs/erk.md, the contract).
//!
//! erk reports, for each piece of text it scanned, where it found secrets: byte ranges in that
//! text, never the secrets. reseetz scans each part's content as one piece of text, so a report
//! says "part 3, bytes 30 to 70". This module reads those reports and decides which parts to hide.
//!
//! It fails closed: every doubt is an error and no error leaves a partly redacted result. The
//! input is untrusted, so sizes are checked (`usize` is 32 bits on some targets) and nothing here
//! panics.

// Offsets and lengths from the report are untrusted: checked math throughout.
#![deny(clippy::arithmetic_side_effects)]

use std::ops::Range;

use serde::Deserialize;

use crate::{Body, COMMITMENT_LEN, MAX_CONTENT_BYTES, MAX_PARTS, SALT_LEN, check_disclosed, commitment};

/// The only erk report version this module reads.
pub const REPORT_VERSION: u64 = 1;
/// The largest redaction list, in bytes. erk's own reader stops at 16 MiB per report.
pub const MAX_LIST_BYTES: usize = 16_777_216;
/// The most findings one report may hold; erk's reader stops at the same number.
pub const MAX_FINDINGS: usize = 100_000;
/// The prefix of the `source` that names a part in a report.
pub const SOURCE_PREFIX: &str = "reseetz-part:";

/// The `source` a report for one part must carry: the part's index and its commitment in lowercase
/// hex. Binding the commitment makes a report for another version of the content a mismatch.
pub fn part_source(index: usize, commitment: &[u8; COMMITMENT_LEN]) -> String {
    let mut out = format!("{SOURCE_PREFIX}{index}:");
    for byte in commitment {
        out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(byte & 15), 16).unwrap_or('0'));
    }
    out
}

/// Why a redaction list was refused. Every variant is a refusal of the whole list.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RedactError {
    /// The list is over [`MAX_LIST_BYTES`].
    #[error("redaction list exceeds {MAX_LIST_BYTES} bytes")]
    ListTooLarge,
    /// A line is not a JSON report of the shape erk writes: bad JSON, a missing or repeated key, a
    /// key this version does not know, a wrong type, or a blank line.
    #[error("report {0} is not a version 1 erk report")]
    Malformed(usize),
    /// `version` is not [`REPORT_VERSION`].
    #[error("report {0} has a version this version does not read")]
    UnknownVersion(usize),
    /// A finding positions itself by line, field, path or column rather than by bytes.
    #[error("report {0} reports positions in a format this version does not know")]
    UnknownPositionFormat(usize),
    /// `count` is not the number of findings, or there are more than [`MAX_FINDINGS`].
    #[error("report {0} has a count that is not its number of findings, or too many")]
    BadCount(usize),
    /// `source` is not [`part_source`] shaped.
    #[error("report {0} does not name a part")]
    BadSource(usize),
    /// `source` names a part the receipt does not have.
    #[error("report {0} is for a part that does not exist")]
    NoSuchPart(usize),
    /// `source` names a part with another commitment: a report for another version of the content.
    #[error("report {0} is for another version of its part")]
    OtherContent(usize),
    /// Two reports name the same part.
    #[error("two reports name part {0}")]
    RepeatedReport(usize),
    /// A part has no report: nothing says erk scanned it.
    #[error("part {0} has no report")]
    MissingReport(usize),
    /// A span is empty or reversed.
    #[error("report {0} has an empty or reversed span")]
    EmptySpan(usize),
    /// A span ends past the part's content.
    #[error("report {0} has a span outside its part")]
    OutsidePart(usize),
    /// A span starts or ends inside a UTF-8 character.
    #[error("report {0} has a span off a character boundary")]
    OffBoundary(usize),
    /// A span starts before the previous one ends, or is not in ascending order, or is repeated.
    #[error("report {0} has spans that overlap, repeat or are out of order")]
    Overlap(usize),
    /// A part is not UTF-8 text, so erk could not have scanned it as it is.
    #[error("part {0} is not UTF-8 text")]
    NotText(usize),
    /// The openings are not one per part.
    #[error("openings are not one per part")]
    OpeningCount,
    /// A part's salt and content do not recompute its commitment.
    #[error("part {0} does not match its commitment")]
    OpeningMismatch(usize),
    /// A part's content is over [`MAX_CONTENT_BYTES`].
    #[error("part {0} is too large")]
    ContentTooLarge(usize),
    /// A redacted receipt's parts are not the receipt's parts, in order and kind.
    #[error("redacted parts do not match the receipt")]
    Shape,
}

/// What the capture holds for one part, kept next to the receipt (`docs/receipt.md`).
#[derive(Clone, Copy, Debug)]
pub struct Opening<'a> {
    /// The part's salt.
    pub salt: [u8; SALT_LEN],
    /// The part's content, exactly as committed.
    pub content: &'a [u8],
}

/// One part of a redacted receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot<'a> {
    /// Nothing was found in it: its salt and content go with the receipt.
    Disclosed {
        /// The part's position.
        index: usize,
        /// The part's kind.
        kind: u64,
        /// The part's salt.
        salt: [u8; SALT_LEN],
        /// The part's content.
        content: &'a [u8],
    },
    /// Something was found in it: its salt and content stay behind, and only its commitment, which
    /// the receipt already holds, stands for it.
    Hidden {
        /// The part's position.
        index: usize,
        /// The part's kind.
        kind: u64,
    },
}

/// A receipt's parts after redaction: one slot per part, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redacted<'a> {
    /// The slots, one per part of the body.
    pub parts: Vec<Slot<'a>>,
}

impl Redacted<'_> {
    /// The positions of the hidden parts, ascending.
    pub fn hidden(&self) -> Vec<usize> {
        self.parts
            .iter()
            .filter_map(|slot| match slot {
                Slot::Hidden { index, .. } => Some(*index),
                Slot::Disclosed { .. } => None,
            })
            .collect()
    }

    /// What a verifier does with a redacted receipt whose signature it has already checked: there is
    /// one slot per part, in order and of the receipt's kind, and each disclosed part recomputes
    /// its commitment. A hidden part needs nothing: its commitment was signed. Returns the hidden
    /// positions.
    pub fn verify(&self, body: &Body) -> Result<Vec<usize>, RedactError> {
        if self.parts.len() != body.parts.len() {
            return Err(RedactError::Shape);
        }
        for (position, (slot, part)) in self.parts.iter().zip(&body.parts).enumerate() {
            match slot {
                Slot::Hidden { index, kind } if *index == position && *kind == part.kind => {}
                Slot::Disclosed { index, kind, salt, content } if *index == position && *kind == part.kind => {
                    check_disclosed(body, *index, *kind, salt, content).map_err(|_| RedactError::OpeningMismatch(position))?;
                }
                _ => return Err(RedactError::Shape),
            }
        }
        Ok(self.hidden())
    }
}

/// One finding as erk writes it, with every field either shape could carry, so that a shape that is
/// not the byte one is recognised and refused rather than skipped.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFinding {
    kind: Option<String>,
    placeholder: Option<String>,
    label: Option<String>,
    start: Option<u64>,
    end: Option<u64>,
    line: Option<u64>,
    field: Option<String>,
    path: Option<String>,
    column: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReport {
    version: Option<u64>,
    source: Option<String>,
    findings: Option<Vec<RawFinding>>,
    count: Option<u64>,
}

/// Checks `spans` against a part's `content`, as the contract's span rules say: each span is
/// non-empty, inside the content, on character boundaries of UTF-8 text, and starts at or after the
/// end of the one before (so none overlaps, repeats or is out of order). `report` only labels the
/// error.
pub fn check_spans(report: usize, content: &[u8], spans: &[Range<usize>]) -> Result<(), RedactError> {
    let mut floor = 0usize;
    for span in spans {
        if span.start >= span.end {
            return Err(RedactError::EmptySpan(report));
        }
        if span.end > content.len() {
            return Err(RedactError::OutsidePart(report));
        }
        if span.start < floor {
            return Err(RedactError::Overlap(report));
        }
        floor = span.end;
    }
    if spans.is_empty() {
        return Ok(());
    }
    let text = std::str::from_utf8(content).map_err(|_| RedactError::NotText(report))?;
    for span in spans {
        if !text.is_char_boundary(span.start) || !text.is_char_boundary(span.end) {
            return Err(RedactError::OffBoundary(report));
        }
    }
    Ok(())
}

/// The part and spans of one report line: the byte spans it names, and the part it names.
struct Parsed {
    index: usize,
    source: String,
    spans: Vec<Range<usize>>,
}

fn parse_source(report: usize, source: &str) -> Result<usize, RedactError> {
    let rest = source.strip_prefix(SOURCE_PREFIX).ok_or(RedactError::BadSource(report))?;
    let (index, hex) = rest.split_once(':').ok_or(RedactError::BadSource(report))?;
    let plain = !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()) && (index == "0" || !index.starts_with('0'));
    let hex_ok = hex.len() == COMMITMENT_LEN.saturating_mul(2) && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !plain || !hex_ok {
        return Err(RedactError::BadSource(report));
    }
    let index = index.parse::<usize>().map_err(|_| RedactError::BadSource(report))?;
    Ok(index)
}

fn parse_report(report: usize, line: &str) -> Result<Parsed, RedactError> {
    let raw: RawReport = serde_json::from_str(line).map_err(|_| RedactError::Malformed(report))?;
    let (Some(version), Some(source), Some(findings), Some(count)) = (raw.version, raw.source, raw.findings, raw.count) else {
        return Err(RedactError::Malformed(report));
    };
    if version != REPORT_VERSION {
        return Err(RedactError::UnknownVersion(report));
    }
    let index = parse_source(report, &source)?;
    if findings.len() > MAX_FINDINGS || u64::try_from(findings.len()).ok() != Some(count) {
        return Err(RedactError::BadCount(report));
    }
    let mut spans = Vec::with_capacity(findings.len());
    for finding in findings {
        if finding.line.is_some() || finding.field.is_some() || finding.path.is_some() || finding.column.is_some() {
            return Err(RedactError::UnknownPositionFormat(report));
        }
        let (Some(start), Some(end), Some(_), Some(_)) = (finding.start, finding.end, finding.kind, finding.placeholder) else {
            return Err(RedactError::Malformed(report));
        };
        let _ = finding.label;
        let start = usize::try_from(start).map_err(|_| RedactError::OutsidePart(report))?;
        let end = usize::try_from(end).map_err(|_| RedactError::OutsidePart(report))?;
        spans.push(start..end);
    }
    Ok(Parsed { index, source, spans })
}

/// Applies a redaction list to a capture.
///
/// `list` is erk's reports, one per line (JSON Lines, so `cat` of erk's `--json` outputs), exactly
/// one report for every part of `body`. `openings` is the capture's salt and content for every
/// part, in order. A part with a finding is hidden; a part without one is disclosed.
///
/// This reads and checks everything before it returns anything: any error is the whole result, so
/// there is no partly redacted receipt.
pub fn apply<'a>(body: &Body, openings: &[Opening<'a>], list: &str) -> Result<Redacted<'a>, RedactError> {
    if list.len() > MAX_LIST_BYTES {
        return Err(RedactError::ListTooLarge);
    }
    if openings.len() != body.parts.len() || body.parts.len() > MAX_PARTS {
        return Err(RedactError::OpeningCount);
    }
    // The openings must be the capture the receipt was signed over, before any report is read
    // against them.
    for (index, (opening, part)) in openings.iter().zip(&body.parts).enumerate() {
        if opening.content.len() > MAX_CONTENT_BYTES {
            return Err(RedactError::ContentTooLarge(index));
        }
        let index64 = u64::try_from(index).map_err(|_| RedactError::OpeningCount)?;
        if commitment(part.kind, index64, &opening.salt, opening.content) != part.commitment {
            return Err(RedactError::OpeningMismatch(index));
        }
    }
    let mut found: Vec<Option<bool>> = vec![None; body.parts.len()];
    let body_lines = list.strip_suffix('\n').unwrap_or(list);
    for (report, line) in body_lines.split('\n').enumerate() {
        let parsed = parse_report(report, line)?;
        let part = body.parts.get(parsed.index).ok_or(RedactError::NoSuchPart(report))?;
        if part_source(parsed.index, &part.commitment) != parsed.source {
            return Err(RedactError::OtherContent(report));
        }
        let opening = openings.get(parsed.index).ok_or(RedactError::NoSuchPart(report))?;
        let slot = found.get_mut(parsed.index).ok_or(RedactError::NoSuchPart(report))?;
        if slot.is_some() {
            return Err(RedactError::RepeatedReport(parsed.index));
        }
        std::str::from_utf8(opening.content).map_err(|_| RedactError::NotText(parsed.index))?;
        check_spans(report, opening.content, &parsed.spans)?;
        *slot = Some(!parsed.spans.is_empty());
    }
    let mut parts = Vec::with_capacity(body.parts.len());
    for (index, (part, opening)) in body.parts.iter().zip(openings).enumerate() {
        match found.get(index).copied().flatten() {
            None => return Err(RedactError::MissingReport(index)),
            Some(true) => parts.push(Slot::Hidden { index, kind: part.kind }),
            Some(false) => parts.push(Slot::Disclosed { index, kind: part.kind, salt: opening.salt, content: opening.content }),
        }
    }
    Ok(Redacted { parts })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Capture, PART_KIND_MESSAGE, PART_KIND_RESPONSE_BLOCK, PART_KIND_SYSTEM_PROMPT, PART_KIND_TOOL_RESULT, Part, SPLIT_MESSAGES,
    };

    /// The four parts of the sample capture: compact JSON, as the v3 cut writes it. The two secrets
    /// are made up (`ghp_` and a counting sequence). The second part has a multi-byte character before
    /// its secret, so a byte span and a character span differ.
    pub(super) const CONTENTS: [&str; 4] = [
        r#""You are a careful release agent.""#,
        r#"{"content":"deploy with token ghp_0123456789abcdefghijklmnopqrstuvwxyz now","role":"user"}"#,
        r#"{"content":"café? no: café, token ghp_0123456789abcdefghijklmnopqrstuvwxyz ok","tool_use_id":"toolu_01","type":"tool_result"}"#,
        r#"{"text":"Done.","type":"text"}"#,
    ];
    pub(super) const KINDS: [u64; 4] = [PART_KIND_SYSTEM_PROMPT, PART_KIND_MESSAGE, PART_KIND_TOOL_RESULT, PART_KIND_RESPONSE_BLOCK];

    pub(super) fn salt(index: usize) -> [u8; SALT_LEN] {
        [u8::try_from(index).unwrap_or(0).wrapping_add(0x11); SALT_LEN]
    }

    pub(super) fn body() -> Body {
        let parts = CONTENTS
            .iter()
            .zip(KINDS)
            .enumerate()
            .map(|(index, (content, kind))| Part { kind, commitment: commitment(kind, index as u64, &salt(index), content.as_bytes()) })
            .collect();
        Body {
            capture: Capture { method: "POST".into(), path: "/v1/messages".into(), status: 200, started_ns: 0, elapsed_ns: 0, flags: 0 },
            split: SPLIT_MESSAGES,
            parts,
            chain: None,
        }
    }

    fn openings() -> Vec<Opening<'static>> {
        CONTENTS.iter().enumerate().map(|(index, content)| Opening { salt: salt(index), content: content.as_bytes() }).collect()
    }

    /// erk's own output for the four parts (tests/erk/README.txt).
    fn sample() -> String {
        let dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(dir.join("tests/erk/redactions.jsonl")).expect("the committed erk sample")
    }

    fn report(index: usize, findings: &str, count: usize) -> String {
        format!(
            r#"{{"version":1,"source":"{}","findings":[{findings}],"count":{count}}}"#,
            part_source(index, &body().parts[index].commitment)
        )
    }

    fn finding(start: u64, end: u64) -> String {
        format!(r#"{{"kind":"github-pat","placeholder":"[ERK:github-pat:1943149e]","start":{start},"end":{end}}}"#)
    }

    /// The sample list with the report of part `index` replaced.
    fn with_report(index: usize, replacement: &str) -> String {
        let sample = sample();
        let mut lines: Vec<&str> = sample.lines().collect();
        lines[index] = replacement;
        lines.join("\n")
    }

    fn with_part_one(replacement: &str) -> String {
        with_report(1, replacement)
    }

    #[test]
    fn the_erk_sample_hides_the_parts_with_secrets_and_the_rest_verifies() {
        let body = body();
        let redacted = apply(&body, &openings(), &sample()).expect("the sample applies");
        assert_eq!(redacted.hidden(), vec![1, 2]);
        assert_eq!(redacted.verify(&body), Ok(vec![1, 2]));
        assert_eq!(
            redacted.parts[0],
            Slot::Disclosed { index: 0, kind: PART_KIND_SYSTEM_PROMPT, salt: salt(0), content: CONTENTS[0].as_bytes() }
        );
        assert!(matches!(redacted.parts[3], Slot::Disclosed { index: 3, .. }));
        // The spans are in bytes of the content: erk's offsets cut exactly the made-up token, and
        // in part 2 a character count would be two short.
        assert_eq!(&CONTENTS[1].as_bytes()[30..70], b"ghp_0123456789abcdefghijklmnopqrstuvwxyz");
        assert_eq!(&CONTENTS[2].as_bytes()[36..76], b"ghp_0123456789abcdefghijklmnopqrstuvwxyz");
        assert_eq!(CONTENTS[2].chars().take_while(|c| *c != 'g').count(), 34);
    }

    #[test]
    fn nothing_disclosed_holds_the_secret() {
        let redacted = apply(&body(), &openings(), &sample()).expect("applies");
        for slot in &redacted.parts {
            if let Slot::Disclosed { content, .. } = slot {
                assert!(!String::from_utf8_lossy(content).contains("ghp_"));
            }
        }
    }

    #[test]
    fn a_disclosure_changed_after_redaction_fails_to_verify() {
        let body = body();
        let mut redacted = apply(&body, &openings(), &sample()).expect("applies");
        if let Slot::Disclosed { content, .. } = &mut redacted.parts[3] {
            *content = br#"{"text":"Done!","type":"text"}"#;
        }
        assert_eq!(redacted.verify(&body), Err(RedactError::OpeningMismatch(3)));
        let mut swapped = apply(&body, &openings(), &sample()).expect("applies");
        swapped.parts.swap(0, 3);
        assert_eq!(swapped.verify(&body), Err(RedactError::Shape));
        let mut short = apply(&body, &openings(), &sample()).expect("applies");
        short.parts.pop();
        assert_eq!(short.verify(&body), Err(RedactError::Shape));
    }

    #[test]
    fn a_hidden_part_cannot_be_unhidden_with_other_content() {
        let body = body();
        let mut redacted = apply(&body, &openings(), &sample()).expect("applies");
        redacted.parts[1] = Slot::Disclosed { index: 1, kind: PART_KIND_MESSAGE, salt: salt(1), content: b"{}" };
        assert_eq!(redacted.verify(&body), Err(RedactError::OpeningMismatch(1)));
    }

    fn refused(list: &str) -> RedactError {
        apply(&body(), &openings(), list).expect_err("must be refused")
    }

    #[test]
    fn every_doubt_is_an_error_and_never_a_partial_result() {
        let at = |s: u64, e: u64| with_part_one(&report(1, &finding(s, e), 1));
        assert_eq!(refused(&at(30, 30)), RedactError::EmptySpan(1));
        assert_eq!(refused(&at(40, 30)), RedactError::EmptySpan(1));
        assert_eq!(refused(&at(30, 1_000)), RedactError::OutsidePart(1));
        assert_eq!(refused(&at(30, u64::MAX)), RedactError::OutsidePart(1));
        assert_eq!(refused(&with_part_one(&report(1, &format!("{},{}", finding(30, 50), finding(40, 70)), 2))), RedactError::Overlap(1));
        assert_eq!(refused(&with_part_one(&report(1, &format!("{0},{0}", finding(30, 50)), 2))), RedactError::Overlap(1));
        assert_eq!(refused(&with_part_one(&report(1, &format!("{},{}", finding(50, 70), finding(30, 40)), 2))), RedactError::Overlap(1));
        assert_eq!(refused(&with_part_one(&report(1, &finding(30, 70), 2))), RedactError::BadCount(1));
        assert_eq!(
            refused(&with_part_one(&report(1, &finding(30, 70), 1).replace("\"version\":1", "\"version\":2"))),
            RedactError::UnknownVersion(1)
        );
        assert_eq!(
            refused(&with_part_one(&report(1, &finding(30, 70), 1).replace("\"version\":1", "\"version\":1,\"x\":1"))),
            RedactError::Malformed(1)
        );
        assert_eq!(
            refused(&with_part_one(&report(1, r#"{"kind":"github-pat","placeholder":"[ERK:github-pat]","line":1,"field":"$"}"#, 1))),
            RedactError::UnknownPositionFormat(1)
        );
        // For a part that does not exist, for another version of the content, repeated, missing.
        assert_eq!(refused(&with_part_one(&report(1, "", 0).replace("part:1:", "part:9:"))), RedactError::NoSuchPart(1));
        assert_eq!(refused(&with_part_one(&report(1, "", 0).replace("part:1:c8", "part:1:c9"))), RedactError::OtherContent(1));
        assert_eq!(refused(&with_part_one(&report(2, "", 0))), RedactError::RepeatedReport(2));
        let sample = sample();
        let three: Vec<&str> = sample.lines().take(3).collect();
        assert_eq!(refused(&three.join("\n")), RedactError::MissingReport(3));
        assert_eq!(refused(""), RedactError::Malformed(0));
        assert_eq!(refused(&format!("{sample}\n")), RedactError::Malformed(4));
    }

    #[test]
    fn a_span_off_a_character_boundary_is_refused() {
        let e = CONTENTS[2].find('é').expect("has é");
        let list = |s: usize, end: usize| with_report(2, &report(2, &finding(s as u64, end as u64), 1));
        assert_eq!(refused(&list(e.saturating_add(1), 76)), RedactError::OffBoundary(2));
        assert_eq!(refused(&list(e, e.saturating_add(1))), RedactError::OffBoundary(2));
        assert!(apply(&body(), &openings(), &list(e, e.saturating_add(2))).is_ok());
    }

    #[test]
    fn a_capture_that_is_not_the_signed_one_is_refused_before_any_report_is_read() {
        let mut other = openings();
        other[3].content = br#"{"text":"Done?","type":"text"}"#;
        assert_eq!(apply(&body(), &other, "not json"), Err(RedactError::OpeningMismatch(3)));
        assert_eq!(apply(&body(), &openings()[..3], &sample()), Err(RedactError::OpeningCount));
    }

    #[test]
    fn a_part_that_is_not_text_cannot_have_been_scanned() {
        let mut changed = body();
        let bad: &[u8] = &[b'"', 0xff, b'"'];
        let old = part_source(0, &changed.parts[0].commitment);
        changed.parts[0].commitment = commitment(PART_KIND_SYSTEM_PROMPT, 0, &salt(0), bad);
        let mut open = openings();
        open[0].content = bad;
        let list = sample().replacen(&old, &part_source(0, &changed.parts[0].commitment), 1);
        assert_eq!(apply(&changed, &open, &list), Err(RedactError::NotText(0)));
    }

    mod props {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        /// A text of ASCII and multi-byte characters, so boundaries are off at random.
        fn text() -> Gen<String> {
            const CHARS: [char; 6] = ['a', 'b', 'é', 'ß', '€', '😀'];
            gens::vec(gens::u8_range(0..=5), 0..=24).map(|v| v.iter().map(|i| CHARS[usize::from(*i)]).collect())
        }

        fn spans() -> Gen<Vec<Range<usize>>> {
            gens::vec(gens::tuple((gens::u64_range(0..=80), gens::u64_range(0..=80))), 0..=6)
                .map(|v| v.into_iter().map(|(a, b)| usize::try_from(a).unwrap_or(0)..usize::try_from(b).unwrap_or(0)).collect())
        }

        /// The rules, stated again as a plain loop over characters instead of boundary calls.
        fn reference(text: &str, spans: &[Range<usize>]) -> bool {
            let starts: Vec<usize> = text.char_indices().map(|(i, _)| i).chain(std::iter::once(text.len())).collect();
            let mut floor = 0;
            for s in spans {
                if s.start >= s.end || s.end > text.len() || s.start < floor || !starts.contains(&s.start) || !starts.contains(&s.end) {
                    return false;
                }
                floor = s.end;
            }
            true
        }

        #[test]
        fn spans_are_accepted_exactly_when_they_are_whole_ordered_and_in_the_part() {
            property(gens::tuple((text(), spans())), |_cx, (text, spans): (String, Vec<Range<usize>>)| {
                prop_assert_eq!(check_spans(0, text.as_bytes(), &spans).is_ok(), reference(&text, &spans));
            })
            .check();
        }

        #[test]
        fn extreme_offsets_never_panic_and_only_a_span_in_the_part_passes() {
            property(gens::tuple((gens::u64_range(0..=u64::MAX), gens::u64_range(0..=u64::MAX))), |_cx, (a, b): (u64, u64)| {
                let list = with_part_one(&report(1, &finding(a, b), 1));
                if apply(&body(), &openings(), &list).is_ok() {
                    prop_assert!(a < b && b <= u64::try_from(CONTENTS[1].len()).unwrap_or(0));
                }
            })
            .check();
        }

        #[test]
        fn arbitrary_text_as_a_list_never_panics_and_never_passes() {
            property(gens::bytes().min_len(0).max_len(512), |_cx, bytes: Vec<u8>| {
                let list = String::from_utf8_lossy(&bytes).into_owned();
                prop_assert!(apply(&body(), &openings(), &list).is_err());
            })
            .check();
        }

        #[test]
        fn an_edited_sample_is_refused_or_still_verifies() {
            property(gens::tuple((gens::u64_range(0..=2000), gens::u8_range(0..=255))), |_cx, (at, byte): (u64, u8)| {
                let mut list = sample().into_bytes();
                let at = usize::try_from(at).unwrap_or(0) % list.len();
                list[at] = byte;
                if let Ok(list) = String::from_utf8(list)
                    && let Ok(redacted) = apply(&body(), &openings(), &list)
                {
                    prop_assert!(redacted.verify(&body()).is_ok());
                }
            })
            .check();
        }
    }
}
