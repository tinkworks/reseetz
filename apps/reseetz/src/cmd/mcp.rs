//! `reseetz mcp`: the capability table as an MCP server over stdio (`reseetz_server::mcp`). One JSON-RPC
//! message per line in, one per line out. Stdout carries only the protocol; logs go to stderr.
//!
//! Like `reseetz call` without `--url`, it runs the methods in-process: no job queue, and writes reach a
//! running server only through a shared store and cache (`DATABASE_URL`, `VALKEY_URL`).

use crate::backend::DbArgs;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    db: DbArgs,
    /// Token secret for the `token.*` tools.
    #[arg(long, env = "RESEETZ_TOKEN_SECRET", default_value = "dev-secret-change-me", hide_env_values = true)]
    secret: String,
}

pub(crate) async fn run(a: Args) -> anyhow::Result<()> {
    let mut server = reseetz_server::mcp::McpServer::new(super::call::local_state(&a.db, a.secret).await?);
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = server.handle_line(&line).await {
            out.write_all(reply.as_bytes()).await?;
            out.write_all(b"\n").await?;
            out.flush().await?;
        }
    }
    Ok(())
}
