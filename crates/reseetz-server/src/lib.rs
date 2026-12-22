//! The API server: a port of golang-build's `cmd/server` onto axum + hyper.
//!
//! [`router`] builds the app; [`serve`] runs it on any listener over HTTP/1.1 and HTTP/2
//! (negotiated by ALPN under TLS, or detected from the h2c preface in plaintext), with WebSocket
//! upgrades on both (RFC 8441 extended CONNECT on HTTP/2) and bounded graceful shutdown.

mod api;
pub mod capture;
pub mod cut;
pub mod embed;
mod error;
mod health;
pub mod mcp;
pub mod methods;
pub mod proxy;
mod serve;
pub mod signing;
mod state;
mod store;
mod traffic;

pub use api::{HealthStatus, Info, TokenRequest, TokenResponse, metrics_router, router, router_with_fallback};
pub use embed::ProxyServer;
pub use error::{ApiError, ErrorDetail, ErrorEnvelope};
pub use health::{Probe, ProbeFuture, ProbeResult};
pub use serve::{PlaintextRefused, ServeOptions, check_plaintext_listener, serve, serve_proxy, shutdown_signal};
pub use state::{AppState, Config};
pub use store::{BoxFut, MemoryStore, NewUser, StoreError, User, UserStore};
pub use traffic::{TrafficRecorder, TrafficStat};
