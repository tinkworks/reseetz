use crate::tlsargs::ServerTls;
use std::time::Duration;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Address to listen on.
    #[arg(long, env = "RESEETZ_ADDR", default_value = "127.0.0.1:8080")]
    addr: String,
    /// HMAC secret for `/api/token` and `/api/me`.
    #[arg(long, env = "RESEETZ_TOKEN_SECRET", default_value = "dev-secret-change-me", hide_env_values = true)]
    token_secret: String,
    /// Grace period for in-flight requests on shutdown.
    #[arg(long, value_parser = super::duration, default_value = "10s")]
    shutdown_timeout: Duration,
    #[command(flatten)]
    tls: ServerTls,
}

pub(crate) async fn run(a: Args) -> anyhow::Result<()> {
    let tls = a.tls.config(&[reseetz_tls::ALPN_H2, reseetz_tls::ALPN_HTTP11])?;

    let state = reseetz_server::AppState::new(reseetz_server::Config { token_secret: a.token_secret.into_bytes(), ..Default::default() });
    let app = reseetz_server::router(state.clone());
    let listener = tokio::net::TcpListener::bind(&a.addr).await?;
    let scheme = if tls.is_some() { "https" } else { "http" };
    tracing::info!(
        addr = %listener.local_addr()?,
        "listening on {scheme}://{} (h1 + h2{})",
        listener.local_addr()?,
        if tls.is_some() { "" } else { "c" }
    );

    let shutdown = {
        let state = state.clone();
        async move {
            reseetz_server::shutdown_signal().await;
            tracing::info!("shutdown requested; failing readiness and draining");
            state.set_shutting_down();
        }
    };
    reseetz_server::serve(
        listener,
        app,
        reseetz_server::ServeOptions { tls, shutdown_timeout: a.shutdown_timeout, ..Default::default() },
        shutdown,
    )
    .await?;
    Ok(())
}
