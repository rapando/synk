//! PostgreSQL access. Runtime-checked queries (`sqlx::query`), so the crate builds
//! without a database; the integration tests in `server/tests/` run every query
//! against a real PostgreSQL.
//!
//! One module per table group.

pub mod admin;
pub mod challenges;
pub mod contacts;
pub mod devices;
pub mod holds;
pub mod invites;
pub mod push_tokens;
pub mod recovery;
pub mod sessions;
pub mod transfer_reports;

use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use crate::config::Config;

/// Embedded `server/migrations` (forward-only).
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Opens the pool and, if configured, applies pending migrations.
pub async fn connect(config: &Config) -> Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(config.db_max_connections)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&config.database_url)
        .await
        // The URL holds a password, so it is not part of the error.
        .context("connecting to PostgreSQL")?;
    if config.run_migrations {
        MIGRATOR.run(&pool).await.context("applying migrations")?;
    }
    Ok(pool)
}

/// The SQLSTATE for a unique violation and the index that raised it, if `e` is one.
pub(crate) fn unique_violation(e: &sqlx::Error) -> Option<String> {
    match e {
        sqlx::Error::Database(db) if db.code().as_deref() == Some("23505") => {
            Some(db.constraint().unwrap_or_default().to_owned())
        }
        _ => None,
    }
}
