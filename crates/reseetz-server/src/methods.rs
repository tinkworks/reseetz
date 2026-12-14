//! The capability table: every operation the server can do is one [`Method`] in [`METHODS`].
//!
//! Fronts are thin clients of it: `GET /api/methods` lists the table, `POST /api/call/{name}`
//! dispatches through [`call`], and `reseetz call` does both from the CLI (in-process, or against a
//! server with `--url`). The REST routes under `/api/*` share the same handlers. Adding an entry
//! here is enough for it to appear in all of them.
//!
//! Each entry carries its [`Safety`] class (a required field, so a new entry can't skip it) and
//! its parameters; [`call`] rejects parameters the entry doesn't declare, and the tests check that
//! the schema's `required` list agrees with what the handlers report missing.

use crate::error::ApiError;
use crate::state::AppState;
use crate::store::{NewUser, User};
use axum::http::StatusCode;
use reseetz_core::paginator::{self, Page};
use reseetz_tokens::StandardClaims;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::future::Future;
use std::pin::Pin;

/// What a handler returns: the result as JSON, or an [`ApiError`].
pub type MethodFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, ApiError>> + Send + 'a>>;

/// What calling an operation can do to the world. Agent fronts (MCP tool annotations) and
/// confirmation prompts key off this, so every entry states it explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Safety {
    /// Reads state; calling it any number of times changes nothing.
    ReadOnly,
    /// Adds or changes state; nothing existing is lost.
    Write,
    /// Removes or overwrites state.
    Destructive,
}

/// The JSON type a parameter takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    String,
    Integer,
}

impl Kind {
    fn schema_type(self) -> &'static str {
        match self {
            Kind::String => "string",
            Kind::Integer => "integer",
        }
    }
}

/// One parameter of a [`Method`].
#[derive(Debug, Serialize)]
pub struct Param {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
    pub help: &'static str,
    /// A valid value, as JSON text (used by the table's agreement tests).
    #[serde(skip)]
    pub example: &'static str,
}

/// One operation: name, help, safety class, parameters and handler.
pub struct Method {
    pub name: &'static str,
    pub help: &'static str,
    pub safety: Safety,
    pub params: &'static [Param],
    pub handler: for<'a> fn(&'a AppState, Params) -> MethodFuture<'a>,
}

/// Wire form of a [`Method`] in `GET /api/methods`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MethodInfo {
    pub name: &'static str,
    pub help: &'static str,
    pub safety: Safety,
    pub params: &'static [Param],
    /// JSON Schema of the params object.
    pub input_schema: Value,
}

impl Method {
    /// JSON Schema for this method's params object.
    pub fn input_schema(&self) -> Value {
        let properties: Map<String, Value> =
            self.params.iter().map(|p| (p.name.to_string(), json!({"type": p.kind.schema_type(), "description": p.help}))).collect();
        let required: Vec<&str> = self.params.iter().filter(|p| p.required).map(|p| p.name).collect();
        json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
    }

    pub fn info(&self) -> MethodInfo {
        MethodInfo { name: self.name, help: self.help, safety: self.safety, params: self.params, input_schema: self.input_schema() }
    }

    pub fn param(&self, name: &str) -> Option<&'static Param> {
        self.params.iter().find(|p| p.name == name)
    }
}

pub static METHODS: &[Method] = &[
    Method {
        name: "users.list",
        help: "List users, one cursor-paginated page.",
        safety: Safety::ReadOnly,
        params: &[
            Param { name: "pageSize", kind: Kind::Integer, required: false, help: "Page size (1-100, default 20).", example: "2" },
            Param { name: "cursor", kind: Kind::String, required: false, help: "nextCursor of the previous page.", example: "\"\"" },
        ],
        handler: users_list,
    },
    Method {
        name: "users.create",
        help: "Create a user.",
        safety: Safety::Write,
        params: &[Param { name: "name", kind: Kind::String, required: true, help: "Display name, 1-100 characters.", example: "\"Ada\"" }],
        handler: users_create,
    },
    Method {
        name: "token.issue",
        help: "Sign an HS256 token for a subject.",
        safety: Safety::ReadOnly,
        params: &[
            Param { name: "sub", kind: Kind::String, required: true, help: "Subject.", example: "\"ada\"" },
            Param { name: "ttlSecs", kind: Kind::Integer, required: false, help: "Lifetime in seconds (max 86400).", example: "60" },
        ],
        handler: token_issue,
    },
    Method {
        name: "token.verify",
        help: "Verify an HS256 token and return its claims.",
        safety: Safety::ReadOnly,
        params: &[Param { name: "token", kind: Kind::String, required: true, help: "The token.", example: "\"x.y.z\"" }],
        handler: token_verify,
    },
    Method {
        name: "admin.traffic",
        help: "Per-route request counts and latency.",
        safety: Safety::ReadOnly,
        params: &[],
        handler: admin_traffic,
    },
    Method {
        name: "admin.healthchecks",
        help: "Run the readiness probes.",
        safety: Safety::ReadOnly,
        params: &[],
        handler: admin_healthchecks,
    },
];

/// The entry named `name`.
pub fn find(name: &str) -> Option<&'static Method> {
    METHODS.iter().find(|m| m.name == name)
}

/// Calls `name` with `params` (a JSON object, or null for none). Unknown methods are a 404;
/// parameters the entry doesn't declare are a 400.
pub async fn call(state: &AppState, name: &str, params: Value) -> Result<Value, ApiError> {
    let method =
        find(name).ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "unknown_method", "unknown method; see GET /api/methods"))?;
    let params = Params::from_value(params)?;
    if params.0.keys().any(|k| method.param(k).is_none()) {
        return Err(ApiError::bad_request("unknown parameter; see GET /api/methods"));
    }
    (method.handler)(state, params).await
}

/// A method's params object, with typed accessors that report errors the same way everywhere.
pub struct Params(Map<String, Value>);

impl Params {
    fn from_value(v: Value) -> Result<Self, ApiError> {
        match v {
            Value::Null => Ok(Params(Map::new())),
            Value::Object(m) => Ok(Params(m)),
            _ => Err(ApiError::bad_request("params must be a JSON object")),
        }
    }

    fn get(&self, name: &'static str) -> Option<&Value> {
        self.0.get(name).filter(|v| !v.is_null())
    }

    fn str(&self, name: &'static str) -> Result<Option<&str>, ApiError> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => v.as_str().map(Some).ok_or_else(|| ApiError::bad_request(format!("parameter `{name}` must be a string"))),
        }
    }

    fn u64(&self, name: &'static str) -> Result<Option<u64>, ApiError> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => {
                v.as_u64().map(Some).ok_or_else(|| ApiError::bad_request(format!("parameter `{name}` must be a non-negative integer")))
            }
        }
    }

    fn req_str(&self, name: &'static str) -> Result<&str, ApiError> {
        self.str(name)?.ok_or_else(|| missing(name))
    }
}

/// The error for a required parameter that wasn't given.
pub fn missing(name: &'static str) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "missing_param", format!("missing parameter `{name}`"))
}

fn to_value<T: Serialize>(v: &T) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

fn users_list(s: &AppState, p: Params) -> MethodFuture<'_> {
    Box::pin(async move {
        let size = p.u64("pageSize")?.map(|n| n.to_string());
        let (body, _hit) = list_users(s, size.as_deref(), p.str("cursor")?.filter(|c| !c.is_empty())).await?;
        serde_json::from_str(&body).map_err(|e| ApiError::internal(e.to_string()))
    })
}

fn users_create(s: &AppState, p: Params) -> MethodFuture<'_> {
    Box::pin(async move { to_value(&create_user(s, p.req_str("name")?).await?) })
}

fn token_issue(s: &AppState, p: Params) -> MethodFuture<'_> {
    Box::pin(async move { to_value(&issue_token(s, p.req_str("sub")?, p.u64("ttlSecs")?)?) })
}

fn token_verify(s: &AppState, p: Params) -> MethodFuture<'_> {
    Box::pin(async move {
        let claims = s.tokens().verify::<StandardClaims>(p.req_str("token")?).map_err(|e| ApiError::unauthorized(e.to_string()))?;
        to_value(&claims)
    })
}

fn admin_traffic(s: &AppState, _p: Params) -> MethodFuture<'_> {
    Box::pin(async move { to_value(&s.traffic().snapshot()) })
}

fn admin_healthchecks(s: &AppState, _p: Params) -> MethodFuture<'_> {
    Box::pin(async move { to_value(&s.probe_all().await) })
}

// Shared by the table's handlers and the REST routes in `api.rs`.

const USERS_GEN: &str = "users:gen";

/// One page of users as JSON, and whether it came from the cache.
pub(crate) async fn list_users(s: &AppState, page_size: Option<&str>, cursor: Option<&str>) -> Result<(String, bool), ApiError> {
    let size = paginator::clamp_page_size(page_size, 20, 100);
    let after = match cursor {
        Some(c) => Some(paginator::decode::<i64>(c).map_err(|e| ApiError::bad_request(e.to_string()))?),
        None => None,
    };
    // Generation-keyed: a write bumps `users:gen`, so older pages are simply never read again.
    let generation = s.0.cache.get(USERS_GEN).await.ok().flatten().unwrap_or_default();
    let key = format!("users:{generation}:{size}:{after:?}");
    if let Ok(Some(body)) = s.0.cache.get(&key).await {
        return Ok((body, true));
    }
    let rows = s.0.store.list(after, size + 1).await.map_err(|e| ApiError::internal(e.0))?;
    let page = Page::from_fetch(rows, size, |u: &User| paginator::encode(&u.id));
    let body = serde_json::to_string(&page).map_err(|e| ApiError::internal(e.to_string()))?;
    if let Err(e) = s.0.cache.set(&key, body.clone(), Some(s.0.cfg.users_cache_ttl)).await {
        tracing::warn!(error = %e, "cache write failed");
    }
    Ok((body, false))
}

pub(crate) async fn create_user(s: &AppState, name: &str) -> Result<User, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.len() > 100 {
        return Err(ApiError::bad_request("name must be 1-100 characters"));
    }
    let user = s.0.store.create(NewUser { name: name.to_string() }).await.map_err(|e| ApiError::internal(e.0))?;
    if let Some(jobs) = &s.0.jobs
        && let Err(e) = jobs.insert(&crate::UserCreated { user_id: user.id, name: user.name.clone() }).await
    {
        tracing::warn!(error = %e, user_id = user.id, "enqueueing user_created failed");
    }
    // Any write invalidates every cached page.
    if let Err(e) = s.0.cache.incr(USERS_GEN).await {
        tracing::warn!(error = %e, "cache invalidation failed");
    }
    Ok(user)
}

pub(crate) fn issue_token(s: &AppState, sub: &str, ttl_secs: Option<u64>) -> Result<crate::TokenResponse, ApiError> {
    if sub.is_empty() {
        return Err(missing("sub"));
    }
    let now = s.tokens().now_unix();
    let exp = now + ttl_secs.unwrap_or(3600).min(86_400);
    let claims =
        StandardClaims { sub: Some(sub.to_string()), iat: Some(now), exp: Some(exp), iss: Some("reseetz".into()), ..Default::default() };
    let token = s.tokens().sign(&claims).map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(crate::TokenResponse { token, expires_at: exp })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;
    use std::collections::HashSet;

    fn state() -> AppState {
        AppState::new(Config::default())
    }

    fn examples(m: &Method, required_only: bool) -> Map<String, Value> {
        m.params
            .iter()
            .filter(|p| p.required || !required_only)
            .map(|p| (p.name.to_string(), serde_json::from_str(p.example).expect("example is JSON")))
            .collect()
    }

    #[test]
    fn names_and_params_are_unique_and_examples_match_their_kind() {
        let mut names = HashSet::new();
        for m in METHODS {
            assert!(names.insert(m.name), "duplicate method {}", m.name);
            assert!(!m.help.is_empty(), "{} has no help", m.name);
            let mut params = HashSet::new();
            for p in m.params {
                assert!(params.insert(p.name), "{}: duplicate param {}", m.name, p.name);
                let v: Value = serde_json::from_str(p.example).expect("example is JSON");
                let ok = match p.kind {
                    Kind::String => v.is_string(),
                    Kind::Integer => v.is_u64(),
                };
                assert!(ok, "{}.{}: example {} isn't a {:?}", m.name, p.name, p.example, p.kind);
            }
        }
    }

    /// The schema's `required` list and the handlers agree in both directions: dropping any
    /// required parameter is reported as that parameter missing, and a call with exactly the
    /// required parameters is never rejected for a missing one.
    #[tokio::test]
    async fn schema_required_lists_agree_with_the_handlers() {
        let s = state();
        for m in METHODS {
            let schema = m.input_schema();
            let required: Vec<&str> = schema["required"].as_array().expect("required").iter().filter_map(Value::as_str).collect();

            let minimal = examples(m, true);
            if let Err(e) = call(&s, m.name, Value::Object(minimal.clone())).await {
                assert_ne!(e.code, "missing_param", "{} with its required params: {}", m.name, e.message);
            }
            for name in &required {
                let mut without = minimal.clone();
                without.remove(*name);
                let e = call(&s, m.name, Value::Object(without)).await.expect_err("missing a required param");
                assert_eq!(e.code, "missing_param", "{} without {name}: {}", m.name, e.message);
                assert!(e.message.contains(name), "{} without {name}: {}", m.name, e.message);
            }
        }
    }

    #[tokio::test]
    async fn every_method_accepts_all_its_declared_params() {
        let s = state();
        for m in METHODS {
            if let Err(e) = call(&s, m.name, Value::Object(examples(m, false))).await {
                assert_ne!(e.status, StatusCode::BAD_REQUEST, "{} rejected its own params: {}", m.name, e.message);
                assert_eq!(m.name, "token.verify", "only the example token fails: {}", e.message);
            }
        }
    }

    #[tokio::test]
    async fn unknown_methods_and_params_and_wrong_types_are_rejected() {
        let s = state();
        let e = call(&s, "nope", Value::Null).await.expect_err("unknown");
        assert_eq!((e.status, e.code), (StatusCode::NOT_FOUND, "unknown_method"));
        let e = call(&s, "admin.traffic", json!({"extra": 1})).await.expect_err("extra param");
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
        let e = call(&s, "users.create", json!({"name": 5})).await.expect_err("wrong type");
        assert_eq!(e.message, "parameter `name` must be a string");
        let e = call(&s, "users.list", json!([])).await.expect_err("not an object");
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn calls_reach_the_same_state_as_the_routes() {
        let s = state();
        let created = call(&s, "users.create", json!({"name": " Margaret "})).await.expect("create");
        assert_eq!(created["name"], "Margaret");
        let page = call(&s, "users.list", json!({"pageSize": 100})).await.expect("list");
        let names: Vec<&str> = page["items"].as_array().expect("items").iter().filter_map(|u| u["name"].as_str()).collect();
        assert!(names.contains(&"Margaret"), "{names:?}");

        let issued = call(&s, "token.issue", json!({"sub": "ada"})).await.expect("issue");
        let claims = call(&s, "token.verify", json!({"token": issued["token"]})).await.expect("verify");
        assert_eq!(claims["sub"], "ada");
    }

    #[test]
    fn schema_lists_properties_and_forbids_extras() {
        let m = find("token.issue").expect("token.issue");
        let schema = m.input_schema();
        assert_eq!(schema["required"], json!(["sub"]));
        assert_eq!(schema["properties"]["ttlSecs"]["type"], "integer");
        assert_eq!(schema["additionalProperties"], false);
        let info = serde_json::to_value(m.info()).expect("info");
        assert_eq!(info["safety"], "read_only");
        assert_eq!(info["params"][0]["name"], "sub");
        assert!(info["params"][0].get("example").is_none());
    }
}
