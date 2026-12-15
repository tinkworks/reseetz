//! A pass-through proxy for the Anthropic Messages API (#1).
//!
//! An agent points its base URL at the proxy; [`router`] forwards every request to the
//! [`Upstream`] over TLS and returns the response as it arrives. Nothing is added, rewritten or
//! buffered: request and response bodies stream through frame by frame (SSE included), and only
//! the hop-by-hop headers of RFC 9110 §7.6.1 are dropped, plus `Host`, which names the upstream.
//!
//! The router carries none of the API server's layers (compression, timeouts, security headers):
//! each would change what the agent or the provider sees.
//!
//! The proxy is the TLS client to the provider, so the upstream connection stays in reseetz's
//! hands. Capture (#2, [`crate::capture`]) and signing (#4) hook in at [`forward`]: when the
//! upstream was given a [`Capturer`] with [`Upstream::with_capture`], both bodies are copied as
//! they stream through, and the copy is stored when the response ends. A request the agent cut
//! short that got no response is stored with the prefix received, once both the upstream request
//! has failed (or `forward` was dropped) and the request body has failed or, after the upstream
//! client started reading it, been dropped short of its end (see [`crate::capture`]); nothing waits
//! or is spawned for it.
//!
//! [`crate::serve_proxy`] allows an HTTP/1 agent to half-close (#68): once a request has arrived
//! whole, the server stops reading the connection, so the request is forwarded, answered and
//! captured even when the agent half-closed or hung up right after sending it. The provider may
//! bill it. A body still short of its length when the agent stops sending is a cut, as above.
//!
//! The API key travels in `x-api-key` or `Authorization`. The proxy forwards it and never logs a
//! header or stores one in a capture; it marks both values sensitive, so `Debug` output redacts
//! them and HTTP/2 never indexes them. Start the proxy with [`crate::serve_proxy`]: it refuses a
//! plaintext listener on a non-loopback address, so the key never crosses a network in the clear.

use crate::capture::Capturer;
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, Version, header};
use axum::response::{IntoResponse, Response};
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use reseetz_client::{Connector, Timeouts};
use std::sync::Arc;
use std::time::Duration;

/// Where the Anthropic API lives.
pub const ANTHROPIC_API: &str = "https://api.anthropic.com";

/// Why an [`Upstream`] could not be built.
#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    /// The base URL is never echoed: it may carry credentials.
    #[error("upstream URL: {0}")]
    Url(String),
    #[error(transparent)]
    Tls(#[from] reseetz_tls::Error),
}

/// The provider requests are forwarded to, and the pooled client that reaches it.
#[derive(Clone)]
pub struct Upstream {
    inner: Arc<Inner>,
}

struct Inner {
    scheme: http::uri::Scheme,
    authority: http::uri::Authority,
    /// Path prefix of the base URL without its trailing slash (`""` for a bare origin).
    prefix: String,
    client: Client<Connector, Body>,
    capture: Option<Capturer>,
}

impl Upstream {
    /// `base` is an origin with an optional path prefix (`https://api.anthropic.com`). `tls`
    /// says which certificates to trust; its ALPN list is replaced with `h2`, `http/1.1`.
    ///
    /// The scheme is `https`; plain `http` only for a loopback host (`127.0.0.1`, `[::1]`,
    /// `localhost`), because the API key travels in every request. Userinfo is refused.
    pub fn new(base: &str, tls: reseetz_tls::ClientOptions) -> Result<Self, UpstreamError> {
        Self::with_timeouts(base, tls, Timeouts::default())
    }

    /// [`Upstream::new`] with its own connect and handshake limits (10 s each by default).
    pub fn with_timeouts(base: &str, mut tls: reseetz_tls::ClientOptions, timeouts: Timeouts) -> Result<Self, UpstreamError> {
        let bad = |why: &str| UpstreamError::Url(why.to_string());
        let uri: Uri = base.parse().map_err(|e: http::uri::InvalidUri| bad(&e.to_string()))?;
        let authority = uri.authority().cloned().ok_or_else(|| bad("missing host"))?;
        if authority.as_str().contains('@') {
            return Err(bad("credentials in a base URL are refused"));
        }
        let scheme = uri.scheme().cloned().ok_or_else(|| bad("missing scheme"))?;
        if scheme == http::uri::Scheme::HTTP {
            if !["127.0.0.1", "[::1]", "localhost"].contains(&authority.host()) {
                return Err(bad("plain http is for loopback hosts only; use https"));
            }
        } else if scheme != http::uri::Scheme::HTTPS {
            return Err(bad("scheme must be https"));
        }
        if uri.query().is_some() {
            return Err(bad("a base URL takes no query"));
        }
        let prefix = uri.path().trim_end_matches('/').to_string();
        tls.alpn = vec![reseetz_tls::ALPN_H2.to_vec(), reseetz_tls::ALPN_HTTP11.to_vec()];
        let client = Client::builder(TokioExecutor::new())
            .timer(TokioTimer::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(Duration::from_secs(90))
            .build(Connector::with_timeouts(reseetz_tls::client_config(tls)?, timeouts));
        Ok(Upstream { inner: Arc::new(Inner { scheme, authority, prefix, client, capture: None }) })
    }

    /// Records every exchange this upstream answers into `capturer`'s store.
    #[must_use]
    pub fn with_capture(self, capturer: Capturer) -> Self {
        let i = &*self.inner;
        let client = i.client.clone();
        Upstream {
            inner: Arc::new(Inner {
                scheme: i.scheme.clone(),
                authority: i.authority.clone(),
                prefix: i.prefix.clone(),
                client,
                capture: Some(capturer),
            }),
        }
    }

    /// The upstream URI for a request the agent sent to `uri` (origin form, path and query kept).
    fn target(&self, uri: &Uri) -> Result<Uri, http::Error> {
        let pq = uri.path_and_query().map_or("/", http::uri::PathAndQuery::as_str);
        Uri::builder()
            .scheme(self.inner.scheme.clone())
            .authority(self.inner.authority.clone())
            .path_and_query(format!("{}{pq}", self.inner.prefix))
            .build()
    }
}

/// The proxy as a servable app. It is opaque on purpose: only [`serve_proxy`](crate::serve_proxy)
/// accepts it, so the proxy cannot be served without the plaintext-on-loopback check.
#[derive(Clone)]
pub struct ProxyApp(pub(crate) Router);

/// An app that forwards every request, whatever its method and path, to `upstream`. Serve it with
/// [`serve_proxy`](crate::serve_proxy); [`serve`](crate::serve) does not accept it.
pub fn router(upstream: Upstream) -> ProxyApp {
    ProxyApp(Router::new().fallback(handle).with_state(upstream))
}

async fn handle(State(upstream): State<Upstream>, req: Request) -> Response {
    forward(&upstream, req).await.unwrap_or_else(IntoResponse::into_response)
}

/// Sends `req` to `upstream` and returns its response with a streaming body.
pub async fn forward(upstream: &Upstream, req: Request) -> Result<Response, ProxyError> {
    let (mut parts, body) = req.into_parts();
    let target = upstream.target(&parts.uri).map_err(|e| ProxyError::BadRequest(e.to_string()))?;
    let exchange = upstream.inner.capture.as_ref().map(|c| c.begin(&parts.method, &parts.uri));
    let body = match &exchange {
        Some(ex) => Body::new(ex.request_body(body)),
        None => body,
    };
    parts.uri = target;
    // The agent may speak HTTP/2 to the proxy; the upstream version is settled by ALPN.
    parts.version = Version::HTTP_11;
    strip_hop_by_hop(&mut parts.headers);
    parts.headers.remove(header::HOST);
    mark_sensitive(&mut parts.headers);
    // Dropped while this waits (the agent went away), `exchange` counts as abandoned, and a request
    // body the upstream client then drops short of its end, after it started reading, as cut
    // (`crate::capture`).
    let resp = match upstream.inner.client.request(Request::from_parts(parts, body)).await {
        Ok(resp) => resp,
        Err(e) => {
            tracing::warn!(error = %e, "upstream request failed");
            if let Some(ex) = exchange {
                ex.upstream_failed();
            }
            return Err(ProxyError::Upstream);
        }
    };
    let (mut parts, body) = resp.into_parts();
    strip_hop_by_hop(&mut parts.headers);
    let body = match exchange {
        Some(ex) => Body::new(ex.response_body(parts.status.as_u16(), body)),
        None => Body::new(body),
    };
    Ok(Response::from_parts(parts, body))
}

/// Why a request was not forwarded, answered in the Anthropic error shape so SDKs report it.
#[derive(Debug)]
pub enum ProxyError {
    BadRequest(String),
    Upstream,
}

impl IntoResponse for ProxyError {
    fn into_response(self) -> Response {
        let (status, kind, message) = match self {
            ProxyError::BadRequest(m) => (StatusCode::BAD_REQUEST, "invalid_request_error", format!("reseetz: {m}")),
            ProxyError::Upstream => (StatusCode::BAD_GATEWAY, "api_error", "reseetz: the upstream API could not be reached".to_string()),
        };
        let body = serde_json::json!({"type": "error", "error": {"type": kind, "message": message}});
        (status, axum::Json(body)).into_response()
    }
}

/// Hop-by-hop headers (RFC 9110 §7.6.1), plus the non-standard ones still seen in the wild.
const HOP_BY_HOP: [HeaderName; 9] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

/// Drops the hop-by-hop headers and every header the `Connection` header names.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in named.iter().chain(HOP_BY_HOP.iter()) {
        headers.remove(name);
    }
}

/// Marks the credential headers sensitive: redacted from `Debug`, never indexed by HPACK.
fn mark_sensitive(headers: &mut HeaderMap) {
    for name in [HeaderName::from_static("x-api-key"), header::AUTHORIZATION] {
        if let header::Entry::Occupied(mut e) = headers.entry(name) {
            e.iter_mut().for_each(|v: &mut HeaderValue| v.set_sensitive(true));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upstream(base: &str) -> Upstream {
        Upstream::new(base, reseetz_tls::ClientOptions::default()).expect("upstream")
    }

    #[test]
    fn target_keeps_path_and_query_under_the_base_prefix() {
        let up = upstream("https://api.anthropic.com");
        let to = up.target(&"/v1/messages?beta=true".parse().expect("uri")).expect("target");
        assert_eq!(to.to_string(), "https://api.anthropic.com/v1/messages?beta=true");
        let up = upstream("https://gateway.example:8443/anthropic/");
        let to = up.target(&"/v1/messages".parse().expect("uri")).expect("target");
        assert_eq!(to.to_string(), "https://gateway.example:8443/anthropic/v1/messages");
    }

    #[test]
    fn rejects_a_base_without_scheme_or_with_a_query() {
        let opts = reseetz_tls::ClientOptions::default;
        assert!(Upstream::new("api.anthropic.com", opts()).is_err());
        assert!(Upstream::new("ftp://api.anthropic.com", opts()).is_err());
        assert!(Upstream::new("https://api.anthropic.com/?x=1", opts()).is_err());
    }

    #[test]
    fn plain_http_is_for_loopback_only() {
        let opts = reseetz_tls::ClientOptions::default;
        for ok in ["http://127.0.0.1:8080", "http://localhost:9", "http://[::1]:8080/p", "https://api.anthropic.com"] {
            assert!(Upstream::new(ok, opts()).is_ok(), "{ok}");
        }
        for bad in [
            "http://api.anthropic.com",
            "http://gateway.example:8080",
            "http://10.0.0.5",
            "http://127.0.0.1.evil.com",
            "http://localhost.evil.com",
        ] {
            assert!(Upstream::new(bad, opts()).is_err(), "{bad}");
        }
    }

    #[test]
    fn userinfo_is_refused_and_never_echoed() {
        let opts = reseetz_tls::ClientOptions::default;
        for base in [
            "https://user:hunter2@gw.example/anthropic",
            "https://hunter2@gw.example",
            "http://user:hunter2@127.0.0.1:8080",
            "ftp://user:hunter2@gw.example",
        ] {
            let err = Upstream::new(base, opts()).err().unwrap_or_else(|| panic!("{base} accepted"));
            let shown = format!("{err} {err:?}");
            assert!(!shown.contains("hunter2") && !shown.contains("user"), "{base}: {shown}");
        }
        let err = Upstream::new("https://user:hunter2@gw.example/?x=1", opts()).err().expect("rejected");
        assert!(!format!("{err} {err:?}").contains("hunter2"));
    }

    #[test]
    fn strips_hop_by_hop_and_connection_named_headers_only() {
        let mut h = HeaderMap::new();
        h.insert(header::CONNECTION, HeaderValue::from_static("keep-alive, x-hop"));
        h.insert("keep-alive", HeaderValue::from_static("timeout=5"));
        h.insert("x-hop", HeaderValue::from_static("1"));
        h.insert(header::TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        h.insert(header::PROXY_AUTHORIZATION, HeaderValue::from_static("Basic eA=="));
        h.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        h.insert(header::CONTENT_LENGTH, HeaderValue::from_static("12"));
        strip_hop_by_hop(&mut h);
        let mut left: Vec<_> = h.keys().map(HeaderName::as_str).collect();
        left.sort_unstable();
        assert_eq!(left, ["anthropic-version", "content-length"]);
    }

    #[test]
    fn credential_headers_are_redacted_from_debug() {
        let mut h = HeaderMap::new();
        h.insert("x-api-key", HeaderValue::from_static("sk-ant-secret"));
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer sk-ant-secret"));
        mark_sensitive(&mut h);
        assert!(!format!("{h:?}").contains("sk-ant-secret"));
    }
}
