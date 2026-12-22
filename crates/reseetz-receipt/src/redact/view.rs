//! The second text erk scans for a part: what the content says once its escapes are read
//! (docs/erk.md, "What is scanned").

use std::collections::BTreeMap;

/// How many times a piece of decoded text is read again by [`text_view`] (JSON inside a string inside
/// a string). Each level doubles the backslashes, so real content stops well before it.
pub const MAX_NESTING: usize = 8;

/// The longest text view, in bytes: erk reads no longer text (`DEFAULT_MAX_INPUT_BYTES` in erk-scan). It
/// bounds the memory too, for content made to be said again at every level.
pub const MAX_VIEW_BYTES: usize = 67_108_864;

/// How much of a line [`push`] repeats: more than a token or a password needs.
const MAX_CLIPPED_LINE: usize = 1024;
/// A shorter rest holds no secret worth a line.
const MIN_CLIPPED_TAIL: usize = 8;
/// This many hex digits in a row are a hash, not the rest of an escape.
const HASH_DIGITS: usize = 32;

/// The text view of a part: the content cut at every quote that no backslash precedes, each piece with
/// its JSON escapes decoded and ended by a newline, in order. A decoded piece that still holds a
/// quote or an escape is followed by its own pieces, down to [`MAX_NESTING`] levels.
///
/// The cut does not ask which quotes open a string and which close one, so nothing depends on the
/// content being whole: a string clipped at either end, a stray quote (`5" wide`) and text that is
/// not JSON all give their pieces. A piece of nothing but JSON punctuation is left out.
///
/// A piece that could start inside an escape (`nghp_…`, clipped after the backslash of `\n`) is followed by
/// its first line without the rest of that escape.
///
/// The strings that a stream of events splits over several events follow, joined. A
/// stream inside such a joined string is not joined again: each level would double the text.
///
/// Escapes are `\n`, `\t`, `\"`, `\\`, `\/`, `\b`, `\f`, `\r` and `\uXXXX` with surrogate pairs; a bad
/// `\u` or an unknown escape is kept as written.
///
/// `None` if the view would be over [`MAX_VIEW_BYTES`].
pub fn text_view(content: &str) -> Option<String> {
    let mut out = String::with_capacity(content.len());
    pieces(content, 0, true, &mut out)?;
    (out.len() <= MAX_VIEW_BYTES).then_some(out)
}

fn pieces(text: &str, depth: usize, join: bool, out: &mut String) -> Option<()> {
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut at = 0usize;
    loop {
        match bytes.get(at) {
            Some(b'\\') => at = at.saturating_add(2),
            Some(b'"') => {
                piece(text.get(start..at).unwrap_or_default(), depth, join, out)?;
                at = at.saturating_add(1);
                start = at;
            }
            Some(_) => at = at.saturating_add(1),
            None => break,
        }
    }
    piece(text.get(start..).unwrap_or_default(), depth, join, out)?;
    if join {
        for joined in joined_strings(text) {
            push(&joined, out)?;
            deeper(&joined, depth, false, out)?;
        }
    }
    Some(())
}

fn piece(body: &str, depth: usize, join: bool, out: &mut String) -> Option<()> {
    if body.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b',' | b':' | b'{' | b'}' | b'[' | b']')) {
        return Some(());
    }
    let decoded = decode_body(body);
    push(&decoded, out)?;
    // Without a backslash the piece is as it was read: it holds no quote and nothing to decode.
    if decoded != body {
        deeper(&decoded, depth, join, out)?;
    }
    Some(())
}

/// Adds a decoded string as a line. A string clipped inside an escape starts with the rest of it, the `n`
/// of `\n` or the `0e9` of `\u00e9`, which hides the start of a token right behind it. So when a string
/// could start that way, its first line follows again without that rest. Not so for a hash: erk knows one by
/// its length, and would take what is left of it for a secret.
fn push(text: &str, out: &mut String) -> Option<()> {
    if out.len().saturating_add(text.len()) > MAX_VIEW_BYTES {
        return None;
    }
    out.push_str(text);
    out.push('\n');
    let mut end = text.find('\n').unwrap_or(text.len()).min(MAX_CLIPPED_LINE);
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    let line = text.get(..end).unwrap_or_default();
    let digits = line.bytes().take(HASH_DIGITS).take_while(u8::is_ascii_hexdigit).count();
    if digits == HASH_DIGITS {
        return Some(());
    }
    let hex = digits.min(4);
    let letter = usize::from(line.starts_with(['b', 'f', 'n', 'r', 't']));
    let whole = line.strip_prefix('u').is_some_and(|l| hex4(l).is_some());
    for rest in (1..=hex.max(letter)).chain(whole.then_some(5)) {
        if let Some(tail) = line.get(rest..).filter(|tail| tail.len() >= MIN_CLIPPED_TAIL) {
            out.push_str(tail);
            out.push('\n');
        }
    }
    Some(())
}

fn deeper(text: &str, depth: usize, join: bool, out: &mut String) -> Option<()> {
    if depth < MAX_NESTING && (text.contains('"') || (text.contains('\\') && decode_body(text) != text)) {
        pieces(text, depth.saturating_add(1), join, out)?;
    }
    Some(())
}

/// The strings of a stream of server-sent events (lines that start with `data:`), joined over its
/// events: a model's answer arrives a few characters at a time, so a token is in no single event.
/// Values are joined when they have the same key and their events the same `index`. `type` names the
/// event and is left out, and so is a string that is whole in one event: it is a piece already. The last
/// event may be cut off anywhere.
fn joined_strings(text: &str) -> Vec<String> {
    if !text.starts_with("data:") && !text.contains("\ndata:") {
        return Vec::new();
    }
    let mut joined: BTreeMap<(String, String), (usize, String)> = BTreeMap::new();
    for line in text.split('\n') {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let (index, values) = event_strings(data);
        for (key, count, value) in values {
            if key != "type" && count > 0 {
                let (fragments, whole) = joined.entry((index.clone(), key)).or_default();
                *fragments = fragments.saturating_add(count);
                whole.push_str(&value);
            }
        }
    }
    joined.into_values().filter(|(fragments, _)| *fragments > 1).map(|(_, whole)| whole).collect()
}

/// The string values of one event, those in a row under one key joined and counted (empty ones are not), and the
/// event's `index` as written. A key is kept once, however many values follow it: the work stays linear.
fn event_strings(data: &str) -> (String, Vec<(String, usize, String)>) {
    let mut index = String::new();
    let mut values = vec![(String::new(), 0usize, String::new())];
    let mut rest = data;
    while let Some((_, after)) = rest.split_once('"') {
        let (body, tail) = after.split_at(closing_quote(after));
        rest = tail.strip_prefix('"').unwrap_or_default();
        let string = decode_body(body);
        let Some(value) = rest.trim_start().strip_prefix(':') else {
            if let Some((_, count, joined)) = values.last_mut().filter(|_| !string.is_empty()) {
                *count = count.saturating_add(1);
                joined.push_str(&string);
            }
            continue;
        };
        if string == "index" {
            index = value.trim_start().chars().take_while(char::is_ascii_digit).take(20).collect();
        }
        values.push((string, 0, String::new()));
    }
    (index, values)
}

/// The position of the first quote no backslash precedes, or the end.
fn closing_quote(text: &str) -> usize {
    let mut escaped = false;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'"' => return at,
            _ => {}
        }
    }
    text.len()
}

/// The body of a JSON string literal (between its quotes) with its escapes decoded.
pub fn decode_body(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some((plain, after)) = rest.split_once('\\') {
        out.push_str(plain);
        let mut chars = after.chars();
        match chars.next() {
            Some(c @ ('"' | '\\' | '/')) => out.push(c),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => {
                if let Some((c, tail)) = unicode(chars.as_str()) {
                    out.push(c);
                    rest = tail;
                    continue;
                }
                out.push_str("\\u");
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
        rest = chars.as_str();
    }
    out.push_str(rest);
    out
}

/// The four hex digits `text` starts with, and the rest.
fn hex4(text: &str) -> Option<(u32, &str)> {
    let (digits, rest) = text.split_at_checked(4)?;
    let all = digits.bytes().all(|b| b.is_ascii_hexdigit());
    all.then(|| u32::from_str_radix(digits, 16).ok()).flatten().map(|unit| (unit, rest))
}

/// The character of a `\u` escape, read after its `\u`, and the rest. A high surrogate takes a following
/// `\uDC00`-`\uDFFF`, and a lone surrogate is U+FFFD.
fn unicode(text: &str) -> Option<(char, &str)> {
    let (unit, rest) = hex4(text)?;
    if (0xD800..0xDC00).contains(&unit)
        && let Some((low, tail)) = rest.strip_prefix("\\u").and_then(hex4)
        && (0xDC00..0xE000).contains(&low)
    {
        let high = unit.saturating_sub(0xD800).saturating_mul(0x400);
        let code = high.saturating_add(low.saturating_sub(0xDC00)).saturating_add(0x1_0000);
        return Some((char::from_u32(code).unwrap_or('\u{FFFD}'), tail));
    }
    Some((char::from_u32(unit).unwrap_or('\u{FFFD}'), rest))
}

#[cfg(test)]
mod tests {
    use super::event_strings;

    #[test]
    fn a_key_is_kept_once_however_many_strings_follow_it() {
        let key = "k".repeat(1_000);
        let event = format!("{{\"index\":{},\"{key}\":[{}\"\"]}}", "7".repeat(1_000), "\"ab\",".repeat(1_000));
        let (index, values) = event_strings(&event);
        assert_eq!(index, "7".repeat(20));
        let kept: usize = values.iter().map(|(key, _, value)| key.len().saturating_add(value.len())).sum();
        assert!(kept < 10_000, "{kept} bytes kept of an event of {}", event.len());
        assert_eq!(values.last(), Some(&(key, 1_000, "ab".repeat(1_000))));
    }
}
