//! `reseetz call`: call an operation from the capability table (`reseetz_server::methods`), in-process or
//! against a running server (`--url`). With no method name, lists the table.
//!
//! The in-process path builds its own state with no job queue, so `users.create` there enqueues no
//! `user_created` job, and cache invalidation reaches a running server only through a shared cache
//! backend. Use `--url` to act on a running server exactly as its routes do.

use crate::backend::DbArgs;
use crate::tlsargs::ClientTls;
use anyhow::{Context as _, bail};
use reseetz_server::methods::{self, Kind};
use serde_json::{Map, Value};

#[derive(clap::Args)]
#[command(after_help = "Run `reseetz call` with no method to list every method with its parameters and safety class.")]
pub(crate) struct Args {
    /// Method name, e.g. `users.list`. Omit to list the methods.
    method: Option<String>,
    /// Parameters as `key=value` (typed by the method's table entry).
    params: Vec<String>,
    /// Parameters as one JSON object (merged under any `key=value` pairs).
    #[arg(long)]
    json: Option<String>,
    /// Call this server's `/api/call/{method}` instead of running the method in-process.
    #[arg(long, env = "RESEETZ_URL")]
    url: Option<String>,
    #[command(flatten)]
    tls: ClientTls,
    #[command(flatten)]
    db: DbArgs,
    /// Token secret for the in-process `token.*` methods.
    #[arg(long, env = "RESEETZ_TOKEN_SECRET", default_value = "dev-secret-change-me", hide_env_values = true)]
    secret: String,
}

pub(crate) async fn run(a: Args) -> anyhow::Result<()> {
    let client = || -> anyhow::Result<_> {
        Ok(reseetz_client::HttpClient::new(reseetz_client::ClientOptions { tls: a.tls.options()?, ..Default::default() })?)
    };
    let base = a.url.as_deref().map(|u| u.trim_end_matches('/').to_string());
    let Some(name) = a.method.as_deref() else {
        let list: Vec<Value> = match &base {
            Some(base) => client()?.get_json(&format!("{base}/api/methods")).await?,
            None => methods::METHODS.iter().map(|m| serde_json::to_value(m.info())).collect::<Result<_, _>>()?,
        };
        print!("{}", format_list(&list));
        return Ok(());
    };
    let params = parse_params(name, a.json.as_deref(), &a.params)?;
    let result: Value = if let Some(base) = &base {
        client()?.post_json(&format!("{base}/api/call/{name}"), &params).await?
    } else {
        let state = local_state(&a.db, a.secret).await?;
        methods::call(&state, name, params).await.map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))?
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

/// In-process state for the table's handlers (also used by `reseetz mcp`): no job queue, the store and
/// cache from `db`.
pub(crate) async fn local_state(db: &DbArgs, secret: String) -> anyhow::Result<reseetz_server::AppState> {
    let cfg = reseetz_server::Config {
        store: crate::backend::user_store(db)?,
        cache: crate::backend::cache(db).await?,
        token_secret: secret.into_bytes(),
        ..Default::default()
    };
    Ok(reseetz_server::AppState::new(cfg))
}

/// Builds the params object from `--json` and `key=value` pairs. Values of parameters the local
/// table knows are typed by it; others are read as JSON when they parse, else as strings.
fn parse_params(method: &str, json: Option<&str>, pairs: &[String]) -> anyhow::Result<Value> {
    let mut out = match json {
        Some(j) => match serde_json::from_str(j).context("--json")? {
            Value::Object(m) => m,
            _ => bail!("--json must be a JSON object"),
        },
        None => Map::new(),
    };
    let entry = methods::find(method);
    for pair in pairs {
        let Some((k, v)) = pair.split_once('=') else { bail!("parameters are key=value, got {pair:?}") };
        let value = match entry.and_then(|m| m.param(k)).map(|p| p.kind) {
            Some(Kind::String) => Value::String(v.to_string()),
            Some(Kind::Integer) => Value::from(v.parse::<u64>().with_context(|| format!("{k} must be a non-negative integer"))?),
            None => serde_json::from_str(v).unwrap_or_else(|_| Value::String(v.to_string())),
        };
        out.insert(k.to_string(), value);
    }
    Ok(Value::Object(out))
}

/// `reseetz call` with no method: one block per method, from `GET /api/methods`-shaped JSON.
fn format_list(list: &[Value]) -> String {
    let mut out = String::new();
    for m in list {
        let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
        out.push_str(&format!("{:<20} {:<12} {}\n", s(&m["name"]), s(&m["safety"]), s(&m["help"])));
        for p in m["params"].as_array().into_iter().flatten() {
            let req = if p["required"] == true { "required" } else { "optional" };
            out.push_str(&format!("    {:<14} {:<8} {req:<9} {}\n", s(&p["name"]), s(&p["kind"]), s(&p["help"])));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pairs_are_typed_by_the_table_and_override_json() {
        let pairs = ["pageSize=5".to_string(), "cursor=123".to_string()];
        let v = parse_params("users.list", Some(r#"{"pageSize": 1}"#), &pairs).expect("params");
        assert_eq!(v, json!({"pageSize": 5, "cursor": "123"}));
        assert!(parse_params("users.list", None, &["pageSize=x".into()]).is_err());
        assert!(parse_params("users.list", None, &["pageSize".into()]).is_err());
        assert!(parse_params("users.list", Some("[]"), &[]).is_err());
    }

    #[test]
    fn unknown_methods_read_values_as_json_or_strings() {
        let v = parse_params("remote.only", None, &["n=3".into(), "s=hi".into()]).expect("params");
        assert_eq!(v, json!({"n": 3, "s": "hi"}));
    }

    #[test]
    fn the_list_shows_every_method_with_its_params_and_safety() {
        let list: Vec<Value> = methods::METHODS.iter().map(|m| serde_json::to_value(m.info()).expect("info")).collect();
        let text = format_list(&list);
        for m in methods::METHODS {
            assert!(text.contains(m.name), "{} missing from:\n{text}", m.name);
        }
        assert!(text.contains("users.create         write"), "{text}");
        assert!(text.contains("    name           string   required"), "{text}");
    }
}
