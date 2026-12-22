//! The proxy's connection to the provider.
//!
//! [`Connector`] does TCP and rustls itself for a pooled `hyper_util` client, so the whole TLS stack
//! stays on `ring` and HTTP/2 is negotiated by ALPN. [`Timeouts`] bounds the connect and the
//! handshake.

mod connector;
mod error;
mod stream;

pub use connector::Connector;
pub use error::Error;
pub use stream::{CONNECT_TIMEOUT, Conn, Stream, Timeouts};

use std::time::Duration;

/// [`reseetz_core::retry::Sleeper`] on the tokio timer.
#[derive(Clone, Copy, Debug, Default)]
pub struct TokioSleeper;

impl reseetz_core::retry::Sleeper for TokioSleeper {
    #[expect(clippy::disallowed_methods, reason = "this is the real `Sleeper` that other code is handed")]
    fn sleep(&self, d: Duration) -> impl std::future::Future<Output = ()> + Send {
        tokio::time::sleep(d)
    }
}
