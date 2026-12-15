//! `reseetz` — one binary for every non-GUI face of reseetz.

mod backend;
mod cmd;
mod tlsargs;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "reseetz", version, about = "reseetz: server, client, load generator")]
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
    /// Run the API + WebSocket server (HTTP/1.1 + HTTP/2, optional TLS).
    Serve(cmd::serve::Args),
    /// Make an HTTP request and print the response.
    Get(cmd::get::Args),
    /// Open a WebSocket, send messages (args or stdin lines) and print replies.
    Ws(cmd::ws::Args),
    /// Generate load against a URL and report throughput and latency percentiles.
    Loadgen(cmd::loadgen::Args),
    /// Write a self-signed development certificate and key.
    Cert(cmd::cert::Args),
    /// Issue or verify HS256 tokens.
    #[command(subcommand)]
    Token(cmd::token::Command),
    /// Write a `.env` for the server from a preset (headless onboarding).
    Env(cmd::env::Args),
    /// Schema migrations (golang-migrate compatible; `--fake` needs no database).
    Migrate(cmd::migrate::Args),
    /// The signing key: create it, show its public key.
    #[command(subcommand)]
    Key(cmd::key::Command),
    /// Verify a receipt offline, or a directory of receipts as a chain, and report what was checked and what was not.
    Verify(cmd::verify::Args),
    /// Background jobs: enqueue, counts, run workers.
    #[command(subcommand)]
    Jobs(cmd::jobs::Command),
    /// Inspect a running deployment: users, health, traffic, status.
    Admin(cmd::admin::Args),
    /// Call an operation from the capability table (no method: list them).
    Call(cmd::call::Args),
    /// Serve the capability table as an MCP server over stdio (one tool per method).
    Mcp(cmd::mcp::Args),
    /// Local stack via docker compose: up, down, ps, logs, env.
    Devup(cmd::devup::Args),
    /// Generate a crate, an `reseetz` subcommand, or a server handler.
    Scaffold(cmd::scaffold::Args),
    /// Event-bus demo: synthetic producers with a live counter report.
    Inspect(cmd::inspect::Args),
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let telemetry = reseetz_telemetry::Config {
        filter: cli.log.clone(),
        format: cli.log_format,
        otlp_endpoint: cli.otlp_endpoint.clone(),
        service_name: "reseetz".into(),
    };

    // Synchronous commands skip building a runtime entirely (and never export traces).
    if matches!(
        cli.command,
        Command::Cert(_)
            | Command::Key(_)
            | Command::Token(_)
            | Command::Env(_)
            | Command::Devup(_)
            | Command::Scaffold(_)
            | Command::Verify(_)
    ) {
        let _guard = reseetz_telemetry::init(&reseetz_telemetry::Config { otlp_endpoint: None, ..telemetry })?;
        return match cli.command {
            Command::Cert(a) => cmd::cert::run(a),
            Command::Key(c) => cmd::key::run(c),
            Command::Token(c) => cmd::token::run(c),
            Command::Env(a) => cmd::env::run(a),
            Command::Devup(a) => cmd::devup::run(a),
            Command::Scaffold(a) => cmd::scaffold::run(a),
            Command::Verify(a) => cmd::verify::run(a),
            _ => unreachable!("matched above"),
        };
    }

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        // Inside the runtime: the OTLP exporter sends spans on it. The guard flushes on exit.
        let _guard = reseetz_telemetry::init(&telemetry)?;
        match cli.command {
            Command::Proxy(a) => cmd::proxy::run(a).await,
            Command::Serve(a) => cmd::serve::run(a).await,
            Command::Get(a) => cmd::get::run(a).await,
            Command::Ws(a) => cmd::ws::run(a).await,
            Command::Loadgen(a) => cmd::loadgen::run(a).await,
            Command::Migrate(a) => cmd::migrate::run(a).await,
            Command::Jobs(c) => cmd::jobs::run(c).await,
            Command::Admin(a) => cmd::admin::run(a).await,
            Command::Call(a) => cmd::call::run(a).await,
            Command::Mcp(a) => cmd::mcp::run(a).await,
            Command::Inspect(a) => cmd::inspect::run(a).await,
            Command::Cert(_)
            | Command::Key(_)
            | Command::Token(_)
            | Command::Env(_)
            | Command::Devup(_)
            | Command::Scaffold(_)
            | Command::Verify(_) => unreachable!("handled above"),
        }
    })
}
