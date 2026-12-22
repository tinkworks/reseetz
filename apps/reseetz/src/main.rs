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
    /// Export traces over OTLP/HTTP to this collector (e.g. <http://localhost:4318>). Needs a build
    /// with `--features otel`.
    #[arg(long, global = true, env = "OTEL_EXPORTER_OTLP_ENDPOINT")]
    otlp_endpoint: Option<String>,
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
    let telemetry = reseetz_telemetry::Config {
        filter: cli.log.clone(),
        format: cli.log_format,
        otlp_endpoint: cli.otlp_endpoint.clone(),
        service_name: "reseetz".into(),
    };

    match cli.command {
        Command::Proxy(a) => {
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
            rt.block_on(async move {
                // Inside the runtime: the OTLP exporter sends spans on it. The guard flushes on exit.
                let _guard = reseetz_telemetry::init(&telemetry)?;
                cmd::proxy::run(a).await
            })
        }
        Command::Key(c) => {
            let _guard = init_offline(telemetry)?;
            cmd::key::run(c)
        }
        Command::Verify(a) => {
            let _guard = init_offline(telemetry)?;
            cmd::verify::run(a)
        }
    }
}

/// Logging for the synchronous commands: they build no runtime and never export traces.
fn init_offline(telemetry: reseetz_telemetry::Config) -> Result<reseetz_telemetry::Guard, reseetz_telemetry::Error> {
    reseetz_telemetry::init(&reseetz_telemetry::Config { otlp_endpoint: None, ..telemetry })
}
