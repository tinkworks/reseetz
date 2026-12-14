use crate::error::ApiError;
use crate::methods;
use crate::state::AppState;
use crate::store::{NewUser, User};
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, MatchedPath, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use reseetz_tokens::StandardClaims;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::SocketAddr;
use tower::ServiceBuilder;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::compression::CompressionLayer;
use tower_http::request_id::{MakeRequestId, PropagateRequestIdLayer, RequestId, SetRequestIdLayer};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// Builds the full application router.
///
/// - `GET /healthz` liveness (cached), `GET /readyz` readiness (fails while shutting down)
/// - `GET /api/info` protocol/peer details (handy for checking HTTP/2 negotiation)
/// - `GET|POST /api/users` cursor-paginated list (cached) / create
/// - `POST /api/token`, `GET /api/me` HS256 bearer tokens
/// - `GET /api/admin/traffic`, `GET /api/admin/healthchecks`
/// - `GET /api/methods` the capability table, `POST /api/call/{name}` call one of its methods
/// - `/ws` WebSocket echo (HTTP/1.1 upgrade or HTTP/2 extended CONNECT)
/// - `GET /metrics` Prometheus/OpenMetrics exposition
///
/// Anything else is a JSON 404.
pub fn router(state: AppState) -> Router {
    build(state, None)
}

/// [`router`], with `fallback` answering every path no route matches, except under `/api`,
/// which keeps its JSON 404. The fallback runs inside the same layers (request ids, tracing,
/// timeouts, compression, security headers). This is how `reseetz serve --features web` mounts the
/// embedded web UI.
pub fn router_with_fallback(state: AppState, fallback: Router) -> Router {
    build(state, Some(fallback))
}

fn build(state: AppState, fallback: Option<Router>) -> Router {
    let api = Router::new()
        .route("/info", get(info))
        .route("/users", get(list_users).post(create_user))
        .route("/token", post(issue_token))
        .route("/me", get(me))
        .route("/admin/traffic", get(admin_traffic))
        .route("/admin/healthchecks", get(admin_healthchecks))
        .route("/methods", get(list_methods))
        .route("/call/{name}", post(call_method))
        .route_layer(middleware::from_fn_with_state(state.clone(), track_traffic))
        // Unknown `/api/*` paths stay JSON 404s even when a fallback serves everything else.
        .fallback(|| async { ApiError::not_found() });

    let ids = Ids(state.clone());
    let timeout = state.0.cfg.request_timeout;
    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/ws", any(ws))
        .route("/metrics", get(metrics))
        .nest("/api", api);
    let app = match fallback {
        Some(f) => app.fallback_service(f),
        None => app.fallback(|| async { ApiError::not_found() }),
    };
    app.layer(
        ServiceBuilder::new()
            .layer(SetRequestIdLayer::new(REQUEST_ID, ids))
            .layer(TraceLayer::new_for_http().make_span_with(make_span))
            .layer(PropagateRequestIdLayer::new(REQUEST_ID))
            .layer(CatchPanicLayer::custom(|_| ApiError::internal("handler panicked").into_response()))
            .layer(TimeoutLayer::with_status_code(StatusCode::REQUEST_TIMEOUT, timeout))
            .layer(CompressionLayer::new().gzip(true))
            .layer(SetResponseHeaderLayer::if_not_present(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")))
            .layer(SetResponseHeaderLayer::if_not_present(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")))
            .layer(SetResponseHeaderLayer::if_not_present(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"))),
    )
    .with_state(state)
}

#[derive(Clone)]
struct Ids(AppState);

impl MakeRequestId for Ids {
    fn make_request_id<B>(&mut self, _req: &http::Request<B>) -> Option<RequestId> {
        HeaderValue::from_str(&self.0.0.ids.next_id()).ok().map(RequestId::new)
    }
}

/// One span per request, carrying the request id and continuing the caller's trace (`traceparent`)
/// when built with `otel`.
fn make_span(req: &http::Request<axum::body::Body>) -> tracing::Span {
    let request_id = req.headers().get(&REQUEST_ID).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let span = tracing::info_span!("request", method = %req.method(), uri = %req.uri(), version = ?req.version(), request_id);
    reseetz_telemetry::propagation::extract(&span, req.headers());
    span
}

async fn track_traffic(State(s): State<AppState>, matched: Option<MatchedPath>, req: Request, next: Next) -> Response {
    let method = req.method().to_string();
    let path = matched.map_or_else(|| "(unmatched)".to_string(), |m| m.as_str().to_string());
    let start = s.0.clock.now();
    s.0.metrics.http_in_flight.inc();
    let resp = next.run(req).await;
    s.0.metrics.http_in_flight.dec();
    let elapsed = s.0.clock.now().saturating_duration_since(start);
    let status = resp.status().as_u16();
    s.0.traffic.record(&method, &path, status, elapsed);
    s.0.metrics.observe_http(&method, &path, status, elapsed);
    resp
}

async fn metrics(State(s): State<AppState>) -> Response {
    render_metrics(s.metrics())
}

fn render_metrics(m: &reseetz_telemetry::metrics::Metrics) -> Response {
    ([(header::CONTENT_TYPE, reseetz_telemetry::metrics::CONTENT_TYPE)], m.render()).into_response()
}

/// A router that serves only `GET /metrics` from `metrics` (plus a JSON 404), for processes that
/// aren't the API server, such as `reseetz tunnel --metrics-addr`.
pub fn metrics_router(metrics: std::sync::Arc<reseetz_telemetry::metrics::Metrics>) -> Router {
    Router::new().route("/metrics", get(move || async move { render_metrics(&metrics) })).fallback(|| async { ApiError::not_found() })
}

/// Body of `/healthz` and `/readyz` (`probes` only on `/readyz`).
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, optional_fields))] // strip:web
pub struct HealthStatus {
    /// `ok`, `unhealthy` or `shutting_down`.
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probes: Option<Vec<crate::ProbeResult>>,
}

async fn healthz(State(s): State<AppState>) -> Response {
    let no_store = [(header::CACHE_CONTROL, "no-store")];
    if s.healthy_cached().await {
        (no_store, Json(HealthStatus { status: "ok", probes: None })).into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, no_store, Json(HealthStatus { status: "unhealthy", probes: None })).into_response()
    }
}

async fn readyz(State(s): State<AppState>) -> Response {
    if s.is_shutting_down() {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(HealthStatus { status: "shutting_down", probes: None })).into_response();
    }
    let probes = s.probe_all().await;
    let ok = probes.iter().all(|p| p.healthy);
    let status = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (status, Json(HealthStatus { status: if ok { "ok" } else { "unhealthy" }, probes: Some(probes) })).into_response()
}

/// Body of `/api/info`.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))] // strip:web
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub http_version: String,
    pub peer: Option<String>,
    pub uptime_secs: u64,
    pub version: &'static str,
}

async fn info(State(s): State<AppState>, req: Request) -> Json<Info> {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|ConnectInfo(a)| a.to_string());
    Json(Info {
        http_version: format!("{:?}", req.version()),
        peer,
        uptime_secs: s.0.clock.now().saturating_duration_since(s.0.started).as_secs(),
        version: env!("CARGO_PKG_VERSION"),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    page_size: Option<String>,
    cursor: Option<String>,
}

async fn list_users(State(s): State<AppState>, Query(q): Query<ListQuery>) -> Result<Response, ApiError> {
    let (body, hit) = methods::list_users(&s, q.page_size.as_deref(), q.cursor.as_deref()).await?;
    let cache = if hit { "hit" } else { "miss" };
    Ok(([(header::CONTENT_TYPE, "application/json")], [(HeaderName::from_static("x-cache"), cache)], body).into_response())
}

async fn create_user(State(s): State<AppState>, Json(new): Json<NewUser>) -> Result<(StatusCode, Json<User>), ApiError> {
    Ok((StatusCode::CREATED, Json(methods::create_user(&s, &new.name).await?)))
}

/// Body of `POST /api/token`.
#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, optional_fields))] // strip:web
#[serde(rename_all = "camelCase")]
pub struct TokenRequest {
    pub sub: String,
    pub ttl_secs: Option<u64>,
}

/// Response of `POST /api/token`.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))] // strip:web
#[serde(rename_all = "camelCase")]
pub struct TokenResponse {
    pub token: String,
    pub expires_at: u64,
}

async fn issue_token(State(s): State<AppState>, Json(req): Json<TokenRequest>) -> Result<Json<TokenResponse>, ApiError> {
    methods::issue_token(&s, &req.sub, req.ttl_secs).map(Json)
}

async fn me(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<StandardClaims>, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| ApiError::unauthorized("missing bearer token"))?;
    s.tokens().verify::<StandardClaims>(token).map(Json).map_err(|e| ApiError::unauthorized(e.to_string()))
}

async fn admin_traffic(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.traffic().snapshot())
}

async fn admin_healthchecks(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.probe_all().await)
}

async fn list_methods() -> Json<Vec<methods::MethodInfo>> {
    Json(methods::METHODS.iter().map(methods::Method::info).collect())
}

/// `POST /api/call/{name}`: the body (a JSON object, or empty for no params) goes to the
/// capability table; the result is the method's JSON.
///
/// A body, and any call to a method that changes state, must be `Content-Type: application/json`:
/// browsers send that type cross-site only after a CORS preflight, which this server never grants,
/// so a page on another origin can't call `write`/`destructive` methods with a simple POST.
async fn call_method(
    State(s): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let empty = body.iter().all(u8::is_ascii_whitespace);
    let changes_state = methods::find(&name).is_some_and(|m| m.safety != methods::Safety::ReadOnly);
    if (!empty || changes_state) && !is_json(&headers) {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "send the params with Content-Type: application/json",
        ));
    }
    let params =
        if empty { Value::Null } else { serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("body must be a JSON object"))? };
    methods::call(&s, &name, params).await.map(Json)
}

/// True when `Content-Type` is `application/json` (parameters such as `charset` allowed).
fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
}

async fn ws(State(s): State<AppState>, up: WebSocketUpgrade) -> Response {
    let metrics = s.metrics().clone();
    up.on_upgrade(move |socket| async move {
        metrics.ws_connections.inc();
        echo(socket, &metrics).await;
        metrics.ws_connections.dec();
    })
}

async fn echo(mut socket: WebSocket, metrics: &reseetz_telemetry::metrics::Metrics) {
    while let Some(Ok(msg)) = socket.recv().await {
        match msg {
            Message::Text(_) | Message::Binary(_) => {
                metrics.ws_messages.inc();
                if socket.send(msg).await.is_err() {
                    break;
                }
            }
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) => {}
        }
    }
}
