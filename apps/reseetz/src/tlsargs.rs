//! TLS flags shared by commands.

use anyhow::Context as _;
use clap::Args;
use std::path::PathBuf;

/// How a client trusts servers.
#[derive(Args, Clone, Debug, Default)]
pub(crate) struct ClientTls {
    /// Trust this CA (PEM) in addition to the built-in webpki roots.
    #[arg(long)]
    pub ca: Option<PathBuf>,
    /// Skip certificate verification (local development only).
    #[arg(short = 'k', long)]
    pub insecure: bool,
    /// Client certificate (PEM) for mutual TLS.
    #[arg(long, requires = "client_key")]
    pub client_cert: Option<PathBuf>,
    /// Client private key (PEM) for mutual TLS.
    #[arg(long, requires = "client_cert")]
    pub client_key: Option<PathBuf>,
}

impl ClientTls {
    pub(crate) fn options(&self) -> anyhow::Result<reseetz_tls::ClientOptions> {
        let trust = if self.insecure {
            reseetz_tls::Trust::Insecure
        } else if let Some(ca) = &self.ca {
            let pem = std::fs::read(ca).with_context(|| format!("reading {}", ca.display()))?;
            reseetz_tls::Trust::WebPkiPlus(reseetz_tls::certs_from_pem(&pem, &ca.display().to_string())?)
        } else {
            reseetz_tls::Trust::WebPki
        };
        let identity = match (&self.client_cert, &self.client_key) {
            (Some(c), Some(k)) => {
                warn_if_exposed(k);
                Some(reseetz_tls::Identity::from_pem_files(c, k)?)
            }
            _ => None,
        };
        Ok(reseetz_tls::ClientOptions { trust, alpn: Vec::new(), identity })
    }
}

/// Where a server's certificate comes from.
#[derive(Args, Clone, Debug, Default)]
pub(crate) struct ServerTls {
    /// Certificate chain (PEM).
    #[arg(long, requires = "key")]
    pub cert: Option<PathBuf>,
    /// Private key (PEM).
    #[arg(long, requires = "cert")]
    pub key: Option<PathBuf>,
    /// Generate an in-memory self-signed certificate for these hosts (comma-separated).
    #[arg(long, value_delimiter = ',', num_args = 0..=1, default_missing_value = "localhost,127.0.0.1", conflicts_with = "cert")]
    pub self_signed: Option<Vec<String>>,
    /// Require client certificates signed by this CA (PEM): mutual TLS.
    #[arg(long)]
    pub client_ca: Option<PathBuf>,
}

impl ServerTls {
    // strip:tunnel begin
    pub(crate) fn enabled(&self) -> bool {
        self.cert.is_some() || self.self_signed.is_some()
    }

    // strip:tunnel end
    /// Builds a server config, or `None` when no TLS flags were given.
    pub(crate) fn config(&self, alpn: &[&[u8]]) -> anyhow::Result<Option<std::sync::Arc<reseetz_tls::rustls::ServerConfig>>> {
        let identity = match (&self.cert, &self.key, &self.self_signed) {
            (Some(c), Some(k), _) => {
                warn_if_exposed(k);
                reseetz_tls::Identity::from_pem_files(c, k)?
            }
            (_, _, Some(hosts)) => {
                let hosts = if hosts.is_empty() { vec!["localhost".to_string()] } else { hosts.clone() };
                tracing::warn!(?hosts, "serving a throwaway self-signed certificate");
                reseetz_tls::self_signed(&hosts)?.identity
            }
            _ => return Ok(None),
        };
        let cfg = self.config_for(identity, alpn)?;
        Ok(Some(cfg))
    }

    /// A config for `identity` with this server's client-auth policy (`--client-ca`), so every
    /// certificate a server presents enforces the same mTLS rule.
    pub(crate) fn config_for(
        &self,
        identity: reseetz_tls::Identity,
        alpn: &[&[u8]],
    ) -> anyhow::Result<std::sync::Arc<reseetz_tls::rustls::ServerConfig>> {
        Ok(match &self.client_ca {
            Some(ca) => {
                let pem = std::fs::read(ca).with_context(|| format!("reading {}", ca.display()))?;
                let cas = reseetz_tls::certs_from_pem(&pem, &ca.display().to_string())?;
                reseetz_tls::server_config_mtls(identity, &cas, alpn)?
            }
            None => reseetz_tls::server_config(identity, alpn)?,
        })
    }
}

/// Warns, like ssh, when a private key file is readable by group or others. Hosts without file
/// modes (`Unavailable`) and read errors stay quiet: loading the key reports those.
fn warn_if_exposed(key: &std::path::Path) {
    if let Ok(Some(mode)) = reseetz_tls::keyfile::exposed(key) {
        tracing::warn!(key = %key.display(), mode = format_args!("{mode:o}"), "private key is readable by group or others; chmod 600 it");
    }
}
