//! The Messages API proxy and what it keeps.
//!
//! [`proxy::router`] builds the pass-through app, [`capture`] copies each exchange as it streams
//! through and [`signing`] writes its receipt, cut into Messages parts by [`cut`]. [`serve_proxy`]
//! runs it on a listener over HTTP/1.1 and HTTP/2 (negotiated by ALPN under TLS, or detected from the
//! h2c preface in plaintext) with bounded graceful shutdown; [`ProxyServer`] does so inside another
//! program.

pub mod capture;
pub mod cut;
pub mod embed;
pub mod proxy;
mod serve;
pub mod signing;

pub use embed::ProxyServer;
pub use serve::{PlaintextRefused, ServeOptions, check_plaintext_listener, serve, serve_proxy, shutdown_signal};
