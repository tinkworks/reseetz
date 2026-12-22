//! Applying erk's redaction list to a capture (docs/erk.md, the contract).
//!
//! erk reports, for each piece of text it scanned, where it found secrets: byte ranges in that
//! text, never the secrets. reseetz hands erk two texts for every part (its content as it is, and
//! the strings inside it decoded, [`text_view`]), so a report says "part 3, text view, bytes 30 to
//! 70". This module reads those reports and decides which parts to hide: a part with a finding, and
//! a part that repeats a value found in another.
//!
//! It fails closed: every doubt is an error and no error leaves a partly redacted result. The
//! input is untrusted, so sizes are checked (`usize` is 32 bits on some targets) and nothing here
//! panics.

// Offsets and lengths from the report are untrusted: checked math throughout.
#![deny(clippy::arithmetic_side_effects)]

use std::collections::BTreeSet;
use std::fmt;
use std::ops::Range;

use serde::Deserialize;
use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};

#[cfg(test)]
mod generated;
mod values;
mod view;

pub use values::{MAX_PIECES, MAX_VALUES, MIN_REPEAT_LEN};
pub use view::{MAX_NESTING, MAX_VIEW_BYTES, decode_body, text_view};

use values::Values;

use crate::{Body, COMMITMENT_LEN, MAX_CONTENT_BYTES, MAX_PARTS, SALT_LEN, check_disclosed, commitment};

/// The only erk report version this module reads.
pub const REPORT_VERSION: u64 = 1;
/// The largest redaction list, in bytes: the whole list, not each report (erk's own limit is the same
/// number for one report).
pub const MAX_LIST_BYTES: usize = 16_777_216;
/// The most findings one report may hold; erk's reader stops at the same number. Checked while
/// reading, so a report cannot make the reader hold more.
pub const MAX_FINDINGS: usize = 100_000;
/// The prefix of the `source` that names a part in a report.
pub const SOURCE_PREFIX: &str = "reseetz-part-v2:";

/// Which of the two texts of a part a report is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// The part's content, as committed.
    Raw,
    /// The strings in the content, decoded: [`text_view`].
    Text,
}

impl View {
    const fn name(self) -> &'static str {
        match self {
            View::Raw => "raw",
            View::Text => "text",
        }
    }
}

/// The `source` a report for one view of one part must carry: the part's index, its commitment in
/// lowercase hex, and the view. Binding the commitment makes a report for another version of the
/// content a mismatch.
pub fn part_source(index: usize, commitment: &[u8; COMMITMENT_LEN], view: View) -> String {
    let digit = |d: u8| char::from_digit(u32::from(d), 16).unwrap_or('0');
    let hex: String = commitment.iter().flat_map(|b| [digit(b >> 4), digit(b & 15)]).collect();
    format!("{SOURCE_PREFIX}{index}:{hex}:{}", view.name())
}

/// Why a redaction list was refused. Every variant is a refusal of the whole list. A report is
/// named by its line in the list, from 0.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RedactError {
    /// The list is over [`MAX_LIST_BYTES`], or has more reports than two for each part.
    #[error("redaction list is too large")]
    ListTooLarge,
    /// A line is not a JSON object of the shape erk writes: bad JSON, an array where an object
    /// belongs, a missing or repeated key, a key this version does not know, a wrong type, or a blank
    /// line.
    #[error("report {0} is not a version 1 erk report")]
    Malformed(usize),
    /// `version` is not [`REPORT_VERSION`].
    #[error("report {0} has a version this version does not read")]
    UnknownVersion(usize),
    /// `"truncated":true`: erk left findings out. Nothing can be disclosed on the word of a report
    /// that says it is incomplete.
    #[error("report {0} is truncated")]
    Truncated(usize),
    /// A finding positions itself by line, field, path or column (whatever their values) rather than
    /// by bytes.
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
    /// Two reports name the same view of the same part.
    #[error("two reports name part {0}")]
    RepeatedReport(usize),
    /// A part lacks the report of one of its views: nothing says erk scanned it.
    #[error("part {0} has no report for both views")]
    MissingReport(usize),
    /// A span is empty or reversed.
    #[error("report {0} has an empty or reversed span")]
    EmptySpan(usize),
    /// A span ends past the text.
    #[error("report {0} has a span outside its part")]
    OutsidePart(usize),
    /// A span starts or ends inside a UTF-8 character.
    #[error("report {0} has a span off a character boundary")]
    OffBoundary(usize),
    /// A span starts before the previous one ends, or is not in ascending order, or is repeated.
    #[error("report {0} has spans that overlap, repeat or are out of order")]
    Overlap(usize),
    /// A part is not text: not UTF-8, or it holds a control character that neither JSON nor an event
    /// stream has (compressed bytes, UTF-16). erk could not have read it.
    #[error("part {0} is not text")]
    NotText(usize),
    /// More than [`MAX_VALUES`] distinct found values to look for, or [`MAX_PIECES`] pieces of them.
    #[error("too many distinct found values")]
    TooManyValues,
    /// The openings are not one per part.
    #[error("openings are not one per part")]
    OpeningCount,
    /// A part's salt and content do not recompute its commitment.
    #[error("part {0} does not match its commitment")]
    OpeningMismatch(usize),
    /// A part's content is over [`MAX_CONTENT_BYTES`], or its text view over [`MAX_VIEW_BYTES`].
    #[error("part {0} is too large")]
    ContentTooLarge(usize),
    /// A redacted receipt's parts are not the receipt's parts, in order and kind.
    #[error("redacted parts do not match the receipt")]
    Shape,
}

/// What the capture holds for one part, kept next to the receipt (`docs/receipt.md`). Its `Debug`
/// output shows neither: the content is not redacted yet, and with the salt a guess at a hidden part
/// can be checked.
#[derive(Clone, Copy)]
pub struct Opening<'a> {
    /// The part's salt.
    pub salt: [u8; SALT_LEN],
    /// The part's content, exactly as committed.
    pub content: &'a [u8],
}

impl fmt::Debug for Opening<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Opening").field("content_len", &self.content.len()).finish_non_exhaustive()
    }
}

/// One part of a redacted receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot<'a> {
    /// Nothing was found in it or repeats a found value: its salt and content go with the receipt.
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
    /// Something was found in it, or it repeats something found elsewhere: its salt and content stay
    /// behind, and only its commitment, which the receipt already holds, stands for it.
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

/// One finding as erk writes it. Read key by key, from a JSON object only: a derived reader would
/// take an array for a struct.
struct RawFinding {
    start: u64,
    end: u64,
}

struct RawReport {
    version: u64,
    source: String,
    findings: Vec<RawFinding>,
    count: u64,
    truncated: bool,
}

/// A refusal while reading, mapped to an error by the caller.
const TOO_MANY: &str = "too many findings";
const POSITIONED: &str = "positioned";

fn once<T, E: de::Error>(slot: &mut Option<T>, value: T) -> Result<(), E> {
    if slot.is_some() {
        return Err(E::custom("repeated key"));
    }
    *slot = Some(value);
    Ok(())
}

impl<'de> Deserialize<'de> for RawFinding {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawFinding;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a finding object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RawFinding, A::Error> {
                let (mut kind, mut placeholder, mut label, mut start, mut end) = (None, None, None, None, None);
                let mut positioned = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "kind" => once(&mut kind, map.next_value::<String>()?)?,
                        "placeholder" => once(&mut placeholder, map.next_value::<String>()?)?,
                        "label" => once(&mut label, map.next_value::<String>()?)?,
                        "start" => once(&mut start, map.next_value::<u64>()?)?,
                        "end" => once(&mut end, map.next_value::<u64>()?)?,
                        // Any of these, with any value, makes it another shape, even beside a span.
                        "line" | "field" | "path" | "column" => {
                            map.next_value::<IgnoredAny>()?;
                            positioned = Some(());
                        }
                        _ => return Err(de::Error::custom("unknown key")),
                    }
                }
                if positioned.is_some() {
                    return Err(de::Error::custom(POSITIONED));
                }
                match (kind, placeholder, start, end) {
                    (Some(_), Some(_), Some(start), Some(end)) => Ok(RawFinding { start, end }),
                    _ => Err(de::Error::custom("missing key")),
                }
            }
        }
        deserializer.deserialize_map(V)
    }
}

/// The findings array, refusing the first element past [`MAX_FINDINGS`] before it is kept.
struct Findings(Vec<RawFinding>);

impl<'de> Deserialize<'de> for Findings {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Findings;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an array of findings")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Findings, A::Error> {
                let mut out = Vec::new();
                while let Some(finding) = seq.next_element::<RawFinding>()? {
                    if out.len() >= MAX_FINDINGS {
                        return Err(de::Error::custom(TOO_MANY));
                    }
                    out.push(finding);
                }
                Ok(Findings(out))
            }
        }
        deserializer.deserialize_seq(V)
    }
}

impl<'de> Deserialize<'de> for RawReport {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawReport;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a report object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RawReport, A::Error> {
                let (mut version, mut source, mut findings, mut count, mut truncated) = (None, None, None, None, None);
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "version" => once(&mut version, map.next_value::<u64>()?)?,
                        "source" => once(&mut source, map.next_value::<String>()?)?,
                        "findings" => once(&mut findings, map.next_value::<Findings>()?)?,
                        "count" => once(&mut count, map.next_value::<u64>()?)?,
                        "truncated" => once(&mut truncated, map.next_value::<bool>()?)?,
                        _ => return Err(de::Error::custom("unknown key")),
                    }
                }
                match (version, source, findings, count) {
                    (Some(version), Some(source), Some(Findings(findings)), Some(count)) => {
                        Ok(RawReport { version, source, findings, count, truncated: truncated.unwrap_or(false) })
                    }
                    _ => Err(de::Error::custom("missing key")),
                }
            }
        }
        deserializer.deserialize_map(V)
    }
}

/// Checks `spans` against a text, as the contract's span rules say: each span is non-empty, inside
/// the text, on character boundaries of UTF-8 text, and starts at or after the end of the one before
/// (so none overlaps, repeats or is out of order). `report` only labels the error.
pub fn check_spans(report: usize, text: &str, spans: &[Range<usize>]) -> Result<(), RedactError> {
    let mut floor = 0usize;
    for span in spans {
        if span.start >= span.end {
            return Err(RedactError::EmptySpan(report));
        }
        if span.end > text.len() {
            return Err(RedactError::OutsidePart(report));
        }
        if span.start < floor {
            return Err(RedactError::Overlap(report));
        }
        floor = span.end;
    }
    for span in spans {
        if !text.is_char_boundary(span.start) || !text.is_char_boundary(span.end) {
            return Err(RedactError::OffBoundary(report));
        }
    }
    Ok(())
}

/// The part, view and spans of one report line.
struct Parsed {
    index: usize,
    view: View,
    source: String,
    spans: Vec<Range<usize>>,
}

fn parse_source(report: usize, source: &str) -> Result<(usize, View), RedactError> {
    let bad = || RedactError::BadSource(report);
    let rest = source.strip_prefix(SOURCE_PREFIX).ok_or_else(bad)?;
    let mut fields = rest.split(':');
    let (index, hex, view) = (fields.next().ok_or_else(bad)?, fields.next().ok_or_else(bad)?, fields.next().ok_or_else(bad)?);
    let plain = !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()) && (index == "0" || !index.starts_with('0'));
    let view = match view {
        "raw" => View::Raw,
        "text" => View::Text,
        _ => return Err(bad()),
    };
    let hex_ok = hex.len() == COMMITMENT_LEN.saturating_mul(2) && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !plain || !hex_ok || fields.next().is_some() {
        return Err(bad());
    }
    Ok((index.parse::<usize>().map_err(|_| bad())?, view))
}

fn parse_report(report: usize, line: &str) -> Result<Parsed, RedactError> {
    let raw: RawReport = serde_json::from_str(line).map_err(|e| {
        let message = e.to_string();
        if message.contains(TOO_MANY) {
            RedactError::BadCount(report)
        } else if message.contains(POSITIONED) {
            RedactError::UnknownPositionFormat(report)
        } else {
            RedactError::Malformed(report)
        }
    })?;
    if raw.truncated {
        return Err(RedactError::Truncated(report));
    }
    if raw.version != REPORT_VERSION {
        return Err(RedactError::UnknownVersion(report));
    }
    let (index, view) = parse_source(report, &raw.source)?;
    if u64::try_from(raw.findings.len()).ok() != Some(raw.count) {
        return Err(RedactError::BadCount(report));
    }
    let mut spans = Vec::with_capacity(raw.findings.len());
    for finding in raw.findings {
        let start = usize::try_from(finding.start).map_err(|_| RedactError::OutsidePart(report))?;
        let end = usize::try_from(finding.end).map_err(|_| RedactError::OutsidePart(report))?;
        spans.push(start..end);
    }
    Ok(Parsed { index, view, source: raw.source, spans })
}

/// One part as `apply` reads it: its two texts, and what each report said.
struct Scanned<'a> {
    raw: &'a str,
    text: String,
    spans: [Option<Vec<Range<usize>>>; 2],
}

/// The part's content as text, if erk could have read it. JSON escapes the control characters below U+0020 and
/// an event stream has only line ends, so any other one means the bytes are something else: compressed, or
/// UTF-16, which passes for UTF-8 with a NUL beside each letter.
fn as_text(content: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(content).ok()?;
    let odd = |b: u8| b < b' ' && !matches!(b, b'\t' | b'\n' | b'\r');
    (!text.bytes().any(odd)).then_some(text)
}

/// Applies a redaction list to a capture.
///
/// `list` is erk's reports, one per line (JSON Lines, so `cat` of erk's `--json` outputs): exactly
/// one report for the [`View::Raw`] and one for the [`View::Text`] of every part of `body`.
/// `openings` is the capture's salt and content for every part, in order. A part with a finding is
/// hidden, and so is a part that repeats a found value or any [`MIN_REPEAT_LEN`] bytes of one; the
/// rest are disclosed.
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
    // against them, and each part must be text erk could scan.
    let mut scanned = Vec::with_capacity(body.parts.len());
    for (index, (opening, part)) in openings.iter().zip(&body.parts).enumerate() {
        if opening.content.len() > MAX_CONTENT_BYTES {
            return Err(RedactError::ContentTooLarge(index));
        }
        let index64 = u64::try_from(index).map_err(|_| RedactError::OpeningCount)?;
        if commitment(part.kind, index64, &opening.salt, opening.content) != part.commitment {
            return Err(RedactError::OpeningMismatch(index));
        }
        let raw = as_text(opening.content).ok_or(RedactError::NotText(index))?;
        let text = text_view(raw).ok_or(RedactError::ContentTooLarge(index))?;
        scanned.push(Scanned { raw, text, spans: [None, None] });
    }
    let lines = list.strip_suffix('\n').unwrap_or(list);
    let most = body.parts.len().saturating_mul(2);
    // A capture without parts has a list without reports, which is no line rather than an empty one.
    let reports = lines.split('\n').filter(|_| !(list.is_empty() && most == 0));
    if reports.clone().take(most.saturating_add(1)).count() > most {
        return Err(RedactError::ListTooLarge);
    }
    for (report, line) in reports.enumerate() {
        let parsed = parse_report(report, line)?;
        let part = body.parts.get(parsed.index).ok_or(RedactError::NoSuchPart(report))?;
        if part_source(parsed.index, &part.commitment, parsed.view) != parsed.source {
            return Err(RedactError::OtherContent(report));
        }
        let one = scanned.get_mut(parsed.index).ok_or(RedactError::NoSuchPart(report))?;
        let [raw_spans, text_spans] = &mut one.spans;
        let (text, slot) = match parsed.view {
            View::Raw => (one.raw, raw_spans),
            View::Text => (one.text.as_str(), text_spans),
        };
        check_spans(report, text, &parsed.spans)?;
        if slot.replace(parsed.spans).is_some() {
            return Err(RedactError::RepeatedReport(parsed.index));
        }
    }
    // Every part, both views; then what was found, as values.
    let mut found = BTreeSet::new();
    for (index, one) in scanned.iter().enumerate() {
        let [Some(raw_spans), Some(text_spans)] = &one.spans else {
            return Err(RedactError::MissingReport(index));
        };
        for (spans, text) in [(raw_spans, one.raw), (text_spans, one.text.as_str())] {
            found.extend(spans.iter().filter_map(|span| text.get(span.clone())).filter(|v| v.len() >= MIN_REPEAT_LEN));
        }
    }
    let values = Values::new(&found).map_err(|_| RedactError::TooManyValues)?;
    let mut parts = Vec::with_capacity(body.parts.len());
    for (index, ((part, opening), one)) in body.parts.iter().zip(openings).zip(&scanned).enumerate() {
        let has_finding = one.spans.iter().flatten().any(|spans| !spans.is_empty());
        if has_finding || values.are_in(one.raw) || values.are_in(&one.text) {
            parts.push(Slot::Hidden { index, kind: part.kind });
        } else {
            parts.push(Slot::Disclosed { index, kind: part.kind, salt: opening.salt, content: opening.content });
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

    /// The parts of the sample capture: compact JSON, as the v3 cut writes it. Every secret is made
    /// up. Part 2 has a multi-byte character before its secret, so a byte span and a character span
    /// differ. Parts 3 to 9 hide a secret behind JSON escapes, so that erk finds it only in the decoded
    /// text; parts 10 and 11 hold the password of part 5 where erk finds nothing. Parts 13 to 16 hold
    /// JSON inside a string that was clipped at its end, clipped at its start, clipped at both, and that
    /// follows a stray quote. Part 17 holds a stream that splits a token over its events.
    pub(super) const CONTENTS: [&str; 18] = [
        r#""You are a careful release agent.""#,
        r#"{"content":"deploy with token ghp_0123456789abcdefghijklmnopqrstuvwxyz now","role":"user"}"#,
        r#"{"content":"café? no: café, token ghp_0123456789abcdefghijklmnopqrstuvwxyz ok","tool_use_id":"toolu_01","type":"tool_result"}"#,
        r#"{"content":"first line\nghp_3123456789abcdefghijklmnopqrstuvwxyz","role":"user"}"#,
        r#"{"content":"a\tghp_4123456789abcdefghijklmnopqrstuvwxyz","role":"user"}"#,
        r#"{"content":"DB_PASSWORD=\"Corr3ct-horse-battery\"","role":"user"}"#,
        r#"{"content":"db:\npassword: Yaml-p4ssw0rd-Made-Up-1","role":"user"}"#,
        r#"{"content":"token=\"ghp_7123456789abcdefghijklmnopqrstuvwxyz\"","role":"user"}"#,
        r#"{"content":"\u0067hp_8123456789abcdefghijklmnopqrstuvwxyz","role":"user"}"#,
        r#"{"content":"ghp_912345\u0036789abcdefghijklmnopqrstuvwxyz","role":"user"}"#,
        r#"{"content":"I typed Corr3ct-horse-battery earlier","tool_use_id":"toolu_02","type":"tool_result"}"#,
        r#"{"content":"I typed Corr3ct-\u0068orse-battery earlier","role":"user"}"#,
        r#"{"text":"Done.","type":"text"}"#,
        r#"{"content":"{\"out\":\"db:\\npassword: Yaml-p4ssw0rd-Made-Up-2\\nho","type":"tool_result"}"#,
        r#"{"content":"t\":\"db:\\npassword: Yaml-p4ssw0rd-Made-Up-3\\nhost: a\"}","type":"tool_result"}"#,
        r#"{"content":"t\":\"db:\\npassword: Yaml-p4ssw0rd-Made-Up-4\\nho","type":"tool_result"}"#,
        r#"{"content":"5\" wide {\"out\":\"db:\\npassword: Yaml-p4ssw0rd-Made-Up-5\\nhost: a\"}","type":"tool_result"}"#,
        r#"{"content":"data: {\"index\":0,\"delta\":{\"text\":\"ghp_a123456789abc\"}}\n\ndata: {\"index\":0,\"delta\":{\"text\":\"defghijklmnopqrstuvwxyz\"}}\n","type":"tool_result"}"#,
    ];
    pub(super) const KINDS: [u64; 18] = [
        PART_KIND_SYSTEM_PROMPT,
        PART_KIND_MESSAGE,
        PART_KIND_TOOL_RESULT,
        PART_KIND_MESSAGE,
        PART_KIND_MESSAGE,
        PART_KIND_MESSAGE,
        PART_KIND_MESSAGE,
        PART_KIND_MESSAGE,
        PART_KIND_MESSAGE,
        PART_KIND_MESSAGE,
        PART_KIND_TOOL_RESULT,
        PART_KIND_MESSAGE,
        PART_KIND_RESPONSE_BLOCK,
        PART_KIND_TOOL_RESULT,
        PART_KIND_TOOL_RESULT,
        PART_KIND_TOOL_RESULT,
        PART_KIND_TOOL_RESULT,
        PART_KIND_TOOL_RESULT,
    ];
    fn text_view(content: &str) -> String {
        super::text_view(content).expect("a short text")
    }

    /// The parts of the sample that hold a secret.
    fn with_a_secret() -> Vec<usize> {
        (1..=11).chain(13..=17).collect()
    }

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

    /// erk's own output for both views of the parts (tests/erk/README.txt), one report a line: the
    /// raw view of part `n` is line `2n`, and its text view line `2n + 1`.
    fn sample() -> String {
        let dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(dir.join("tests/erk/redactions.jsonl")).expect("the committed erk sample")
    }

    fn line(index: usize, view: View) -> usize {
        index.saturating_mul(2).saturating_add(usize::from(view == View::Text))
    }

    fn report(index: usize, view: View, findings: &str, count: usize) -> String {
        format!(
            r#"{{"version":1,"source":"{}","findings":[{findings}],"count":{count}}}"#,
            part_source(index, &body().parts[index].commitment, view)
        )
    }

    fn finding(start: u64, end: u64) -> String {
        format!(r#"{{"kind":"github-pat","placeholder":"[ERK:github-pat:1943149e]","start":{start},"end":{end}}}"#)
    }

    /// The sample list with one report line replaced.
    fn with_line(at: usize, replacement: &str) -> String {
        let sample = sample();
        let mut lines: Vec<&str> = sample.lines().collect();
        lines[at] = replacement;
        lines.join("\n")
    }

    /// The sample list with the findings of one report removed.
    fn clean(index: usize, view: View) -> String {
        with_line(line(index, view), &report(index, view, "", 0))
    }

    fn refused(list: &str) -> RedactError {
        apply(&body(), &openings(), list).expect_err("must be refused")
    }

    fn hidden(list: &str) -> Vec<usize> {
        apply(&body(), &openings(), list).expect("applies").hidden()
    }

    #[test]
    fn the_erk_sample_hides_every_part_with_a_secret_and_the_rest_verifies() {
        let body = body();
        let redacted = apply(&body, &openings(), &sample()).expect("the sample applies");
        assert_eq!(redacted.hidden(), with_a_secret());
        assert_eq!(redacted.verify(&body), Ok(with_a_secret()));
        assert_eq!(
            redacted.parts[0],
            Slot::Disclosed { index: 0, kind: PART_KIND_SYSTEM_PROMPT, salt: salt(0), content: CONTENTS[0].as_bytes() }
        );
        assert!(matches!(redacted.parts[12], Slot::Disclosed { index: 12, .. }));
        // The spans are in bytes of the text: erk's offsets cut exactly the made-up token, and in part 2
        // a character count would be two short.
        assert_eq!(&CONTENTS[1].as_bytes()[30..70], b"ghp_0123456789abcdefghijklmnopqrstuvwxyz");
        assert_eq!(&CONTENTS[2].as_bytes()[36..76], b"ghp_0123456789abcdefghijklmnopqrstuvwxyz");
        assert_eq!(CONTENTS[2].chars().take_while(|c| *c != 'g').count(), 34);
    }

    /// Each row of the review's table: erk finds nothing in the raw view (or finds it only where the
    /// text is not escaped), the text view finds it, and the part is hidden.
    #[test]
    fn a_secret_behind_json_escapes_is_found_in_the_text_view_and_hides_its_part() {
        let rows = [
            ("token after a newline", 3),
            ("token after a tab", 4),
            ("quoted env password", 5),
            ("yaml password after a newline", 6),
            ("token after an escaped quote", 7),
            ("token starting with a unicode escape", 8),
            ("token with a unicode escape in the middle", 9),
        ];
        for (name, index) in rows {
            assert!(hidden(&sample()).contains(&index), "{name}: hidden with the real list");
        }
        // Where the raw view finds nothing, the text report alone hides the part.
        let sample = sample();
        let lines: Vec<&str> = sample.lines().collect();
        let found = |index, view| !parse_report(0, lines[line(index, view)]).expect("a report").spans.is_empty();
        for index in [5, 6, 8, 9].into_iter().chain(13..=17) {
            assert!(!found(index, View::Raw) && found(index, View::Text), "part {index} is hidden by its text report alone");
        }
    }

    #[test]
    fn a_value_found_in_one_part_hides_every_part_that_repeats_it() {
        // Part 5's password, raw in part 10 and behind a unicode escape in part 11, which erk found
        // nothing in. Without a finding in part 5 they are disclosed.
        let all = hidden(&sample());
        assert!(all.contains(&10) && all.contains(&11));
        let without = hidden(&clean(5, View::Text));
        assert!(!without.contains(&5) && !without.contains(&10) && !without.contains(&11));
    }

    #[test]
    fn a_found_value_shorter_than_the_minimum_hides_its_own_part_only() {
        // "Corr3ct-horse-b" is 15 bytes, under MIN_REPEAT_LEN: part 5 is hidden, parts 10 and 11 are not.
        let found = |end| hidden(&with_line(line(5, View::Text), &report(5, View::Text, &finding(21, end), 1)));
        assert_eq!(&text_view(CONTENTS[5])[21..36], "Corr3ct-horse-b");
        assert!(found(36).contains(&5) && !found(36).contains(&10) && !found(36).contains(&11));
        // At the minimum it is looked for.
        assert!(found(37).contains(&10) && found(37).contains(&11));
    }

    #[test]
    fn a_value_found_raw_with_escapes_hides_a_part_that_holds_it_plain() {
        // erk found `ghp_9123456789…` as written in part 1; part 0 holds the same token decoded. No 16 bytes of
        // it are the same in both.
        let contents =
            [r#"{"c":"ghp_9123456789abcdefghijklmnopqrstuvwxyz"}"#, r#"{"c":"ghp_912345\u0036789abcde\u0066ghijklmno\u0070qrstuvwxyz"}"#];
        let parts = (0..2)
            .map(|i| Part {
                kind: PART_KIND_MESSAGE,
                commitment: commitment(PART_KIND_MESSAGE, i as u64, &salt(i), contents[i].as_bytes()),
            })
            .collect();
        let mut two = body();
        two.parts = parts;
        let open: Vec<Opening> = (0..2).map(|i| Opening { salt: salt(i), content: contents[i].as_bytes() }).collect();
        let src = |i: usize, v: View| part_source(i, &two.parts[i].commitment, v);
        let clean = |i: usize, v: View| format!(r#"{{"version":1,"source":"{}","findings":[],"count":0}}"#, src(i, v));
        let found = format!(
            r#"{{"version":1,"source":"{}","findings":[{{"kind":"github-pat","placeholder":"[ERK:github-pat:1943149e]","start":6,"end":61}}],"count":1}}"#,
            src(1, View::Raw)
        );
        assert_eq!(&contents[1][6..61], "ghp_912345\\u0036789abcde\\u0066ghijklmno\\u0070qrstuvwxyz");
        let list = [clean(0, View::Raw), clean(0, View::Text), found, clean(1, View::Text)].join("\n");
        assert_eq!(apply(&two, &open, &list).expect("applies").hidden(), vec![0, 1]);
    }

    #[test]
    fn nothing_disclosed_holds_a_secret() {
        let redacted = apply(&body(), &openings(), &sample()).expect("applies");
        for slot in &redacted.parts {
            if let Slot::Disclosed { content, .. } = slot {
                let content = String::from_utf8_lossy(content);
                assert!(!content.contains("ghp_") && !content.contains("Corr3ct"));
            }
        }
    }

    #[test]
    fn a_disclosure_changed_after_redaction_fails_to_verify() {
        let body = body();
        let mut redacted = apply(&body, &openings(), &sample()).expect("applies");
        if let Slot::Disclosed { content, .. } = &mut redacted.parts[12] {
            *content = br#"{"text":"Done!","type":"text"}"#;
        }
        assert_eq!(redacted.verify(&body), Err(RedactError::OpeningMismatch(12)));
        let mut swapped = apply(&body, &openings(), &sample()).expect("applies");
        swapped.parts.swap(0, 12);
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

    #[test]
    fn every_doubt_is_an_error_and_never_a_partial_result() {
        let at = |s: u64, e: u64| with_line(2, &report(1, View::Raw, &finding(s, e), 1));
        assert_eq!(refused(&at(30, 30)), RedactError::EmptySpan(2));
        assert_eq!(refused(&at(40, 30)), RedactError::EmptySpan(2));
        assert_eq!(refused(&at(30, 1_000)), RedactError::OutsidePart(2));
        assert_eq!(refused(&at(30, u64::MAX)), RedactError::OutsidePart(2));
        let two = |a: String, b: String| with_line(2, &report(1, View::Raw, &format!("{a},{b}"), 2));
        assert_eq!(refused(&two(finding(30, 50), finding(40, 70))), RedactError::Overlap(2));
        assert_eq!(refused(&two(finding(30, 50), finding(30, 50))), RedactError::Overlap(2));
        assert_eq!(refused(&two(finding(50, 70), finding(30, 40))), RedactError::Overlap(2));
        assert_eq!(refused(&with_line(2, &report(1, View::Raw, &finding(30, 70), 2))), RedactError::BadCount(2));
        let good = report(1, View::Raw, &finding(30, 70), 1);
        assert_eq!(refused(&with_line(2, &good.replace("\"version\":1", "\"version\":2"))), RedactError::UnknownVersion(2));
        assert_eq!(refused(&with_line(2, &good.replace("\"version\":1", "\"version\":1,\"x\":1"))), RedactError::Malformed(2));
        assert_eq!(refused(&with_line(2, &good.replace("\"version\":1,", "\"version\":1,\"version\":1,"))), RedactError::Malformed(2));
        assert_eq!(refused(&with_line(2, &good.replace(":raw", ":other"))), RedactError::BadSource(2));
        // A shape that is not bytes, whatever else the finding says.
        let shaped = |extra: &str| {
            let f = format!(r#"{{"kind":"github-pat","placeholder":"[ERK:github-pat]","start":30,"end":70{extra}}}"#);
            with_line(2, &report(1, View::Raw, &f, 1))
        };
        assert_eq!(refused(&shaped(r#","line":1,"field":"$""#)), RedactError::UnknownPositionFormat(2));
        assert_eq!(refused(&shaped(r#","path":null"#)), RedactError::UnknownPositionFormat(2));
        assert_eq!(refused(&shaped(r#","column":1"#)), RedactError::UnknownPositionFormat(2));
        // For a part that does not exist, for another version of the content, repeated, missing.
        assert_eq!(refused(&with_line(2, &report(1, View::Raw, "", 0).replace("v2:1:", "v2:99:"))), RedactError::NoSuchPart(2));
        assert_eq!(refused(&with_line(2, &report(1, View::Raw, "", 0).replace("v2:1:c8", "v2:1:c9"))), RedactError::OtherContent(2));
        assert_eq!(refused(&with_line(3, &report(1, View::Raw, "", 0))), RedactError::RepeatedReport(1));
        let sample = sample();
        let lines: Vec<&str> = sample.lines().collect();
        assert_eq!(refused(&lines[..35].join("\n")), RedactError::MissingReport(17));
        assert_eq!(refused(&lines[2..].join("\n")), RedactError::MissingReport(0));
        assert_eq!(refused(""), RedactError::Malformed(0));
        assert_eq!(refused(&format!("{sample}\n")), RedactError::ListTooLarge);
    }

    #[test]
    fn a_truncated_report_never_discloses_anything() {
        let cut = report(1, View::Raw, &finding(30, 70), 1).replace("\"count\":1}", "\"count\":1,\"truncated\":true}");
        assert_eq!(refused(&with_line(2, &cut)), RedactError::Truncated(2));
        let clean = report(0, View::Raw, "", 0).replace("\"count\":0}", "\"count\":0,\"truncated\":true}");
        assert_eq!(refused(&with_line(0, &clean)), RedactError::Truncated(0));
        let not = report(0, View::Raw, "", 0).replace("\"count\":0}", "\"count\":0,\"truncated\":false}");
        assert!(apply(&body(), &openings(), &with_line(0, &not)).is_ok());
        assert_eq!(
            refused(&with_line(0, &report(0, View::Raw, "", 0).replace("\"count\":0}", "\"count\":0,\"truncated\":1}"))),
            RedactError::Malformed(0)
        );
    }

    #[test]
    fn a_report_that_is_not_an_object_is_malformed() {
        for shape in [r#"[1,"x",[],0]"#, "[]", "null", r#""x""#, "5"] {
            assert_eq!(refused(&with_line(0, shape)), RedactError::Malformed(0), "{shape}");
        }
        let in_array = report(1, View::Raw, "[1,2]", 1);
        assert_eq!(refused(&with_line(2, &in_array)), RedactError::Malformed(2));
    }

    #[test]
    fn findings_are_bounded_while_they_are_read() {
        let many = |n: usize| with_line(0, &report(0, View::Raw, &vec![finding(0, 1); n].join(","), n));
        assert_eq!(refused(&many(MAX_FINDINGS.saturating_add(1))), RedactError::BadCount(0));
        // Elements that are not findings stop at the first: a long run of them is no work.
        let junk = format!(r#"{{"version":1,"source":"s","findings":[{}],"count":0}}"#, vec!["{}"; 2_000_000].join(","));
        assert_eq!(refused(&with_line(0, &junk)), RedactError::Malformed(0));
        let too_long = vec!["x"; CONTENTS.len().saturating_mul(2).saturating_add(2)].join("\n");
        assert_eq!(refused(&too_long), RedactError::ListTooLarge);
    }

    #[test]
    fn a_span_off_a_character_boundary_is_refused() {
        let e = CONTENTS[2].find('é').expect("has é");
        let list = |s: usize, end: usize| with_line(line(2, View::Raw), &report(2, View::Raw, &finding(s as u64, end as u64), 1));
        assert_eq!(refused(&list(e.saturating_add(1), 76)), RedactError::OffBoundary(4));
        assert_eq!(refused(&list(e, e.saturating_add(1))), RedactError::OffBoundary(4));
        assert!(apply(&body(), &openings(), &list(e, e.saturating_add(2))).is_ok());
    }

    #[test]
    fn a_capture_that_is_not_the_signed_one_is_refused_before_any_report_is_read() {
        let mut other = openings();
        other[12].content = br#"{"text":"Done?","type":"text"}"#;
        assert_eq!(apply(&body(), &other, "not json"), Err(RedactError::OpeningMismatch(12)));
        assert_eq!(apply(&body(), &openings()[..3], &sample()), Err(RedactError::OpeningCount));
    }

    #[test]
    fn a_part_that_is_not_text_cannot_have_been_scanned() {
        let refusal = |content: &[u8]| {
            let mut changed = body();
            changed.parts[0].commitment = commitment(PART_KIND_SYSTEM_PROMPT, 0, &salt(0), content);
            let mut open = openings();
            open[0].content = content;
            apply(&changed, &open, &sample()).expect_err("the sample is for other content")
        };
        // A stray byte, a character cut in half at the end, UTF-16, and the start of a gzip stream.
        for bad in [&b"\"\xff\""[..], b"\"a\xc3", b"\"\0a\0\"\0", b"\x1f\x8b\x08"] {
            assert_eq!(refusal(bad), RedactError::NotText(0), "{bad:?}");
        }
        // JSON may hold a DEL as it is, so it is text, and the list is read.
        assert_eq!(refusal(b"\"a\x7f\"\t\r\n"), RedactError::OtherContent(0));
    }

    #[test]
    fn the_text_view_decodes_strings_keys_and_escapes() {
        assert_eq!(text_view(r#"{"a\nb":"x\ty","n":1}"#), "a\nb\nx\ty\nn\n:1}\n");
        assert_eq!(text_view(r#""\u0067h\ud83d\ude00\ud83d\u0041\uZZ \q""#), "gh😀\u{FFFD}A\\uZZ \\q\n");
        assert_eq!(text_view(r#"data: {"text":"a\"b"}"#), "data: {\ntext\na\"b\na\nb\n");
        // What a stream splits is joined by key and index, and a string whole in one event is not said twice.
        let stream = concat!(
            "data: {\"index\":0,\"t\":\"x1\"}\r\n\ndata: {\"index\":1,\"t\":\"y\"}\r\n\n",
            "data: {\"t\":\"\",\"index\":0}\r\n\ndata: {\"index\":0,\"t\":\"x2\"}"
        );
        let view = text_view(stream);
        assert!(view.ends_with("\nx1x2\n") && view.matches('y').count() == 1, "{view}");
        assert_eq!(text_view(r#""unterminated\n"#), "unterminated\n\n");
        // A string clipped inside an escape is there without the rest of the escape too.
        assert_eq!(text_view(r#""nghp_01234567""#), "nghp_01234567\nghp_01234567\n");
        assert_eq!(text_view(r#""u00e9ghp_01234567\nx""#), "u00e9ghp_01234567\nx\nghp_01234567\n");
        assert_eq!(text_view(r#""e9ghp_01234567""#), "e9ghp_01234567\n9ghp_01234567\nghp_01234567\n");
        // A hash is not clipped: without its first digits erk would not know it for one.
        let hash = "e3b0c44298fc1c149afbf4c8996fb924";
        assert_eq!(text_view(&format!("\"{hash}\"")), format!("{hash}\n"));
        // JSON inside a string is read again, to a depth.
        assert_eq!(text_view(r#"{"i":"{\"k\":\"v\\nw\"}"}"#), "i\n{\"k\":\"v\\nw\"}\nk\nv\nw\n");
    }

    /// Makes tests/erk/redactions.jsonl again with the erk named by `RESEETZ_ERK` (docs/erk.md, "The
    /// sample"). erk is no dependency, so this runs by hand.
    #[test]
    #[ignore = "needs an erk binary in RESEETZ_ERK, and writes the sample"]
    fn regenerate_the_sample() {
        let erk = std::env::var_os("RESEETZ_ERK").expect("RESEETZ_ERK names an erk binary");
        let scratch = reseetz_testkit::Scratch::new("erk-sample");
        let scan = |source: &str, text: &str| format!("{}\n", reseetz_testkit::erk_report(&erk, scratch.path(), source, text));
        let body = body();
        let mut list = String::new();
        for (index, content) in CONTENTS.iter().enumerate() {
            let commitment = &body.parts[index].commitment;
            list.push_str(&scan(&part_source(index, commitment, View::Raw), content));
            list.push_str(&scan(&part_source(index, commitment, View::Text), &text_view(content)));
        }
        let dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
        std::fs::write(dir.join("tests/erk/redactions.jsonl"), list).expect("write the sample");
    }

    /// erk scans the `source` label too, and would write a placeholder over a hash it took for a secret.
    #[test]
    fn erk_returns_the_source_labels_unchanged() {
        let body = body();
        let mut expected: Vec<String> = Vec::new();
        for (index, part) in body.parts.iter().enumerate() {
            expected.push(part_source(index, &part.commitment, View::Raw));
            expected.push(part_source(index, &part.commitment, View::Text));
        }
        let sample = sample();
        let sources: Vec<String> = sample.lines().map(|l| parse_report(0, l).expect("a report").source).collect();
        assert_eq!(sources, expected);
    }

    /// A capture of `contents`, and a list that reports `found` (part, view, start, end) and nothing else.
    fn redact(contents: &[&str], found: &[(usize, View, usize, usize)]) -> Result<Vec<usize>, RedactError> {
        let mut body = body();
        body.parts = contents
            .iter()
            .enumerate()
            .map(|(i, c)| Part { kind: PART_KIND_MESSAGE, commitment: commitment(PART_KIND_MESSAGE, i as u64, &salt(i), c.as_bytes()) })
            .collect();
        let openings: Vec<Opening> = contents.iter().enumerate().map(|(i, c)| Opening { salt: salt(i), content: c.as_bytes() }).collect();
        let line = |source: String, spans: Vec<String>| {
            format!(r#"{{"version":1,"source":"{source}","findings":[{}],"count":{}}}"#, spans.join(","), spans.len())
        };
        let mut list = Vec::new();
        for (i, part) in body.parts.iter().enumerate() {
            for view in [View::Raw, View::Text] {
                let of = found.iter().filter(|f| f.0 == i && f.1 == view);
                list.push(line(part_source(i, &part.commitment, view), of.map(|f| finding(f.2 as u64, f.3 as u64)).collect()));
            }
        }
        apply(&body, &openings, &list.join("\n")).map(|r| r.hidden())
    }

    #[test]
    fn an_empty_capture_can_be_redacted() {
        assert_eq!(redact(&[], &[]), Ok(vec![]));
        assert_eq!(redact(&["", ""], &[]), Ok(vec![]));
        let mut none = body();
        none.parts.clear();
        assert_eq!(apply(&none, &[], ""), Ok(Redacted { parts: vec![] }));
        assert_eq!(apply(&none, &[], "\n"), Err(RedactError::ListTooLarge));
    }

    #[test]
    fn a_clipped_repeat_hides_its_part_and_common_text_does_not() {
        let secret = r#"{"c":"ghp_0123456789abcdefghijklmnopqrstuvwxyz"}"#;
        let clipped = r#"{"c":"... 89abcdefghijklmnop"}"#;
        let short = r#"{"c":"... 9abcdefghijklmn"}"#;
        assert_eq!(redact(&[secret, clipped, short], &[(0, View::Raw, 6, 46)]), Ok(vec![0, 1]));
        // What stands around a value erk cut too wide is JSON or a run of one character, not a secret.
        let wide = r#"{"c":"pw","role":"user","x":"--------------------"}"#;
        let other = r#"{"c":"hi","role":"user","x":"--------------------?"}"#;
        assert_eq!(redact(&[wide, other], &[(0, View::Raw, 6, wide.len())]), Ok(vec![0]));
    }

    #[test]
    fn a_list_made_for_the_first_contract_is_refused() {
        // Its text view held less, so it does not say that erk saw what this one holds.
        assert_eq!(refused(&sample().replace("reseetz-part-v2:", "reseetz-part:")), RedactError::BadSource(0));
    }

    #[test]
    fn debug_output_of_an_opening_shows_neither_salt_nor_content() {
        assert_eq!(format!("{:?}", openings()[1]), format!("Opening {{ content_len: {}, .. }}", CONTENTS[1].len()));
    }

    #[test]
    fn values_are_counted_as_erk_reported_them() {
        let values: Vec<String> = (0..=MAX_VALUES).map(|i| format!("\\u0061bcdefgh-{i:08}")).collect();
        let found: BTreeSet<&str> = values.iter().map(String::as_str).collect();
        assert!(Values::new(&found).is_err());
        let found: BTreeSet<&str> = values.iter().take(MAX_VALUES).map(String::as_str).collect();
        let values = Values::new(&found).unwrap_or_else(|_| panic!("a full list"));
        assert!(values.are_in("x abcdefgh-00009999") && !values.are_in("x abcdefgh-00010001 and other text"));
    }

    #[test]
    fn a_value_with_no_telling_piece_is_looked_for_whole() {
        // Every 16 bytes of these hold a space. The third starts with the second, which finds both.
        let found = BTreeSet::from(["one two three four one", "one two three four two", "one two three four two x", "short words"]);
        let values = Values::new(&found).unwrap_or_else(|_| panic!("four values"));
        for text in found.iter().filter(|v| v.len() >= MIN_REPEAT_LEN) {
            assert!(values.are_in(&format!("so {text}.")), "{text}");
        }
        for text in ["one two three four", "one two three four tw", "one two three four three", "short words", ""] {
            assert!(!values.are_in(text), "{text}");
        }
        // A long one counts from its first 256 bytes on.
        let long = "one two three ".repeat(40);
        let values = Values::new(&BTreeSet::from([long.as_str()])).unwrap_or_else(|_| panic!("one value"));
        assert!(values.are_in(&long[..256]) && !values.are_in(&long[..255]));
    }

    #[test]
    fn a_stream_in_a_joined_string_is_not_joined_again() {
        // Each level a stream of two events whose joined text is the next: joined at every level, the view
        // would double with each.
        let mut text = "z".repeat(1000);
        for _ in 0..MAX_NESTING {
            let (a, b) = text.split_at(text.len() / 2);
            let event = |t: &str| format!("data: {{\"index\":0,\"text\":{}}}\n", serde_json::to_string(t).expect("a string"));
            text = format!("{}{}", event(a), event(b));
        }
        let ratio = text_view(&text).len() / text.len();
        assert!(ratio <= 2 * (MAX_NESTING + 1), "{ratio}");
    }

    #[test]
    fn a_text_view_longer_than_erk_reads_is_refused() {
        // The view says the text once for each level of quotes.
        let nested = |bytes, levels| (0..levels).fold("x y ".repeat(bytes / 4), |t, _| serde_json::to_string(&t).expect("a string"));
        assert!(super::text_view(&nested(MAX_VIEW_BYTES / 2 - 64, 2)).is_some());
        let content = nested(MAX_CONTENT_BYTES, 3);
        let mut one = body();
        let content = &content[..MAX_CONTENT_BYTES];
        one.parts = vec![Part { kind: PART_KIND_MESSAGE, commitment: commitment(PART_KIND_MESSAGE, 0, &salt(0), content.as_bytes()) }];
        let open = [Opening { salt: salt(0), content: content.as_bytes() }];
        assert_eq!(apply(&one, &open, "not read"), Err(RedactError::ContentTooLarge(0)));
    }

    mod props {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        /// A text of ASCII and multi-byte characters, so boundaries are off at random. No letter that could be the
        /// rest of a clipped escape.
        fn text() -> Gen<String> {
            const CHARS: [char; 6] = ['x', 'y', 'é', 'ß', '€', '😀'];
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
                prop_assert_eq!(check_spans(0, &text, &spans).is_ok(), reference(&text, &spans));
            })
            .check();
        }

        #[test]
        fn extreme_offsets_never_panic_and_only_a_span_in_the_part_passes() {
            property(gens::tuple((gens::u64_range(0..=u64::MAX), gens::u64_range(0..=u64::MAX))), |_cx, (a, b): (u64, u64)| {
                let list = with_line(2, &report(1, View::Raw, &finding(a, b), 1));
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
        fn the_text_view_and_the_decoder_never_panic() {
            property(gens::bytes().min_len(0).max_len(256), |_cx, bytes: Vec<u8>| {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let _ = text_view(&text);
                let _ = decode_body(&text);
            })
            .check();
        }

        #[test]
        fn an_escape_free_string_decodes_to_itself() {
            property(text(), |_cx, text: String| {
                prop_assert_eq!(decode_body(&text), text.clone());
                prop_assert_eq!(text_view(&format!("\"{text}\"")), if text.is_empty() { String::new() } else { format!("{text}\n") });
            })
            .check();
        }

        #[test]
        fn an_edited_sample_is_refused_or_still_verifies() {
            property(gens::tuple((gens::u64_range(0..=4000), gens::u8_range(0..=255))), |_cx, (at, byte): (u64, u8)| {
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
