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
    // Hold store (task 9): storage from SYNK_HOLD_STORAGE; hold events go to the same
    // event bus that serves `/v1/events`.
    let hold_storage = synk_server::storage::from_config(&config.holds.storage)?;
    let state = AppState::with_holds(
        config.clone(),
        pool.clone(),
        Arc::new(SystemClock),
        hold_storage,
    );
    // Push (task 18): FCM when SYNK_FCM_* are set, otherwise nothing is sent.
    state
        .push
        .set_sender(synk_server::push::sender_from_config(&config.push)?);
    let jobs = jobs::spawn(state.clone());
    let hold_sweeper = synk_server::holds::spawn_sweeper(state.clone());
    // Relay (task 8): own listeners, same process; see PROTOCOL §8.2 "Relay deployment".
    let relay = if config.relay.enabled {
        Some(synk_server::relay::spawn(&state).await?)
    } else {
        tracing::info!("relay disabled");
        None
    };

    let listener = tokio::net::TcpListener::bind(config.listen_addr)
        .await
        .with_context(|| format!("binding {}", config.listen_addr))?;
    synk_server::serve(listener, state, shutdown_signal()).await?;

    jobs.abort();
    hold_sweeper.abort();
    if let Some(relay) = relay {
        relay.shutdown().await;
    }
    pool.close().await;
    tracing::info!("stopped");
    Ok(())
}

fn init_logging(config: &Config) -> Result<()> {
    let filter = EnvFilter::try_new(&config.log_filter).context("SYNK_LOG")?;
    // The iroh crates log endpoint ids (transport keys) below WARN (task 8).
    let filter = synk_server::relay::cap_dependency_logs(filter);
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
