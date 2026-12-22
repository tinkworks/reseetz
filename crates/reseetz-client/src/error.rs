#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid url {0:?}: {1}")]
    Url(String, String),
    #[error("connect: {0}")]
    Io(#[from] std::io::Error),
    #[error("tls: {0}")]
    Tls(#[from] reseetz_tls::Error),
    #[error("timed out after {0:?}")]
    Timeout(std::time::Duration),
}
