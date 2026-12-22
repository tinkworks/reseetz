//! The second text erk scans for a part: what the content says once its escapes are read
//! (docs/erk.md, "What is scanned").

use std::collections::BTreeMap;

/// How many times a piece of decoded text is read again by [`text_view`] (JSON inside a string inside
/// a string). Each level doubles the backslashes, so real content stops well before it.
pub const MAX_NESTING: usize = 8;

/// How much of a line [`push`] repeats: more than a token or a password needs.
const MAX_CLIPPED_LINE: usize = 1024;
/// A shorter rest holds no secret worth a line.
const MIN_CLIPPED_TAIL: usize = 8;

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
/// The strings a stream of events splits over several events follow, joined: [`joined_strings`].
///
/// Escapes are `\n`, `\t`, `\"`, `\\`, `\/`, `\b`, `\f`, `\r` and `\uXXXX` with surrogate pairs; a bad
/// `\u` or an unknown escape is kept as written.
pub fn text_view(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    pieces(content, 0, &mut out);
    out
}

fn pieces(text: &str, depth: usize, out: &mut String) {
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut at = 0usize;
    loop {
        match bytes.get(at) {
            Some(b'\\') => at = at.saturating_add(2),
            Some(b'"') => {
                piece(text.get(start..at).unwrap_or_default(), depth, out);
                at = at.saturating_add(1);
                start = at;
            }
            Some(_) => at = at.saturating_add(1),
            None => break,
        }
    }
    piece(text.get(start..).unwrap_or_default(), depth, out);
    for joined in joined_strings(text) {
        push(&joined, out);
        deeper(&joined, depth, out);
    }
}

fn piece(body: &str, depth: usize, out: &mut String) {
    if body.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b',' | b':' | b'{' | b'}' | b'[' | b']')) {
        return;
    }
    let decoded = decode_body(body);
    push(&decoded, out);
    // Without a backslash the piece is as it was read: it holds no quote and nothing to decode.
    if decoded != body {
        deeper(&decoded, depth, out);
    }
}

/// Adds a decoded string as a line. A string clipped inside an escape starts with the rest of it, the `n`
/// of `\n` or the `0e9` of `\u00e9`, which hides the start of a token right behind it. So when a string
/// could start that way, its first line follows again without that rest.
fn push(text: &str, out: &mut String) {
    out.push_str(text);
    out.push('\n');
    let mut end = text.find('\n').unwrap_or(text.len()).min(MAX_CLIPPED_LINE);
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    let line = text.get(..end).unwrap_or_default();
    let hex = line.bytes().take(4).take_while(u8::is_ascii_hexdigit).count();
    let letter = usize::from(line.starts_with(['b', 'f', 'n', 'r', 't']));
    let whole = line.strip_prefix('u').is_some_and(|l| hex4(l).is_some());
    for rest in (1..=hex.max(letter)).chain(whole.then_some(5)) {
        if let Some(tail) = line.get(rest..).filter(|tail| tail.len() >= MIN_CLIPPED_TAIL) {
            out.push_str(tail);
            out.push('\n');
        }
    }
}

fn deeper(text: &str, depth: usize, out: &mut String) {
    if depth < MAX_NESTING && (text.contains('"') || (text.contains('\\') && decode_body(text) != text)) {
        pieces(text, depth.saturating_add(1), out);
    }
}

/// The strings of a stream of server-sent events (lines that start with `data:`), joined over its
/// events: a model's answer arrives a few characters at a time, so a token is in no single event.
/// Values are joined when they have the same key and their events the same `index`. `type` names the
/// event and is left out. The last event may be cut off anywhere.
fn joined_strings(text: &str) -> Vec<String> {
    if !text.starts_with("data:") && !text.contains("\ndata:") {
        return Vec::new();
    }
    let mut joined: BTreeMap<(String, String), String> = BTreeMap::new();
    for line in text.split('\n') {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let (index, values) = event_strings(data);
        for (key, value) in values {
            if key != "type" {
                joined.entry((index.clone(), key)).or_default().push_str(&value);
            }
        }
    }
    joined.into_values().filter(|s| !s.is_empty()).collect()
}

/// The string values of one event with the key each stands under, and the event's `index` as written.
fn event_strings(data: &str) -> (String, Vec<(String, String)>) {
    let mut index = String::new();
    let mut key = String::new();
    let mut values = Vec::new();
    let mut rest = data;
    while let Some((_, after)) = rest.split_once('"') {
        let (body, tail) = after.split_at(closing_quote(after));
        rest = tail.strip_prefix('"').unwrap_or_default();
        let string = decode_body(body);
        let Some(value) = rest.trim_start().strip_prefix(':') else {
            values.push((key.clone(), string));
            continue;
        };
        if string == "index" {
            index = value.trim_start().chars().take_while(char::is_ascii_digit).collect();
        }
        key = string;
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
