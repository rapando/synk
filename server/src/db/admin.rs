//! The admin dashboard's queries (PROTOCOL §8.2 "Admin dashboard"): account lists and
//! counts, account status changes, and dashboard sessions (`admin_sessions`, stored as
//! SHA-256 of the cookie token).

use sqlx::PgPool;
use synk_proto::api::AccountStatus;
use synk_proto::identity::DeviceKey;
use synk_proto::username::Username;

use super::devices::{Released, decode_username};
use crate::error::ApiErr;
use synk_proto::ids::HoldId;

/// Most accounts one dashboard page lists per section.
pub const LIST_LIMIT: i64 = 500;

/// An active account as the dashboard shows it.
#[derive(Debug, Clone)]
pub struct AccountRow {
    /// `devices.id`.
    pub id: i64,
    /// Username.
    pub username: Username,
    /// Device key (the page shows a short fingerprint of it).
    pub device_key: DeviceKey,
    /// Status.
    pub status: AccountStatus,
    /// Registration, Unix seconds.
    pub created_at: i64,
    /// Transfer reports this device has sent (not yet deleted by retention).
    pub reports: i64,
}

/// Active accounts with one of `statuses`, oldest registration first, at most
/// [`LIST_LIMIT`].
pub async fn accounts(db: &PgPool, statuses: &[AccountStatus]) -> Result<Vec<AccountRow>, ApiErr> {
    let names: Vec<&str> = statuses.iter().map(|s| s.as_str()).collect();
    let rows: Vec<(i64, String, Vec<u8>, String, i64, i64)> = sqlx::query_as(
        "SELECT id, username, device_key, status, created_at,
                (SELECT count(*) FROM transfer_reports r WHERE r.reporter_device = devices.id)
         FROM devices
         WHERE released_at IS NULL AND status = ANY($1)
         ORDER BY created_at, id
         LIMIT $2",
    )
    .bind(&names)
    .bind(LIST_LIMIT)
    .fetch_all(db)
    .await?;
    rows.into_iter()
        .map(|(id, name, key, status, created_at, reports)| {
            Ok(AccountRow {
                id,
                username: decode_username(name)?,
                device_key: DeviceKey::from_slice(&key).map_err(|_| {
                    tracing::error!("stored device key has the wrong length");
                    ApiErr::internal()
                })?,
                status: AccountStatus::from_name(&status),
                created_at,
                reports,
            })
        })
        .collect()
}

/// The dashboard's counts line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Active accounts waiting for approval.
    pub pending: i64,
    /// Approved.
    pub approved: i64,
    /// Rejected.
    pub rejected: i64,
    /// Disabled.
    pub disabled: i64,
    /// Holds uploading or ready.
    pub active_holds: i64,
    /// Plaintext bytes of those holds.
    pub held_bytes: i64,
}

/// Counts of active accounts by status, and of open holds.
pub async fn counts(db: &PgPool) -> Result<Counts, ApiErr> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT status, count(*) FROM devices WHERE released_at IS NULL GROUP BY status",
    )
    .fetch_all(db)
    .await?;
    let mut c = Counts::default();
    for (status, n) in rows {
        match AccountStatus::from_name(&status) {
            AccountStatus::Pending => c.pending = n,
            AccountStatus::Approved => c.approved = n,
            AccountStatus::Rejected => c.rejected = n,
            AccountStatus::Disabled => c.disabled = n,
            AccountStatus::Unknown => {}
        }
    }
    let (holds, bytes): (i64, i64) = sqlx::query_as(
        "SELECT count(*), COALESCE(sum(size), 0)::BIGINT FROM held_files
         WHERE state IN ('uploading', 'ready')",
    )
    .fetch_one(db)
    .await?;
    c.active_holds = holds;
    c.held_bytes = bytes;
    Ok(c)
}

/// Result of [`set_status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusChange {
    /// Changed. `sessions_revoked` counts the sessions deleted with a disable.
    Changed {
        /// Sessions deleted (disable only; 0 otherwise).
        sessions_revoked: u64,
    },
    /// The account is not active or its status is not `from` (changed meanwhile, or a
    /// stale page): nothing happened.
    NotApplicable,
}

/// Moves active device `id` from status `from` to `to` (compare-and-set), recording
/// `admin` as the changer. Disabling also deletes the device's sessions and push token
/// in the same transaction.
pub async fn set_status(
    db: &PgPool,
    id: i64,
    from: AccountStatus,
    to: AccountStatus,
    now: i64,
) -> Result<StatusChange, ApiErr> {
    let mut tx = db.begin().await?;
    let done = sqlx::query(
        "UPDATE devices
         SET status = $3, status_changed_at = $4, status_changed_by = 'admin'
         WHERE id = $1 AND released_at IS NULL AND status = $2",
    )
    .bind(id)
    .bind(from.as_str())
    .bind(to.as_str())
    .bind(now)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() != 1 {
        return Ok(StatusChange::NotApplicable);
    }
    let mut sessions_revoked = 0;
    if to == AccountStatus::Disabled {
        sessions_revoked = sqlx::query("DELETE FROM sessions WHERE device_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        sqlx::query("DELETE FROM push_tokens WHERE device_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(StatusChange::Changed { sessions_revoked })
}

/// What [`delete_account`] removed, for the caller's follow-up (events, storage).
#[derive(Debug, Clone)]
pub struct Deleted {
    /// Sessions that were revoked.
    pub sessions_revoked: u64,
    /// Held files (either direction) whose objects the caller must delete from storage.
    pub holds: Vec<HoldId>,
    /// The device, its key, and its connected contacts, shaped like a release so the
    /// same event hook (`events::devices_released`) closes connections and tells the
    /// contacts.
    pub gone: Released,
}

/// Deletes device `id` for good, whatever its status, in one transaction: the device
/// row, which cascades to its sessions, push token, contact edges (from and to it),
/// invites, held files and transfer reports. Reports that named it as the peer stay
/// with the peer cleared. Adds that were made before anyone owned the username (no
/// `to_device`) stay, as they do after a 90-day release. Returns `None` when no active device has
/// that id. The caller deletes the hold objects after the commit.
pub async fn delete_account(db: &PgPool, id: i64) -> Result<Option<Deleted>, ApiErr> {
    let mut tx = db.begin().await?;
    let row: Option<(Vec<u8>,)> = sqlx::query_as(
        "SELECT device_key FROM devices
         WHERE id = $1 AND released_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((key,)) = row else {
        return Ok(None);
    };
    let device_key = DeviceKey::from_slice(&key).map_err(|_| {
        tracing::error!("stored device key has the wrong length");
        ApiErr::internal()
    })?;
    // Connected pairs whose other side stays active, before the edges go.
    let contacts: Vec<(i64,)> = sqlx::query_as(
        "SELECT e.to_device FROM contact_edges e
         JOIN contact_edges r ON r.from_device = e.to_device AND r.to_device = e.from_device
         JOIN devices d ON d.id = e.to_device AND d.released_at IS NULL
         WHERE e.from_device = $1",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let holds: Vec<(Vec<u8>,)> = sqlx::query_as(
        "SELECT id FROM held_files
         WHERE (sender_device = $1 OR receiver_device = $1) AND objects_deleted_at IS NULL",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let sessions_revoked = sqlx::query("DELETE FROM sessions WHERE device_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    // Everything else hangs off the device row by ON DELETE CASCADE / SET NULL.
    sqlx::query("DELETE FROM devices WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let holds = holds
        .into_iter()
        .filter_map(|(h,)| HoldId::from_slice(&h).ok())
        .collect();
    Ok(Some(Deleted {
        sessions_revoked,
        holds,
        gone: Released {
            id,
            device_key,
            contacts: contacts.into_iter().map(|(c,)| c).collect(),
        },
    }))
}

/// Stores a dashboard session.
pub async fn insert_session(
    db: &PgPool,
    token_hash: &[u8; 32],
    now: i64,
    expires_at: i64,
) -> Result<(), ApiErr> {
    sqlx::query(
        "INSERT INTO admin_sessions (token_hash, created_at, expires_at) VALUES ($1, $2, $3)",
    )
    .bind(token_hash.as_slice())
    .bind(now)
    .bind(expires_at)
    .execute(db)
    .await?;
    Ok(())
}

/// Whether `token_hash` is an unexpired dashboard session.
pub async fn session_valid(db: &PgPool, token_hash: &[u8; 32], now: i64) -> Result<bool, ApiErr> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM admin_sessions WHERE token_hash = $1 AND expires_at > $2",
    )
    .bind(token_hash.as_slice())
    .bind(now)
    .fetch_optional(db)
    .await?;
    Ok(found.is_some())
}

/// Ends a dashboard session (logout). Idempotent.
pub async fn delete_session(db: &PgPool, token_hash: &[u8; 32]) -> Result<(), ApiErr> {
    sqlx::query("DELETE FROM admin_sessions WHERE token_hash = $1")
        .bind(token_hash.as_slice())
        .execute(db)
        .await?;
    Ok(())
}

/// Deletes dashboard sessions that expired at or before `now`. Returns the count.
pub async fn delete_expired_sessions(db: &PgPool, now: i64) -> Result<u64, sqlx::Error> {
    let r = sqlx::query("DELETE FROM admin_sessions WHERE expires_at <= $1")
        .bind(now)
        .execute(db)
        .await?;
    Ok(r.rows_affected())
}
