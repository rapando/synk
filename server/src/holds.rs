//! Hold store services shared by the handlers (`routes/holds.rs`) and the sweeper:
//! the [`HoldNotifier`] hook, object deletion, and [`sweep`].
//!
//! Expiry is enforced twice (synk-server skill): [`sweep`] marks and deletes, and every
//! read and write checks the deadline itself (`db::holds::HoldRow::effective_state`
//! and the conditional `UPDATE`s), so an expired hold is never served even when the
//! sweeper is behind. A bucket lifecycle rule is the third net (deployment, task 20).

use std::fmt;
use std::time::Duration;

use synk_proto::api::HoldStatus;
use synk_proto::ids::HoldId;
use tokio::task::JoinHandle;

use crate::db::holds::{self as db, Deadlines};
use crate::state::AppState;

/// Who to tell when a hold changes. Every method has a no-op default.
///
/// In the server this is [`crate::events::Events`] (the state's own bus, see
/// [`AppState::with_holds`]), which publishes `ServerEvent::HoldReady { hold }`,
/// `ServerEvent::HoldDelivered { hold_id, receipt }`, and `ServerEvent::HoldExpired { hold_id }`
/// to the device's open `/v1/events` connections. `device_id` is `devices.id`. Each call happens exactly once per transition (only the
/// request or sweeper instance whose compare-and-set made the change calls it), after
/// the change is committed. Implementations must not block.
pub trait HoldNotifier: Send + Sync + fmt::Debug + 'static {
    /// A hold finished uploading: tell the receiver.
    fn hold_ready(&self, receiver_device: i64, hold: &HoldStatus) {
        let _ = (receiver_device, hold);
    }

    /// The receiver confirmed delivery: tell the sender, with the receiver's signed
    /// receipt (opaque).
    fn hold_delivered(&self, sender_device: i64, hold_id: HoldId, receipt: &[u8]) {
        let _ = (sender_device, hold_id, receipt);
    }

    /// A hold expired unclaimed (24 h after completion), or its upload was dropped after
    /// 24 h without activity: tell the sender.
    fn hold_expired(&self, sender_device: i64, hold_id: HoldId) {
        let _ = (sender_device, hold_id);
    }
}

/// Tells nobody (for embedders and tests that do not want hold events).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopHoldNotifier;

impl HoldNotifier for NoopHoldNotifier {}

impl AppState {
    /// Current deadlines for hold reads and writes.
    pub fn hold_deadlines(&self) -> Deadlines {
        Deadlines {
            now: self.now(),
            idle_secs: self.config.holds.idle_secs,
        }
    }
}

/// Deletes every object of a terminal hold and records it. On failure the row keeps
/// `objects_deleted_at = NULL` and the sweeper tries again; returns whether it worked.
pub async fn delete_objects(state: &AppState, id: HoldId) -> bool {
    match state.hold_storage.delete_hold(id).await {
        Ok(n) => {
            tracing::debug!(hold = ?id, objects = n, "hold objects deleted");
            match db::mark_objects_deleted(&state.db, &id, state.now()).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(
                        hold = ?id,
                        kind = crate::error::db_error_kind(&e),
                        "recording hold object deletion failed"
                    );
                    false
                }
            }
        }
        Err(e) => {
            tracing::warn!(hold = ?id, error = %e, "deleting hold objects failed");
            false
        }
    }
}

/// What one [`sweep`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Ready holds that passed `expires_at`.
    pub expired: u64,
    /// Uploads dropped after the idle limit.
    pub idle_dropped: u64,
    /// Open holds cancelled because the sender or receiver was released.
    pub released: u64,
    /// Terminal holds whose objects were deleted by this run.
    pub objects_deleted: u64,
    /// Terminal holds whose object deletion failed (retried next run).
    pub delete_failures: u64,
    /// Tombstone rows deleted.
    pub tombstones_purged: u64,
}

/// Holds handled per step per run; the next run continues.
const SWEEP_BATCH: i64 = 1000;

/// One sweeper pass at the state's current time. Idempotent and safe on several
/// instances at once: transitions are compare-and-set `UPDATE`s (the instance that
/// changes a row notifies), deletions tolerate missing objects, and a tombstone row is
/// deleted only after its objects are confirmed gone.
pub async fn sweep(state: &AppState) -> Result<SweepReport, sqlx::Error> {
    let d = state.hold_deadlines();
    let mut report = SweepReport::default();

    for ended in db::expire_ready(&state.db, d.now).await? {
        report.expired += 1;
        tracing::info!(hold = ?ended.id, "hold expired");
        state
            .hold_notifier
            .hold_expired(ended.sender_device, ended.id);
    }
    for ended in db::expire_idle(&state.db, d).await? {
        report.idle_dropped += 1;
        tracing::info!(hold = ?ended.id, "idle hold upload dropped");
        state
            .hold_notifier
            .hold_expired(ended.sender_device, ended.id);
    }
    report.released = db::cancel_released(&state.db, d.now).await?;

    for id in db::objects_pending(&state.db, SWEEP_BATCH).await? {
        if delete_objects(state, id).await {
            report.objects_deleted += 1;
        } else {
            report.delete_failures += 1;
        }
    }

    let ended_before = d.now - state.config.holds.tombstone_secs;
    let purge = db::purgeable(&state.db, ended_before, SWEEP_BATCH).await?;
    let mut gone = Vec::with_capacity(purge.len());
    for id in purge {
        // Once more before the row goes: removes an object that a write racing the
        // terminal transition stored after the first deletion.
        match state.hold_storage.delete_hold(id).await {
            Ok(_) => gone.push(id),
            Err(e) => tracing::warn!(hold = ?id, error = %e, "deleting hold objects failed"),
        }
    }
    report.tombstones_purged = db::delete_tombstones(&state.db, &gone).await?;
    Ok(report)
}

/// Runs [`sweep`] every `holds.sweep_interval_secs` until the handle is aborted.
pub fn spawn_sweeper(state: AppState) -> JoinHandle<()> {
    tokio::spawn(async move {
        let secs = state.config.holds.sweep_interval_secs.max(1);
        let mut tick = tokio::time::interval(Duration::from_secs(secs));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match sweep(&state).await {
                Ok(r) if r == SweepReport::default() => {}
                Ok(r) => tracing::info!(
                    expired = r.expired,
                    idle_dropped = r.idle_dropped,
                    released = r.released,
                    objects_deleted = r.objects_deleted,
                    delete_failures = r.delete_failures,
                    tombstones_purged = r.tombstones_purged,
                    "hold sweep"
                ),
                Err(e) => {
                    tracing::warn!(kind = crate::error::db_error_kind(&e), "hold sweep failed")
                }
            }
        }
    })
}
