//! Shared application state handed to every handler.

use std::sync::Arc;

use sqlx::PgPool;

use crate::clock::Clock;
use crate::config::Config;
use crate::rate_limit::RateLimiter;

/// Cheap to clone.
#[derive(Debug, Clone)]
pub struct AppState(Arc<Inner>);

/// The contents of [`AppState`].
#[derive(Debug)]
pub struct Inner {
    /// Configuration.
    pub config: Config,
    /// Database pool.
    pub db: PgPool,
    /// Time source.
    pub clock: Arc<dyn Clock>,
    /// Rate limiter (same clock).
    pub limiter: RateLimiter,
}

impl AppState {
    /// Builds state from parts (the pool is already connected and migrated).
    pub fn new(config: Config, db: PgPool, clock: Arc<dyn Clock>) -> Self {
        let limiter = RateLimiter::new(clock.clone());
        Self(Arc::new(Inner {
            config,
            db,
            clock,
            limiter,
        }))
    }

    /// Current time in Unix seconds.
    pub fn now(&self) -> i64 {
        self.0.clock.now()
    }
}

impl std::ops::Deref for AppState {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.0
    }
}
