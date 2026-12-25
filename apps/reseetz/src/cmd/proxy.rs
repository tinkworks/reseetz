//! `reseetz proxy`: the pass-through proxy an agent points its base URL at (docs/proxy.md).
//!
//! Startup checks everything before it listens, so a bad setting fails at once instead of on the
//! first request: the listen address must be loopback, the upstream URL must be one
//! `Upstream::new` accepts, the signing key must load (`userkey::load` refuses a file others can
//! read), and the receipt directory must be ours and closed to everyone else. The key is read
//! from a file only; no flag takes its contents, so it never shows in a process list.

use anyhow::Context as _;
use reseetz_server::capture::{CaptureStore, Capturer};
use reseetz_server::proxy::{self, ANTHROPIC_API, Upstream};
use reseetz_server::signing::ReceiptSigner;
use reseetz_tls::userkey;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Address to listen on: a loopback IP and port (`127.0.0.1` or `[::1]`). Port 0 picks a free one.
    #[arg(long, env = "RESEETZ_LISTEN", default_value = "127.0.0.1:8080", value_parser = loopback)]
    listen: SocketAddr,
    /// The provider's base URL that requests are forwarded to (https; plain http on loopback only).
    #[arg(long, env = "RESEETZ_UPSTREAM", default_value = ANTHROPIC_API)]
    upstream: String,
    /// The signing key file. Default: `$XDG_CONFIG_HOME/reseetz/key.pk8`, else
    /// `~/.config/reseetz/key.pk8` (`reseetz key new` makes it).
    #[arg(long, env = "RESEETZ_KEY_FILE")]
    key_file: Option<PathBuf>,
    /// Where receipts go: created mode 0700 if missing, refused if others can access it. Default:
    /// `$XDG_DATA_HOME/reseetz/receipts`, else `~/.local/share/reseetz/receipts`.
    #[arg(long, env = "RESEETZ_RECEIPT_DIR")]
    receipt_dir: Option<PathBuf>,
    /// Grace period for in-flight requests on shutdown.
    #[arg(long, value_parser = super::duration, default_value = "10s")]
    shutdown_timeout: Duration,
}

/// Parses the listen address and refuses one that is not loopback: an agent's API key crosses the
/// proxy in plaintext, so for now the proxy only listens where no network can reach it.
fn loopback(s: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = s.parse().map_err(|_| format!("{s:?} is not an IP address and port (try 127.0.0.1:8080)"))?;
    if addr.ip().to_canonical().is_loopback() {
        Ok(addr)
    } else {
        Err(format!(
            "{addr} is not a loopback address; the proxy listens on loopback only (127.0.0.1 or [::1]) so the API key never crosses a network"
        ))
    }
}

/// `$XDG_DATA_HOME/reseetz/receipts`, else `$HOME/.local/share/reseetz/receipts`.
fn default_receipt_dir(xdg_data_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let base = match (xdg_data_home.filter(|s| !s.is_empty()), home.filter(|s| !s.is_empty())) {
        (Some(xdg), _) => PathBuf::from(xdg),
        (None, Some(home)) => PathBuf::from(home).join(".local").join("share"),
        (None, None) => return None,
    };
    Some(base.join("reseetz").join("receipts"))
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The end of the start-up line when the signer skipped receipts that do not verify (`skipped`,
/// highest sequence first): how many, the newest few, and how to look at them. Empty with none.
fn skipped_note(skipped: &[u64], receipt_dir: &Path) -> String {
    const SHOWN: usize = 5;
    if skipped.is_empty() {
        return String::new();
    }
    let mut seqs = skipped.iter().take(SHOWN).map(u64::to_string).collect::<Vec<_>>().join(", ");
    if skipped.len() > SHOWN {
        seqs.push_str(", ...");
    }
    format!(
        "; skipped {} receipt(s) that do not verify (seq {seqs}): see `reseetz verify --chain {}`",
        skipped.len(),
        receipt_dir.display()
    )
}

pub(crate) async fn run(a: Args) -> anyhow::Result<()> {
    let upstream = Upstream::new(&a.upstream, reseetz_tls::ClientOptions::default()).context("--upstream is not usable")?;

    let key_file = match a.key_file {
        Some(p) => p,
        None => userkey::default_path(var("XDG_CONFIG_HOME").as_deref(), var("HOME").as_deref())
            .context("no signing key file: pass --key-file or set RESEETZ_KEY_FILE")?,
    };
    let key = userkey::load(&key_file).map_err(|e| {
        let missing = matches!(&e, reseetz_tls::Error::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound);
        let hint = if missing { format!("; create one with `reseetz key new --file {}`", key_file.display()) } else { String::new() };
        anyhow::Error::new(e).context(format!("cannot use the signing key {}{hint}", key_file.display()))
    })?;

    let receipt_dir = match a.receipt_dir {
        Some(p) => p,
        None => default_receipt_dir(var("XDG_DATA_HOME").as_deref(), var("HOME").as_deref())
            .context("no receipt directory: pass --receipt-dir or set RESEETZ_RECEIPT_DIR")?,
    };
    reseetz_tls::keyfile::private_dir(&receipt_dir)
        .with_context(|| format!("cannot use the receipt directory {}", receipt_dir.display()))?;

    // The key signs each capture at capture time (#4): checked once here, so a key that cannot
    // sign fails at startup beside the other checks. The parsed pair keeps what it needs, so the
    // loaded key's private bytes are dropped (and wiped) before serving starts.
    let signer = ReceiptSigner::from_user_key(&key, receipt_dir.clone()).context("the signing key cannot sign receipts")?;
    let skipped_receipts = signer.skipped_at_start().len();
    let skipped_note = skipped_note(signer.skipped_at_start(), &receipt_dir);
    let public_hex = key.public_hex();
    drop(key);

    let clock: reseetz_core::clock::SharedClock = Arc::new(reseetz_core::clock::System);
    let capturer = Capturer::new(CaptureStore::default(), clock).with_signer(Arc::new(signer));
    let app = proxy::router(upstream.with_capture(capturer));

    let listener = tokio::net::TcpListener::bind(a.listen).await.with_context(|| format!("cannot listen on {}", a.listen))?;
    let addr = listener.local_addr()?;
    tracing::info!(
        %addr,
        public_key = %public_hex,
        receipt_dir = %receipt_dir.display(),
        skipped_receipts,
        "proxy listening on http://{addr}; point the agent's base URL here{skipped_note}"
    );

    let shutdown = async {
        reseetz_server::shutdown_signal().await;
        tracing::info!("shutdown requested; draining");
    };
    let opts = reseetz_server::ServeOptions { shutdown_timeout: a.shutdown_timeout, ..Default::default() };
    reseetz_server::serve_proxy(listener, app, opts, shutdown).await?;
    tracing::info!("proxy stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_addresses_are_accepted() {
        for ok in ["127.0.0.1:8080", "127.0.0.1:0", "[::1]:8080", "[::ffff:127.0.0.1]:1"] {
            loopback(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for bad in ["0.0.0.0:8080", "[::]:8080", "10.0.0.5:8080", "192.168.1.2:80"] {
            let err = loopback(bad).expect_err(bad);
            assert!(err.contains("loopback only"), "{err}");
        }
        assert!(loopback("localhost:8080").expect_err("a name").contains("IP address"));
    }

    #[test]
    fn the_receipt_dir_defaults_under_xdg_data_home_then_home() {
        assert_eq!(default_receipt_dir(Some("/x"), Some("/h")), Some(PathBuf::from("/x/reseetz/receipts")));
        assert_eq!(default_receipt_dir(Some(""), Some("/h")), Some(PathBuf::from("/h/.local/share/reseetz/receipts")));
        assert_eq!(default_receipt_dir(None, None), None);
    }

    #[test]
    fn the_skipped_note_counts_every_receipt_and_names_the_newest_five() {
        let dir = Path::new("/r");
        assert_eq!(skipped_note(&[], dir), "");
        assert_eq!(skipped_note(&[2], dir), "; skipped 1 receipt(s) that do not verify (seq 2): see `reseetz verify --chain /r`");
        assert!(skipped_note(&[5, 4, 3, 2, 1], dir).contains("skipped 5 receipt(s) that do not verify (seq 5, 4, 3, 2, 1):"));
        assert!(skipped_note(&[6, 5, 4, 3, 2, 1], dir).contains("skipped 6 receipt(s) that do not verify (seq 6, 5, 4, 3, 2, ...):"));
    }
}
