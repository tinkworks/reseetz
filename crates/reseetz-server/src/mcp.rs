//! The MCP front of the capability table: every [`METHODS`] entry is an
//! MCP tool, and `tools/call` dispatches through [`methods::call`].
//!
//! [`McpServer::handle_line`] answers one JSON-RPC message (one line of the stdio transport); the
//! `reseetz mcp` command is the read-stdin, write-stdout loop around it. Stdout is the protocol, so
//! nothing else may write there: logs go to stderr.
//!
//! Tool annotations come from each entry's [`Safety`]. A tool result carries the method's full
//! JSON as text, and also as `structuredContent` (objects only) when the client negotiated a
//! revision that defines it; hosts that pass only `content` to the model still see the data.

use crate::methods::{self, METHODS, Method, Safety};
use crate::state::AppState;
use serde_json::{Value, json};

/// Protocol revisions this server speaks, newest first.
pub const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// The first revision with `structuredContent` in tool results.
const STRUCTURED_SINCE: &str = "2025-06-18";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// One MCP session over the capability table.
pub struct McpServer {
    state: AppState,
    /// The revision agreed in `initialize`; the newest until then.
    version: &'static str,
}

impl McpServer {
    pub fn new(state: AppState) -> Self {
        McpServer { state, version: PROTOCOL_VERSIONS[0] }
    }

    /// Answers one line of the stdio transport. Notifications and client responses get no reply.
    pub async fn handle_line(&mut self, line: &str) -> Option<String> {
        let reply = match serde_json::from_str::<Value>(line) {
            Ok(msg) => self.handle(msg).await?,
            Err(_) => error(Value::Null, PARSE_ERROR, "parse error"),
        };
        Some(reply.to_string())
    }

    async fn handle(&mut self, msg: Value) -> Option<Value> {
        let Value::Object(msg) = msg else { return Some(error(Value::Null, INVALID_REQUEST, "expected one JSON-RPC object")) };
        let id = msg.get("id").cloned();
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            // A client response (we send no requests) gets no reply; anything else with an id is invalid.
            if msg.contains_key("result") || msg.contains_key("error") {
                return None;
            }
            return id.map(|id| error(id, INVALID_REQUEST, "missing method"));
        };
        // Notifications (`notifications/initialized`, `notifications/cancelled`) need no reply.
        let id = id?;
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        Some(match method {
            "initialize" => {
                let asked = params["protocolVersion"].as_str().unwrap_or_default();
                self.version = PROTOCOL_VERSIONS.iter().copied().find(|v| *v == asked).unwrap_or(PROTOCOL_VERSIONS[0]);
                result(
                    id,
                    json!({
                        "protocolVersion": self.version,
                        "capabilities": {"tools": {"listChanged": false}},
                        "serverInfo": {"name": "reseetz", "version": env!("CARGO_PKG_VERSION")},
                    }),
                )
            }
            "ping" => result(id, json!({})),
            "tools/list" => result(id, json!({"tools": METHODS.iter().map(tool).collect::<Vec<_>>()})),
            "tools/call" => match self.call(&params).await {
                Ok(r) => result(id, r),
                Err(message) => error(id, INVALID_PARAMS, message),
            },
            _ => error(id, METHOD_NOT_FOUND, "method not found"),
        })
    }

    /// `tools/call`: an unknown tool is a protocol error; a method's own error is a tool result
    /// with `isError`, so the model can read it and retry.
    async fn call(&self, params: &Value) -> Result<Value, &'static str> {
        let name = params["name"].as_str().ok_or("missing tool name")?;
        methods::find(name).ok_or("unknown tool")?;
        let args = params.get("arguments").cloned().unwrap_or(Value::Null);
        Ok(match methods::call(&self.state, name, args).await {
            Ok(v) => {
                let mut r = json!({"content": [{"type": "text", "text": v.to_string()}], "isError": false});
                if v.is_object() && self.version >= STRUCTURED_SINCE {
                    r["structuredContent"] = v;
                }
                r
            }
            Err(e) => json!({"content": [{"type": "text", "text": format!("{}: {}", e.code, e.message)}], "isError": true}),
        })
    }
}

/// The `tools/list` entry for a table entry.
fn tool(m: &Method) -> Value {
    let (read_only, destructive, idempotent) = match m.safety {
        Safety::ReadOnly => (true, false, true),
        Safety::Write => (false, false, false),
        Safety::Destructive => (false, true, false),
    };
    json!({
        "name": m.name,
        "description": m.help,
        "inputSchema": m.input_schema(),
        "annotations": {
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "idempotentHint": idempotent,
            "openWorldHint": false,
        },
    })
}

fn result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    async fn ask(s: &mut McpServer, msg: Value) -> Value {
        let line = s.handle_line(&msg.to_string()).await.expect("a reply");
        serde_json::from_str(&line).expect("reply is JSON")
    }

    async fn initialized(version: &str) -> McpServer {
        let mut s = McpServer::new(AppState::new(Config::default()));
        let r = ask(&mut s, json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": version}})).await;
        assert!(r["result"]["capabilities"]["tools"].is_object(), "{r}");
        s
    }

    fn call_msg(name: &str, args: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": name, "arguments": args}})
    }

    #[tokio::test]
    async fn initialize_agrees_a_known_revision_or_offers_the_newest() {
        for (asked, agreed) in [("2025-03-26", "2025-03-26"), ("2024-11-05", "2024-11-05"), ("1999-01-01", PROTOCOL_VERSIONS[0])] {
            let mut s = McpServer::new(AppState::new(Config::default()));
            let r = ask(&mut s, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": asked}})).await;
            assert_eq!(r["result"]["protocolVersion"], agreed, "{r}");
            assert_eq!(r["id"], 1);
        }
    }

    #[tokio::test]
    async fn tools_list_is_the_table_with_annotations_from_each_safety_class() {
        let mut s = initialized("2025-06-18").await;
        let r = ask(&mut s, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await;
        let tools = r["result"]["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), METHODS.len());
        for (t, m) in tools.iter().zip(METHODS) {
            assert_eq!(t["name"], m.name);
            assert_eq!(t["inputSchema"], m.input_schema());
            let a = &t["annotations"];
            assert_eq!(a["readOnlyHint"], m.safety == Safety::ReadOnly, "{}", m.name);
            assert_eq!(a["destructiveHint"], m.safety == Safety::Destructive, "{}", m.name);
        }
        let annotations = |safety| tool(&Method { safety, ..*methods::find("admin.traffic").expect("entry") })["annotations"].clone();
        assert_eq!(annotations(Safety::Destructive)["destructiveHint"], true);
        assert_eq!(annotations(Safety::Write)["readOnlyHint"], false);
    }

    #[tokio::test]
    async fn results_carry_the_full_json_as_text_and_structured_only_on_newer_revisions() {
        for (version, structured) in [("2025-06-18", true), ("2025-03-26", false)] {
            let mut s = initialized(version).await;
            let r = ask(&mut s, call_msg("users.create", json!({"name": "Hedy"}))).await;
            let res = &r["result"];
            assert_eq!(res["isError"], false, "{r}");
            let text: Value = serde_json::from_str(res["content"][0]["text"].as_str().expect("text")).expect("text is the JSON");
            assert_eq!(text["name"], "Hedy");
            assert_eq!(res.get("structuredContent").is_some(), structured, "{version}: {r}");
            if structured {
                assert_eq!(res["structuredContent"], text);
            }
        }
    }

    #[tokio::test]
    async fn method_errors_are_tool_errors_and_unknown_tools_are_protocol_errors() {
        let mut s = initialized("2025-06-18").await;
        let r = ask(&mut s, call_msg("users.create", json!({}))).await;
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert_eq!(r["result"]["content"][0]["text"], "missing_param: missing parameter `name`");
        let r = ask(&mut s, call_msg("nope", json!({}))).await;
        assert_eq!(r["error"]["code"], INVALID_PARAMS, "{r}");
        let r = ask(&mut s, json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"})).await;
        assert_eq!(r["error"]["code"], METHOD_NOT_FOUND, "{r}");
    }

    #[tokio::test]
    async fn notifications_get_no_reply_and_garbage_gets_a_parse_error() {
        let mut s = initialized("2025-06-18").await;
        assert_eq!(s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await, None);
        assert_eq!(s.handle_line(r#"{"jsonrpc":"2.0","id":9,"result":{}}"#).await, None);
        let r = ask(&mut s, json!({"jsonrpc": "2.0", "id": 10})).await;
        assert_eq!(r["error"]["code"], INVALID_REQUEST);
        let r: Value = serde_json::from_str(&s.handle_line("{not json").await.expect("reply")).expect("JSON");
        assert_eq!((r["id"].clone(), r["error"]["code"].clone()), (Value::Null, json!(PARSE_ERROR)));
        let r = ask(&mut s, json!([{"jsonrpc": "2.0", "id": 1, "method": "ping"}])).await;
        assert_eq!(r["error"]["code"], INVALID_REQUEST);
        let r = ask(&mut s, json!({"jsonrpc": "2.0", "id": "p", "method": "ping"})).await;
        assert_eq!((r["id"].clone(), r["result"].clone()), (json!("p"), json!({})));
    }
}
