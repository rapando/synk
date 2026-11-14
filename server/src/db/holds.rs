//! `held_files`: metadata of held files (PROTOCOL §7.3; `migrations/0004_holds.sql`).
//!
//! Every state change is one conditional `UPDATE … WHERE state = …` (compare-and-set),
//! so concurrent requests and several sweeper instances cannot both perform the same
//! transition, and the one that does is the one that sends the notification. Writes
//! also refuse holds that are past their deadline even if the sweeper has not marked
//! them yet ([`HoldRow::effective_state`] is the read-side twin of that rule).

use sqlx::{PgConnection, PgPool};
use synk_proto::api::{HoldState, HoldStatus};
use synk_proto::chunking::IndexSet;
use synk_proto::identity::DeviceKey;
use synk_proto::ids::HoldId;

use crate::crypto;
use crate::error::ApiErr;

/// A new hold, validated by the caller.
#[derive(Debug, Clone)]
pub struct NewHold {
    /// Server-chosen random id.
    pub id: HoldId,
    /// `devices.id` of the sender.
    pub sender_device: i64,
    /// `devices.id` of the receiver.
    pub receiver_device: i64,
    /// Plaintext size.
    pub size: u64,
    /// Leaf size (`log2`).
    pub leaf_log2: u8,
    /// Number of segments.
    pub chunk_count: u64,
    /// Exact header envelope length.
    pub header_len: u32,
}

/// Deadlines that decide whether a hold is still live.
#[derive(Debug, Clone, Copy)]
pub struct Deadlines {
    /// Current time.
    pub now: i64,
    /// An upload with no write for this long is dropped.
    pub idle_secs: i64,
}

impl Deadlines {
    /// Latest `last_activity_at` that still counts as live.
    fn idle_cutoff(&self) -> i64 {
        self.now - self.idle_secs
    }
}

/// One `held_files` row with both device keys.
#[derive(Debug, Clone)]
pub struct HoldRow {
    /// Id.
    pub id: HoldId,
    /// `devices.id` of the sender.
    pub sender_device: i64,
    /// `devices.id` of the receiver.
    pub receiver_device: i64,
    /// Sender's device key.
    pub sender_key: DeviceKey,
    /// Receiver's device key.
    pub receiver_key: DeviceKey,
    /// Both devices are active (not released).
    pub devices_active: bool,
    /// Plaintext size.
    pub size: u64,
    /// Leaf size (`log2`).
    pub leaf_log2: u8,
    /// Segments.
    pub chunk_count: u64,
    /// Header envelope length.
    pub header_len: u32,
    /// Header stored.
    pub header_uploaded: bool,
    /// Segment bitmap (`get_bit` numbering).
    pub uploaded_bits: Vec<u8>,
    /// Stored state.
    pub state: HoldState,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds.
    pub last_activity_at: i64,
    /// Unix seconds.
    pub completed_at: Option<i64>,
    /// Unix seconds.
    pub expires_at: Option<i64>,
    /// The receiver's signed delivery receipt (opaque; `delivered` only).
    pub receipt: Option<Vec<u8>>,
}

impl HoldRow {
    /// The state as clients must see it now: a ready hold past `expires_at` and an
    /// upload idle past the limit are `Expired` even before the sweeper marks them.
    pub fn effective_state(&self, d: Deadlines) -> HoldState {
        match self.state {
            HoldState::Ready if self.expires_at.is_none_or(|e| e <= d.now) => HoldState::Expired,
            HoldState::Uploading if self.last_activity_at <= d.idle_cutoff() => HoldState::Expired,
            s => s,
        }
    }

    /// True when segment `index` is stored.
    pub fn has_segment(&self, index: u64) -> bool {
        bit_is_set(&self.uploaded_bits, index)
    }

    /// Number of stored segments.
    pub fn uploaded_count(&self) -> u64 {
        self.uploaded_bits
            .iter()
            .map(|b| u64::from(b.count_ones()))
            .sum()
    }

    /// The API view.
    pub fn status(&self, d: Deadlines) -> HoldStatus {
        HoldStatus {
            hold_id: self.id,
            sender_device_key: self.sender_key,
            receiver_device_key: self.receiver_key,
            size: self.size,
            leaf_log2: self.leaf_log2,
            chunk_count: self.chunk_count,
            uploaded: bitmap_to_set(&self.uploaded_bits, self.chunk_count),
            header_uploaded: self.header_uploaded,
            state: self.effective_state(d),
            created_at: self.created_at,
            completed_at: self.completed_at,
            expires_at: self.expires_at,
            receipt: self
                .receipt
                .clone()
                .filter(|_| self.state == HoldState::Delivered)
                .map(synk_proto::ByteBuf),
        }
    }
}

/// `get_bit` numbering: byte `i / 8`, bit `i % 8` from the least significant.
fn bit_is_set(bits: &[u8], index: u64) -> bool {
    usize::try_from(index / 8)
        .ok()
        .and_then(|byte| bits.get(byte))
        .is_some_and(|b| b & (1 << (index % 8)) != 0)
}

/// The set bits of `bits` below `n`, as an [`IndexSet`].
pub fn bitmap_to_set(bits: &[u8], n: u64) -> IndexSet {
    let mut set = IndexSet::new();
    let mut run: Option<u64> = None;
    for i in 0..n {
        match (bit_is_set(bits, i), run) {
            (true, None) => run = Some(i),
            (false, Some(start)) => {
                set.insert_range(start..i);
                run = None;
            }
            _ => {}
        }
    }
    if let Some(start) = run {
        set.insert_range(start..n);
    }
    set
}

fn parse_state(s: &str) -> Result<HoldState, ApiErr> {
    Ok(match s {
        "uploading" => HoldState::Uploading,
        "ready" => HoldState::Ready,
        "delivered" => HoldState::Delivered,
        "expired" => HoldState::Expired,
        "cancelled" => HoldState::Cancelled,
        _ => {
            tracing::error!("stored hold state is not valid");
            return Err(ApiErr::internal());
        }
    })
}

/// Columns of [`HoldRow`], for every `SELECT`/`RETURNING` below (`h` = held_files,
/// `s`/`r` = the sender's/receiver's `devices` row).
const COLUMNS: &str = "h.id, h.sender_device, h.receiver_device, s.device_key AS sender_key,
    r.device_key AS receiver_key,
    (s.released_at IS NULL AND r.released_at IS NULL) AS devices_active, h.size,
    h.leaf_log2, h.chunk_count, h.header_len, h.header_uploaded, h.uploaded_chunks,
    h.state, h.created_at, h.last_activity_at, h.completed_at, h.expires_at, h.receipt";

/// Joins of [`COLUMNS`] onto `h` (the table, or a CTE named `h` returning `*`).
const JOINS: &str =
    "JOIN devices s ON s.id = h.sender_device JOIN devices r ON r.id = h.receiver_device";

#[derive(sqlx::FromRow)]
struct RawRow {
    id: Vec<u8>,
    sender_device: i64,
    receiver_device: i64,
    sender_key: Vec<u8>,
    receiver_key: Vec<u8>,
    devices_active: bool,
    size: i64,
    leaf_log2: i16,
    chunk_count: i64,
    header_len: i32,
    header_uploaded: bool,
    uploaded_chunks: Vec<u8>,
    state: String,
    created_at: i64,
    last_activity_at: i64,
    completed_at: Option<i64>,
    expires_at: Option<i64>,
    receipt: Option<Vec<u8>>,
}

fn decode(raw: RawRow) -> Result<HoldRow, ApiErr> {
    fn bad<E>(what: &'static str) -> impl Fn(E) -> ApiErr {
        move |_| {
            tracing::error!(what, "stored hold row does not decode");
            ApiErr::internal()
        }
    }
    Ok(HoldRow {
        id: HoldId::from_slice(&raw.id).map_err(bad("id"))?,
        sender_device: raw.sender_device,
        receiver_device: raw.receiver_device,
        sender_key: DeviceKey::from_slice(&raw.sender_key).map_err(bad("sender key"))?,
        receiver_key: DeviceKey::from_slice(&raw.receiver_key).map_err(bad("receiver key"))?,
        devices_active: raw.devices_active,
        size: u64::try_from(raw.size).map_err(bad("size"))?,
        leaf_log2: u8::try_from(raw.leaf_log2).map_err(bad("leaf_log2"))?,
        chunk_count: u64::try_from(raw.chunk_count).map_err(bad("chunk_count"))?,
        header_len: u32::try_from(raw.header_len).map_err(bad("header_len"))?,
        header_uploaded: raw.header_uploaded,
        uploaded_bits: raw.uploaded_chunks,
        state: parse_state(&raw.state)?,
        created_at: raw.created_at,
        last_activity_at: raw.last_activity_at,
        completed_at: raw.completed_at,
        expires_at: raw.expires_at,
        receipt: raw.receipt,
    })
}

fn to_i64(v: u64) -> Result<i64, ApiErr> {
    i64::try_from(v).map_err(|_| ApiErr::bad_request("value out of range"))
}

/// Outcome of [`create`].
#[derive(Debug, Clone)]
pub enum CreateOutcome {
    /// Stored.
    Created(Box<HoldRow>),
    /// The sender's open holds plus this one would exceed the per-sender quota.
    OverQuota {
        /// Bytes already held for the sender (open holds).
        held: u64,
    },
}

/// Inserts a hold if the sender's open holds (uploading or ready, not past their
/// deadline) plus this one stay within `max_sender_bytes`. A transaction-scoped advisory
/// lock per sender serialises concurrent creates, so two racing creates cannot both
/// pass the limit.
pub async fn create(
    db: &PgPool,
    new: &NewHold,
    max_sender_bytes: u64,
    d: Deadlines,
) -> Result<CreateOutcome, ApiErr> {
    let mut tx = db.begin().await?;
    lock_sender(&mut tx, new.sender_device).await?;
    let held: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(size), 0)::BIGINT FROM held_files
         WHERE sender_device = $1
           AND ((state = 'uploading' AND last_activity_at > $2)
             OR (state = 'ready' AND expires_at > $3))",
    )
    .bind(new.sender_device)
    .bind(d.idle_cutoff())
    .bind(d.now)
    .fetch_one(&mut *tx)
    .await?;
    let held = u64::try_from(held).unwrap_or(0);
    if held.saturating_add(new.size) > max_sender_bytes {
        return Ok(CreateOutcome::OverQuota { held });
    }
    let bitmap_len = usize::try_from(new.chunk_count.div_ceil(8))
        .map_err(|_| ApiErr::bad_request("file too large"))?;
    let raw: RawRow = sqlx::query_as(&format!(
        "WITH h AS (
             INSERT INTO held_files (id, sender_device, receiver_device, size, leaf_log2,
                 chunk_count, header_len, uploaded_chunks, created_at, last_activity_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
             RETURNING *)
         SELECT {COLUMNS} FROM h {JOINS}"
    ))
    .bind(new.id.as_bytes().as_slice())
    .bind(new.sender_device)
    .bind(new.receiver_device)
    .bind(to_i64(new.size)?)
    .bind(i16::from(new.leaf_log2))
    .bind(to_i64(new.chunk_count)?)
    .bind(i32::try_from(new.header_len).map_err(|_| ApiErr::bad_request("header too large"))?)
    .bind(vec![0u8; bitmap_len])
    .bind(d.now)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(CreateOutcome::Created(Box::new(decode(raw)?)))
}

/// Transaction-scoped advisory lock on one sender's quota.
async fn lock_sender(conn: &mut PgConnection, device: i64) -> Result<(), ApiErr> {
    let digest = crypto::sha256(&[b"synk/hold-quota\0", &device.to_be_bytes()]);
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(first))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// `devices.id` of the active device with this device key.
pub async fn active_device_id(db: &PgPool, key: &DeviceKey) -> Result<Option<i64>, ApiErr> {
    Ok(
        sqlx::query_scalar("SELECT id FROM devices WHERE device_key = $1 AND released_at IS NULL")
            .bind(key.as_bytes().as_slice())
            .fetch_optional(db)
            .await?,
    )
}

/// The hold with this id, whatever its state.
pub async fn get(db: &PgPool, id: &HoldId) -> Result<Option<HoldRow>, ApiErr> {
    let raw: Option<RawRow> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM held_files h {JOINS} WHERE h.id = $1"
    ))
    .bind(id.as_bytes().as_slice())
    .fetch_optional(db)
    .await?;
    raw.map(decode).transpose()
}

/// Which holds [`list`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListRole {
    /// Everything the caller sent, tombstones included (newest first).
    Sender,
    /// Holds for the caller that are ready and not past `expires_at`.
    Receiver,
}

/// The caller's holds in `role`, at most `limit`.
pub async fn list(
    db: &PgPool,
    me: i64,
    role: ListRole,
    now: i64,
    limit: i64,
) -> Result<Vec<HoldRow>, ApiErr> {
    let filter = match role {
        ListRole::Sender => "h.sender_device = $1 AND $2::BIGINT IS NOT NULL",
        ListRole::Receiver => "h.receiver_device = $1 AND h.state = 'ready' AND h.expires_at > $2",
    };
    let rows: Vec<RawRow> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM held_files h {JOINS}
         WHERE {filter} AND s.released_at IS NULL AND r.released_at IS NULL
         ORDER BY h.created_at DESC, h.id LIMIT $3"
    ))
    .bind(me)
    .bind(now)
    .bind(limit)
    .fetch_all(db)
    .await?;
    rows.into_iter().map(decode).collect()
}

/// Records the header as stored. `false` when the hold is no longer a live upload.
pub async fn mark_header(db: &PgPool, id: &HoldId, d: Deadlines) -> Result<bool, ApiErr> {
    let r = sqlx::query(
        "UPDATE held_files SET header_uploaded = TRUE, last_activity_at = $2
         WHERE id = $1 AND state = 'uploading' AND last_activity_at > $3",
    )
    .bind(id.as_bytes().as_slice())
    .bind(d.now)
    .bind(d.idle_cutoff())
    .execute(db)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Records segment `index` as stored. `false` when the hold is no longer a live upload.
pub async fn mark_segment(
    db: &PgPool,
    id: &HoldId,
    index: u64,
    d: Deadlines,
) -> Result<bool, ApiErr> {
    let r = sqlx::query(
        "UPDATE held_files
         SET uploaded_chunks = set_bit(uploaded_chunks, $2, 1), last_activity_at = $3
         WHERE id = $1 AND state = 'uploading' AND last_activity_at > $4 AND $2 < chunk_count",
    )
    .bind(id.as_bytes().as_slice())
    .bind(to_i64(index)?)
    .bind(d.now)
    .bind(d.idle_cutoff())
    .execute(db)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// `uploading` → `ready` if the header and every segment are stored and the upload is
/// live; sets `completed_at = now` and `expires_at = now + ttl_secs`. `None` otherwise.
pub async fn complete(
    db: &PgPool,
    id: &HoldId,
    d: Deadlines,
    ttl_secs: i64,
) -> Result<Option<HoldRow>, ApiErr> {
    let raw: Option<RawRow> = sqlx::query_as(&format!(
        "WITH h AS (
             UPDATE held_files
             SET state = 'ready', completed_at = $2, expires_at = $2 + $3,
                 last_activity_at = $2
             WHERE id = $1 AND state = 'uploading' AND last_activity_at > $4
               AND header_uploaded AND bit_count(uploaded_chunks) = chunk_count
             RETURNING *)
         SELECT {COLUMNS} FROM h {JOINS}"
    ))
    .bind(id.as_bytes().as_slice())
    .bind(d.now)
    .bind(ttl_secs)
    .bind(d.idle_cutoff())
    .fetch_optional(db)
    .await?;
    raw.map(decode).transpose()
}

/// `ready` → `delivered` while not past `expires_at`, keeping the receiver's receipt on
/// the tombstone. `true` when this call did it.
pub async fn deliver(db: &PgPool, id: &HoldId, now: i64, receipt: &[u8]) -> Result<bool, ApiErr> {
    let r = sqlx::query(
        "UPDATE held_files SET state = 'delivered', delivered_at = $2, ended_at = $2,
                receipt = $3
         WHERE id = $1 AND state = 'ready' AND expires_at > $2",
    )
    .bind(id.as_bytes().as_slice())
    .bind(now)
    .bind(receipt)
    .execute(db)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// `uploading` | `ready` → `cancelled`. `true` when this call did it.
pub async fn cancel(db: &PgPool, id: &HoldId, now: i64) -> Result<bool, ApiErr> {
    let r = sqlx::query(
        "UPDATE held_files SET state = 'cancelled', cancelled_at = $2, ended_at = $2
         WHERE id = $1 AND state IN ('uploading', 'ready')",
    )
    .bind(id.as_bytes().as_slice())
    .bind(now)
    .execute(db)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Records that every object of a terminal hold is deleted.
pub async fn mark_objects_deleted(db: &PgPool, id: &HoldId, now: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE held_files SET objects_deleted_at = $2
         WHERE id = $1 AND ended_at IS NOT NULL AND objects_deleted_at IS NULL",
    )
    .bind(id.as_bytes().as_slice())
    .bind(now)
    .execute(db)
    .await?;
    Ok(())
}

// --- sweeper (holds::sweep) ---

/// A hold that just ended, and who to tell.
#[derive(Debug, Clone, Copy)]
pub struct Ended {
    /// Id.
    pub id: HoldId,
    /// `devices.id` of the sender.
    pub sender_device: i64,
}

fn ended_rows(rows: Vec<(Vec<u8>, i64)>) -> Vec<Ended> {
    rows.into_iter()
        .filter_map(|(id, sender_device)| {
            HoldId::from_slice(&id)
                .ok()
                .map(|id| Ended { id, sender_device })
        })
        .collect()
}

/// Ready holds past `expires_at` → `expired`. Returns the ones this call changed.
pub async fn expire_ready(db: &PgPool, now: i64) -> Result<Vec<Ended>, sqlx::Error> {
    let rows = sqlx::query_as(
        "UPDATE held_files SET state = 'expired', ended_at = $1
         WHERE state = 'ready' AND expires_at <= $1
         RETURNING id, sender_device",
    )
    .bind(now)
    .fetch_all(db)
    .await?;
    Ok(ended_rows(rows))
}

/// Uploads idle since the cutoff → `expired`. Returns the ones this call changed.
pub async fn expire_idle(db: &PgPool, d: Deadlines) -> Result<Vec<Ended>, sqlx::Error> {
    let rows = sqlx::query_as(
        "UPDATE held_files SET state = 'expired', ended_at = $1
         WHERE state = 'uploading' AND last_activity_at <= $2
         RETURNING id, sender_device",
    )
    .bind(d.now)
    .bind(d.idle_cutoff())
    .fetch_all(db)
    .await?;
    Ok(ended_rows(rows))
}

/// Open holds of released devices (either side) → `cancelled`. Returns how many.
pub async fn cancel_released(db: &PgPool, now: i64) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE held_files h SET state = 'cancelled', cancelled_at = $1, ended_at = $1
         WHERE h.state IN ('uploading', 'ready') AND EXISTS (
             SELECT 1 FROM devices d
             WHERE d.id IN (h.sender_device, h.receiver_device) AND d.released_at IS NOT NULL)",
    )
    .bind(now)
    .execute(db)
    .await?;
    Ok(r.rows_affected())
}

/// Terminal holds whose objects are not yet confirmed deleted (oldest first).
pub async fn objects_pending(db: &PgPool, limit: i64) -> Result<Vec<HoldId>, sqlx::Error> {
    let rows: Vec<(Vec<u8>,)> = sqlx::query_as(
        "SELECT id FROM held_files
         WHERE ended_at IS NOT NULL AND objects_deleted_at IS NULL
         ORDER BY ended_at LIMIT $1",
    )
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id,)| HoldId::from_slice(&id).ok())
        .collect())
}

/// Tombstones to delete: objects gone and either ended before `ended_before` or
/// belonging to a released device.
pub async fn purgeable(
    db: &PgPool,
    ended_before: i64,
    limit: i64,
) -> Result<Vec<HoldId>, sqlx::Error> {
    let rows: Vec<(Vec<u8>,)> = sqlx::query_as(
        "SELECT h.id FROM held_files h
         WHERE h.ended_at IS NOT NULL AND h.objects_deleted_at IS NOT NULL
           AND (h.ended_at < $1 OR EXISTS (
               SELECT 1 FROM devices d
               WHERE d.id IN (h.sender_device, h.receiver_device)
                 AND d.released_at IS NOT NULL))
         ORDER BY h.ended_at LIMIT $2",
    )
    .bind(ended_before)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id,)| HoldId::from_slice(&id).ok())
        .collect())
}

/// Deletes tombstone rows (only terminal rows whose objects are gone).
pub async fn delete_tombstones(db: &PgPool, ids: &[HoldId]) -> Result<u64, sqlx::Error> {
    let raw: Vec<Vec<u8>> = ids.iter().map(|i| i.as_bytes().to_vec()).collect();
    let r = sqlx::query(
        "DELETE FROM held_files
         WHERE id = ANY($1) AND ended_at IS NOT NULL AND objects_deleted_at IS NOT NULL",
    )
    .bind(&raw)
    .execute(db)
    .await?;
    Ok(r.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_uses_get_bit_numbering() {
        // Bits 0, 1, 2 and 9 set: byte 0 = 0b0000_0111, byte 1 = 0b0000_0010.
        let bits = [0b0000_0111u8, 0b0000_0010];
        assert!(bit_is_set(&bits, 0) && bit_is_set(&bits, 2) && bit_is_set(&bits, 9));
        assert!(!bit_is_set(&bits, 3) && !bit_is_set(&bits, 8) && !bit_is_set(&bits, 99));
        let set = bitmap_to_set(&bits, 12);
        assert_eq!(set.ranges(), &[0..3, 9..10]);
        assert_eq!(
            bitmap_to_set(&[0xff, 0x0f], 12).ranges(),
            std::slice::from_ref(&(0..12))
        );
        assert!(bitmap_to_set(&[], 0).is_empty());
    }
}
