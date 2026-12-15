//! End-to-end: real server on an ephemeral port, real client, real TLS. One test binary for the
//! whole suite (each `tests/*.rs` file links its own binary, so they're kept together).
#![expect(clippy::disallowed_methods, reason = "end-to-end tests drive the built binary and the scripts as child processes")]

use reseetz_client::{ClientOptions, HttpClient};
use reseetz_core::paginator::Page;
use reseetz_server::{AppState, Config, ServeOptions, User};
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

struct Server {
    addr: SocketAddr,
    state: AppState,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Server {
    async fn start(tls: Option<Arc<reseetz_tls::rustls::ServerConfig>>) -> Server {
        let state = AppState::new(Config::default());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (stop, rx) = oneshot::channel::<()>();
        let app = reseetz_server::router(state.clone());
        let opts = ServeOptions { tls, shutdown_timeout: Duration::from_secs(2), ..Default::default() };
        let task = tokio::spawn(reseetz_server::serve(listener, app, opts, async {
            let _ = rx.await;
        }));
        Server { addr, state, stop: Some(stop), task }
    }

    fn url(&self, scheme: &str, path: &str) -> String {
        format!("{scheme}://{}{path}", self.addr)
    }

    async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let r = tokio::time::timeout(Duration::from_secs(5), self.task).await;
        assert!(matches!(r, Ok(Ok(Ok(())))), "server shut down cleanly: {r:?}");
    }
}

fn client(opts: ClientOptions) -> HttpClient {
    HttpClient::new(opts).expect("client")
}

fn tls_pair() -> (Arc<reseetz_tls::rustls::ServerConfig>, reseetz_tls::ClientOptions) {
    let ss = reseetz_tls::self_signed(&["localhost".into(), "127.0.0.1".into()]).expect("cert");
    let server = reseetz_tls::server_config(ss.identity.clone(), &[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11]).expect("server cfg");
    let client = reseetz_tls::ClientOptions { trust: reseetz_tls::Trust::Custom(ss.identity.certs), ..Default::default() };
    (server, client)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plaintext_api_h1_and_h2c() {
    let srv = Server::start(None).await;
    let h1 = client(ClientOptions::default());

    let health = h1.get(&srv.url("http", "/healthz")).await.expect("healthz");
    assert_eq!(health.status, 200);
    assert_eq!(health.headers.get("cache-control").map(http::HeaderValue::as_bytes), Some(&b"no-store"[..]));
    assert!(health.headers.contains_key("x-request-id"));
    assert_eq!(health.headers.get("x-content-type-options").map(http::HeaderValue::as_bytes), Some(&b"nosniff"[..]));

    let info: Value = h1.get_json(&srv.url("http", "/api/info")).await.expect("info");
    assert_eq!(info["httpVersion"], "HTTP/1.1");
    assert!(info["peer"].as_str().is_some_and(|p| p.starts_with("127.0.0.1:")));

    let h2c = client(ClientOptions { h2c: true, ..Default::default() });
    let info: Value = h2c.get_json(&srv.url("http", "/api/info")).await.expect("h2c info");
    assert_eq!(info["httpVersion"], "HTTP/2.0");

    // Pagination + caching + invalidation.
    let first = h1.get(&srv.url("http", "/api/users?pageSize=2")).await.expect("users");
    assert_eq!(first.headers.get("x-cache").map(http::HeaderValue::as_bytes), Some(&b"miss"[..]));
    let page: Page<User> = first.json().expect("page");
    assert_eq!(page.items.iter().map(|u| u.id).collect::<Vec<_>>(), vec![1, 2]);
    assert!(page.has_more);
    let again = h1.get(&srv.url("http", "/api/users?pageSize=2")).await.expect("users");
    assert_eq!(again.headers.get("x-cache").map(http::HeaderValue::as_bytes), Some(&b"hit"[..]));
    let cursor = page.next_cursor.expect("cursor");
    let next: Page<User> = h1.get_json(&srv.url("http", &format!("/api/users?pageSize=10&cursor={cursor}"))).await.expect("next");
    assert_eq!(next.items.first().map(|u| u.id), Some(3));
    assert!(!next.has_more);

    let created: User = h1.post_json(&srv.url("http", "/api/users"), &serde_json::json!({"name": "Margaret"})).await.expect("create");
    assert_eq!(created.id, 6);
    let after = h1.get(&srv.url("http", "/api/users?pageSize=2")).await.expect("users");
    assert_eq!(after.headers.get("x-cache").map(http::HeaderValue::as_bytes), Some(&b"miss"[..]), "create invalidated the cache");

    let bad = h1.post_json::<_, Value>(&srv.url("http", "/api/users"), &serde_json::json!({"name": " "})).await;
    assert!(matches!(bad, Err(reseetz_client::Error::Status { status: 400, .. })));
    let bad_cursor = h1.get(&srv.url("http", "/api/users?cursor=@@")).await.expect("resp");
    assert_eq!(bad_cursor.status, 400);

    let missing = h1.get(&srv.url("http", "/nope")).await.expect("404");
    assert_eq!(missing.status, 404);
    let body: Value = missing.json().expect("json");
    assert_eq!(body["error"]["code"], "not_found");

    // Traffic is keyed by matched route.
    let traffic: Vec<Value> = h1.get_json(&srv.url("http", "/api/admin/traffic")).await.expect("traffic");
    let users_get = traffic.iter().find(|t| t["path"] == "/api/users" && t["method"] == "GET").expect("users route");
    assert_eq!(users_get["count"], 5);
    assert_eq!(users_get["status4xx"], 1);

    let probes: Vec<Value> = h1.get_json(&srv.url("http", "/api/admin/healthchecks")).await.expect("probes");
    assert!(probes.iter().all(|p| p["healthy"] == true), "{probes:?}");

    // Prometheus exposition reflects the same requests, by matched route.
    let _ = reseetz_client::ws::connect(&srv.url("ws", "/ws"), reseetz_tls::ClientOptions::default()).await.expect("ws");
    let metrics = h1.get(&srv.url("http", "/metrics")).await.expect("metrics");
    assert_eq!(metrics.status, 200);
    assert!(metrics.headers.get("content-type").is_some_and(|v| v.as_bytes().starts_with(b"application/openmetrics-text")));
    let text = metrics.text();
    assert!(text.contains(r#"reseetz_http_requests_total{method="GET",route="/api/users",status="200"} 4"#), "{text}");
    assert!(text.contains(r#"reseetz_http_requests_total{method="GET",route="/api/users",status="400"} 1"#), "{text}");
    assert!(text.contains("reseetz_http_request_duration_seconds_bucket"), "{text}");
    assert!(text.contains("reseetz_build_info"), "{text}");

    // Readiness drains before shutdown.
    assert_eq!(h1.get(&srv.url("http", "/readyz")).await.expect("ready").status, 200);
    srv.state.set_shutting_down();
    assert_eq!(h1.get(&srv.url("http", "/readyz")).await.expect("ready").status, 503);
    srv.shutdown().await;
}

/// Every entry in the capability table is listed by `GET /api/methods` and callable at
/// `POST /api/call/{name}`, with no per-method route code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capability_table_is_listed_and_callable_over_http() {
    let srv = Server::start(None).await;
    let h1 = client(ClientOptions::default());

    let listed: Vec<Value> = h1.get_json(&srv.url("http", "/api/methods")).await.expect("methods");
    let names: Vec<&str> = listed.iter().filter_map(|m| m["name"].as_str()).collect();
    let table: Vec<&str> = reseetz_server::methods::METHODS.iter().map(|m| m.name).collect();
    assert_eq!(names, table);
    assert!(listed.iter().all(|m| m["safety"].is_string() && m["inputSchema"]["type"] == "object"), "{listed:?}");

    for m in reseetz_server::methods::METHODS {
        let params: serde_json::Map<String, Value> = m
            .params
            .iter()
            .filter(|p| p.required)
            .map(|p| (p.name.to_string(), serde_json::from_str(p.example).expect("example")))
            .collect();
        let resp = h1.post_json::<_, Value>(&srv.url("http", &format!("/api/call/{}", m.name)), &params).await;
        match resp {
            Ok(_) => {}
            Err(reseetz_client::Error::Status { status, body }) => {
                assert_ne!(status, 404, "{} not routed: {body}", m.name);
                assert!(!body.contains("missing_param"), "{}: {body}", m.name);
            }
            Err(e) => panic!("{}: {e}", m.name),
        }
    }

    let created: Value =
        h1.post_json(&srv.url("http", "/api/call/users.create"), &serde_json::json!({"name": "Hedy"})).await.expect("call");
    let user: User = h1
        .get_json(&srv.url("http", "/api/users?pageSize=100"))
        .await
        .map(|p: Page<User>| p.items.into_iter().find(|u| u.name == "Hedy").expect("created through the table, listed by the route"))
        .expect("users");
    assert_eq!(Value::from(user.id), created["id"]);

    let empty = h1.send(http::Method::POST, &srv.url("http", "/api/call/admin.traffic"), &[], None).await.expect("empty body");
    assert_eq!(empty.status, 200);
    // A cross-site page can send `text/plain` without a preflight; it must not reach a write.
    let text = [(http::header::CONTENT_TYPE, http::HeaderValue::from_static("text/plain"))];
    let csrf = h1
        .send(http::Method::POST, &srv.url("http", "/api/call/users.create"), &text, Some(r#"{"name":"Eve"}"#.into()))
        .await
        .expect("text/plain body");
    assert_eq!(csrf.status, 415);
    let bare = h1.send(http::Method::POST, &srv.url("http", "/api/call/users.create"), &[], None).await.expect("bare write");
    assert_eq!(bare.status, 415);
    let unknown = h1.post_json::<_, Value>(&srv.url("http", "/api/call/nope"), &serde_json::json!({})).await;
    assert!(matches!(unknown, Err(reseetz_client::Error::Status { status: 404, .. })), "{unknown:?}");
    srv.shutdown().await;
}

/// `reseetz mcp` over real stdio: every table entry is a tool, a call goes through the table, and
/// every stdout line is a JSON-RPC message (logs, even at `debug`, stay on stderr).
#[test]
fn mcp_serves_the_capability_table_over_stdio() {
    use std::io::Write as _;
    let mut child = reseetz_testkit::spawn_group(
        std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"))
            .args(["mcp", "--log", "debug"])
            .env_remove("DATABASE_URL")
            .env_remove("VALKEY_URL")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    )
    .expect("spawn reseetz mcp");
    let input = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"e2e","version":"0"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"users.create","arguments":{"name":"Hedy"}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"users.list","arguments":{"pageSize":100}}}"#,
    ];
    child.child().stdin.take().expect("stdin").write_all(format!("{}\n", input.join("\n")).as_bytes()).expect("write");
    let out = child.wait_with_output().expect("reseetz mcp exits at EOF");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let replies: Vec<Value> = String::from_utf8(out.stdout)
        .expect("utf-8")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("stdout line isn't JSON ({e}): {l}")))
        .collect();
    assert!(replies.iter().all(|r| r["jsonrpc"] == "2.0"), "{replies:?}");
    let ids: Vec<&Value> = replies.iter().map(|r| &r["id"]).collect();
    assert_eq!(ids, [1, 2, 3, 4], "the notification gets no reply");

    let tools: Vec<&str> = replies[1]["result"]["tools"].as_array().expect("tools").iter().filter_map(|t| t["name"].as_str()).collect();
    let table: Vec<&str> = reseetz_server::methods::METHODS.iter().map(|m| m.name).collect();
    assert_eq!(tools, table);
    assert_eq!(replies[2]["result"]["structuredContent"]["name"], "Hedy", "{}", replies[2]);
    let listed = replies[3]["result"]["content"][0]["text"].as_str().expect("text");
    assert!(listed.contains("\"Hedy\""), "the create and the list share the session's state: {listed}");
}

// The table walk: every method `GET /api/methods` lists is called once through each front (HTTP
// `/api/call`, `reseetz mcp`, in-process `reseetz call`) and judged against a committed baseline, so a new
// method with no way to call it shows up as a gap instead of going untested. Arguments come from
// `tests/table-walk/fixtures.json`, which lists exceptions only; known failures and skips live in
// `tests/table-walk/baseline.json`. Each run writes report.json and report.md under
// `target/tmp/table-walk/<commit>/`.

const FRONTS: [&str; 3] = ["http", "mcp", "cli"];

#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    Pass,
    Fail(String),
    Skip(String),
}

impl Outcome {
    fn label(&self) -> (&'static str, &str) {
        match self {
            Outcome::Pass => ("pass", ""),
            Outcome::Fail(d) => ("fail", d),
            Outcome::Skip(d) => ("skip", d),
        }
    }
}

/// How to call one method: its params and, when it should fail, the error code it must return.
#[derive(Clone, Debug, PartialEq)]
struct Call {
    params: Value,
    expect: Option<String>,
}

/// The call for each listed method: its fixture, `{}` when it has no required params, or a
/// "no fixture" gap naming what it requires.
fn walk_plan(listed: &[Value], fixtures: &Value) -> Vec<(String, Result<Call, String>)> {
    listed
        .iter()
        .filter_map(|m| m["name"].as_str().map(|name| (name, m)))
        .map(|(name, m)| {
            let plan = if let Some(f) = fixtures["methods"].get(name) {
                Ok(Call {
                    params: f.get("params").cloned().unwrap_or_else(|| serde_json::json!({})),
                    expect: f["expect"].as_str().map(str::to_owned),
                })
            } else {
                let required: Vec<&str> = m["inputSchema"]["required"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                if required.is_empty() {
                    Ok(Call { params: serde_json::json!({}), expect: None })
                } else {
                    Err(format!("no fixture; requires {}", required.join(", ")))
                }
            };
            (name.to_owned(), plan)
        })
        .collect()
}

/// A front's answer (the result, or an error code and message) judged against the call.
fn judge(answer: Result<Value, (String, String)>, expect: Option<&str>) -> Outcome {
    match (answer, expect) {
        (Ok(_), None) => Outcome::Pass,
        (Ok(_), Some(code)) => Outcome::Fail(format!("expected error `{code}`, got a result")),
        (Err((code, _)), Some(want)) if code == want => Outcome::Pass,
        (Err((code, message)), _) => Outcome::Fail(format!("{code}: {message}")),
    }
}

/// Outcomes that aren't passes and aren't in the baseline, then baseline keys that now pass or
/// were never walked.
fn against_baseline(outcomes: &[(String, Outcome)], known: &serde_json::Map<String, Value>) -> (Vec<String>, Vec<String>) {
    let regressions = outcomes
        .iter()
        .filter(|(key, o)| *o != Outcome::Pass && !known.contains_key(key))
        .map(|(key, o)| format!("{key}: {} {}", o.label().0, o.label().1))
        .collect();
    let mut stale: Vec<String> =
        known.keys().filter(|k| outcomes.iter().find(|(key, _)| key == *k).is_none_or(|(_, o)| *o == Outcome::Pass)).cloned().collect();
    stale.sort();
    (regressions, stale)
}

fn walk_key(method: &str, front: &str) -> String {
    format!("{method} via {front}")
}

/// An `ApiError` envelope's code and message.
fn envelope(body: &str) -> (String, String) {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    match v["error"]["code"].as_str() {
        Some(code) => (code.to_owned(), v["error"]["message"].as_str().unwrap_or_default().to_owned()),
        None => ("unparsed".to_owned(), body.to_owned()),
    }
}

/// "code: message", as the MCP and CLI fronts print an `ApiError`.
fn code_message(text: &str) -> (String, String) {
    match text.split_once(": ") {
        Some((code, message)) => (code.to_owned(), message.to_owned()),
        None => ("unparsed".to_owned(), text.to_owned()),
    }
}

async fn walk_http(srv: &Server, calls: &[(String, Call)]) -> Vec<Result<Value, (String, String)>> {
    let h1 = client(ClientOptions::default());
    let mut out = Vec::new();
    for (name, call) in calls {
        out.push(match h1.post_json::<_, Value>(&srv.url("http", &format!("/api/call/{name}")), &call.params).await {
            Ok(v) => Ok(v),
            Err(reseetz_client::Error::Status { body, .. }) => Err(envelope(&body)),
            Err(e) => Err(("transport".to_owned(), e.to_string())),
        });
    }
    out
}

/// One `reseetz mcp` session: `tools/list` must match `listed`, then one `tools/call` per call.
fn walk_mcp(listed: &[&str], calls: &[(String, Call)]) -> Vec<Result<Value, (String, String)>> {
    use std::io::Write as _;
    let mut lines = vec![
        serde_json::json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "table-walk", "version": "0"}}}),
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    ];
    for (i, (name, call)) in calls.iter().enumerate() {
        lines.push(
            serde_json::json!({"jsonrpc": "2.0", "id": i + 2, "method": "tools/call", "params": {"name": name, "arguments": call.params}}),
        );
    }
    let input: String = lines.iter().map(|l| format!("{l}\n")).collect();
    let mut child = reseetz_testkit::spawn_group(
        std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"))
            .arg("mcp")
            .env_remove("DATABASE_URL")
            .env_remove("VALKEY_URL")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    )
    .expect("spawn reseetz mcp");
    child.child().stdin.take().expect("stdin").write_all(input.as_bytes()).expect("write");
    let out = child.wait_with_output().expect("reseetz mcp exits at EOF");
    assert!(out.status.success(), "rb mcp: {}", String::from_utf8_lossy(&out.stderr));
    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let reply = |id: usize| replies.iter().find(|r| r["id"] == id);
    let tools: Vec<&str> =
        reply(1).and_then(|r| r["result"]["tools"].as_array()).into_iter().flatten().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(tools, listed, "rb mcp's tools/list is the table /api/methods lists");
    (0..calls.len())
        .map(|i| match reply(i + 2) {
            None => Err(("no_reply".to_owned(), "rb mcp sent no reply".to_owned())),
            Some(r) if r.get("error").is_some() => Err(("rpc".to_owned(), r["error"]["message"].to_string())),
            Some(r) => {
                let text = r["result"]["content"][0]["text"].as_str().unwrap_or_default();
                if r["result"]["isError"] == true {
                    Err(code_message(text))
                } else {
                    serde_json::from_str(text).map_err(|e| ("unparsed".to_owned(), e.to_string()))
                }
            }
        })
        .collect()
}

/// In-process `reseetz call <name> --json <params>`, one process per call.
fn walk_cli(calls: &[(String, Call)]) -> Vec<Result<Value, (String, String)>> {
    calls
        .iter()
        .map(|(name, call)| {
            let out = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"))
                .args(["call", name, "--json", &call.params.to_string()])
                .env_remove("DATABASE_URL")
                .env_remove("VALKEY_URL")
                .env_remove("RESEETZ_URL")
                .output()
                .expect("run reseetz call");
            if out.status.success() {
                serde_json::from_slice(&out.stdout).map_err(|e| ("unparsed".to_owned(), e.to_string()))
            } else {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let line = stderr.lines().find_map(|l| l.strip_prefix("Error: ")).unwrap_or(stderr.trim());
                Err(code_message(line))
            }
        })
        .collect()
}

fn write_walk_report(outcomes: &[(String, Outcome)], regressions: &[String], stale: &[String]) -> std::path::PathBuf {
    let rev = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(repo_root())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or_else(|| "unknown".to_owned(), |o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("table-walk").join(rev);
    std::fs::create_dir_all(&dir).expect("report dir");
    let rows: Vec<Value> =
        outcomes.iter().map(|(key, o)| serde_json::json!({"call": key, "outcome": o.label().0, "detail": o.label().1})).collect();
    let json = serde_json::json!({"outcomes": rows, "regressions": regressions, "staleBaseline": stale});
    std::fs::write(dir.join("report.json"), serde_json::to_string_pretty(&json).expect("json")).expect("report.json");
    let count = |l: &str| outcomes.iter().filter(|(_, o)| o.label().0 == l).count();
    let mut md = format!(
        "# Table walk\n\n{} pass, {} fail, {} skip; {} regressions, {} stale baseline entries.\n\n| Call | Outcome | Detail |\n|---|---|---|\n",
        count("pass"),
        count("fail"),
        count("skip"),
        regressions.len(),
        stale.len()
    );
    for (key, o) in outcomes {
        md.push_str(&format!("| {key} | {} | {} |\n", o.label().0, o.label().1.replace('|', "\\|")));
    }
    std::fs::write(dir.join("report.md"), md).expect("report.md");
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn table_walk_calls_every_method_through_every_front() {
    let fixtures: Value = serde_json::from_str(&repo_file("apps/reseetz/tests/table-walk/fixtures.json")).expect("fixtures.json");
    let baseline: Value = serde_json::from_str(&repo_file("apps/reseetz/tests/table-walk/baseline.json")).expect("baseline.json");
    let known = baseline["known"].as_object().cloned().unwrap_or_default();

    let srv = Server::start(None).await;
    let listed: Vec<Value> = client(ClientOptions::default()).get_json(&srv.url("http", "/api/methods")).await.expect("methods");
    let names: Vec<&str> = listed.iter().filter_map(|m| m["name"].as_str()).collect();
    if let Some(methods) = fixtures["methods"].as_object() {
        let unknown: Vec<&String> = methods.keys().filter(|k| !names.contains(&k.as_str())).collect();
        assert!(unknown.is_empty(), "fixtures for methods the table doesn't list: {unknown:?}");
    }

    let plan = walk_plan(&listed, &fixtures);
    let calls: Vec<(String, Call)> = plan.iter().filter_map(|(n, p)| p.clone().ok().map(|c| (n.clone(), c))).collect();
    let http = walk_http(&srv, &calls).await;
    srv.shutdown().await;
    let mcp = tokio::task::spawn_blocking({
        let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
        let calls = calls.clone();
        move || walk_mcp(&names.iter().map(String::as_str).collect::<Vec<_>>(), &calls)
    })
    .await
    .expect("mcp walk");
    let cli = tokio::task::spawn_blocking({
        let calls = calls.clone();
        move || walk_cli(&calls)
    })
    .await
    .expect("cli walk");

    let mut answers = [http, mcp, cli].map(Vec::into_iter);
    let mut outcomes = Vec::new();
    for (name, p) in &plan {
        for (front, answers) in FRONTS.iter().zip(answers.iter_mut()) {
            let outcome = match p {
                Ok(call) => judge(answers.next().expect("one answer per call"), call.expect.as_deref()),
                Err(gap) => Outcome::Skip(gap.clone()),
            };
            outcomes.push((walk_key(name, front), outcome));
        }
    }
    let (regressions, stale) = against_baseline(&outcomes, &known);
    let dir = write_walk_report(&outcomes, &regressions, &stale);
    assert_eq!(outcomes.len(), names.len() * FRONTS.len());
    assert!(
        regressions.is_empty(),
        "table walk regressions (add a fixture, fix the method, or baseline it with a reason; report in {}):\n{}",
        dir.display(),
        regressions.join("\n")
    );
    assert!(stale.is_empty(), "baseline entries that pass or no longer exist; remove them: {stale:?}");
}

/// The walk's own logic, without a server: a new method needing params with no fixture is a gap
/// and so a regression, an expected error is a pass, a baselined failure isn't a regression, and
/// a baseline entry that passes is stale.
#[test]
fn table_walk_reports_gaps_expected_errors_and_stale_baseline_entries() {
    let listed = vec![
        serde_json::json!({"name": "a.list", "inputSchema": {"required": []}}),
        serde_json::json!({"name": "a.new", "inputSchema": {"required": ["id", "kind"]}}),
        serde_json::json!({"name": "a.verify", "inputSchema": {"required": ["token"]}}),
    ];
    let fixtures = serde_json::json!({"methods": {"a.verify": {"params": {"token": "t"}, "expect": "unauthorized"}}});
    let plan = walk_plan(&listed, &fixtures);
    assert_eq!(plan[0], ("a.list".into(), Ok(Call { params: serde_json::json!({}), expect: None })));
    assert_eq!(plan[1], ("a.new".into(), Err("no fixture; requires id, kind".into())));
    assert_eq!(plan[2].1.as_ref().map(|c| c.expect.as_deref()), Ok(Some("unauthorized")));

    let err = |c: &str| Err((c.to_owned(), "m".to_owned()));
    assert_eq!(judge(Ok(Value::Null), None), Outcome::Pass);
    assert_eq!(judge(err("unauthorized"), Some("unauthorized")), Outcome::Pass);
    assert_eq!(judge(Ok(Value::Null), Some("unauthorized")), Outcome::Fail("expected error `unauthorized`, got a result".into()));
    assert_eq!(judge(err("internal"), None), Outcome::Fail("internal: m".into()));

    let outcomes = vec![
        (walk_key("a.list", "http"), Outcome::Pass),
        (walk_key("a.list", "cli"), Outcome::Fail("internal: m".into())),
        (walk_key("a.new", "http"), Outcome::Skip("no fixture; requires id, kind".into())),
        (walk_key("a.verify", "mcp"), Outcome::Pass),
    ];
    let known: serde_json::Map<String, Value> = serde_json::from_value(serde_json::json!({
        "a.list via cli": "known: no store in-process",
        "a.verify via mcp": "fixed since",
        "a.gone via http": "method removed",
    }))
    .expect("known");
    let (regressions, stale) = against_baseline(&outcomes, &known);
    assert_eq!(regressions, ["a.new via http: skip no fixture; requires id, kind"]);
    assert_eq!(stale, ["a.gone via http", "a.verify via mcp"]);
    assert_eq!(envelope(r#"{"error":{"code":"bad_request","message":"x"}}"#), ("bad_request".into(), "x".into()));
    assert_eq!(code_message("missing_param: missing parameter `name`").0, "missing_param");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_negotiates_h2_by_alpn_and_falls_back_to_h1() {
    let (server_tls, client_tls) = tls_pair();
    let srv = Server::start(Some(server_tls)).await;
    // The server listens on 127.0.0.1 only: `localhost` can resolve to ::1 first, where another
    // program may hold the same port number (#199).
    let url = srv.url("https", "/api/info");

    let auto = client(ClientOptions { tls: client_tls.clone(), ..Default::default() });
    let info: Value = auto.get_json(&url).await.expect("h2");
    assert_eq!(info["httpVersion"], "HTTP/2.0");

    let h1 = client(ClientOptions { tls: client_tls.clone(), http1_only: true, ..Default::default() });
    let info: Value = h1.get_json(&url).await.expect("h1");
    assert_eq!(info["httpVersion"], "HTTP/1.1");

    // Untrusted cert is refused; --insecure accepts it.
    let strict = client(ClientOptions::default());
    assert!(strict.get(&url).await.is_err());
    let insecure = client(ClientOptions {
        tls: reseetz_tls::ClientOptions { trust: reseetz_tls::Trust::Insecure, ..Default::default() },
        ..Default::default()
    });
    assert_eq!(insecure.get(&url).await.expect("insecure").status, 200);

    // Tokens over TLS.
    let tok: Value =
        auto.post_json(&srv.url("https", "/api/token"), &serde_json::json!({"sub": "ada", "ttlSecs": 60})).await.expect("token");
    let bearer = format!("Bearer {}", tok["token"].as_str().expect("token str"));
    let me = auto
        .send(
            http::Method::GET,
            &srv.url("https", "/api/me"),
            &[(http::header::AUTHORIZATION, http::HeaderValue::from_str(&bearer).expect("hv"))],
            None,
        )
        .await
        .expect("me");
    assert_eq!(me.status, 200);
    assert_eq!(me.json::<Value>().expect("json")["sub"], "ada");
    let anon = auto.get(&srv.url("https", "/api/me")).await.expect("anon");
    assert_eq!(anon.status, 401);

    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fallback_router_serves_unmatched_paths_but_api_keeps_json_404s() {
    // A stand-in for an app mounted behind the API (a single-page UI, say).
    let state = AppState::new(Config::default());
    let spa = axum::Router::new().fallback(|| async { ([(http::header::CONTENT_TYPE, "text/html")], "<html>spa</html>") });
    let app = reseetz_server::router_with_fallback(state, spa);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (stop, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(reseetz_server::serve(listener, app, ServeOptions::default(), async {
        let _ = rx.await;
    }));
    let c = client(ClientOptions::default());

    for path in ["/", "/users", "/admin/traffic?x=1"] {
        let r = c.get(&format!("http://{addr}{path}")).await.expect("spa");
        assert_eq!((r.status.as_u16(), &r.body[..]), (200, &b"<html>spa</html>"[..]), "{path}");
        // The server's layers wrap the fallback too.
        assert!(r.headers.contains_key("x-request-id"), "{path}");
        assert_eq!(r.headers.get("x-frame-options").map(http::HeaderValue::as_bytes), Some(&b"DENY"[..]));
    }
    for path in ["/api/nope", "/api/users/1/missing"] {
        let r = c.get(&format!("http://{addr}{path}")).await.expect("api 404");
        assert_eq!(r.status, 404, "{path}");
        let v: Value = serde_json::from_slice(&r.body).expect("json envelope");
        assert_eq!(v["error"]["code"], "not_found", "{path}");
    }
    let r = c.get(&format!("http://{addr}/healthz")).await.expect("healthz");
    assert_eq!(r.status, 200);
    let info: Value = c.get_json(&format!("http://{addr}/api/info")).await.expect("info");
    assert_eq!(info["httpVersion"], "HTTP/1.1");

    let _ = stop.send(());
    let _ = task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn websocket_echo_over_ws_and_wss() {
    let srv = Server::start(None).await;
    let mut ws = reseetz_client::ws::connect(&srv.url("ws", "/ws"), reseetz_tls::ClientOptions::default()).await.expect("ws");
    let (reply, _) = reseetz_client::ws::round_trip(&mut ws, "hello").await.expect("echo");
    assert_eq!(reply, "hello");
    let _ = ws.close(None).await;
    srv.shutdown().await;

    let (server_tls, client_tls) = tls_pair();
    let srv = Server::start(Some(server_tls)).await;
    let mut wss = reseetz_client::ws::connect(&format!("wss://localhost:{}/ws", srv.addr.port()), client_tls).await.expect("wss");
    for msg in ["one", "two", "three"] {
        assert_eq!(reseetz_client::ws::round_trip(&mut wss, msg).await.expect("echo").0, msg);
    }
    let _ = wss.close(None).await;
    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn loadgen_against_a_live_server() {
    let srv = Server::start(None).await;
    for (name, opts) in [("h1", ClientOptions::default()), ("h2c", ClientOptions { h2c: true, ..Default::default() })] {
        let target = reseetz_client::loadgen::HttpTarget { client: client(opts), url: srv.url("http", "/healthz") };
        let run = reseetz_client::loadgen::start(
            Arc::new(target),
            reseetz_client::loadgen::Config { concurrency: 8, duration: Duration::from_secs(10), max_requests: Some(400) },
        );
        let snap = tokio::time::timeout(Duration::from_secs(10), run.wait()).await.expect("finishes");
        assert_eq!(snap.total, 400, "{name}");
        assert_eq!(snap.statuses.get(&200), Some(&400), "{name}: {snap:?}");
        assert_eq!(snap.errors, 0, "{name}");
    }
    srv.shutdown().await;
}

/// Runs the `reseetz` binary off the async runtime so the in-process server keeps serving.
async fn reseetz_cli(args: Vec<String>) -> std::process::Output {
    tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"))
            .args(&args)
            .env_remove("DATABASE_URL")
            .env_remove("VALKEY_URL")
            .env_remove("RESEETZ_URL")
            .output()
            .expect("run reseetz")
    })
    .await
    .expect("join")
}

fn stdout_ok(out: &std::process::Output, what: &str) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{what}: {:?}\nstdout: {stdout}\nstderr: {}", out.status, String::from_utf8_lossy(&out.stderr));
    stdout
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admin_commands_against_a_live_server() {
    let srv = Server::start(None).await;
    let h1 = client(ClientOptions::default());
    // 5 seeded + 100 created: `reseetz admin users` has to follow the cursor past one 100-row page.
    for i in 0..100 {
        let _: User =
            h1.post_json(&srv.url("http", "/api/users"), &serde_json::json!({"name": format!("user-{i}")})).await.expect("create");
    }
    let url = srv.url("http", "");
    let admin = |rest: &[&str]| {
        let mut args: Vec<String> = ["admin", "--url", &url].map(String::from).to_vec();
        args.extend(rest.iter().map(ToString::to_string));
        reseetz_cli(args)
    };

    let users: Vec<Value> = serde_json::from_str(&stdout_ok(&admin(&["users", "--json"]).await, "users --json")).expect("users json");
    assert_eq!(users.len(), 105);
    assert_eq!(users.last().map(|u| u["name"].clone()), Some(Value::from("user-99")));
    let table = stdout_ok(&admin(&["users"]).await, "users");
    assert!(table.starts_with("      ID  NAME\n"), "{table}");
    assert!(table.ends_with("105 users\n"), "{table}");

    let probes: Vec<Value> = serde_json::from_str(&stdout_ok(&admin(&["health", "--json"]).await, "health --json")).expect("health json");
    assert!(!probes.is_empty() && probes.iter().all(|p| p["healthy"] == true), "{probes:?}");
    let health = stdout_ok(&admin(&["health"]).await, "health");
    assert!(health.lines().all(|l| l.starts_with("ok  ")), "{health}");

    let traffic: Vec<Value> =
        serde_json::from_str(&stdout_ok(&admin(&["traffic", "--json"]).await, "traffic --json")).expect("traffic json");
    let posts = traffic.iter().find(|t| t["path"] == "/api/users" && t["method"] == "POST").expect("POST /api/users row");
    assert_eq!(posts["count"], 100);
    let table = stdout_ok(&admin(&["traffic"]).await, "traffic");
    assert!(table.lines().next().is_some_and(|h| h.starts_with("METHOD")), "{table}");
    assert!(table.lines().any(|l| l.starts_with("POST") && l.contains("/api/users")), "{table}");

    let status = stdout_ok(&admin(&["status"]).await, "status");
    assert!(status.contains("liveness   200") && status.contains("readiness  200"), "{status}");
    assert!(status.contains("protocol   HTTP/1.1"), "{status}");

    // Readiness flips while the server drains.
    srv.state.set_shutting_down();
    let status = stdout_ok(&admin(&["status"]).await, "status while draining");
    assert!(status.contains("readiness  503"), "{status}");
    srv.shutdown().await;

    let down = admin(&["status"]).await;
    assert!(!down.status.success(), "no server: status fails");
}

/// `reseetz migrate --fake` needs no database: the CI smoke for the migrate command.
#[tokio::test]
async fn migrate_fake_runs_without_a_database() {
    let migrate = |rest: &[&str]| reseetz_cli(["migrate", "--fake"].iter().chain(rest).map(ToString::to_string).collect());
    let embedded = reseetz_db::migrate::MIGRATIONS;
    let last = embedded.last().expect("migrations").version;

    let list = stdout_ok(&migrate(&["list"]).await, "list");
    assert_eq!(list.lines().count(), embedded.len(), "{list}");
    let status = stdout_ok(&migrate(&["status"]).await, "status");
    assert!(status.contains(&format!("version: none  dirty: false  pending: {}", embedded.len())), "{status}");
    let up = stdout_ok(&migrate(&["up"]).await, "up");
    assert!(up.contains(&format!("version: {last}  dirty: false  pending: 0")), "{up}");
    let one = stdout_ok(&migrate(&["up-one"]).await, "up-one");
    assert!(one.contains("version: 1  dirty: false"), "{one}");
    let forced = stdout_ok(&migrate(&["force", "none"]).await, "force none");
    assert!(forced.contains("forced to None"), "{forced}");

    let bad = migrate(&["force", "abc"]).await;
    assert!(!bad.status.success(), "a non-numeric version is rejected");
}

// ---------------------------------------------------------------------------------------------
// Data layer. Tests named `*_on_test_backend` run on the in-memory fakes by default and, when
// `RESEETZ_TEST_DATABASE_URL` is set (feature `postgres`), on a throwaway database of their own
// (`reseetz_db::testdb`); CI's `integration` job runs them on every supported Postgres major. A test
// that passes on the fake but fails on Postgres is a bug in the test, the code or the fake.
// The remaining Postgres/Valkey tests skip unless their `RESEETZ_TEST_*` variable is set.
// ---------------------------------------------------------------------------------------------

#[cfg(any(feature = "postgres", feature = "valkey"))]
fn test_env(var: &str) -> Option<String> {
    let v = std::env::var(var).ok().filter(|v| !v.is_empty());
    if v.is_none() {
        eprintln!("skipping: {var} is not set");
    }
    v
}

#[cfg(feature = "postgres")]
type TestDb = reseetz_db::testdb::TestDatabase;
#[cfg(not(feature = "postgres"))]
type TestDb = std::convert::Infallible;

/// A fresh database when `RESEETZ_TEST_DATABASE_URL` is set, else `None` (use the fakes).
#[cfg(feature = "postgres")]
async fn test_database() -> Option<TestDb> {
    let base = reseetz_db::testdb::url_from_env()?;
    Some(TestDb::create(&base).await.expect("create test database"))
}

#[cfg(not(feature = "postgres"))]
#[expect(clippy::unused_async, reason = "the same signature as the `postgres` build's, which awaits")]
async fn test_database() -> Option<TestDb> {
    if reseetz_db::testdb::url_from_env().is_some() {
        eprintln!("{} is set but feature `postgres` is off: running on the fakes", reseetz_db::testdb::ENV);
    }
    None
}

fn test_migrator(db: Option<&TestDb>) -> Box<dyn reseetz_db::migrate::Migrator> {
    match db {
        None => Box::new(reseetz_db::migrate::FakeMigrator::new(reseetz_db::migrate::MIGRATIONS)),
        #[cfg(feature = "postgres")]
        Some(db) => Box::new(reseetz_db::pg::PgMigrator::new(reseetz_db::pg::pool(db.url(), 4).expect("pool"))),
        #[cfg(not(feature = "postgres"))]
        Some(never) => match *never {},
    }
}

/// Migrations up → down → up, from an empty database.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migrations_round_trip_on_test_backend() {
    use reseetz_db::migrate::MIGRATIONS;

    let db = test_database().await;
    let m = test_migrator(db.as_ref());
    // Only a real database has tables to look at; the fake tracks versions alone.
    #[cfg(feature = "postgres")]
    let pool = db.as_ref().map(|db| reseetz_db::pg::pool(db.url(), 1).expect("pool"));
    let users_table = async |expected: bool| {
        #[cfg(feature = "postgres")]
        if let Some(pool) = &pool {
            let c = pool.get().await.expect("conn");
            let row = c.query_one("SELECT to_regclass('users') IS NOT NULL", &[]).await.expect("to_regclass");
            assert_eq!(row.get::<_, bool>(0), expected, "users table exists");
        }
        let _ = expected;
    };
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    let last = versions.last().copied();

    assert_eq!(m.status().await.map(|s| (s.current, s.dirty)), Ok((None, false)), "starts empty");
    assert_eq!(m.up_all().await, Ok(versions.clone()));
    let st = m.status().await.expect("status");
    assert_eq!((st.current, st.dirty, st.pending()), (last, false, vec![]));
    assert_eq!(m.up_one().await, Ok(None), "nothing left to apply");
    users_table(true).await;

    let mut downs = Vec::new();
    while let Some(v) = m.down_one().await.expect("down") {
        downs.push(v);
    }
    let expected: Vec<i64> = versions.iter().rev().skip(1).copied().collect();
    assert_eq!(downs, expected, "each down reports the version that becomes current");
    assert_eq!(m.status().await.map(|s| (s.current, s.dirty)), Ok((None, false)));
    users_table(false).await;

    assert_eq!(m.up_one().await, Ok(versions.first().copied()));
    assert_eq!(m.up_all().await, Ok(versions[1..].to_vec()));
}

/// The `UserStore` contract: `MemoryStore` by default, `PgUserStore` on a migrated database.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_store_on_test_backend() {
    use reseetz_server::{MemoryStore, NewUser, UserStore};

    let db = test_database().await;
    let store: Arc<dyn UserStore> = match &db {
        None => Arc::new(MemoryStore::default()),
        #[cfg(feature = "postgres")]
        Some(db) => {
            test_migrator(Some(db)).up_all().await.expect("migrate");
            Arc::new(reseetz_server::PgUserStore(reseetz_db::pg::pool(db.url(), 4).expect("pool")))
        }
        #[cfg(not(feature = "postgres"))]
        Some(never) => match *never {},
    };

    store.ping().await.expect("ping");
    assert_eq!(store.list(None, 10).await.expect("list empty"), vec![]);
    let ada = store.create(NewUser { name: "ada".into() }).await.expect("create");
    let grace = store.create(NewUser { name: "grace".into() }).await.expect("create");
    assert_eq!((ada.name.as_str(), grace.name.as_str()), ("ada", "grace"));
    assert!(grace.id > ada.id, "ids ascend");
    assert_eq!(store.list(None, 10).await.expect("list"), vec![ada.clone(), grace.clone()]);
    assert_eq!(store.list(Some(ada.id), 10).await.expect("list after"), vec![grace.clone()]);
    assert_eq!(store.list(None, 1).await.expect("list limit"), vec![ada]);
    assert_eq!(store.list(Some(grace.id), 10).await.expect("list past end"), vec![]);
}

/// TLS to Postgres: `RESEETZ_TEST_DATABASE_TLS_URL` (`sslmode=require`) to a server whose self-signed
/// certificate is in `RESEETZ_PG_CA`. The connection must be encrypted, and must fail without that CA.
#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_over_tls_trusts_rb_pg_ca_only() {
    let Some(url) = test_env("RESEETZ_TEST_DATABASE_TLS_URL") else { return };
    assert!(std::env::var_os("RESEETZ_PG_CA").is_some(), "RESEETZ_TEST_DATABASE_TLS_URL needs RESEETZ_PG_CA");

    let pool = reseetz_db::pg::pool(&url, 1).expect("pool");
    let c = pool.get().await.expect("connect over TLS");
    let row = c.query_one("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()", &[]).await.expect("pg_stat_ssl");
    assert!(row.get::<_, bool>(0), "connection is encrypted");

    let cfg: reseetz_db::pg::tokio_postgres::Config = url.parse().expect("url");
    let webpki_only = reseetz_tls::client_config(reseetz_tls::ClientOptions {
        trust: reseetz_tls::Trust::WebPki,
        alpn: vec![b"postgresql".to_vec()],
        identity: None,
    })
    .expect("client config");
    let r = cfg.connect(reseetz_db::pg::MakeRustls::new(webpki_only)).await;
    assert!(r.is_err(), "a self-signed server certificate is rejected without RESEETZ_PG_CA");
}

/// `PgStore` against the same `Store` contract suite `MemStore` runs in-module (claims under
/// contention, uniqueness, retries, rescue, periodic exactly-once, clean, LISTEN wakeups), plus
/// transactional enqueue, on a database of its own.
#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_job_store_meets_the_store_contract() {
    use reseetz_core::cache::BoxFut;
    use reseetz_db::migrate::Migrator;
    use reseetz_jobs::conformance::{Harness, run_all};
    use reseetz_jobs::{NewJob, PgStore, PingArgs, Store};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Pg {
        pool: reseetz_db::pg::Pool,
        store: Arc<dyn Store>,
    }
    impl Harness for Pg {
        fn fresh(&self) -> BoxFut<'_, Arc<dyn Store>> {
            Box::pin(async {
                let c = self.pool.get().await.expect("conn");
                c.batch_execute("TRUNCATE reseetz_job, reseetz_periodic").await.expect("truncate");
                self.store.clone()
            })
        }
        fn now(&self) -> SystemTime {
            UNIX_EPOCH + reseetz_core::clock::Clock::unix(&reseetz_core::clock::System)
        }
        // Moving every stored time back is moving the database's clock forward.
        fn advance(&self, d: Duration) -> BoxFut<'_, ()> {
            Box::pin(async move {
                let c = self.pool.get().await.expect("conn");
                let back = d.as_secs_f64();
                c.execute(
                    "UPDATE reseetz_job SET scheduled_at = scheduled_at - make_interval(secs => $1),
                         attempted_at = attempted_at - make_interval(secs => $1),
                         finalized_at = finalized_at - make_interval(secs => $1),
                         created_at = created_at - make_interval(secs => $1)",
                    &[&back],
                )
                .await
                .expect("shift jobs");
                c.execute("UPDATE reseetz_periodic SET next_run_at = next_run_at - make_interval(secs => $1)", &[&back])
                    .await
                    .expect("shift periodic");
            })
        }
    }

    let Some(db) = test_database().await else {
        eprintln!("skipping: {} is not set (MemStore runs the same suite in reseetz-jobs)", reseetz_db::testdb::ENV);
        return;
    };
    let url = db.url().to_string();
    let pool = reseetz_db::pg::pool(&url, 16).expect("pool");
    reseetz_db::pg::PgMigrator::new(pool.clone()).up_all().await.expect("migrate");

    let store: Arc<dyn Store> = Arc::new(PgStore::new(pool.clone(), Some(&url)).await.expect("store with LISTEN"));
    let h = Pg { pool: pool.clone(), store: store.clone() };
    run_all(&h).await;

    // insert_in: the job (and its wakeup) exist only if the caller's transaction commits.
    h.fresh().await;
    let job = || NewJob::from_args(&PingArgs { message: "tx".into() }, h.now()).expect("job");
    let mut c = pool.get().await.expect("conn");
    let tx = c.transaction().await.expect("begin");
    assert!(PgStore::insert_in(&*tx, &job()).await.expect("insert_in").is_some());
    tx.rollback().await.expect("rollback");
    assert_eq!(store.counts().await.expect("counts").available, 0, "rolled back: no job");
    let tx = c.transaction().await.expect("begin");
    let id = PgStore::insert_in(&*tx, &job()).await.expect("insert_in");
    tx.commit().await.expect("commit");
    assert!(id.is_some());
    assert_eq!(store.counts().await.expect("counts").available, 1, "committed: one job");
    drop(c);
}

#[cfg(feature = "valkey")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn valkey_cache_get_set_incr() {
    use reseetz_core::cache::Cache;

    let Some(url) = test_env("RESEETZ_TEST_VALKEY_URL") else { return };
    let cache = reseetz_db::valkey::ValkeyCache::connect(&url).await.expect("connect");
    cache.ping().await.expect("ping");
    // Per-process keys: reruns against the same server don't see each other's values.
    let key = |name: &str| format!("reseetz-e2e:{}:{name}", std::process::id());

    assert_eq!(cache.get(&key("missing")).await, Ok(None));
    cache.set(&key("plain"), "v1".into(), None).await.expect("set");
    assert_eq!(cache.get(&key("plain")).await, Ok(Some("v1".into())));
    cache.set(&key("plain"), "v2".into(), None).await.expect("overwrite");
    assert_eq!(cache.get(&key("plain")).await, Ok(Some("v2".into())));
    cache.set(&key("ttl"), "x".into(), Some(Duration::from_secs(60))).await.expect("set with ttl");
    assert_eq!(cache.get(&key("ttl")).await, Ok(Some("x".into())));
    assert_eq!(cache.incr(&key("gen")).await, Ok(1));
    assert_eq!(cache.incr(&key("gen")).await, Ok(2));
    assert_eq!(cache.get(&key("gen")).await, Ok(Some("2".into())));
}

// docs/benchmarks.md is the one source of published numbers (AGENTS.md, "Benchmarks and public
// docs"): every measured row is dated, names a known machine and a command, and the README only
// quotes rows that exist.
fn repo_file(path: &str) -> String {
    let full = repo_root().join(path);
    std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("{}: {e}", full.display()))
}

/// The checkout this test runs in, read at run time. A path baked in with `env!` names the
/// checkout that compiled the binary, which a reused or seeded worktree can leave stale
/// (docs/development.md, "Working in several worktrees").
fn repo_root() -> std::path::PathBuf {
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    // Absolute: Bazel sets a path relative to the test's directory, and the release tests change it.
    std::path::absolute(&manifest).expect("an absolute manifest dir").join("../..")
}

fn rust_sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name != "target" && name != "node_modules" {
                rust_sources(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") && name != "build.rs" {
            out.push(path);
        }
    }
}

// strip:bazel begin
/// The Bazel build (docs/bazel.md) names every crate and the toolchain a second time.
#[test]
fn bazel_names_every_crate_and_the_pinned_toolchain() {
    let module = repo_file("MODULE.bazel");
    let root = repo_file("BUILD.bazel");
    let mut crates = vec!["apps/reseetz".to_string()];
    for entry in std::fs::read_dir(repo_root().join("crates")).expect("read crates/").flatten() {
        if entry.path().join("Cargo.toml").is_file() {
            crates.push(format!("crates/{}", entry.file_name().to_string_lossy()));
        }
    }
    for krate in crates {
        assert!(module.contains(&format!("\"//{krate}:Cargo.toml\"")), "MODULE.bazel: no manifest for {krate}");
        assert!(root.contains(&format!("\"//{krate}:repo_files\"")), "BUILD.bazel: no repo_files for {krate}");
    }
    let toolchain = repo_file("rust-toolchain.toml");
    let channel = toolchain.lines().find(|l| l.starts_with("channel")).and_then(|l| l.split('"').nth(1)).expect("a channel");
    assert!(module.contains(&format!("versions = [\"{channel}\"]")), "MODULE.bazel: toolchain isn't {channel}");
}
// strip:bazel end

/// Lines in `source` (at `depth` directories below its crate root) whose `include_str!` or
/// `include_bytes!` path climbs out of the crate. `cargo package` leaves such files out, so the
/// crate can't be published (README "Releases → crates.io").
fn includes_outside_crate(source: &str, depth: usize) -> Vec<usize> {
    let mut hits = Vec::new();
    for (i, line) in source.lines().enumerate() {
        for mac in ["include_str!(", "include_bytes!("] {
            let Some(path) = line.split(mac).nth(1).and_then(|r| r.split('"').nth(1)) else { continue };
            let mut level = depth;
            for part in path.split('/') {
                match part {
                    ".." => {
                        let Some(up) = level.checked_sub(1) else {
                            hits.push(i + 1);
                            break;
                        };
                        level = up;
                    }
                    "" | "." => {}
                    _ => level += 1,
                }
            }
        }
    }
    hits
}

#[test]
fn no_crate_embeds_files_from_outside_its_directory() {
    let root = repo_root();
    let mut hits = Vec::new();
    let mut crates = 0;
    for group in ["apps", "crates"] {
        for entry in std::fs::read_dir(root.join(group)).expect("read crate dir").flatten() {
            let krate = entry.path();
            if !krate.join("Cargo.toml").is_file() {
                continue;
            }
            crates += 1;
            let mut files = Vec::new();
            rust_sources(&krate.join("src"), &mut files);
            for f in files {
                let depth = f.parent().and_then(|p| p.strip_prefix(&krate).ok()).map_or(0, |p| p.components().count());
                let src = std::fs::read_to_string(&f).unwrap_or_default();
                hits.extend(includes_outside_crate(&src, depth).into_iter().map(|n| format!("{}:{n}", f.display())));
            }
        }
    }
    assert!(crates > 5, "found only {crates} crates");
    assert!(hits.is_empty(), "embed files from inside the crate so it packages for crates.io: {hits:?}");
}

#[test]
fn include_outside_crate_is_found() {
    let src = "let a = include_str!(\"../sql/x.sql\");\nlet b = include_bytes!(concat!(\"../../../sql/\", $f));\n";
    assert_eq!(includes_outside_crate(src, 1), vec![2]);
    assert_eq!(includes_outside_crate(src, 0), vec![1, 2]);
    assert_eq!(includes_outside_crate("include_str!(concat!(\"../migrations/\", $file))", 1), Vec::<usize>::new());
}

/// `reseetz devup` drives the repo's `docker-compose.yml`; `reseetz devup env` must point at what it
/// publishes (same user, password, database and host ports).
#[test]
fn devup_env_matches_the_compose_file() {
    let compose = repo_file("docker-compose.yml");
    for service in ["postgres:", "valkey:", "otel-collector:", "api:"] {
        assert!(compose.contains(&format!("\n  {service}\n")), "compose file defines {service}");
    }
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz")).args(["devup", "env"]).output().expect("reseetz devup env");
    let env = String::from_utf8(out.stdout).expect("utf8");
    assert!(out.status.success());
    let mut checked = 0;
    for line in env.lines() {
        let (_, url) = line.split_once('=').expect("KEY=value");
        let (_, rest) = url.split_once("://").expect("scheme");
        let (auth, host) = rest.split_once('@').unwrap_or(("", rest));
        let port = host.split(['/', '?']).next().and_then(|h| h.rsplit_once(':')).map(|(_, p)| p).expect("port");
        assert!(compose.contains(&format!("\"127.0.0.1:{port}:{port}\"")), "{line}: compose publishes {port}");
        if let Some((user, pass)) = auth.split_once(':') {
            let db = host.split_once('/').and_then(|(_, d)| d.split('?').next()).expect("database");
            for want in [format!("POSTGRES_USER: {user}"), format!("POSTGRES_PASSWORD: {pass}"), format!("POSTGRES_DB: {db}")] {
                assert!(compose.contains(&want), "{line}: compose sets {want}");
            }
        }
        checked += 1;
    }
    assert_eq!(checked, 3, "{env}");
}

fn cells(line: &str) -> Option<Vec<&str>> {
    let inner = line.trim().strip_prefix('|')?.strip_suffix('|')?;
    Some(inner.split('|').map(str::trim).collect())
}

fn is_row_id(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_uppercase()) && s.len() > 1 && c.all(|d| d.is_ascii_digit())
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn slug(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

/// Row ids, the machine ids they may name, and the heading anchors of a benchmarks file.
fn benchmark_rows(doc: &str) -> (Vec<String>, Vec<String>) {
    let mut machines = Vec::new();
    let mut ids = Vec::new();
    let mut header: Option<Vec<String>> = None;
    for line in doc.lines() {
        let Some(row) = cells(line) else {
            header = None;
            continue;
        };
        let Some(h) = &header else {
            header = Some(row.iter().map(std::string::ToString::to_string).collect());
            continue;
        };
        if row.iter().all(|c| c.chars().all(|ch| ch == '-')) {
            continue;
        }
        if h[0] == "Id" {
            machines.push(row[0].to_string());
            continue;
        }
        assert_eq!(h[0], "Row", "unknown table: {line}");
        assert!(is_row_id(row[0]), "row id {:?}: {line}", row[0]);
        assert_eq!(row.len(), h.len(), "cell count: {line}");
        let col = |name: &str| row[h.iter().position(|c| c == name).unwrap_or_else(|| panic!("no {name} column: {line}"))];
        for name in ["Measure", "Value", "Runs (range)", "Command"] {
            if h.iter().any(|c| c == name) {
                assert!(!col(name).is_empty(), "{} has no {name}", row[0]);
            }
        }
        assert!(is_date(col("Date")), "{} date {:?}", row[0], col("Date"));
        assert!(machines.iter().any(|m| m == col("Machine")), "{} machine {:?} isn't in Machines", row[0], col("Machine"));
        assert!(!ids.contains(&row[0].to_string()), "duplicate row {}", row[0]);
        ids.push(row[0].to_string());
    }
    let anchors = doc.lines().filter_map(|l| l.strip_prefix("## ")).map(slug).collect();
    (ids, anchors)
}

/// Every `docs/benchmarks.md` link: the anchor must exist, and so must each row id in its text.
fn check_readme_links(readme: &str, ids: &[String], anchors: &[String]) -> usize {
    let mut links = 0;
    for (at, _) in readme.match_indices("](docs/benchmarks.md") {
        let text = &readme[readme[..at].rfind('[').expect("link text") + 1..at];
        let rest = &readme[at + "](docs/benchmarks.md".len()..];
        let target = &rest[..rest.find(')').expect("link end")];
        if let Some(anchor) = target.strip_prefix('#') {
            assert!(anchors.iter().any(|a| a == anchor), "README links #{anchor}, which docs/benchmarks.md lacks");
        }
        for id in text.split([',', ' ']).filter(|t| is_row_id(t)) {
            assert!(ids.iter().any(|r| r == id), "README cites row {id}, which docs/benchmarks.md lacks");
        }
        links += 1;
    }
    links
}

#[test]
fn benchmarks_doc_rows_are_complete_and_readme_quotes_only_its_rows() {
    let (ids, anchors) = benchmark_rows(&repo_file("docs/benchmarks.md"));
    let readme = repo_file("README.md");
    assert!(check_readme_links(&readme, &ids, &anchors) > 0, "README links no benchmark row");
    // "~170 MB" is an estimate: published numbers are measured, and quoted from a row.
    assert!(!readme.contains('~'), "README has an approximate number; measure it into docs/benchmarks.md");
}

#[test]
#[should_panic(expected = "machine")]
fn benchmark_rows_need_a_known_machine() {
    benchmark_rows(
        "| Id | Machine |\n| --- | --- |\n| `a` | x |\n\n| Row | Measure | Value | Date | Machine | Command |\n| --- | --- | --- | --- | --- | --- |\n| B1 | m | 1 s | 2026-12-10 | `b` | c |\n",
    );
}

#[test]
#[should_panic(expected = "date")]
fn benchmark_rows_need_a_date() {
    benchmark_rows(
        "| Row | Measure | Value | Date | Machine | Command |\n| --- | --- | --- | --- | --- | --- |\n| B1 | m | 1 s | recently | `a` | c |\n",
    );
}

#[test]
#[should_panic(expected = "cites row B9")]
fn readme_cannot_cite_a_missing_row() {
    check_readme_links("fast ([B9](docs/benchmarks.md#build-loop))", &["B1".into()], &["build-loop".into()]);
}

#[test]
#[should_panic(expected = "#sizes")]
fn readme_cannot_link_a_missing_section() {
    check_readme_links("[S1](docs/benchmarks.md#sizes)", &["S1".into()], &["build-loop".into()]);
}

/// The name prefixes CI's `test` job skips on a pull request that changes none of the release
/// tests' inputs (`.github/workflows/ci.yml`, `release_tests` in scripts/ci/changes.sh).
const RELEASE_TEST_PREFIXES: &[&str] = &["changelog_", "first_publish_", "publish_", "release_", "set_version_"];

/// What a release-script test calls: the helpers that run a script under scripts/release.
const RELEASE_HARNESS: &[&str] = &["publish_sh(", "release_sh_with_fake_cargo(", "release_script(", "script("];

/// The `#[test]` functions of `source` whose name a prefix matches but whose body calls no
/// release-script helper (directly or through a setup helper that wraps one).
fn release_named_tests_without_harness(source: &str) -> Vec<String> {
    // A setup helper counts when its own body reaches the harness (checked one level deep).
    let mut bodies: Vec<(String, bool, String)> = Vec::new();
    let (mut name, mut is_test, mut body, mut test_attr) = (None::<String>, false, String::new(), false);
    for line in source.lines() {
        if line == "#[test]" || line.starts_with("#[tokio::test") {
            test_attr = true;
        }
        if let Some(rest) = line.strip_prefix("fn ").or_else(|| line.strip_prefix("async fn ")) {
            name = rest.split('(').next().map(str::to_string);
            is_test = test_attr;
            test_attr = false;
            body.clear();
        }
        if name.is_some() {
            body.push_str(line);
            body.push('\n');
        }
        if line == "}"
            && let Some(n) = name.take()
        {
            bodies.push((n, is_test, std::mem::take(&mut body)));
        }
    }
    let uses_harness = |text: &str| RELEASE_HARNESS.iter().any(|h| text.contains(h));
    let wrappers: Vec<&str> = bodies.iter().filter(|(_, t, b)| !t && uses_harness(b)).map(|(n, _, _)| n.as_str()).collect();
    bodies
        .iter()
        .filter(|(n, t, _)| *t && RELEASE_TEST_PREFIXES.iter().any(|p| n.starts_with(p)))
        .filter(|(_, _, b)| !uses_harness(b) && !wrappers.iter().any(|w| b.contains(&format!("{w}("))))
        .map(|(n, _, _)| n.clone())
        .collect()
}

#[test]
fn only_release_script_tests_take_a_name_the_pull_request_filter_skips() {
    let stray = release_named_tests_without_harness(include_str!("e2e.rs"));
    assert!(
        stray.is_empty(),
        "{stray:?} take a release-script test name (skipped on a PR that changes none of their inputs) but run no script under scripts/release: rename them"
    );
    let ci = repo_file(".github/workflows/ci.yml");
    let filter = format!("test(/^({})/)", RELEASE_TEST_PREFIXES.join("|"));
    assert!(ci.contains(&filter), "ci.yml's release-test filter no longer matches RELEASE_TEST_PREFIXES ({filter})");
}

#[test]
fn a_test_named_like_a_release_test_without_the_harness_is_found() {
    let source = "#[test]\nfn release_wire_format_is_stable() {\n    assert!(true);\n}\n#[test]\nfn publish_ok() {\n    publish_sh(a, b, c);\n}\n\
         #[tokio::test(flavor = \"multi_thread\")]\nasync fn release_drains_connections() {\n    assert!(true);\n}\n";
    assert_eq!(
        release_named_tests_without_harness(source),
        vec!["release_wire_format_is_stable".to_string(), "release_drains_connections".to_string()]
    );
}

// scripts/release/publish.sh and set-version.sh (crates.io publishing, README "Releases →
// crates.io"), run against a throwaway workspace and a local sparse index: no network.
// CI's `test` job skips the tests named `changelog_`, `first_publish_`, `publish_`, `release_` and
// `set_version_` on a pull request that changes none of their inputs (`release_tests` in
// scripts/ci/changes.sh): a release-script test takes one of those names, and no other test does.
/// A fresh directory for one test, removed when it drops, on a failed assertion too (reseetz-testkit).
#[cfg(unix)]
fn scratch(name: &str) -> reseetz_testkit::Scratch {
    reseetz_testkit::Scratch::new(&format!("e2e-{name}"))
}

#[cfg(unix)]
fn write(path: &std::path::Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("path has a parent")).expect("create parent dir");
    std::fs::write(path, text).expect("write file");
}

#[cfg(unix)]
fn script(name: &str) -> std::path::PathBuf {
    repo_root().join("scripts/release").join(name)
}

/// Runs publish.sh `cmd` in `ws` with a local index and a cargo stand-in that records every call
/// except `metadata`. Returns (success, stdout, recorded cargo calls).
#[cfg(unix)]
fn publish_sh(ws: &std::path::Path, index: &std::path::Path, cmd: &str) -> (bool, String, String) {
    release_sh_with_fake_cargo("publish.sh", ws, index, &[cmd])
}

/// Runs the release script `name` with `args`, as `publish_sh` does.
#[cfg(unix)]
fn release_sh_with_fake_cargo(name: &str, ws: &std::path::Path, index: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    let calls = ws.join("calls");
    let _ = std::fs::remove_file(&calls);
    let fake = ws.join("fake-cargo");
    write(&fake, &format!("#!/bin/sh\nif [ \"$1\" = metadata ]; then exec cargo \"$@\"; fi\necho \"$*\" >> '{}'\n", calls.display()));
    std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod fake cargo");
    let out = std::process::Command::new("bash")
        .arg(script(name))
        .args(args)
        .current_dir(ws)
        .env("CARGO", &fake)
        .env("CRATES_INDEX", index)
        .env("GITHUB_REPOSITORY", "owner/repo")
        .output()
        .expect("run a release script");
    let recorded = std::fs::read_to_string(&calls).unwrap_or_default();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned(), recorded)
}

/// A workspace of `ab`, `abc` and `beta` at 0.2.0, plus `gamma`, which keeps `publish = false`.
#[cfg(unix)]
fn publish_workspace(name: &str) -> reseetz_testkit::Scratch {
    let ws = scratch(name);
    write(&ws.join("Cargo.toml"), "[workspace]\nresolver = \"3\"\nmembers = [\"ab\", \"abc\", \"beta\", \"gamma\"]\n");
    for krate in ["ab", "abc", "beta", "gamma"] {
        let publish = if krate == "gamma" { "publish = false\n" } else { "" };
        write(
            &ws.join(krate).join("Cargo.toml"),
            &format!("[package]\nname = \"{krate}\"\nversion = \"0.2.0\"\nedition = \"2024\"\n{publish}"),
        );
        write(&ws.join(krate).join("src/lib.rs"), "");
    }
    ws
}

#[cfg(unix)]
fn index_line(name: &str, vers: &str) -> String {
    format!("{{\"name\":\"{name}\",\"vers\":\"{vers}\"}}\n")
}

/// `publish_workspace` with its sparse index (layout 2/ab, 3/a/abc, be/ta/beta): `ab` is up,
/// `abc` has only an older release, `beta` has none. Returns (workspace, index).
#[cfg(unix)]
fn publish_workspace_with_index(name: &str) -> (reseetz_testkit::Scratch, std::path::PathBuf) {
    let ws = publish_workspace(name);
    let index = ws.join("index");
    write(&index.join("2/ab"), &index_line("ab", "0.2.0"));
    write(&index.join("3/a/abc"), &index_line("abc", "0.1.0"));
    (ws, index)
}

// publish.sh's cases are separate tests, each on its own workspace, so nextest runs them in
// parallel.

#[test]
#[cfg(unix)]
fn publish_lists_packages_and_finds_the_crates_not_on_the_index() {
    let (ws, index) = publish_workspace_with_index("publish-list");
    let (ok, out, calls) = publish_sh(&ws, &index, "list");
    assert!(ok && calls.is_empty());
    assert_eq!(out, "ab 0.2.0\nabc 0.2.0\nbeta 0.2.0\n", "gamma has publish = false");
    let (ok, _, calls) = publish_sh(&ws, &index, "package");
    assert!(ok);
    assert_eq!(calls, "package --locked -p ab -p abc -p beta\n", "package covers every publishable crate");
    let (ok, out, _) = publish_sh(&ws, &index, "pending");
    assert!(ok);
    assert_eq!(out, "abc 0.2.0\nbeta 0.2.0\n");
    let (ok, out, _) = publish_sh(&ws, &index, "unpublished");
    assert!(ok);
    assert_eq!(out, "beta\n", "only beta has no version at all: trusted publishing can't create it");
}

#[test]
#[cfg(unix)]
fn publish_skips_crates_on_the_index() {
    let (ws, index) = publish_workspace_with_index("publish");
    let (ok, _, calls) = publish_sh(&ws, &index, "semver");
    assert!(ok);
    assert_eq!(calls, "semver-checks check-release -p abc\n", "beta has no earlier release to compare with");
    let (ok, _, calls) = publish_sh(&ws, &index, "publish");
    assert!(ok);
    assert_eq!(calls, "publish --locked -p abc -p beta\n");
}

#[test]
#[cfg(unix)]
fn publish_rerun_carries_on_and_a_finished_release_publishes_nothing() {
    let (ws, index) = publish_workspace_with_index("publish-rerun");
    // Stopped after abc reached the index (a rate limit, say): the rerun carries on with beta.
    write(&index.join("3/a/abc"), &(index_line("abc", "0.1.0") + &index_line("abc", "0.2.0")));
    let (ok, _, calls) = publish_sh(&ws, &index, "publish");
    assert!(ok);
    assert_eq!(calls, "publish --locked -p beta\n");

    // Everything is up: rerunning the release publishes nothing and succeeds.
    write(&index.join("be/ta/beta"), &index_line("beta", "0.2.0"));
    let (ok, out, calls) = publish_sh(&ws, &index, "publish");
    assert!(ok, "{out}");
    assert!(calls.is_empty(), "a finished release published again: {calls}");
    let (ok, _, calls) = publish_sh(&ws, &index, "semver");
    assert!(ok && calls.is_empty());
}

#[test]
#[cfg(unix)]
fn publish_api_checks_released_crates_as_a_minor_release_until_bumped() {
    let ws = publish_workspace("publish-api");
    let index = ws.join("index");
    // `ab` is at its published version (a PR between releases), `abc` is bumped past its release
    // (a release PR), `beta` has never been published: no baseline.
    write(&index.join("2/ab"), &index_line("ab", "0.2.0"));
    write(&index.join("3/a/abc"), &index_line("abc", "0.1.0"));

    let (ok, out, calls) = publish_sh(&ws, &index, "released");
    assert!(ok && calls.is_empty());
    assert_eq!(out, "ab 0.2.0\nabc 0.2.0\n", "beta has no release");
    let (ok, _, calls) = publish_sh(&ws, &index, "api");
    assert!(ok);
    assert_eq!(
        calls, "semver-checks check-release -p ab --release-type minor\nsemver-checks check-release -p abc\n",
        "an unbumped crate is checked as a minor release, a bumped one as its bump"
    );
}

/// Runs preflight.sh at `level` in `ws`, with a gh stand-in that answers 404 for the environments
/// in `missing` and 200 for the rest. Returns (success, stdout).
#[cfg(unix)]
fn preflight_sh(ws: &std::path::Path, index: &std::path::Path, level: &str, missing: &[&str]) -> (bool, String) {
    let bin = ws.join("bin");
    let mut gh = String::from("#!/bin/sh\ncase \"$2\" in\n");
    for env in missing {
        gh.push_str(&format!("  */environments/{env}) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;\n"));
    }
    gh.push_str("esac\nexit 0\n");
    write(&bin.join("gh"), &gh);
    std::fs::set_permissions(bin.join("gh"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod fake gh");
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let out = std::process::Command::new("bash")
        .arg(script("preflight.sh"))
        .arg(level)
        .current_dir(ws)
        .env("PATH", path)
        .env("CRATES_INDEX", index)
        .env("GITHUB_REPOSITORY", "owner/repo")
        .output()
        .expect("run preflight.sh");
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
#[cfg(unix)]
fn release_preflight_fails_on_unpublished_crates_and_warns_on_missing_environments() {
    let ws = publish_workspace("preflight");
    let index = ws.join("index");
    write(&index.join("2/ab"), &index_line("ab", "0.2.0"));
    write(&index.join("3/a/abc"), &index_line("abc", "0.1.0"));

    let (ok, out) = preflight_sh(&ws, &index, "error", &["crates-io"]);
    assert!(!ok, "a release fails in its first job:\n{out}");
    assert!(out.contains("::error::crates never published: beta "), "{out}");
    assert!(out.contains("::warning::environment 'crates-io' is missing"), "a missing environment only warns: {out}");
    assert!(!out.contains("'release' is missing"), "{out}");

    let (ok, out) = preflight_sh(&ws, &index, "warning", &["crates-io"]);
    assert!(ok, "a dry run only warns:\n{out}");
    assert!(out.contains("::warning::crates never published: beta "), "{out}");

    write(&index.join("be/ta/beta"), &index_line("beta", "0.1.0"));
    let (ok, out) = preflight_sh(&ws, &index, "error", &[]);
    assert!(ok, "{out}");
    assert!(out.starts_with("release setup: ok (release crates-io;"), "{out}");

    let (ok, out) = preflight_sh(&ws, &index, "Error", &[]);
    assert!(!ok && out.is_empty(), "an unknown level is a usage error, not a silent pass: {out}");
}

#[test]
#[cfg(unix)]
fn first_publish_publishes_only_crates_the_index_has_never_seen() {
    let ws = publish_workspace("first-publish");
    let index = ws.join("index");
    // `ab` is up to date and `abc` has an older release: neither is new, so neither goes up with
    // the personal token (abc 0.2.0 waits for the release). `beta` was never published.
    write(&index.join("2/ab"), &index_line("ab", "0.2.0"));
    write(&index.join("3/a/abc"), &index_line("abc", "0.1.0"));
    let (ok, out, calls) = release_sh_with_fake_cargo("first-publish.sh", &ws, &index, &[]);
    assert!(ok, "{out}");
    assert_eq!(calls, "publish --locked -p beta\n");
    assert!(out.contains("Never published (1): beta "), "{out}");
    assert!(out.contains("https://crates.io/crates/beta/settings/new-trusted-publisher"), "{out}");
    assert!(out.contains("Repository owner: owner   Repository name: repo"), "{out}");
}

#[test]
#[cfg(unix)]
fn publish_is_a_no_op_when_no_crate_opts_in() {
    let ws = scratch("publish-none");
    write(&ws.join("Cargo.toml"), "[package]\nname = \"solo\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n");
    write(&ws.join("src/lib.rs"), "");
    let index = ws.join("index");
    for cmd in ["list", "pending", "package", "semver", "released", "api", "publish", "unpublished"] {
        let (ok, _, calls) = publish_sh(&ws, &index, cmd);
        assert!(ok, "{cmd} failed with nothing publishable");
        assert!(calls.is_empty(), "{cmd} ran cargo with nothing publishable: {calls}");
    }
}

#[test]
#[cfg(unix)]
fn publish_stops_when_the_index_cannot_be_read() {
    let ws = publish_workspace("publish-down");
    // A port nothing listens on: the lookup fails, which must never read as "not published".
    let port = std::net::TcpListener::bind("127.0.0.1:0").expect("bind").local_addr().expect("addr").port();
    let index = std::path::PathBuf::from(format!("http://127.0.0.1:{port}"));
    for cmd in ["pending", "semver", "released", "api", "publish"] {
        let (ok, _, calls) = publish_sh(&ws, &index, cmd);
        assert!(!ok, "{cmd} succeeded without the index");
        assert!(calls.is_empty(), "{cmd} ran cargo without the index: {calls}");
    }
}

// A crate can package a generated, gitignored file, which cargo counts as uncommitted. publish.sh checks the tree itself instead: a clean tree (ignored files aside) passes
// --allow-dirty, and a modified or untracked file stops the run before cargo.
#[test]
#[cfg(unix)]
fn publish_allows_ignored_files_but_stops_on_uncommitted_changes() {
    let ws = publish_workspace("publish-dirty");
    let index = ws.join("index");
    write(&ws.join(".gitignore"), "/index/\n/calls\n/fake-cargo\n/target/\n/ab/dist/\n");
    git(&ws, &["init", "-q"]);
    git(&ws, &["add", "-A"]);
    git(&ws, &["commit", "-qm", "init"]);
    write(&ws.join("ab/dist/index.html"), "<!doctype html>");

    for (cmd, expected) in [
        ("package", "package --locked --allow-dirty -p ab -p abc -p beta\n"),
        ("publish", "publish --locked --allow-dirty -p ab -p abc -p beta\n"),
    ] {
        let (ok, out, calls) = publish_sh(&ws, &index, cmd);
        assert!(ok, "{cmd} failed on a clean tree: {out}");
        assert_eq!(calls, expected, "an ignored file is not a change");
    }

    write(&ws.join("beta/src/lib.rs"), "pub fn edited() {}\n");
    write(&ws.join("notes.txt"), "untracked");
    for cmd in ["package", "publish"] {
        let (ok, _, calls) = publish_sh(&ws, &index, cmd);
        assert!(!ok, "{cmd} ran with uncommitted changes");
        assert!(calls.is_empty(), "{cmd} ran cargo with uncommitted changes: {calls}");
    }
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
#[cfg(unix)]
fn set_version_rewrites_the_workspace_version_and_internal_pins() {
    let dir = scratch("set-version");
    write(&dir.join("Cargo.toml"), &repo_file("Cargo.toml"));
    let run = |v: &str| {
        std::process::Command::new("bash").arg(script("set-version.sh")).arg(v).current_dir(&dir).output().expect("run set-version.sh")
    };

    let out = run("1.2.3-rc.1");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let root = std::fs::read_to_string(dir.join("Cargo.toml")).expect("read Cargo.toml");
    assert!(root.contains("[workspace.package]\nversion = \"1.2.3-rc.1\"\n"));
    let pins: Vec<&str> = root.lines().filter(|l| l.starts_with("reseetz-") && l.contains("path = ")).collect();
    assert!(pins.len() >= 5, "internal deps not found: {pins:?}");
    for pin in pins {
        assert!(pin.ends_with(", version = \"=1.2.3-rc.1\" }"), "pin not rewritten: {pin}");
    }

    assert_eq!(run("1.2").status.code(), Some(2), "a malformed version is refused");
}

// The release-PR flow (README "Releases"): changelog.sh, release.sh and notes.sh,
// run against throwaway git repositories with a local bare origin and stand-ins for cargo and gh.

/// Runs `git args` in `dir` with a fixed identity; panics on failure. Returns stdout.
#[cfg(unix)]
fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=reseetz-e2e",
            "-c",
            "user.email=reseetz-e2e@example.invalid",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Runs a release script in `dir` with `env`; returns (exit code, stdout, stderr).
#[cfg(unix)]
fn release_script(dir: &std::path::Path, name: &str, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let out = std::process::Command::new("bash")
        .arg(script(name))
        .args(args)
        .current_dir(dir)
        .envs(env.iter().copied())
        .env("GIT_AUTHOR_NAME", "reseetz-e2e")
        .env("GIT_AUTHOR_EMAIL", "reseetz-e2e@example.invalid")
        .env("GIT_COMMITTER_NAME", "reseetz-e2e")
        .env("GIT_COMMITTER_EMAIL", "reseetz-e2e@example.invalid")
        .output()
        .unwrap_or_else(|e| panic!("run {name}: {e}"));
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[cfg(unix)]
const CHANGELOG: &str = "# Changelog\n\n## [Unreleased]\n\n### Fixed\n\n- the thing\n\n## [0.1.0] - 2026-01-01\n\n- first\n";

/// A repository holding this checkout's Cargo.toml plus `changelog`, with
/// one commit on `main`.
#[cfg(unix)]
fn release_repo(name: &str, changelog: &str) -> reseetz_testkit::Scratch {
    let dir = scratch(name);
    write(&dir.join("Cargo.toml"), &repo_file("Cargo.toml"));
    write(&dir.join("CHANGELOG.md"), changelog);
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-qm", "init"]);
    dir
}

#[test]
#[cfg(unix)]
fn changelog_cut_moves_unreleased_entries_under_the_version() {
    let dir = scratch("changelog");
    write(&dir.join("CHANGELOG.md"), CHANGELOG);
    let (code, _, err) = release_script(&dir, "changelog.sh", &["cut", "0.2.0", "2026-12-11"], &[]);
    assert_eq!(code, Some(0), "{err}");
    let got = std::fs::read_to_string(dir.join("CHANGELOG.md")).expect("read CHANGELOG.md");
    assert_eq!(
        got,
        "# Changelog\n\n## [Unreleased]\n\n## [0.2.0] - 2026-12-11\n\n### Fixed\n\n- the thing\n\n## [0.1.0] - 2026-01-01\n\n- first\n"
    );
    let (_, out, _) = release_script(&dir, "changelog.sh", &["section", "0.2.0"], &[]);
    assert_eq!(out, "### Fixed\n\n- the thing\n", "section is trimmed of blank lines");
    let (_, out, _) = release_script(&dir, "changelog.sh", &["section", "0.1.0"], &[]);
    assert_eq!(out, "- first\n");

    // Unreleased is now empty, and 0.2.0 exists: both refuse.
    let (code, _, err) = release_script(&dir, "changelog.sh", &["cut", "0.3.0", "2026-12-12"], &[]);
    assert_eq!(code, Some(1));
    assert!(err.contains("nothing under"), "{err}");
    write(&dir.join("CHANGELOG.md"), &CHANGELOG.replace("## [0.1.0]", "## [0.2.0]"));
    let (code, _, err) = release_script(&dir, "changelog.sh", &["cut", "0.2.0", "2026-12-12"], &[]);
    assert_eq!(code, Some(1));
    assert!(err.contains("already has a [0.2.0]"), "{err}");
}

/// AGENTS.md is read on every agent turn, so its size is a cost on every turn: it keeps its
/// sections in order and within a byte budget (issue #36). Grow the rules by moving detail into
/// docs/, not by raising the budget.
#[test]
fn agents_md_keeps_its_sections_and_size_budget() {
    let agents = repo_file("AGENTS.md");
    let sections: Vec<&str> = agents.lines().filter_map(|l| l.strip_prefix("## ")).collect();
    assert_eq!(
        sections,
        [
            "Purpose",
            "Properties that must never break",
            "Next",
            "Working rules",
            "Layout",
            "Benchmarks and public docs",
            "CI",
            "Build & validate",
            "Unsafe boundaries",
            "Map"
        ],
        "AGENTS.md sections changed: update this list and docs/development.md together"
    );
    let map = agents.find("\n## Map\n").expect("a Map section");
    let (rules, map) = agents.split_at(map);
    // Measured with the template's names: a renamed copy's longer prefix (reseetz_core -> acme_core) isn't
    // growth, and the budget would otherwise depend on the name chosen in init.py.
    let (rules_len, map_len) = (len_as_template(rules), len_as_template(map));
    assert!(rules_len <= 11_500, "AGENTS.md rules are {rules_len} bytes (as the template), over the 11,500 budget");
    assert!(map_len <= 3_000, "AGENTS.md Map is {map_len} bytes (as the template), over the 3,000 budget: one line per crate");
    assert!(!agents.contains("Push directly to `main`"), "branch and PR, never push to main");
}

/// `text`'s length in bytes with the names init.py gave this copy (`.template.toml`'s `name` and
/// `bin`) counted as the template's `reseetz`; the plain length in the template itself.
fn len_as_template(text: &str) -> usize {
    let Ok(origin) = std::fs::read_to_string(repo_root().join(".template.toml")) else { return text.len() };
    let field = |key: &str| {
        origin.lines().find_map(|l| l.strip_prefix(&format!("{key} = \"")).and_then(|v| v.strip_suffix('"')).map(str::to_owned))
    };
    let (Some(name), Some(bin)) = (field("name"), field("bin")) else { return text.len() };
    let upper = name.to_uppercase();
    let prefixes = [format!("{name}-"), format!("{name}_"), format!("{upper}_")];
    let extra = |word: &str| word.len().saturating_sub(2);
    let growth: usize = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .map(|token| {
            if token == bin {
                extra(&bin)
            } else if prefixes.iter().any(|p| token.starts_with(p.as_str())) {
                extra(&name)
            } else {
                0
            }
        })
        .sum();
    text.len().saturating_sub(growth)
}

/// The rows of the README table under `heading`: each row's first cell.
fn readme_table_keys(heading: &str) -> Vec<String> {
    let readme = repo_file("README.md");
    let at = readme.find(&format!("\n{heading}\n")).unwrap_or_else(|| panic!("README has no {heading}"));
    let body = &readme[at + heading.len() + 2..];
    let body = &body[..body.find("\n#").unwrap_or(body.len())];
    body.lines()
        .filter(|l| l.starts_with("| `"))
        .map(|l| l.trim_start_matches("| ").split(" |").next().unwrap_or_default().to_owned())
        .collect()
}

/// README "Commands" names every `reseetz` subcommand and no other: a hand-kept table that mirrors the
/// code drifts unless something checks it (AGENTS.md, "Layout").
#[test]
fn readme_command_table_matches_the_cli() {
    let help = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz")).arg("--help").output().expect("reseetz --help");
    let help = String::from_utf8_lossy(&help.stdout);
    let commands = help.split("Commands:\n").nth(1).expect("reseetz --help lists commands");
    let mut cli: Vec<&str> =
        commands.lines().take_while(|l| l.starts_with("  ")).filter_map(|l| l.split_whitespace().next()).filter(|c| *c != "help").collect();
    let mut readme: Vec<String> = readme_table_keys("### Commands")
        .iter()
        .flat_map(|cell| {
            cell.split("`reseetz ").skip(1).map(|c| c.split([' ', '`']).next().unwrap_or_default().to_owned()).collect::<Vec<_>>()
        })
        .collect();
    cli.sort_unstable();
    readme.sort();
    assert_eq!(readme, cli, "README \"### Commands\" and `reseetz --help` list different subcommands");
}

/// README "API" lists every route the router serves and no other.
#[test]
fn readme_route_table_matches_the_router() {
    let src = repo_file("crates/reseetz-server/src/api.rs");
    let build = &src[src.find("fn build(").expect("api.rs has fn build")..];
    let build = &build[..build.find("\n}\n").expect("end of fn build")];
    // Routes before `let app` are nested under /api.
    let split = build.find("let app = Router::new()").expect("the top-level router");
    let mut router: Vec<String> = build
        .match_indices(".route(\"")
        .map(|(at, m)| {
            let path = &build[at + m.len()..];
            let path = &path[..path.find('"').expect("closing quote")];
            if at < split { format!("/api{path}") } else { path.to_owned() }
        })
        .collect();
    let mut readme: Vec<String> = readme_table_keys("### API")
        .iter()
        .flat_map(|cell| {
            cell.split('`')
                .filter_map(|code| code.split_whitespace().last().filter(|p| p.starts_with('/')))
                .map(|p| p.split('?').next().unwrap_or_default().to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    router.sort();
    readme.sort();
    readme.dedup();
    assert_eq!(readme, router, "README \"### API\" and the router (reseetz-server api.rs) list different routes");
}

/// changelog.d/ fragments fold into the release section by kind, after Unreleased's own entries
/// and in file-name order; the fragments are deleted, and a malformed one stops the cut.
#[test]
#[cfg(unix)]
fn changelog_cut_folds_fragments_in_by_kind_and_deletes_them() {
    let dir = scratch("changelog-fragments");
    write(&dir.join("CHANGELOG.md"), CHANGELOG);
    write(&dir.join("changelog.d/README.md"), "not a fragment\n");
    write(&dir.join("changelog.d/b-retry.fixed.md"), "- retry \\[no longer\\] panics\n");
    write(&dir.join("changelog.d/a-cache.fixed.md"), "- cache\n  keeps its entries\n");
    write(&dir.join("changelog.d/zz-api.added.md"), "- a new API\n");
    let (code, _, err) = release_script(&dir, "changelog.sh", &["check"], &[]);
    assert_eq!(code, Some(0), "{err}");
    let (code, _, err) = release_script(&dir, "changelog.sh", &["cut", "0.2.0", "2026-12-12"], &[]);
    assert_eq!(code, Some(0), "{err}");
    let (_, out, _) = release_script(&dir, "changelog.sh", &["section", "0.2.0"], &[]);
    assert_eq!(out, "### Added\n\n- a new API\n\n### Fixed\n\n- the thing\n- cache\n  keeps its entries\n- retry \\[no longer\\] panics\n");
    let left: Vec<_> =
        std::fs::read_dir(dir.join("changelog.d")).expect("read changelog.d").map(|e| e.expect("entry").file_name()).collect();
    assert_eq!(left, ["README.md"], "the fragments are folded in and deleted");

    // Fragments alone are enough to cut: Unreleased is empty now.
    write(&dir.join("changelog.d/later.changed.md"), "- later\n");
    let (code, _, err) = release_script(&dir, "changelog.sh", &["cut", "0.3.0", "2026-12-13"], &[]);
    assert_eq!(code, Some(0), "{err}");
    let (_, out, _) = release_script(&dir, "changelog.sh", &["section", "0.3.0"], &[]);
    assert_eq!(out, "### Changed\n\n- later\n");

    // A badly named or written fragment, or an entry outside a known heading, stops the cut.
    write(&dir.join("changelog.d/x.misc.md"), "- x\n");
    write(&dir.join("changelog.d/y.fixed.md"), "prose\n");
    let (code, _, err) = release_script(&dir, "changelog.sh", &["cut", "0.4.0", "2026-12-14"], &[]);
    assert_eq!(code, Some(1));
    assert!(err.contains("x.misc.md: name it") && err.contains("y.fixed.md: write '- ' bullets"), "{err}");
    std::fs::remove_file(dir.join("changelog.d/x.misc.md")).expect("rm");
    std::fs::remove_file(dir.join("changelog.d/y.fixed.md")).expect("rm");
    let text = std::fs::read_to_string(dir.join("CHANGELOG.md")).expect("read CHANGELOG.md");
    write(&dir.join("CHANGELOG.md"), &text.replace("## [Unreleased]\n", "## [Unreleased]\n\n### Notes\n\n- x\n"));
    write(&dir.join("changelog.d/z.fixed.md"), "- z\n");
    let (code, _, err) = release_script(&dir, "changelog.sh", &["cut", "0.4.0", "2026-12-14"], &[]);
    assert_eq!(code, Some(1));
    assert!(err.contains("unknown heading under Unreleased: ### Notes"), "{err}");
}

/// apps/reseetz/Cargo.toml's `cargo binstall` templates name the archive package-cli.sh builds and the
/// binary inside it; a template that drifts from the archive layout fails the check.
#[test]
#[cfg(unix)]
fn binstall_metadata_names_the_packaged_archive() {
    let dir = scratch("binstall");
    let target = "x86_64-unknown-linux-gnu";
    write(&dir.join(format!("target/{target}/dist/reseetz")), "rb");
    write(&dir.join("README.md"), "readme");
    write(&dir.join("LICENSE-FSL.md"), "license");
    let (code, _, err) = release_script(&dir, "package-cli.sh", &["0.2.0", target], &[]);
    assert_eq!(code, Some(0), "{err}");

    let manifest = repo_root().join("apps/reseetz/Cargo.toml");
    let manifest = manifest.to_str().expect("utf-8 path");
    let env = [("MANIFEST", manifest), ("TARGETS", target)];
    let (code, out, err) = release_script(&dir, "check-binstall.sh", &["dist", "0.2.0"], &env);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains(&format!("reseetz-0.2.0-{target}.tar.gz → reseetz-0.2.0-{target}/reseetz")), "{out}");

    // A `v` in the archive's directory (the tag has one, the archive doesn't) is caught.
    let drifted = dir.join("drifted.toml");
    write(&drifted, &repo_file("apps/reseetz/Cargo.toml").replace("bin-dir = \"reseetz-", "bin-dir = \"reseetz-v"));
    let env = [("MANIFEST", drifted.to_str().expect("utf-8 path")), ("TARGETS", target)];
    let (code, _, err) = release_script(&dir, "check-binstall.sh", &["dist", "0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains(&format!("bin-dir reseetz-v0.2.0-{target}/reseetz is not in")), "{err}");

    // A target with no archive in dist is caught too.
    let env = [("MANIFEST", manifest), ("TARGETS", "aarch64-apple-darwin")];
    let (code, _, err) = release_script(&dir, "check-binstall.sh", &["dist", "0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains("reseetz-0.2.0-aarch64-apple-darwin.tar.gz, which is not in dist"), "{err}");
}

/// The license is chosen once, in root Cargo.toml (`scripts/template/init.py --license` switches
/// it): every manifest that names one, the license files and every crate's links to them, the
/// README's License section, CONTRIBUTING, `deny.toml`'s allow list and the release metadata
/// (`license.sh`) must all say the same.
#[test]
#[cfg(unix)]
fn license_is_one_choice_everywhere() {
    let root = repo_root();
    let manifest_license =
        |text: &str| text.lines().find_map(|l| l.strip_prefix("license = \"").and_then(|l| l.strip_suffix('"')).map(str::to_owned));
    let spdx = manifest_license(&repo_file("Cargo.toml")).expect("root Cargo.toml sets license");
    let files: Vec<&str> = match spdx.as_str() {
        "MIT OR Apache-2.0" => vec!["LICENSE-MIT", "LICENSE-APACHE"],
        "MIT" => vec!["LICENSE-MIT"],
        "Apache-2.0" => vec!["LICENSE-APACHE"],
        "FSL-1.1-ALv2" => vec!["LICENSE-FSL.md"],
        other => panic!("license {other:?}: this test knows MIT, Apache-2.0, MIT OR Apache-2.0 and FSL-1.1-ALv2"),
    };

    let tracked = git(&root, &["ls-files"]);
    let mut crate_dirs = std::collections::BTreeMap::<&str, Vec<&str>>::new();
    for path in tracked.lines() {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        if name == "Cargo.toml" {
            if let Some(own) = manifest_license(&repo_file(path)) {
                assert_eq!(own, spdx, "{path}: license differs from root Cargo.toml's");
            }
        } else if name.starts_with("LICENSE") {
            assert!(files.contains(&name), "{path}: {spdx} has no {name}; init.py --license removes it");
            crate_dirs.entry(dir).or_default().push(name);
        }
    }
    for (dir, mut have) in crate_dirs {
        have.sort_unstable();
        let mut want = files.clone();
        want.sort_unstable();
        assert_eq!(have, want, "{dir:?}: license files");
    }

    let readme = repo_file("README.md");
    let section = readme.split("\n## License\n").nth(1).expect("README has a License section");
    let section = section.split("\n## ").next().unwrap_or(section);
    for name in ["LICENSE-MIT", "LICENSE-APACHE", "LICENSE-FSL.md"] {
        let linked = section.contains(&format!("]({name})"));
        assert_eq!(linked, files.contains(&name), "README's License section and {name} for {spdx}");
    }
    let contributing = repo_file("CONTRIBUTING.md").replace('\n', " ");
    assert!(contributing.contains(&format!("licensed under {spdx}, as in")), "CONTRIBUTING.md names {spdx}");
    let deny = repo_file("deny.toml");
    // FSL-1.1-ALv2 is never an allowed dependency license: reseetz's own crates are private to cargo-deny.
    let allowed = if spdx == "FSL-1.1-ALv2" { vec![] } else { spdx.split(" OR ").collect() };
    for id in allowed {
        assert!(deny.contains(&format!("\"{id}\",")), "deny.toml's license allow list lacks {id}");
    }

    let (code, out, err) = release_script(&root, "license.sh", &[], &[]);
    assert_eq!((code, out.trim()), (Some(0), spdx.as_str()), "{err}");
    let (code, out, err) = release_script(&root, "license.sh", &["--brew"], &[]);
    let brew = if files.len() == 2 { "license any_of: [\"MIT\", \"Apache-2.0\"]".to_owned() } else { format!("license \"{spdx}\"") };
    assert_eq!((code, out.trim()), (Some(0), brew.as_str()), "{err}");
}

/// A repo (`release_repo`) pushed to a local bare origin, and stand-ins for cargo and gh that
/// record their arguments (gh also keeps the PR body) in the origin's directory as `calls`.
/// Returns (repo, origin, env).
#[cfg(unix)]
fn release_pr_setup(name: &str, changelog: &str) -> (reseetz_testkit::Scratch, reseetz_testkit::Scratch, Vec<(String, String)>) {
    use std::os::unix::fs::PermissionsExt;
    let dir = release_repo(name, changelog);
    let origin = scratch(&format!("{name}-origin"));
    git(&dir, &["init", "-q", "--bare", origin.to_str().expect("utf-8 path")]);
    git(&dir, &["remote", "add", "origin", origin.to_str().expect("utf-8 path")]);
    git(&dir, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
    let calls = origin.join("calls");
    let mut env = vec![("RELEASE_DATE".to_owned(), "2026-12-11".to_owned())];
    for (tool, body) in [
        ("cargo", format!("#!/bin/sh\necho \"cargo $*\" >> '{0}'\n", calls.display())),
        (
            "gh",
            format!(
                "#!/bin/sh\necho \"gh $*\" >> '{0}'\nwhile [ $# -gt 0 ]; do [ \"$1\" = --body-file ] && cat \"$2\" >> '{0}'; shift; done\n",
                calls.display()
            ),
        ),
    ] {
        let fake = origin.join(tool);
        write(&fake, &body);
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod fake");
        env.push((tool.to_uppercase(), fake.display().to_string()));
    }
    (dir, origin, env)
}

#[test]
#[cfg(unix)]
fn release_opens_a_pr_from_a_release_branch_and_never_tags() {
    let (dir, origin, env) = release_pr_setup("release-pr", CHANGELOG);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    write(&dir.join("changelog.d/api.added.md"), "- a new API\n");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-qm", "a change with a fragment"]);
    git(&dir, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
    let (code, _, err) = release_script(&dir, "release.sh", &["0.2.0"], &env);
    assert_eq!(code, Some(0), "{err}");

    // The branch is on origin with the version, the pins and the changelog moved; no tag anywhere.
    let branch = git(&origin, &["rev-parse", "refs/heads/release/v0.2.0"]);
    assert_eq!(git(&origin, &["log", "-1", "--format=%s", &branch]), "Release v0.2.0");
    let toml = git(&origin, &["show", &format!("{branch}:Cargo.toml")]);
    assert!(toml.contains("[workspace.package]\nversion = \"0.2.0\"\n") && toml.contains("version = \"=0.2.0\""));
    assert!(
        git(&origin, &["show", &format!("{branch}:CHANGELOG.md")])
            .contains("## [Unreleased]\n\n## [0.2.0] - 2026-12-11\n\n### Added\n\n- a new API\n\n### Fixed\n")
    );
    assert_eq!(git(&origin, &["ls-tree", "--name-only", &branch, "changelog.d/"]), "", "the release commit deletes the fragments");
    assert_eq!(git(&origin, &["tag", "-l"]), "", "the release workflow makes the tag, not release.sh");
    assert_eq!(git(&dir, &["tag", "-l"]), "");

    let calls = std::fs::read_to_string(origin.join("calls")).expect("read calls");
    assert!(calls.contains("cargo update --workspace --offline\n"), "{calls}");
    assert!(
        calls.contains("gh pr create --base main --head release/v0.2.0 --title Release v0.2.0 --body-file ")
            && calls.ends_with(
                "### Fixed\n\n- the thing\n\n---\n\nMerge once the Release workflow's dry run on this PR passes: merging publishes v0.2.0.\n"
            ),
        "the PR body is the changelog section and when to merge: {calls}"
    );

    // Again: the branch is already on origin.
    git(&dir, &["switch", "-q", "--detach", "origin/main"]);
    let (code, _, err) = release_script(&dir, "release.sh", &["0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains("already on origin"), "{err}");
}

#[test]
#[cfg(unix)]
fn release_refuses_a_dirty_tree_an_existing_tag_or_an_empty_changelog() {
    let (dir, _origin, env) = release_pr_setup("release-refuse", CHANGELOG);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let pushed = |dir: &std::path::Path| git(dir, &["ls-remote", "--heads", "origin", "release/*"]);

    write(&dir.join("stray"), "x");
    let (code, _, err) = release_script(&dir, "release.sh", &["0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains("not clean"), "{err}");
    std::fs::remove_file(dir.join("stray")).expect("remove stray");

    // The tag only on origin (made by an earlier release) still counts.
    git(&dir, &["tag", "v0.2.0"]);
    git(&dir, &["push", "-q", "origin", "v0.2.0"]);
    git(&dir, &["tag", "-d", "v0.2.0"]);
    let (code, _, err) = release_script(&dir, "release.sh", &["0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains("v0.2.0 exists"), "{err}");

    let (code, _, _) = release_script(&dir, "release.sh", &["0.2"], &env);
    assert_eq!(code, Some(2), "a malformed version is refused");
    assert_eq!(pushed(&dir), "");

    let (dir, _origin, env) = release_pr_setup("release-empty", "# Changelog\n\n## [Unreleased]\n\n## [0.1.0] - 2026-01-01\n\n- first\n");
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (code, _, err) = release_script(&dir, "release.sh", &["0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains("nothing under"), "{err}");
    assert_eq!(pushed(&dir), "", "nothing is pushed for an empty release");
}

#[test]
#[cfg(unix)]
fn notes_cover_an_untagged_commit() {
    // The release job writes notes before the tag exists, from the commit.
    let dir = release_repo("notes", CHANGELOG);
    git(&dir, &["tag", "v0.1.0"]);
    write(&dir.join("CHANGELOG.md"), &CHANGELOG.replace("## [Unreleased]\n", "## [Unreleased]\n\n## [0.2.0] - 2026-12-11\n"));
    git(&dir, &["commit", "-qam", "fix the thing"]);
    let head = git(&dir, &["rev-parse", "HEAD"]);
    let (code, out, err) = release_script(&dir, "notes.sh", &["v0.2.0", &head], &[("GITHUB_REPOSITORY", "o/r")]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.starts_with("### Fixed\n\n- the thing\n\n## Changes since v0.1.0\n\n- fix the thing ("), "{out}");
    assert!(out.contains("https://github.com/o/r/releases/download/v0.2.0/"));
}

/// `scripts/leak-check.sh <cmd>` with its own temp dir, so the entries these checks plant never
/// reach the real one and other tests' scratch dirs never count.
#[cfg(target_os = "linux")]
fn leak_check(tmp: &std::path::Path, script: &str) -> (Option<i32>, String) {
    leak_check_in(tmp, tmp, script)
}

/// `leak_check` with `dirs` as the directory it searches and `tmp` as the command's `TMPDIR`.
#[cfg(target_os = "linux")]
fn leak_check_in(tmp: &std::path::Path, dirs: &std::path::Path, script: &str) -> (Option<i32>, String) {
    let out = std::process::Command::new(repo_root().join("scripts/leak-check.sh"))
        .args(["sh", "-c", script])
        .env("TMPDIR", tmp)
        .env("LEAK_CHECK_DIRS", dirs)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run leak-check.sh");
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
#[cfg(target_os = "linux")]
fn leak_check_fails_a_run_that_leaves_a_dir_or_a_process() {
    let tmp = scratch("leak-check");
    let (code, err) = leak_check(&tmp, "mkdir \"$TMPDIR/reseetz-test-made-and-removed\"; rmdir \"$TMPDIR/reseetz-test-made-and-removed\"");
    assert_eq!(code, Some(0), "{err}");

    let (code, err) = leak_check(&tmp, "exit 7");
    assert_eq!(code, Some(7), "the command's own failure wins: {err}");

    let (code, err) = leak_check(&tmp, "mkdir \"$TMPDIR/reseetz-test-left-behind\" \"$TMPDIR/other\"");
    assert_eq!(code, Some(3), "{err}");
    assert!(err.contains("reseetz-test-left-behind") && !err.contains("other"), "only `reseetz-test-` entries count: {err}");

    // A directory given as a symlink is searched too: macOS's /tmp is one (-> private/tmp).
    let real = tmp.join("real");
    let link = tmp.join("link");
    std::fs::create_dir(&real).expect("mkdir real");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    let (code, err) = leak_check_in(&real, &link, "mkdir \"$TMPDIR/reseetz-test-behind-a-link\"");
    assert_eq!(code, Some(3), "{err}");
    assert!(err.contains("reseetz-test-behind-a-link"), "{err}");

    // The bug behind #69: a shell stopped by pid orphans its child, which let go of the output,
    // so nextest's leak-timeout can't see it. The sweep lists the `sleep` and kills it.
    let (code, err) = leak_check(&tmp, "sleep 600 >/dev/null 2>&1 & exit 0");
    assert_eq!(code, Some(3), "{err}");
    assert!(err.contains("sleep 600"), "{err}");
}

/// `reseetz key new` writes an owner-only key and prints only its public half; a second run
/// refuses; `key show` refuses a key that group or others can read.
#[cfg(unix)]
#[test]
fn key_new_refuses_to_overwrite_and_show_refuses_an_open_key() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = reseetz_testkit::Scratch::new("e2e-key");
    let file = dir.join("key.pk8");
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"))
            .args(args)
            .arg("--file")
            .arg(&file)
            .env_remove("RESEETZ_KEY_FILE")
            .output()
            .expect("reseetz key")
    };
    let made = run(&["key", "new"]);
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let public = String::from_utf8_lossy(&made.stdout).trim().to_owned();
    assert_eq!(public.len(), 64, "{public}");
    assert_eq!(std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777, 0o600);
    let private = std::fs::read(&file).expect("read");
    let private_hex = private.iter().map(|b| format!("{b:02x}")).collect::<String>();
    assert!(!String::from_utf8_lossy(&made.stdout).contains(&private_hex));
    assert!(!String::from_utf8_lossy(&made.stderr).contains(&private_hex));

    let again = run(&["key", "new"]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("already exists"));
    assert_eq!(std::fs::read(&file).expect("read"), private, "the key is untouched");

    let shown = run(&["key", "show"]);
    assert_eq!(String::from_utf8_lossy(&shown.stdout).trim(), public);

    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let open = run(&["key", "show"]);
    assert!(!open.status.success());
    assert!(String::from_utf8_lossy(&open.stderr).contains("accessible to others"));
    assert_eq!(open.stdout, b"");
}

// `reseetz proxy` (#5): the built binary, pointed at a fake provider on loopback.

/// What the fake provider got: each request's `x-api-key`, path and body.
#[cfg(unix)]
type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, String, Vec<u8>)>>>;

/// The answer the fake provider gives every request.
#[cfg(unix)]
const FAKE_MESSAGE: &str =
    r#"{"id":"msg_01","type":"message","role":"assistant","content":[{"type":"text","text":"Hi."}],"stop_reason":"end_turn"}"#;

/// A stand-in Messages API on `http://127.0.0.1:<port>`, on its own runtime, so the tests that drive
/// the binary stay plain blocking code. Stops when dropped.
#[cfg(unix)]
struct FakeProvider {
    url: String,
    seen: Seen,
    _stop: oneshot::Sender<()>,
    _rt: tokio::runtime::Runtime,
}

#[cfg(unix)]
impl FakeProvider {
    fn start() -> FakeProvider {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
        let seen = Seen::default();
        let record = seen.clone();
        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let record = record.clone();
            async move {
                let key = req.headers().get("x-api-key").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
                let path = req.uri().path().to_owned();
                let body = axum::body::to_bytes(req.into_body(), 1 << 20).await.expect("request body");
                record.lock().expect("seen").push((key, path, body.to_vec()));
                (
                    [(http::header::CONTENT_TYPE, "application/json"), (http::HeaderName::from_static("request-id"), "req_fake")],
                    FAKE_MESSAGE,
                )
            }
        });
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let (stop, rx) = oneshot::channel::<()>();
        rt.spawn(reseetz_server::serve(listener, app, ServeOptions::default(), async {
            let _ = rx.await;
        }));
        FakeProvider { url, seen, _stop: stop, _rt: rt }
    }
}

/// `reseetz proxy` with `args`, reading nothing from the host: `HOME` is `home` and no `RESEETZ_*`
/// or XDG variable is inherited.
#[cfg(unix)]
fn proxy_command(home: &std::path::Path, args: &[&std::ffi::OsStr]) -> std::process::Command {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"));
    cmd.arg("proxy").args(args).args(["--log-format", "json"]).env("HOME", home);
    for var in
        ["RESEETZ_LISTEN", "RESEETZ_UPSTREAM", "RESEETZ_KEY_FILE", "RESEETZ_RECEIPT_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "RUST_LOG"]
    {
        cmd.env_remove(var);
    }
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    cmd
}

/// Makes a signing key with `reseetz key new` in `dir/keys` and returns its path.
#[cfg(unix)]
fn proxy_key(dir: &std::path::Path) -> std::path::PathBuf {
    let file = dir.join("keys").join("key.pk8");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"))
        .args(["key", "new", "--file"])
        .arg(&file)
        .env_remove("RESEETZ_KEY_FILE")
        .output()
        .expect("reseetz key new");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    file
}

/// Waits for `child` to exit, for at most a generous cap (it is killed past it), and returns its
/// output. A proxy that should have refused but started instead fails here rather than hanging.
#[cfg(unix)]
fn wait_capped(child: reseetz_testkit::GroupChild, what: &str) -> std::process::Output {
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let out = rx.recv_timeout(Duration::from_secs(60));
    if out.is_err() {
        let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
    }
    waiter.join().expect("waiter");
    out.unwrap_or_else(|_| panic!("{what}: still running after 60 s")).expect("wait")
}

/// Runs `reseetz proxy` expecting it to refuse at startup: its exit code and stderr.
#[cfg(unix)]
fn proxy_refusal(home: &std::path::Path, args: &[&std::ffi::OsStr]) -> (Option<i32>, String) {
    let child = reseetz_testkit::spawn_group(&mut proxy_command(home, args)).expect("spawn reseetz proxy");
    let out = wait_capped(child, "a proxy that should refuse");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!stderr.contains("proxy listening"), "it refused before listening: {stderr}");
    (out.status.code(), stderr)
}

/// Sends one `POST /v1/messages` to `addr` over HTTP/1.1 and returns the raw response.
#[cfg(unix)]
fn agent_request(addr: SocketAddr, api_key: &str, body: &str) -> String {
    use std::io::{Read as _, Write as _};
    let mut tcp = std::net::TcpStream::connect(addr).expect("connect to the proxy");
    tcp.set_read_timeout(Some(Duration::from_secs(60))).expect("read timeout");
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nhost: {addr}\r\nx-api-key: {api_key}\r\nanthropic-version: 2023-06-01\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    tcp.write_all(head.as_bytes()).and_then(|()| tcp.write_all(body.as_bytes())).expect("send");
    let mut resp = String::new();
    tcp.read_to_string(&mut resp).expect("read the response");
    resp
}

/// The proxy starts on a free loopback port, forwards an agent's request to the provider and its
/// answer back unchanged, sets up the receipt directory owner-only, and stops cleanly on SIGTERM.
#[cfg(unix)]
#[test]
fn proxy_forwards_an_agent_request_and_stops_cleanly_on_sigterm() {
    use std::io::BufRead as _;
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("proxy-run");
    let key = proxy_key(&dir);
    let receipts = dir.join("data").join("receipts");
    let provider = FakeProvider::start();
    let mut child = reseetz_testkit::spawn_group(&mut proxy_command(
        &dir,
        &[
            "--listen".as_ref(),
            "127.0.0.1:0".as_ref(),
            "--upstream".as_ref(),
            provider.url.as_ref(),
            "--key-file".as_ref(),
            key.as_ref(),
            "--receipt-dir".as_ref(),
            receipts.as_ref(),
        ],
    ))
    .expect("spawn reseetz proxy");

    // Every stderr line goes to the channel; the test waits on the "listening" line for the port.
    let stderr = child.child().stderr.take().expect("stderr");
    let (tx, lines) = std::sync::mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let mut log = Vec::new();
    let addr: SocketAddr = loop {
        let line = lines.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|e| panic!("no listening line ({e}): {log:#?}"));
        log.push(line.clone());
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("stderr line isn't JSON ({e}): {line}"));
        if v["message"].as_str().is_some_and(|m| m.starts_with("proxy listening")) {
            break v["addr"].as_str().expect("addr field").parse().expect("socket address");
        }
    };
    assert!(addr.ip().is_loopback() && addr.port() != 0, "{addr}");
    assert_eq!(std::fs::metadata(&receipts).expect("receipt dir").permissions().mode() & 0o777, 0o700);

    let body = r#"{"model":"claude-sonnet-4-5","max_tokens":64,"messages":[{"role":"user","content":"Say hi."}]}"#;
    let api_key = "sk-ant-api03-e2e-not-real";
    let resp = agent_request(addr, api_key, body);
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    assert!(resp.to_ascii_lowercase().contains("request-id: req_fake"), "{resp}");
    assert!(resp.ends_with(FAKE_MESSAGE), "the provider's body arrives unchanged: {resp}");
    let seen = provider.seen.lock().expect("seen").clone();
    assert_eq!(seen, [(api_key.to_owned(), "/v1/messages".to_owned(), body.as_bytes().to_vec())]);

    let pid = child.id().to_string();
    let killed = std::process::Command::new("kill").args(["-TERM", &pid]).status().expect("kill -TERM");
    assert!(killed.success());
    let out = wait_capped(child, "the proxy after SIGTERM");
    reader.join().expect("reader");
    log.extend(lines.try_iter());
    assert!(out.status.success(), "a SIGTERM stops the proxy with exit 0: {:?}\n{log:#?}", out.status);
    assert!(log.iter().any(|l| l.contains("proxy stopped")), "{log:#?}");
    let all = log.join("\n");
    assert!(!all.contains(api_key), "the API key is never logged");
    let private = std::fs::read(&key).expect("key");
    assert!(!all.contains(&private.iter().map(|b| format!("{b:02x}")).collect::<String>()), "the private key is never logged");
}

/// Each bad setting is refused before the proxy listens, with a message that names it: exit 2 for a
/// usage error (clap's), 1 for a setting that fails its check.
#[cfg(unix)]
#[test]
fn proxy_refuses_bad_settings_before_it_listens() {
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("proxy-refuse");
    let key = proxy_key(&dir);
    let receipts = dir.join("receipts");
    let provider = FakeProvider::start();
    let args = |listen: &str, upstream: &str, key: &std::path::Path, receipts: &std::path::Path| -> Vec<std::ffi::OsString> {
        [
            "--listen".as_ref(),
            OsStr::new(listen),
            "--upstream".as_ref(),
            OsStr::new(upstream),
            "--key-file".as_ref(),
            key.as_os_str(),
            "--receipt-dir".as_ref(),
            receipts.as_os_str(),
        ]
        .iter()
        .map(|s| s.to_os_string())
        .collect()
    };
    let refuse = |a: Vec<std::ffi::OsString>| proxy_refusal(&dir, &a.iter().map(std::ffi::OsString::as_os_str).collect::<Vec<_>>());

    // A missing key, with a hint to make one.
    let missing = dir.join("keys").join("missing.pk8");
    let (code, err) = refuse(args("127.0.0.1:0", &provider.url, &missing, &receipts));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("missing.pk8") && err.contains("reseetz key new"), "{err}");

    // A key others can read.
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let (code, err) = refuse(args("127.0.0.1:0", &provider.url, &key, &receipts));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("accessible to others"), "{err}");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    // An upstream `Upstream::new` refuses: plain http off loopback, and not a URL at all.
    for bad in ["http://example.com", "not a url"] {
        let (code, err) = refuse(args("127.0.0.1:0", bad, &key, &receipts));
        assert_eq!(code, Some(1), "{bad}: {err}");
        assert!(err.contains("--upstream"), "{bad}: {err}");
    }

    // A non-loopback listen address, refused by name.
    for bad in ["0.0.0.0:0", "[::]:0", "10.0.0.5:8080"] {
        let (code, err) = refuse(args(bad, &provider.url, &key, &receipts));
        assert_eq!(code, Some(2), "{bad}: {err}");
        assert!(err.contains("not a loopback address") && err.contains("loopback only"), "{bad}: {err}");
    }

    // A receipt directory others can enter, left as it was.
    let open = dir.join("open-receipts");
    std::fs::create_dir(&open).expect("mkdir");
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let (code, err) = refuse(args("127.0.0.1:0", &provider.url, &key, &open));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("open-receipts") && err.contains("mode 755"), "{err}");
    assert_eq!(std::fs::metadata(&open).expect("meta").permissions().mode() & 0o777, 0o755);
    assert!(provider.seen.lock().expect("seen").is_empty(), "nothing was forwarded");
}

/// `reseetz proxy --help` lists every flag and its variable, and no flag takes the key itself.
#[test]
fn proxy_help_lists_every_flag() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz")).args(["proxy", "--help"]).output().expect("reseetz proxy --help");
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    for want in [
        "--listen",
        "RESEETZ_LISTEN",
        "127.0.0.1:8080",
        "--upstream",
        "RESEETZ_UPSTREAM",
        "https://api.anthropic.com",
        "--key-file",
        "RESEETZ_KEY_FILE",
        "--receipt-dir",
        "RESEETZ_RECEIPT_DIR",
        "--shutdown-timeout",
    ] {
        assert!(help.contains(want), "{want} missing from:\n{help}");
    }
    let key_flags: Vec<&str> = help.split_whitespace().filter(|w| w.starts_with("--key")).collect();
    assert!(key_flags.iter().all(|f| *f == "--key-file"), "the key is passed as a file only: {key_flags:?}");
}

/// Runs `reseetz verify` with `args`, reading nothing from the host: no `RESEETZ_*` log variable
/// is inherited.
#[cfg(unix)]
fn verify_command(args: &[&std::ffi::OsStr]) -> std::process::Output {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"));
    cmd.arg("verify").args(args).stdin(std::process::Stdio::null());
    for var in ["RESEETZ_LOG_FORMAT", "RUST_LOG", "OTEL_EXPORTER_OTLP_ENDPOINT"] {
        cmd.env_remove(var);
    }
    cmd.output().expect("reseetz verify")
}

#[cfg(unix)]
fn verify_output_text(out: &std::process::Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// The decoded bytes of a golden receipt in docs/receipt-examples (stored as one line of hex).
#[cfg(unix)]
fn golden_receipt_bytes(file: &str) -> Vec<u8> {
    let text = repo_file(&format!("docs/receipt-examples/{file}"));
    text.trim()
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            let s = std::str::from_utf8(pair).expect("hex is ASCII");
            u8::from_str_radix(s, 16).expect("hex")
        })
        .collect()
}

#[cfg(unix)]
fn verify_receipt_file(dir: &std::path::Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write receipt copy");
    path
}

/// `reseetz verify path` fails, and its output carries the `reseetz-receipt` crate's reason for
/// these bytes, verbatim.
#[cfg(unix)]
fn assert_verify_rejects(path: &std::path::Path, bytes: &[u8]) {
    let expected = reseetz_receipt::Receipt::parse(bytes).expect_err("the crate rejects these bytes").to_string();
    let out = verify_command(&[path.as_os_str()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "verify unexpectedly passed: {text}");
    assert!(text.contains(&expected), "reason {expected:?} missing from: {text}");
}

#[cfg(unix)]
fn cbor_head(out: &mut Vec<u8>, base: u8, n: u64) {
    if let Ok(b) = u8::try_from(n) {
        if b < 24 {
            out.push(base | b);
        } else {
            out.push(base | 0x18);
            out.push(b);
        }
    } else if let Ok(v) = u16::try_from(n) {
        out.push(base | 0x19);
        out.extend(v.to_be_bytes());
    } else if let Ok(v) = u32::try_from(n) {
        out.push(base | 0x1a);
        out.extend(v.to_be_bytes());
    } else {
        out.push(base | 0x1b);
        out.extend(n.to_be_bytes());
    }
}

#[cfg(unix)]
fn cbor_uint(out: &mut Vec<u8>, n: u64) {
    cbor_head(out, 0x00, n);
}

#[cfg(unix)]
fn cbor_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    cbor_head(out, 0x40, u64::try_from(bytes.len()).expect("length fits"));
    out.extend(bytes);
}

#[cfg(unix)]
fn cbor_text(out: &mut Vec<u8>, text: &str) {
    cbor_head(out, 0x60, u64::try_from(text.len()).expect("length fits"));
    out.extend(text.as_bytes());
}

/// A body encoded without the writer's checks (mirroring reseetz-receipt's test-only `Raw`):
/// valid, or with one extra capture field when `extra_capture_field` is set.
#[cfg(unix)]
fn verify_raw_body(extra_capture_field: bool) -> Vec<u8> {
    let mut out = Vec::new();
    cbor_head(&mut out, 0xa0, 3);
    cbor_uint(&mut out, 1);
    cbor_head(&mut out, 0xa0, if extra_capture_field { 7 } else { 6 });
    cbor_uint(&mut out, 1);
    cbor_text(&mut out, "POST");
    cbor_uint(&mut out, 2);
    cbor_text(&mut out, "/v1/messages");
    cbor_uint(&mut out, 3);
    cbor_uint(&mut out, 200);
    cbor_uint(&mut out, 4);
    cbor_uint(&mut out, 0);
    cbor_uint(&mut out, 5);
    cbor_uint(&mut out, 0);
    cbor_uint(&mut out, 6);
    cbor_uint(&mut out, 0);
    if extra_capture_field {
        cbor_uint(&mut out, 7);
        cbor_uint(&mut out, 0);
    }
    cbor_uint(&mut out, 2);
    cbor_uint(&mut out, 0);
    cbor_uint(&mut out, 3);
    cbor_head(&mut out, 0x80, 2);
    for kind in [1u64, 2] {
        cbor_head(&mut out, 0xa0, 2);
        cbor_uint(&mut out, 1);
        cbor_uint(&mut out, kind);
        cbor_uint(&mut out, 2);
        cbor_bytes(&mut out, &[0u8; 32]);
    }
    out
}

/// An envelope around `body_bytes`, validly signed under `version` with the seed-1 key, whatever
/// the body holds — so a rejection can only come from the rule under test.
#[cfg(unix)]
fn verify_sign_raw(body_bytes: &[u8], version: u64) -> Vec<u8> {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    let pair = Ed25519KeyPair::from_seed_unchecked(&[1u8; 32]).expect("32-byte seed");
    let mut signer = [0u8; 32];
    signer.copy_from_slice(pair.public_key().as_ref());
    let message = reseetz_receipt::signed_message(version, body_bytes);
    let mut signature = [0u8; 64];
    signature.copy_from_slice(pair.sign(&message).as_ref());
    let mut out = Vec::new();
    cbor_head(&mut out, 0xa0, 4);
    cbor_uint(&mut out, 1);
    cbor_uint(&mut out, version);
    cbor_uint(&mut out, 2);
    cbor_bytes(&mut out, body_bytes);
    cbor_uint(&mut out, 3);
    cbor_bytes(&mut out, &signer);
    cbor_uint(&mut out, 4);
    cbor_bytes(&mut out, &signature);
    out
}

/// The golden complete-exchange receipt verifies at the CLI, and the report names what was
/// checked (signature, structure, the seed-1 signer, the capture) and what was not.
#[cfg(unix)]
#[test]
fn verify_golden_complete_receipt_reports_checked_and_not_checked() {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    let dir = scratch("verify-complete");
    let path = verify_receipt_file(&dir, "complete-exchange.receipt", &golden_receipt_bytes("complete-exchange.hex"));
    let out = verify_command(&[path.as_os_str()]);
    assert!(out.status.success(), "{}", verify_output_text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let pair = Ed25519KeyPair::from_seed_unchecked(&[1u8; 32]).expect("32-byte seed");
    let signer_hex: String = pair.public_key().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    for want in [
        "valid",
        "signature and structure verified",
        signer_hex.as_str(),
        "POST",
        "/v1/messages",
        "200",
        "not checked",
        "signer trust",
        "provider proof",
    ] {
        assert!(stdout.contains(want), "{want:?} missing from:\n{stdout}");
    }
}

/// The golden truncated-exchange receipt verifies, and the report says it is truncated.
#[cfg(unix)]
#[test]
fn verify_golden_truncated_receipt_reports_truncated() {
    let dir = scratch("verify-truncated");
    let path = verify_receipt_file(&dir, "truncated-exchange.receipt", &golden_receipt_bytes("truncated-exchange.hex"));
    let out = verify_command(&[path.as_os_str()]);
    assert!(out.status.success(), "{}", verify_output_text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(stdout.contains("valid") && stdout.contains("truncated"), "report missing verdict/truncated:\n{stdout}");
}

/// One flipped byte in a copy of the golden receipt (in its signature) is rejected at the CLI
/// with the crate's reason.
#[cfg(unix)]
#[test]
fn verify_rejects_a_receipt_with_a_flipped_byte() {
    let dir = scratch("verify-flipped");
    let mut bytes = golden_receipt_bytes("complete-exchange.hex");
    let last = bytes.len().saturating_sub(1);
    bytes[last] ^= 0x01;
    let path = verify_receipt_file(&dir, "flipped.receipt", &bytes);
    assert_verify_rejects(&path, &bytes);
}

/// A file cut in half is rejected at the CLI with the crate's reason.
#[cfg(unix)]
#[test]
fn verify_rejects_a_truncated_file() {
    let dir = scratch("verify-half");
    let good = golden_receipt_bytes("complete-exchange.hex");
    let bytes = &good[..good.len() / 2];
    let path = verify_receipt_file(&dir, "half.receipt", bytes);
    assert_verify_rejects(&path, bytes);
}

/// An empty file is rejected at the CLI with the crate's reason.
#[cfg(unix)]
#[test]
fn verify_rejects_an_empty_file() {
    let dir = scratch("verify-empty");
    let path = verify_receipt_file(&dir, "empty.receipt", &[]);
    assert_verify_rejects(&path, &[]);
}

/// An oversized input is rejected at the CLI with the crate's reason.
#[cfg(unix)]
#[test]
fn verify_rejects_an_oversized_file() {
    let dir = scratch("verify-oversized");
    let bytes = vec![0u8; reseetz_receipt::MAX_RECEIPT_BYTES + 1];
    let path = verify_receipt_file(&dir, "oversized.receipt", &bytes);
    assert_verify_rejects(&path, &bytes);
}

/// A validly signed version 2 receipt is rejected at the CLI: the reason names the version.
#[cfg(unix)]
#[test]
fn verify_rejects_an_unknown_version() {
    let dir = scratch("verify-version");
    let bytes = verify_sign_raw(&verify_raw_body(false), 2);
    let path = verify_receipt_file(&dir, "version-2.receipt", &bytes);
    assert_verify_rejects(&path, &bytes);
}

/// A validly signed body with an extra capture field is rejected at the CLI: the reason names
/// the fields.
#[cfg(unix)]
#[test]
fn verify_rejects_an_unknown_field() {
    let dir = scratch("verify-field");
    let bytes = verify_sign_raw(&verify_raw_body(true), 1);
    let path = verify_receipt_file(&dir, "extra-field.receipt", &bytes);
    assert_verify_rejects(&path, &bytes);
}

/// A missing receipt file fails non-zero and the message names the path.
#[cfg(unix)]
#[test]
fn verify_missing_file_fails_and_names_the_path() {
    let dir = scratch("verify-missing");
    let missing = dir.join("no-such-receipt.bin");
    let out = verify_command(&[missing.as_os_str()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "verify unexpectedly passed: {text}");
    assert!(text.contains("no-such-receipt.bin"), "path missing from: {text}");
}

/// `--require-provider-proof` on a good v1 receipt fails, naming the missing provider proof
/// (spec rule 9: a v1 receipt never carries one).
#[cfg(unix)]
#[test]
fn verify_require_provider_proof_rejects_a_good_receipt() {
    let dir = scratch("verify-proof");
    let path = verify_receipt_file(&dir, "complete-exchange.receipt", &golden_receipt_bytes("complete-exchange.hex"));
    let out = verify_command(&[path.as_os_str(), "--require-provider-proof".as_ref()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "verify unexpectedly passed: {text}");
    assert!(text.contains("provider proof"), "provider proof missing from: {text}");
}

/// `reseetz verify --help` exits 0 and documents the positional receipt path and the flag.
#[test]
fn verify_help_documents_the_receipt_path_and_flag() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz")).args(["verify", "--help"]).output().expect("reseetz verify --help");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("RECEIPT"), "positional missing from:\n{help}");
    assert!(help.contains("--require-provider-proof"), "flag missing from:\n{help}");
    assert!(help.contains("--chain"), "chain flag missing from:\n{help}");
    assert!(help.contains("--json"), "json flag missing from:\n{help}");
}

/// A 3-receipt chain (seq 0, 1, 2) written as `<seq>.receipt` files into `dir`, linked by
/// `prev`, with the given `refused` count on each receipt.
#[cfg(unix)]
fn verify_chain_files(dir: &std::path::Path, refused: [u64; 3]) -> Vec<std::path::PathBuf> {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    let pair = Ed25519KeyPair::from_seed_unchecked(&[1u8; 32]).expect("32-byte seed");
    let mut signer = [0u8; reseetz_receipt::SIGNER_LEN];
    signer.copy_from_slice(pair.public_key().as_ref());
    let mut prev = [0u8; reseetz_receipt::CHAIN_HASH_LEN];
    let mut paths = Vec::new();
    for (seq, refused) in refused.iter().enumerate() {
        let seq = u64::try_from(seq).expect("small seq");
        let body = reseetz_receipt::Body {
            capture: reseetz_receipt::Capture {
                method: "POST".into(),
                path: "/v1/messages".into(),
                status: 200,
                started_ns: 0,
                elapsed_ns: 0,
                flags: 0,
            },
            split: 0,
            parts: vec![
                reseetz_receipt::Part { kind: reseetz_receipt::PART_KIND_REQUEST_BODY, commitment: [0u8; 32] },
                reseetz_receipt::Part { kind: reseetz_receipt::PART_KIND_RESPONSE_BODY, commitment: [0u8; 32] },
            ],
            chain: Some(reseetz_receipt::ChainFields { seq, prev, refused: *refused }),
        };
        let receipt = reseetz_receipt::Receipt::build(&body, signer, |m| {
            let mut signature = [0u8; 64];
            signature.copy_from_slice(pair.sign(m).as_ref());
            signature
        })
        .expect("chain receipt builds");
        prev = receipt.chain_hash();
        paths.push(verify_receipt_file(dir, &format!("{seq:020}.receipt"), &receipt.encode()));
    }
    paths
}

/// `verify --chain` on a 3-chain whose last receipt records 2 refusals exits 0 and reports
/// the gap of 2 after seq 1.
#[cfg(unix)]
#[test]
fn verify_chain_reports_a_recorded_gap_and_exits_zero() {
    let dir = scratch("verify-chain-gap");
    verify_chain_files(dir.path(), [0, 0, 2]);
    let out = verify_command(&["--chain".as_ref(), dir.path().as_os_str()]);
    let text = verify_output_text(&out);
    assert!(out.status.success(), "recorded gaps alone exit 0: {text}");
    for want in ["gap after seq 1: refused 2", "total refused: 2", "valid"] {
        assert!(text.contains(want), "{want:?} missing from:\n{text}");
    }
}

/// Deleting the middle receipt makes `verify --chain` exit non-zero and report the missing
/// seq and the broken link.
#[cfg(unix)]
#[test]
fn verify_chain_reports_a_missing_receipt_and_exits_nonzero() {
    let dir = scratch("verify-chain-missing");
    let paths = verify_chain_files(dir.path(), [0, 0, 0]);
    std::fs::remove_file(&paths[1]).expect("delete the middle receipt");
    let out = verify_command(&["--chain".as_ref(), dir.path().as_os_str()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "a dropped receipt must fail: {text}");
    for want in ["missing seq 1", "broken prev link at seq 2"] {
        assert!(text.contains(want), "{want:?} missing from:\n{text}");
    }
}

/// `--chain` together with the positional receipt is a usage error.
#[cfg(unix)]
#[test]
fn verify_chain_with_a_positional_receipt_is_a_usage_error() {
    let dir = scratch("verify-chain-conflict");
    let paths = verify_chain_files(dir.path(), [0, 0, 0]);
    let out = verify_command(&[paths[0].as_os_str(), "--chain".as_ref(), dir.path().as_os_str()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "--chain plus a positional receipt must fail: {text}");
}

/// Parses the JSON object `reseetz verify --json` prints on stdout.
#[cfg(unix)]
fn verify_json_stdout(out: &std::process::Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("stdout is not one JSON object ({e}):\n{}", verify_output_text(out)))
}

/// `verify <complete> --json` prints the full receipt object: capture fields, two parts, no
/// chain, and the checked/not-checked lists.
#[cfg(unix)]
#[test]
fn verify_json_reports_complete_receipt_fields() {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    let dir = scratch("verify-json-complete");
    let path = verify_receipt_file(&dir, "complete-exchange.receipt", &golden_receipt_bytes("complete-exchange.hex"));
    let out = verify_command(&[path.as_os_str(), "--json".as_ref()]);
    assert!(out.status.success(), "{}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], true);
    assert_eq!(value["mode"], "receipt");
    assert_eq!(value["path"], path.display().to_string());
    assert_eq!(value["version"], 1);
    let pair = Ed25519KeyPair::from_seed_unchecked(&[1u8; 32]).expect("32-byte seed");
    let signer_hex: String = pair.public_key().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(value["signer"], signer_hex);
    assert_eq!(value["capture"]["method"], "POST");
    assert_eq!(value["capture"]["path"], "/v1/messages");
    assert_eq!(value["capture"]["status"], 200);
    assert_eq!(value["capture"]["truncated"], false);
    assert!(value["capture"]["started_ns"].as_u64().is_some());
    assert!(value["capture"]["elapsed_ns"].as_u64().is_some());
    assert_eq!(value["capture"]["flags"], 0);
    let parts = value["parts"].as_array().expect("parts array");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["index"], 0);
    assert_eq!(parts[0]["kind"], 1);
    assert_eq!(parts[0]["kind_name"], "request body");
    assert_eq!(parts[0]["commitment"].as_str().expect("commitment").len(), 64);
    assert_eq!(parts[1]["index"], 1);
    assert_eq!(parts[1]["kind"], 2);
    assert_eq!(parts[1]["kind_name"], "response body");
    assert!(value["chain"].is_null(), "v1 chain must be null: {}", value["chain"]);
    let checked = value["checked"].as_array().expect("checked array");
    assert!(checked.iter().any(|v| v == "signature and structure verified"));
    assert!(checked.iter().any(|v| v == "version, field rules and field ranges verified"));
    let not_checked = value["not_checked"].as_array().expect("not_checked array");
    assert_eq!(not_checked.len(), 4);
    assert!(not_checked.iter().any(|v| v.as_str().is_some_and(|s| s.contains("signer trust"))));
    assert!(not_checked.iter().any(|v| v.as_str().is_some_and(|s| s.contains("provider proof"))));
}

/// `verify <truncated> --json` reports the truncated flag in capture.
#[cfg(unix)]
#[test]
fn verify_json_reports_truncated_capture() {
    let dir = scratch("verify-json-truncated");
    let path = verify_receipt_file(&dir, "truncated-exchange.receipt", &golden_receipt_bytes("truncated-exchange.hex"));
    let out = verify_command(&[path.as_os_str(), "--json".as_ref()]);
    assert!(out.status.success(), "{}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], true);
    assert_eq!(value["capture"]["truncated"], true);
    assert_eq!(value["capture"]["flags"], 1);
}

/// `verify <flipped> --json` fails non-zero and prints `valid: false` with the crate's reason.
#[cfg(unix)]
#[test]
fn verify_json_reports_rejection_reason() {
    let dir = scratch("verify-json-flipped");
    let mut bytes = golden_receipt_bytes("complete-exchange.hex");
    let last = bytes.len().saturating_sub(1);
    bytes[last] ^= 0x01;
    let expected = reseetz_receipt::Receipt::parse(&bytes).expect_err("the crate rejects these bytes").to_string();
    let path = verify_receipt_file(&dir, "flipped.receipt", &bytes);
    let out = verify_command(&[path.as_os_str(), "--json".as_ref()]);
    assert!(!out.status.success(), "a flipped receipt must fail: {}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], false);
    let error = value["error"].as_str().expect("error string");
    assert!(error.contains(&expected), "reason {expected:?} missing from {error:?}");
}

/// `verify <missing> --json` fails non-zero and prints the path in the error.
#[cfg(unix)]
#[test]
fn verify_json_missing_file_reports_error() {
    let dir = scratch("verify-json-missing");
    let missing = dir.join("no-such-receipt.bin");
    let out = verify_command(&[missing.as_os_str(), "--json".as_ref()]);
    assert!(!out.status.success(), "a missing file must fail: {}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], false);
    let error = value["error"].as_str().expect("error string");
    assert!(error.contains("no-such-receipt.bin"), "path missing from {error:?}");
}

/// `verify <good> --json --require-provider-proof` fails non-zero with the provider-proof error.
#[cfg(unix)]
#[test]
fn verify_json_require_provider_proof_reports_error() {
    let dir = scratch("verify-json-proof");
    let path = verify_receipt_file(&dir, "complete-exchange.receipt", &golden_receipt_bytes("complete-exchange.hex"));
    let out = verify_command(&[path.as_os_str(), "--json".as_ref(), "--require-provider-proof".as_ref()]);
    assert!(!out.status.success(), "provider proof must fail: {}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], false);
    let error = value["error"].as_str().expect("error string");
    assert!(error.contains("provider proof"), "provider proof missing from {error:?}");
}

/// `verify --chain <dir> --json` on a gap chain exits 0 and reports the receipts, files, gap
/// and total refused.
#[cfg(unix)]
#[test]
fn verify_json_chain_reports_gap_and_exits_zero() {
    let dir = scratch("verify-json-chain-gap");
    let paths = verify_chain_files(dir.path(), [0, 0, 2]);
    let out = verify_command(&["--chain".as_ref(), dir.path().as_os_str(), "--json".as_ref()]);
    assert!(out.status.success(), "recorded gaps alone exit 0: {}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], true);
    assert_eq!(value["mode"], "chain");
    assert_eq!(value["directory"], dir.path().display().to_string());
    assert_eq!(value["receipts"], 3);
    let files: Vec<String> = paths.iter().map(|path| path.display().to_string()).collect();
    assert_eq!(value["files"], serde_json::json!(files));
    assert_eq!(value["problems"], serde_json::json!([]));
    let gaps = value["gaps"].as_array().expect("gaps array");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0], serde_json::json!({"after_seq": 1, "seq": 2, "refused": 2}));
    assert_eq!(value["total_refused"], 2);
    assert_eq!(value["checked"].as_array().expect("checked").len(), 2);
    assert_eq!(value["not_checked"].as_array().expect("not_checked").len(), 4);
}

/// `verify --chain <dir> --json` with the middle receipt deleted exits non-zero with the same
/// failure as text mode, and prints `valid: false` and the chain problems.
#[cfg(unix)]
#[test]
fn verify_json_chain_reports_invalid_chain() {
    let dir = scratch("verify-json-chain-missing");
    let paths = verify_chain_files(dir.path(), [0, 0, 0]);
    std::fs::remove_file(&paths[1]).expect("delete the middle receipt");
    let text_out = verify_command(&["--chain".as_ref(), dir.path().as_os_str()]);
    let out = verify_command(&["--chain".as_ref(), dir.path().as_os_str(), "--json".as_ref()]);
    assert!(!out.status.success(), "a dropped receipt must fail: {}", verify_output_text(&out));
    assert_eq!(out.status.code(), text_out.status.code(), "json and text modes exit alike");
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], false);
    let problems = value["problems"].as_array().expect("problems array");
    assert!(!problems.is_empty(), "problems must be non-empty");
    assert!(problems.iter().any(|p| p.as_str().is_some_and(|s| s.contains("missing seq 1"))), "missing seq problem not in {problems:?}");
    assert!(problems.iter().any(|p| p.as_str().is_some_and(|s| s.contains("broken prev link"))), "broken link problem not in {problems:?}");
}
