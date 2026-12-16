//! Cutting a captured Messages exchange into semantic parts for a v3 receipt (#16, split 1).
//!
//! The cut is defined over parsed JSON values, never over the captured bytes: a part's content
//! is `serde_json::to_vec` of its value — object keys in ascending byte order (`serde_json`'s
//! `Map` is a `BTreeMap` in this workspace: no `preserve_order`, no `arbitrary_precision`),
//! compact, arrays in order, strings minimally escaped, numbers as `serde_json` writes the
//! parsed i64/u64/f64. Capture whitespace and key order are therefore not preserved; a holder
//! of the bodies recomputes the same parts by parsing and cutting. (A second-language
//! reimplementation of this serialization is future work, noted as such in docs/receipt.md.)
//!
//! [`cut_bodies`] (and the crate-internal `cut(capture)` helper) returns `None` for every
//! exchange it cannot compute exactly — truncated, unparsable, or any shape below it does not
//! state — and the signer falls back to a v2 split-0 receipt of the whole bodies. It never
//! guesses. The body-level entry point is public so tests and fuzz targets can exercise the
//! request and response parsers directly; callers get `(kind, content)` pairs in capture order.

use crate::capture::Capture;
use reseetz_receipt::{
    MAX_PARTS, PART_KIND_MESSAGE, PART_KIND_RESPONSE_BLOCK, PART_KIND_SYSTEM_PROMPT, PART_KIND_TOOL_CALL, PART_KIND_TOOL_RESULT,
};
use serde_json::Value;

/// The parts of `capture` as `(kind, content)` pairs in capture order, or `None` when the
/// exchange does not cut exactly (see the module docs).
pub(crate) fn cut(capture: &Capture) -> Option<Vec<(u64, Vec<u8>)>> {
    cut_bodies(&capture.request_body, &capture.response_body, capture.truncated)
}

/// Cuts a request body and a response body into `(kind, content)` pairs, or `None` when
/// `truncated` or the exchange does not cut exactly (see the module docs). Request parts come
/// first (system prompt kind 3, then messages), response blocks (kind 7) last. Exposed for
/// fuzzing and callers that have the two bodies without a [`crate::capture::Capture`].
pub fn cut_bodies(request_body: &[u8], response_body: &[u8], truncated: bool) -> Option<Vec<(u64, Vec<u8>)>> {
    if truncated {
        return None;
    }
    let request: Value = serde_json::from_slice(request_body).ok()?;
    let request = request.as_object()?;
    let messages = request.get("messages")?.as_array()?;

    let mut parts: Vec<(u64, Vec<u8>)> = Vec::new();
    if let Some(system) = request.get("system") {
        parts.push((PART_KIND_SYSTEM_PROMPT, serde_json::to_vec(system).ok()?));
    }
    for message in messages {
        let message = message.as_object()?;
        match message.get("content") {
            Some(Value::Array(blocks)) => {
                for block in blocks {
                    let kind = match block.as_object().and_then(|b| b.get("type")).and_then(Value::as_str) {
                        Some("tool_result") => PART_KIND_TOOL_RESULT,
                        Some("tool_use") => PART_KIND_TOOL_CALL,
                        _ => PART_KIND_MESSAGE,
                    };
                    parts.push((kind, serde_json::to_vec(block).ok()?));
                }
            }
            _ => parts.push((PART_KIND_MESSAGE, serde_json::to_vec(message).ok()?)),
        }
    }

    for content in response_parts(response_body)? {
        parts.push((PART_KIND_RESPONSE_BLOCK, content));
    }

    if parts.is_empty() || parts.len() > MAX_PARTS {
        return None;
    }
    Some(parts)
}

/// The response's content blocks, each serialized, or `None` when the body cuts neither as
/// JSON nor as SSE. A body that parses as JSON but has no `content` array (an error shape)
/// is `None` at once — SSE is not tried.
fn response_parts(body: &[u8]) -> Option<Vec<Vec<u8>>> {
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        let blocks = value.as_object()?.get("content")?.as_array()?;
        let mut parts = Vec::with_capacity(blocks.len());
        for block in blocks {
            parts.push(serde_json::to_vec(block).ok()?);
        }
        return Some(parts);
    }
    sse_parts(body)
}

/// One SSE content block being assembled.
struct Block {
    index: u64,
    value: Value,
    input_json: String,
    stopped: bool,
}

/// Assembles the blocks of an SSE response body, or `None` on anything unexpected: an event
/// whose data is not JSON, an unknown event or delta type, a missing or non-string delta
/// field, an out-of-order, unknown or already-stopped block index, unparsable accumulated
/// tool input, or a block still open at the end of the body. Comment (`:`) lines and `ping`
/// events carry nothing and are ignored; a blank line ends an event.
fn sse_parts(body: &[u8]) -> Option<Vec<Vec<u8>>> {
    let text = std::str::from_utf8(body).ok()?;
    let mut blocks: Vec<Block> = Vec::new();
    let mut event_name: Option<String> = None;
    let mut data_lines: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            if event_name.is_some() || !data_lines.is_empty() {
                apply_event(&mut blocks, event_name.take(), &data_lines)?;
                data_lines.clear();
            }
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event_name = Some(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        }
        // Other SSE fields (id, retry, ...) carry nothing for the cut and are ignored.
    }
    if blocks.is_empty() || blocks.iter().any(|b| !b.stopped) {
        return None;
    }
    let mut parts = Vec::with_capacity(blocks.len());
    for block in blocks {
        parts.push(serde_json::to_vec(&block.value).ok()?);
    }
    Some(parts)
}

/// Applies one dispatched SSE event to the blocks being assembled.
fn apply_event(blocks: &mut Vec<Block>, event_name: Option<String>, data_lines: &[String]) -> Option<()> {
    if data_lines.is_empty() {
        // An event with no data can only be a ping (which carries nothing); anything else is
        // malformed for the cut.
        return match event_name.as_deref() {
            None | Some("ping") => Some(()),
            Some(_) => None,
        };
    }
    let data: Value = serde_json::from_str(&data_lines.join("\n")).ok()?;
    let object = data.as_object()?;
    let event_type = object.get("type").and_then(Value::as_str).or(event_name.as_deref())?;
    match event_type {
        "ping" | "message_start" | "message_delta" | "message_stop" => Some(()),
        "content_block_start" => {
            let index = object.get("index")?.as_u64()?;
            if blocks.last().is_some_and(|b| index <= b.index) {
                return None;
            }
            let content_block = object.get("content_block")?.clone();
            if !content_block.is_object() {
                return None;
            }
            blocks.push(Block { index, value: content_block, input_json: String::new(), stopped: false });
            Some(())
        }
        "content_block_delta" => {
            let index = object.get("index")?.as_u64()?;
            let block = blocks.iter_mut().find(|b| b.index == index)?;
            if block.stopped {
                return None;
            }
            let delta = object.get("delta")?.as_object()?;
            let field = |name: &str| delta.get(name).and_then(Value::as_str);
            match delta.get("type")?.as_str()? {
                "text_delta" => append_str(block, "text", field("text")?),
                "thinking_delta" => append_str(block, "thinking", field("thinking")?),
                "signature_delta" => append_str(block, "signature", field("signature")?),
                "input_json_delta" => {
                    block.input_json.push_str(field("partial_json")?);
                    Some(())
                }
                _ => None,
            }
        }
        "content_block_stop" => {
            let index = object.get("index")?.as_u64()?;
            let block = blocks.iter_mut().find(|b| b.index == index)?;
            if block.stopped {
                return None;
            }
            block.stopped = true;
            if !block.input_json.is_empty() {
                let input: Value = serde_json::from_str(&block.input_json).ok()?;
                block.value.as_object_mut()?.insert("input".to_string(), input);
            }
            Some(())
        }
        _ => None,
    }
}

/// Appends `addition` to the string at `key` in `block`'s object (absent starts from "").
fn append_str(block: &mut Block, key: &str, addition: &str) -> Option<()> {
    let object = block.value.as_object_mut()?;
    match object.get_mut(key) {
        None => {
            object.insert(key.to_string(), Value::String(addition.to_string()));
        }
        Some(Value::String(existing)) => existing.push_str(addition),
        Some(_) => return None,
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn capture(request: &str, response: &str) -> Capture {
        Capture {
            method: "POST".into(),
            path: "/v1/messages".into(),
            request_body: request.as_bytes().to_vec(),
            response_body: response.as_bytes().to_vec(),
            status: 200,
            started: Duration::ZERO,
            elapsed: Duration::ZERO,
            truncated: false,
        }
    }

    fn kinds_and_contents(parts: &[(u64, Vec<u8>)]) -> Vec<(u64, Vec<u8>)> {
        parts.to_vec()
    }

    #[test]
    fn cut_string_system_and_string_content_messages() {
        let c = capture(
            r#"{"system":"be brief","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"hello"}]}"#,
            r#"{"content":[{"type":"text","text":"Done."}]}"#,
        );
        let parts = cut(&c).expect("cuts");
        assert_eq!(
            kinds_and_contents(&parts),
            vec![
                (PART_KIND_SYSTEM_PROMPT, br#""be brief""#.to_vec()),
                (PART_KIND_MESSAGE, br#"{"content":"hi","role":"user"}"#.to_vec()),
                (PART_KIND_MESSAGE, br#"{"content":"hello","role":"assistant"}"#.to_vec()),
                (PART_KIND_RESPONSE_BLOCK, br#"{"text":"Done.","type":"text"}"#.to_vec()),
            ]
        );
    }

    #[test]
    fn cut_block_message_kinds_follow_the_blocks() {
        let c = capture(
            r#"{"messages":[{"role":"user","content":[{"type":"text","text":"run it"},{"type":"tool_use","id":"t1","name":"lookup","input":{}},{"type":"tool_result","tool_use_id":"t0","content":"42"}]}]}"#,
            r#"{"content":[]}"#,
        );
        let parts = cut(&c).expect("cuts");
        assert_eq!(
            parts.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
            vec![PART_KIND_MESSAGE, PART_KIND_TOOL_CALL, PART_KIND_TOOL_RESULT]
        );
        assert_eq!(parts[1].1, br#"{"id":"t1","input":{},"name":"lookup","type":"tool_use"}"#.to_vec());
        assert_eq!(parts[2].1, br#"{"content":"42","tool_use_id":"t0","type":"tool_result"}"#.to_vec());
    }

    #[test]
    fn cut_system_array_value_is_one_whole_part() {
        let c = capture(
            r#"{"system":[{"type":"text","text":"one"},{"type":"text","text":"two"}],"messages":[{"role":"user","content":"hi"}]}"#,
            r#"{"content":[]}"#,
        );
        let parts = cut(&c).expect("cuts");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].0, PART_KIND_SYSTEM_PROMPT);
        assert_eq!(parts[0].1, br#"[{"text":"one","type":"text"},{"text":"two","type":"text"}]"#.to_vec());
    }

    #[test]
    fn cut_response_json_blocks_are_kind_7_parts() {
        let c = capture(
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            r#"{"id":"msg_1","content":[{"type":"text","text":"a"},{"type":"tool_use","id":"t1","name":"lookup","input":{"q":1}}]}"#,
        );
        let parts = cut(&c).expect("cuts");
        assert_eq!(
            kinds_and_contents(&parts),
            vec![
                (PART_KIND_MESSAGE, br#"{"content":"hi","role":"user"}"#.to_vec()),
                (PART_KIND_RESPONSE_BLOCK, br#"{"text":"a","type":"text"}"#.to_vec()),
                (PART_KIND_RESPONSE_BLOCK, br#"{"id":"t1","input":{"q":1},"name":"lookup","type":"tool_use"}"#.to_vec()),
            ]
        );
    }

    #[test]
    fn cut_sse_text_deltas_concatenate() {
        let c = capture(
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\"}}\n\n\
             event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
             event: ping\ndata: {\"type\":\"ping\"}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi \"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"there.\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
             event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
             event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        let parts = cut(&c).expect("cuts");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1], (PART_KIND_RESPONSE_BLOCK, br#"{"text":"Hi there.","type":"text"}"#.to_vec()));
    }

    #[test]
    fn cut_sse_input_json_deltas_become_the_parsed_input() {
        let c = capture(
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"lookup\",\"input\":{}}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"q\\\": \"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"1}\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        );
        let parts = cut(&c).expect("cuts");
        assert_eq!(
            parts[1].1,
            br#"{"id":"t1","input":{"q":1},"name":"lookup","type":"tool_use"}"#.to_vec(),
            "the accumulated partial JSON is parsed into the block's input"
        );
    }

    #[test]
    fn cut_sse_thinking_and_signature_deltas_concatenate() {
        let c = capture(
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm \"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"ok\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig-\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"1\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        );
        let parts = cut(&c).expect("cuts");
        assert_eq!(parts[1].1, br#"{"signature":"sig-1","thinking":"hmm ok","type":"thinking"}"#.to_vec());
    }

    #[test]
    fn cut_falls_back_on_unexpected_sse_shapes() {
        let request = r#"{"messages":[{"role":"user","content":"hi"}]}"#;
        // An unknown delta type.
        let unknown_delta = capture(
            request,
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"bogus_delta\",\"text\":\"x\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        );
        assert_eq!(cut(&unknown_delta), None);
        // A block still open at the end of the body.
        let unstopped = capture(
            request,
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"x\"}}\n\n",
        );
        assert_eq!(cut(&unstopped), None);
        // An error event.
        let error_event = capture(request, "event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"boom\"}}\n\n");
        assert_eq!(cut(&error_event), None);
        // Accumulated tool input that is not JSON.
        let bad_input = capture(
            request,
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"input\":{}}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{oops\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        );
        assert_eq!(cut(&bad_input), None);
    }

    #[test]
    fn an_sse_body_with_no_content_block_falls_back_to_whole_bodies() {
        let request = r#"{"messages":[{"role":"user","content":"hi"}]}"#;
        // A stream that never starts a content block carries no response part; cutting it would
        // leave the response uncommitted in the receipt, so it falls back to whole bodies.
        for body in ["", "5\r\nhello\r\n0\r\n\r\n", "event: ping\ndata: {\"type\":\"ping\"}\n\n"] {
            assert_eq!(cut(&capture(request, body)), None, "body {body:?} must not cut");
        }
    }

    #[test]
    fn the_public_body_entry_matches_cut_and_rejects_truncated_and_chunked_framing() {
        use reseetz_receipt::{Body, ChainFields, Part, SPLIT_MESSAGES};
        let c =
            capture(r#"{"system":"be brief","messages":[{"role":"user","content":"hi"}]}"#, r#"{"content":[{"type":"text","text":"ok"}]}"#);
        let parts = cut(&c).expect("cuts");
        assert_eq!(cut_bodies(&c.request_body, &c.response_body, false), Some(parts.clone()));
        assert_eq!(cut_bodies(&c.request_body, &c.response_body, true), None, "a truncated capture never cuts");
        // A chunked HTTP body is framing, not JSON or SSE: it falls back rather than guessing.
        assert_eq!(cut_bodies(b"5\r\nhello\r\n0\r\n\r\n", &c.response_body, false), None);
        assert_eq!(cut_bodies(&c.request_body, b"5\r\nhello\r\n0\r\n\r\n", false), None);
        // What the fuzz targets assert for every cut: its kinds are a valid split-1 body.
        let body = Body {
            capture: reseetz_receipt::Capture {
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
        assert_eq!(body.validate(), Ok(()));
    }
}
