//! `reseetz` — one binary for every non-GUI face of reseetz.

mod cmd;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "reseetz", version, about = "Proves what a model said: a proxy that keeps verifiable receipts, and their verifier")]
struct Cli {
    /// Log filter, e.g. `info`, `reseetz_server=debug` (also `RUST_LOG`).
    #[arg(long, global = true, env = "RUST_LOG", default_value = "info")]
    log: String,
    /// Log format: `text` (human) or `json` (one object per line).
    #[arg(long, global = true, env = "RESEETZ_LOG_FORMAT", default_value = "text")]
    log_format: reseetz_telemetry::LogFormat,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the pass-through proxy an agent points its base URL at (loopback only).
    Proxy(cmd::proxy::Args),
    /// The signing key: create it, show its public key.
    #[command(subcommand)]
    Key(cmd::key::Command),
    /// Verify a receipt offline, or a directory of receipts as a chain, and report what was checked and what was not.
    Verify(cmd::verify::Args),
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    reseetz_telemetry::init(&reseetz_telemetry::Config { filter: cli.log, format: cli.log_format })?;

    match cli.command {
        Command::Proxy(a) => {
            warn_no_traces();
            tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(cmd::proxy::run(a))
        }
        Command::Key(c) => cmd::key::run(c),
        Command::Verify(a) => cmd::verify::run(a),
    }
}

/// The proxy exports no traces. Whoever starts it with the standard variable for an OpenTelemetry
/// collector is told so, rather than left waiting for them. An empty value means unset, as
/// OpenTelemetry has it. The one-shot commands never exported any and say nothing: the variable is
/// often set for another program.
fn warn_no_traces() {
    const VAR: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
    if std::env::var_os(VAR).is_some_and(|v| !v.is_empty()) {
        tracing::warn!("{VAR} is set, but reseetz exports no traces; it only writes logs");
    }
}
