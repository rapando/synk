//! Background maintenance: the 90-day username release (which also drops the device's
//! contact edges and cancels its invites), and deleting expired sessions, challenges,
//! long-expired invites, and old transfer reports. Every step is one idempotent statement (or one transaction), so
//! several instances may run it at the same time. Tests call [`run_once`] directly
//! after moving a fake clock.

use std::time::Duration;

use tokio::task::JoinHandle;

use crate::db;
use crate::state::AppState;

/// Challenges are kept this long after expiry (a late use reports `expired`, not
/// `unauthorized`), then deleted.
const CHALLENGE_GRACE_SECS: i64 = 3600;

/// Invites are kept this long after expiry (used or not), then deleted.
const INVITE_RETENTION_SECS: i64 = 30 * 86_400;

/// What one run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaintenanceReport {
    /// Devices whose username was released by this run.
    pub released: u64,
    /// Expired sessions deleted (API and admin dashboard).
    pub sessions_deleted: u64,
    /// Old challenges deleted.
    pub challenges_deleted: u64,
    /// Long-expired invites deleted.
    pub invites_deleted: u64,
    /// Transfer reports past their retention deleted.
    pub reports_deleted: u64,
    /// Unanswered recovery requests that expired and were closed.
    pub recoveries_closed: u64,
}

/// Runs every maintenance step once at the state's current time.
pub async fn run_once(state: &AppState) -> Result<MaintenanceReport, sqlx::Error> {
    let now = state.now();
    let cutoff = now - state.config.release_after_days * 86_400;
    let released = db::devices::release_inactive(&state.db, cutoff, now).await?;
    // Former contacts get ContactRemoved; relay and event connections close (task 8).
    crate::events::devices_released(state, &released);
    let released = released.len() as u64;
    // Expired API sessions and admin dashboard sessions.
    let sessions_deleted = db::sessions::delete_expired(&state.db, now).await?
        + db::admin::delete_expired_sessions(&state.db, now).await?;
    let challenges_deleted =
        db::challenges::delete_expired(&state.db, now - CHALLENGE_GRACE_SECS).await?;
    let invites_deleted =
        db::invites::delete_expired(&state.db, now - INVITE_RETENTION_SECS).await?;
    let reports_deleted = db::transfer_reports::delete_older_than(
        &state.db,
        now - state.config.transfer_report_retention_days * 86_400,
    )
    .await?;
    let recoveries_closed = db::recovery::close_expired(&state.db, now).await?;
    Ok(MaintenanceReport {
        released,
        sessions_deleted,
        challenges_deleted,
        invites_deleted,
        reports_deleted,
        recoveries_closed,
    })
}

/// Runs [`run_once`] every `job_interval_secs` until the handle is aborted.
pub fn spawn(state: AppState) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick =
            tokio::time::interval(Duration::from_secs(state.config.job_interval_secs.max(1)));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match run_once(&state).await {
                Ok(r) => tracing::info!(
                    released = r.released,
                    sessions_deleted = r.sessions_deleted,
                    challenges_deleted = r.challenges_deleted,
                    invites_deleted = r.invites_deleted,
                    reports_deleted = r.reports_deleted,
                    "maintenance run"
                ),
                Err(e) => tracing::warn!(
                    kind = crate::error::db_error_kind(&e),
                    "maintenance run failed"
                ),
            }
        }
    })
}
