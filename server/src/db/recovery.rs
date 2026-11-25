//! `recovery_requests`: username recovery (PROTOCOL §3.3 "Recover username", §8.2).
//!
//! A device that lost its key asks for its username; the administrator approves or
//! rejects. Only SHA-256 of the claim token is stored. Approval replaces the keys of the
//! username's `devices` row in place (see [`approve`]).

use sqlx::{PgPool, Row as _};
use synk_proto::api::RecoveryStatus;
use synk_proto::identity::{DeviceCert, DeviceKey, TransportKey};
use synk_proto::ids::{DeviceFingerprint, HoldId, RecoveryId, RecoveryToken};
use synk_proto::username::Username;

use super::devices::{DeviceMeta, decode_cert, decode_username, encode_cert};
use super::unique_violation;
use crate::crypto;
use crate::error::ApiErr;

/// Most history rows the dashboard shows.
pub const HISTORY_LIMIT: i64 = 20;
/// Most open requests the dashboard lists.
pub const OPEN_LIMIT: i64 = 200;

/// SHA-256 of a claim token: the only form that is stored or compared.
pub fn token_hash(token: &RecoveryToken) -> [u8; 32] {
    crypto::sha256(&[b"synk/recovery-token\0", token.as_bytes()])
}

fn status_from(name: &str) -> RecoveryStatus {
    match name {
        "approved" => RecoveryStatus::Approved,
        "rejected" => RecoveryStatus::Rejected,
        "closed" => RecoveryStatus::Closed,
        _ => RecoveryStatus::Pending,
    }
}

/// Constant-time equality of two byte strings (the length is not secret).
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Result of [`create`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateOutcome {
    /// Stored (a pending request of the same device key was closed).
    Created,
    /// No active device owns the username: register instead.
    NoOwner,
    /// The new device key or transport key already belongs to an active device.
    KeyInUse,
    /// The username already has the configured number of open requests.
    TooMany,
    /// Another request of this device key won a race.
    Duplicate,
}

/// What [`create`] stores.
#[derive(Debug)]
pub struct NewRequest<'a> {
    /// Chosen by the server.
    pub id: &'a RecoveryId,
    /// [`token_hash`] of the claim token.
    pub token_hash: [u8; 32],
    /// The username to recover.
    pub username: &'a Username,
    /// Generation 1 certificate of the new device key.
    pub cert: &'a DeviceCert,
    /// The new device.
    pub meta: &'a DeviceMeta,
    /// Now.
    pub now: i64,
    /// When an unanswered request stops being open.
    pub expires_at: i64,
    /// Open requests allowed for the username.
    pub max_open: i64,
}

/// Whether an active device owns `username`.
pub async fn has_owner(db: &PgPool, username: &Username) -> Result<bool, ApiErr> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM devices WHERE released_at IS NULL AND lower(username) = lower($1)",
    )
    .bind(username.as_str())
    .fetch_optional(db)
    .await?;
    Ok(found.is_some())
}

/// Whether an active device already has `device_key` or `transport_key`.
pub async fn keys_in_use(
    db: &PgPool,
    device_key: &DeviceKey,
    transport_key: &TransportKey,
) -> Result<bool, ApiErr> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM devices
         WHERE released_at IS NULL AND (device_key = $1 OR transport_key = $2) LIMIT 1",
    )
    .bind(device_key.as_bytes().as_slice())
    .bind(transport_key.as_bytes().as_slice())
    .fetch_optional(db)
    .await?;
    Ok(found.is_some())
}

/// Stores a request. In one transaction (serialised per username by an advisory lock):
/// checks the username has an owner and the keys are free, closes any open request of
/// the same device key (a repeat replaces it), enforces the per-username cap, and
/// inserts.
pub async fn create(db: &PgPool, r: &NewRequest<'_>) -> Result<CreateOutcome, ApiErr> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(format!("synk-recovery:{}", r.username.as_str()))
        .execute(&mut *tx)
        .await?;
    let owner: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM devices WHERE released_at IS NULL AND lower(username) = lower($1)",
    )
    .bind(r.username.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    if owner.is_none() {
        return Ok(CreateOutcome::NoOwner);
    }
    let used: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM devices
         WHERE released_at IS NULL AND (device_key = $1 OR transport_key = $2) LIMIT 1",
    )
    .bind(r.cert.device_key.as_bytes().as_slice())
    .bind(r.cert.transport_key.as_bytes().as_slice())
    .fetch_optional(&mut *tx)
    .await?;
    if used.is_some() {
        return Ok(CreateOutcome::KeyInUse);
    }
    sqlx::query(
        "UPDATE recovery_requests SET status = 'closed', decided_at = $2
         WHERE device_key = $1 AND status = 'pending'",
    )
    .bind(r.cert.device_key.as_bytes().as_slice())
    .bind(r.now)
    .execute(&mut *tx)
    .await?;
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM recovery_requests
         WHERE username = $1 AND status = 'pending' AND expires_at > $2",
    )
    .bind(r.username.as_str())
    .bind(r.now)
    .fetch_one(&mut *tx)
    .await?;
    if open >= r.max_open {
        return Ok(CreateOutcome::TooMany);
    }
    let inserted = sqlx::query(
        "INSERT INTO recovery_requests
            (id, token_hash, username, device_key, transport_key, hold_key, cert,
             cert_generation, fingerprint, platform, model, os, device_name, status,
             created_at, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, 'pending', $14, $15)",
    )
    .bind(r.id.as_bytes().as_slice())
    .bind(r.token_hash.as_slice())
    .bind(r.username.as_str())
    .bind(r.cert.device_key.as_bytes().as_slice())
    .bind(r.cert.transport_key.as_bytes().as_slice())
    .bind(r.cert.hold_key.as_bytes().as_slice())
    .bind(encode_cert(r.cert)?)
    .bind(i64::from(r.cert.generation))
    .bind(r.meta.fingerprint.as_bytes().as_slice())
    .bind(r.meta.platform.as_str())
    .bind(r.meta.model.as_str())
    .bind(r.meta.os.as_str())
    .bind(r.meta.name.as_str())
    .bind(r.now)
    .bind(r.expires_at)
    .execute(&mut *tx)
    .await;
    match inserted {
        Ok(_) => {}
        Err(e) if unique_violation(&e).is_some() => return Ok(CreateOutcome::Duplicate),
        Err(e) => return Err(e.into()),
    }
    tx.commit().await?;
    Ok(CreateOutcome::Created)
}

/// The request `id` if `token` is its claim token: the status as the device sees it (an
/// unanswered request past `expires_at` reads as closed). The token is compared in
/// constant time against the stored hash. A wrong id and a wrong token are the same
/// `None`.
pub async fn claim(
    db: &PgPool,
    id: &RecoveryId,
    token: &RecoveryToken,
    now: i64,
) -> Result<Option<RecoveryStatus>, ApiErr> {
    let row: Option<(Vec<u8>, String, i64)> = sqlx::query_as(
        "SELECT token_hash, status, expires_at FROM recovery_requests WHERE id = $1",
    )
    .bind(id.as_bytes().as_slice())
    .fetch_optional(db)
    .await?;
    // Hash even when the id is unknown, so both failures take the same work.
    let given = token_hash(token);
    let Some((stored, status, expires_at)) = row else {
        return Ok(None);
    };
    if !constant_time_eq(&stored, &given) {
        return Ok(None);
    }
    let status = status_from(&status);
    Ok(Some(
        if status == RecoveryStatus::Pending && expires_at <= now {
            RecoveryStatus::Closed
        } else {
            status
        },
    ))
}

/// Withdraws open request `id` (the caller checked the token). Idempotent.
pub async fn cancel(db: &PgPool, id: &RecoveryId, now: i64) -> Result<(), ApiErr> {
    sqlx::query(
        "UPDATE recovery_requests SET status = 'closed', decided_at = $2
         WHERE id = $1 AND status = 'pending'",
    )
    .bind(id.as_bytes().as_slice())
    .bind(now)
    .execute(db)
    .await?;
    Ok(())
}

/// Closes pending requests that expired at or before `now`. Returns the count.
pub async fn close_expired(db: &PgPool, now: i64) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE recovery_requests SET status = 'closed', decided_at = $1
         WHERE status = 'pending' AND expires_at <= $1",
    )
    .bind(now)
    .execute(db)
    .await?;
    Ok(r.rows_affected())
}

/// What the app reported about a device (all `None` for devices that sent nothing).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Party {
    /// Hardware fingerprint.
    pub fingerprint: Option<DeviceFingerprint>,
    /// `android`, `ios`, `macos`, `other`.
    pub platform: Option<String>,
    /// Model.
    pub model: Option<String>,
    /// OS and version.
    pub os: Option<String>,
    /// Device name.
    pub name: Option<String>,
}

/// The device that owns the username now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// `devices.id`.
    pub device_id: i64,
    /// What it reported at registration (or at an earlier recovery).
    pub party: Party,
    /// Registration, Unix seconds.
    pub registered_at: i64,
    /// Last login, Unix seconds.
    pub last_login_at: i64,
}

/// A request as the dashboard shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRow {
    /// Request id.
    pub id: RecoveryId,
    /// The username.
    pub username: Username,
    /// Status.
    pub status: RecoveryStatus,
    /// Requested, Unix seconds.
    pub created_at: i64,
    /// Expiry, Unix seconds.
    pub expires_at: i64,
    /// Decided, Unix seconds.
    pub decided_at: Option<i64>,
    /// The requesting device.
    pub requester: Party,
    /// The current owner, if the username still has one.
    pub owner: Option<Owner>,
}

const SELECT_ROWS: &str = "SELECT r.id AS r_id, r.username AS r_username, r.status AS r_status,
        r.created_at AS r_created, r.expires_at AS r_expires, r.decided_at AS r_decided,
        r.fingerprint AS r_fp, r.platform AS r_platform, r.model AS r_model, r.os AS r_os,
        r.device_name AS r_name,
        d.id AS d_id, d.fingerprint AS d_fp, d.platform AS d_platform, d.model AS d_model,
        d.os AS d_os, d.device_name AS d_name, d.created_at AS d_created,
        d.last_login_at AS d_login
     FROM recovery_requests r
     LEFT JOIN devices d ON lower(d.username) = r.username AND d.released_at IS NULL";

fn fingerprint(bytes: Option<Vec<u8>>) -> Option<DeviceFingerprint> {
    bytes.and_then(|b| DeviceFingerprint::from_slice(&b).ok())
}

fn request_row(row: &sqlx::postgres::PgRow) -> Result<RequestRow, ApiErr> {
    let id: Vec<u8> = row.try_get("r_id")?;
    let status: String = row.try_get("r_status")?;
    let owner_id: Option<i64> = row.try_get("d_id")?;
    let owner = match owner_id {
        Some(device_id) => Some(Owner {
            device_id,
            party: Party {
                fingerprint: fingerprint(row.try_get("d_fp")?),
                platform: row.try_get("d_platform")?,
                model: row.try_get("d_model")?,
                os: row.try_get("d_os")?,
                name: row.try_get("d_name")?,
            },
            registered_at: row.try_get("d_created")?,
            last_login_at: row.try_get("d_login")?,
        }),
        None => None,
    };
    Ok(RequestRow {
        id: RecoveryId::from_slice(&id).map_err(|_| {
            tracing::error!("stored recovery id has the wrong length");
            ApiErr::internal()
        })?,
        username: decode_username(row.try_get("r_username")?)?,
        status: status_from(&status),
        created_at: row.try_get("r_created")?,
        expires_at: row.try_get("r_expires")?,
        decided_at: row.try_get("r_decided")?,
        requester: Party {
            fingerprint: fingerprint(row.try_get("r_fp")?),
            platform: row.try_get("r_platform")?,
            model: row.try_get("r_model")?,
            os: row.try_get("r_os")?,
            name: row.try_get("r_name")?,
        },
        owner,
    })
}

/// Open (pending, unexpired) requests, oldest first, with the current owner of each
/// username.
pub async fn list_open(db: &PgPool, now: i64) -> Result<Vec<RequestRow>, ApiErr> {
    let rows = sqlx::query(&format!(
        "{SELECT_ROWS} WHERE r.status = 'pending' AND r.expires_at > $1
         ORDER BY r.created_at, r.id LIMIT $2"
    ))
    .bind(now)
    .bind(OPEN_LIMIT)
    .fetch_all(db)
    .await?;
    rows.iter().map(request_row).collect()
}

/// The open request `id`, if it is still open.
pub async fn get_open(
    db: &PgPool,
    id: &RecoveryId,
    now: i64,
) -> Result<Option<RequestRow>, ApiErr> {
    let row = sqlx::query(&format!(
        "{SELECT_ROWS} WHERE r.id = $1 AND r.status = 'pending' AND r.expires_at > $2"
    ))
    .bind(id.as_bytes().as_slice())
    .bind(now)
    .fetch_optional(db)
    .await?;
    row.as_ref().map(request_row).transpose()
}

/// The last [`HISTORY_LIMIT`] approved or rejected requests, newest decision first.
pub async fn history(db: &PgPool) -> Result<Vec<RequestRow>, ApiErr> {
    let rows = sqlx::query(&format!(
        "{SELECT_ROWS} WHERE r.status IN ('approved', 'rejected')
         ORDER BY r.decided_at DESC, r.id LIMIT $1"
    ))
    .bind(HISTORY_LIMIT)
    .fetch_all(db)
    .await?;
    rows.iter().map(request_row).collect()
}

/// Number of open requests.
pub async fn open_count(db: &PgPool, now: i64) -> Result<i64, ApiErr> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM recovery_requests WHERE status = 'pending' AND expires_at > $1",
    )
    .bind(now)
    .fetch_one(db)
    .await?)
}

/// Rejects open request `id`. `false` when it is not open any more.
pub async fn reject(db: &PgPool, id: &RecoveryId, now: i64) -> Result<bool, ApiErr> {
    let r = sqlx::query(
        "UPDATE recovery_requests SET status = 'rejected', decided_at = $2
         WHERE id = $1 AND status = 'pending' AND expires_at > $2",
    )
    .bind(id.as_bytes().as_slice())
    .bind(now)
    .execute(db)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// What an approval changed, for the caller's follow-up (events, storage).
#[derive(Debug, Clone)]
pub struct Approved {
    /// `devices.id` (unchanged: contact edges and invites stay with it).
    pub device_id: i64,
    /// The key the username had before.
    pub old_device_key: DeviceKey,
    /// The new certificate (generation 1).
    pub cert: DeviceCert,
    /// Connected contacts (their `ContactCertRotated` carries the new certificate; their
    /// client sees a different device key and blocks with the key-change warning).
    pub contacts: Vec<i64>,
    /// Sessions of the old key that were deleted.
    pub sessions_revoked: u64,
    /// Holds addressed to the device that were deleted; the caller deletes their stored
    /// objects after the commit.
    pub holds: Vec<HoldId>,
    /// Senders of still-open holds that were deleted, to tell with `HoldExpired`.
    pub open_holds: Vec<(i64, HoldId)>,
}

/// Result of [`approve`].
#[derive(Debug, Clone)]
pub enum Approval {
    /// Done.
    Approved(Box<Approved>),
    /// The request is unknown, decided, or expired.
    NotOpen,
    /// Nobody owns the username any more (it was deleted or released). The request stays
    /// pending.
    NoOwner,
    /// The new keys now belong to another active device. The request stays pending.
    KeysInUse,
}

/// Approves open request `id` in one transaction (compare-and-set on `pending`; the
/// request row and the username's active `devices` row are locked):
///
/// - the `devices` row is kept (contact edges, invites, and the username stay) and gets
///   the requesting device's keys, certificate (generation 1) and device info; status
///   `approved`, last login now, status change by `admin`;
/// - everything bound to the old key goes: the device's sessions and push token, and held
///   files addressed to it (sealed to the old hold key, useless now);
/// - other open requests for the username become closed.
pub async fn approve(db: &PgPool, id: &RecoveryId, now: i64) -> Result<Approval, ApiErr> {
    let mut tx = db.begin().await?;
    let req: Option<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT username, cert FROM recovery_requests
         WHERE id = $1 AND status = 'pending' AND expires_at > $2 FOR UPDATE",
    )
    .bind(id.as_bytes().as_slice())
    .bind(now)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((username, cert_bytes)) = req else {
        return Ok(Approval::NotOpen);
    };
    let owner: Option<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT id, device_key FROM devices
         WHERE released_at IS NULL AND lower(username) = lower($1) FOR UPDATE",
    )
    .bind(&username)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((device_id, old_key)) = owner else {
        return Ok(Approval::NoOwner);
    };
    let old_device_key = DeviceKey::from_slice(&old_key).map_err(|_| {
        tracing::error!("stored device key has the wrong length");
        ApiErr::internal()
    })?;
    let replaced = sqlx::query(
        "UPDATE devices d
         SET device_key = r.device_key, transport_key = r.transport_key,
             hold_key = r.hold_key, cert = r.cert, cert_generation = 1,
             fingerprint = r.fingerprint, platform = r.platform, model = r.model,
             os = r.os, device_name = r.device_name,
             status = 'approved', status_changed_at = $3, status_changed_by = 'admin',
             last_login_at = $3
         FROM recovery_requests r
         WHERE r.id = $1 AND d.id = $2",
    )
    .bind(id.as_bytes().as_slice())
    .bind(device_id)
    .bind(now)
    .execute(&mut *tx)
    .await;
    match replaced {
        Ok(_) => {}
        // Dropping the transaction rolls it back: the request stays pending.
        Err(e) if unique_violation(&e).is_some() => return Ok(Approval::KeysInUse),
        Err(e) => return Err(e.into()),
    }
    let contacts: Vec<(i64,)> = sqlx::query_as(
        "SELECT e.to_device FROM contact_edges e
         JOIN contact_edges r ON r.from_device = e.to_device AND r.to_device = e.from_device
         JOIN devices d ON d.id = e.to_device AND d.released_at IS NULL
         WHERE e.from_device = $1",
    )
    .bind(device_id)
    .fetch_all(&mut *tx)
    .await?;
    let sessions_revoked = sqlx::query("DELETE FROM sessions WHERE device_id = $1")
        .bind(device_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    sqlx::query("DELETE FROM push_tokens WHERE device_id = $1")
        .bind(device_id)
        .execute(&mut *tx)
        .await?;
    let open_holds: Vec<(Vec<u8>, i64)> = sqlx::query_as(
        "SELECT id, sender_device FROM held_files
         WHERE receiver_device = $1 AND state IN ('uploading', 'ready')",
    )
    .bind(device_id)
    .fetch_all(&mut *tx)
    .await?;
    // Every row addressed to the device goes (tombstones too); only those whose objects
    // are not yet confirmed deleted need a storage call.
    let holds: Vec<(Vec<u8>, bool)> = sqlx::query_as(
        "DELETE FROM held_files WHERE receiver_device = $1
         RETURNING id, objects_deleted_at IS NULL",
    )
    .bind(device_id)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE recovery_requests SET status = 'closed', decided_at = $3
         WHERE username = $2 AND status = 'pending' AND id <> $1",
    )
    .bind(id.as_bytes().as_slice())
    .bind(&username)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE recovery_requests SET status = 'approved', decided_at = $2 WHERE id = $1")
        .bind(id.as_bytes().as_slice())
        .bind(now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Approval::Approved(Box::new(Approved {
        device_id,
        old_device_key,
        cert: decode_cert(&cert_bytes)?,
        contacts: contacts.into_iter().map(|(c,)| c).collect(),
        sessions_revoked,
        holds: holds
            .into_iter()
            .filter(|(_, objects_left)| *objects_left)
            .filter_map(|(h, _)| HoldId::from_slice(&h).ok())
            .collect(),
        open_holds: open_holds
            .into_iter()
            .filter_map(|(h, s)| Some((s, HoldId::from_slice(&h).ok()?)))
            .collect(),
    })))
}
