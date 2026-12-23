//! TLS configuration on rustls with the `ring` provider (no C toolchain beyond ring's, no
//! global provider install). Builds server configs, client configs (webpki roots, a custom CA,
//! or `insecure` for local dev), and self-signed certificates for development.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use std::sync::Arc;

pub mod keyfile;
pub mod userkey;

pub use rustls;
pub use rustls_pki_types as pki;

pub const ALPN_H2: &[u8] = b"h2";
pub const ALPN_HTTP11: &[u8] = b"http/1.1";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("tls: {0}")]
    Rustls(#[from] rustls::Error),
    #[error("reading {path}: {source}")]
    Io { path: String, source: std::io::Error },
    #[error("pem: {0}")]
    Pem(String),
    #[error("certificate generation: {0}")]
    Generate(#[from] rcgen::Error),
    #[error("{0} already exists; a key is never overwritten (see docs/signing-key.md to rotate)")]
    KeyExists(String),
    #[error("{path} is accessible to others (mode {mode:o}); run `chmod 600 {path}` or make a new key")]
    KeyExposed { path: String, mode: u32 },
    #[error("the key directory {path} {why}; fix it (`chmod 700 {path}`) or use another directory")]
    KeyDirUnsafe { path: String, why: &'static str },
    #[error("the directory {path} {why}; fix it (`chmod 700 {path}`) or use another directory")]
    PrivateDirUnsafe { path: String, why: String },
    #[error("{0} is not owned by you; refusing to use it as your key")]
    KeyNotOwned(String),
    #[error(
        "{0} is not a PKCS#8 Ed25519 key; if it is empty or cut short by an interrupted write, move it aside and run `reseetz key new` (docs/signing-key.md)"
    )]
    KeyInvalid(String),
    #[error("an earlier key write left {0}; it holds no usable key: delete it and run `reseetz key new` again (docs/signing-key.md)")]
    KeyTempLeftover(String),
    #[error("the system random generator failed; no key was made")]
    Rng,
    #[error("{0} is not supported on this platform")]
    Unavailable(&'static str),
}

/// The ring-backed provider. rustls 0.23.48 deprecates it for lacking post-quantum key exchange, but
/// the only provider with that support is `aws-lc-rs`, which this workspace bans (see AGENTS.md).
#[expect(deprecated, reason = "ring has no post-quantum key exchange; aws-lc-rs, which has it, is banned")]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A certificate chain and its private key.
pub struct Identity {
    pub certs: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
}

impl Clone for Identity {
    fn clone(&self) -> Self {
        Identity { certs: self.certs.clone(), key: self.key.clone_key() }
    }
}

/// Generates a self-signed certificate valid for `hosts` (DNS names and/or IP addresses).
pub fn self_signed(hosts: &[String]) -> Result<Identity, Error> {
    let ck = rcgen::generate_simple_self_signed(hosts.to_vec())?;
    Ok(Identity {
        certs: vec![ck.cert.der().clone()],
        key: PrivateKeyDer::try_from(ck.signing_key.serialize_der()).map_err(|e| Error::Pem(e.to_string()))?,
    })
}

/// Server config advertising `alpn` (e.g. `[ALPN_H2, ALPN_HTTP11]`; empty for none).
pub fn server_config(id: Identity, alpn: &[&[u8]]) -> Result<Arc<ServerConfig>, Error> {
    let mut cfg = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(id.certs, id.key)?;
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Ok(Arc::new(cfg))
}

/// How a client decides to trust servers.
#[derive(Clone, Default)]
pub enum Trust {
    /// Mozilla's root set (webpki-roots), compiled in.
    #[default]
    WebPki,
    /// Only these CAs (e.g. a self-signed dev cert).
    Custom(Vec<CertificateDer<'static>>),
    /// Both the webpki roots and these CAs.
    WebPkiPlus(Vec<CertificateDer<'static>>),
    /// Accept any certificate. Local development only.
    Insecure,
}

#[derive(Clone, Default)]
pub struct ClientOptions {
    pub trust: Trust,
    pub alpn: Vec<Vec<u8>>,
    /// Client certificate for mutual TLS.
    pub identity: Option<Identity>,
}

pub fn client_config(opts: ClientOptions) -> Result<Arc<ClientConfig>, Error> {
    let p = provider();
    let builder = ClientConfig::builder_with_provider(p.clone()).with_safe_default_protocol_versions()?;
    let builder = match opts.trust {
        Trust::Insecure => builder.dangerous().with_custom_certificate_verifier(Arc::new(NoVerify(p))),
        trust => {
            let mut roots = RootCertStore::empty();
            let extra = match trust {
                Trust::WebPki => Vec::new(),
                Trust::Custom(cas) => cas,
                Trust::WebPkiPlus(cas) => {
                    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                    cas
                }
                Trust::Insecure => unreachable!("handled above"),
            };
            if extra.is_empty() && roots.is_empty() {
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            }
            for ca in extra {
                roots.add(ca)?;
            }
            builder.with_root_certificates(roots)
        }
    };
    let mut cfg = match opts.identity {
        Some(id) => builder.with_client_auth_cert(id.certs, id.key)?,
        None => builder.with_no_client_auth(),
    };
    cfg.alpn_protocols = opts.alpn;
    Ok(Arc::new(cfg))
}

/// Parses a host into the name rustls verifies against (DNS name or IP).
pub fn server_name(host: &str) -> Result<ServerName<'static>, Error> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    ServerName::try_from(host.to_string()).map_err(|e| Error::Pem(format!("invalid server name {host:?}: {e}")))
}

#[derive(Debug)]
struct NoVerify(Arc<CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_self_signed_identity_builds_configs() {
        let id = self_signed(&["localhost".into(), "127.0.0.1".into()]).expect("generate");
        assert_eq!(id.certs.len(), 1);
        let server = server_config(id.clone(), &[ALPN_H2, ALPN_HTTP11]).expect("server");
        assert_eq!(server.alpn_protocols, vec![b"h2".to_vec(), b"http/1.1".to_vec()]);
        client_config(ClientOptions { trust: Trust::Custom(id.certs.clone()), ..Default::default() }).expect("custom");
        client_config(ClientOptions::default()).expect("webpki");
        client_config(ClientOptions { trust: Trust::Insecure, identity: Some(id), ..Default::default() }).expect("insecure");
    }

    #[test]
    fn parses_server_names() {
        assert!(server_name("localhost").is_ok());
        assert!(server_name("[::1]").is_ok());
        assert!(server_name("127.0.0.1").is_ok());
    }
}
