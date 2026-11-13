//! `synk-server`: reads configuration from the environment (see `server/.env.example`),
//! applies migrations, starts the maintenance job, and serves the API until SIGINT or
//! SIGTERM.

use std::sync::Arc;

use anyhow::{Context, Result};
use synk_server::clock::SystemClock;
use synk_server::config::{Config, LogFormat};
use synk_server::{AppState, db, jobs};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::from_env()?;
    init_logging(&config)?;
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        listen = %config.listen_addr,
        "starting"
    );

    let pool = db::connect(&config).await?;
    let state = AppState::new(config.clone(), pool.clone(), Arc::new(SystemClock));
    let jobs = jobs::spawn(state.clone());

    let listener = tokio::net::TcpListener::bind(config.listen_addr)
        .await
        .with_context(|| format!("binding {}", config.listen_addr))?;
    synk_server::serve(listener, state, shutdown_signal()).await?;

    jobs.abort();
    pool.close().await;
    tracing::info!("stopped");
    Ok(())
}

fn init_logging(config: &Config) -> Result<()> {
    let filter = EnvFilter::try_new(&config.log_filter).context("SYNK_LOG")?;
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    let result = match config.log_format {
        LogFormat::Text => builder.try_init(),
        LogFormat::Json => builder.json().try_init(),
    };
    result.map_err(|e| anyhow::anyhow!("logging: {e}"))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
    tracing::info!("shutting down");
}
