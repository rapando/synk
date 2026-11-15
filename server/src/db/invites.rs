//! `invites`: single-use bearer invites, stored as SHA-256 of the token (SPEC §5).
//!
//! Accepting connects both sides and marks the invite used in one transaction; the
//! invite row is locked (`FOR UPDATE`), so of two concurrent accepts exactly one wins.

use sqlx::{PgConnection, PgPool};
use synk_proto::api::{InvitePreview, InviteSummary};
use synk_proto::identity::DeviceKey;
use synk_proto::ids::{InviteId, InviteToken};
use synk_proto::username::Username;

use super::contacts::{self, ConnectedContact};
use super::devices::{decode_cert, decode_username};
use crate::crypto;
use crate::error::ApiErr;

/// SHA-256 of an invite token: the only form that is stored or compared.
pub fn token_hash(token: &InviteToken) -> [u8; 32] {
    crypto::sha256(&[b"synk/invite-token\0", token.as_bytes()])
}

/// Why an invite cannot be previewed or accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteRefusal {
    /// Unknown token, cancelled invite, or released or not approved owner.
    NotFound,
    /// Already accepted (by someone else, or by the caller who is no longer connected).
    Used,
    /// Past `expires_at`.
    Expired,
    /// The caller owns it.
    Own,
}

impl InviteRefusal {
    /// The API error for this refusal.
    pub fn into_api(self) -> ApiErr {
        match self {
            Self::NotFound => ApiErr::not_found(),
            Self::Used => ApiErr::conflict("invite already used"),
            Self::Expired => ApiErr::expired("invite expired"),
            Self::Own => ApiErr::bad_request("you cannot accept your own invite"),
        }
    }
}

/// Result of a successful [`accept`].
#[derive(Debug, Clone)]
pub enum Accepted {
    /// The invite was consumed and the pair connected.
    Connected(ConnectedContact),
    /// The pair was already connected; the invite was left untouched.
    AlreadyConnected(ConnectedContact),
}

/// Result of [`cancel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    /// Cancelled now, or already cancelled.
    Cancelled,
    /// Not the caller's invite, or unknown.
    NotFound,
    /// Already accepted; cannot be cancelled.
    Used,
}

/// Stores a new invite.
pub async fn insert(
    db: &PgPool,
    id: &InviteId,
    hash: &[u8; 32],
    owner: i64,
    now: i64,
    expires_at: i64,
) -> Result<(), ApiErr> {
    sqlx::query(
        "INSERT INTO invites (id, token_hash, owner_device, created_at, expires_at)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id.as_bytes().as_slice())
    .bind(hash.as_slice())
    .bind(owner)
    .bind(now)
    .bind(expires_at)
    .execute(db)
    .await?;
    Ok(())
}

/// The owner's open invites: unused, not cancelled, unexpired. Newest first.
pub async fn list_open(db: &PgPool, owner: i64, now: i64) -> Result<Vec<InviteSummary>, ApiErr> {
    let rows: Vec<(Vec<u8>, i64, i64)> = sqlx::query_as(
        "SELECT id, created_at, expires_at FROM invites
         WHERE owner_device = $1 AND used_at IS NULL AND cancelled_at IS NULL
           AND expires_at > $2
         ORDER BY created_at DESC, id",
    )
    .bind(owner)
    .bind(now)
    .fetch_all(db)
    .await?;
    rows.into_iter()
        .map(|(id, created_at, expires_at)| {
            Ok(InviteSummary {
                invite_id: InviteId::from_slice(&id).map_err(|_| {
                    tracing::error!("stored invite id has the wrong length");
                    ApiErr::internal()
                })?,
                created_at,
                expires_at,
            })
        })
        .collect()
}

/// Cancels invite `id` if `owner` owns it and it is unused. Idempotent.
pub async fn cancel(
    db: &PgPool,
    id: &InviteId,
    owner: i64,
    now: i64,
) -> Result<CancelOutcome, ApiErr> {
    let row: Option<(Option<i64>,)> = sqlx::query_as(
        "UPDATE invites
         SET cancelled_at = CASE WHEN used_at IS NULL THEN COALESCE(cancelled_at, $3) END
         WHERE id = $1 AND owner_device = $2
         RETURNING used_at",
    )
    .bind(id.as_bytes().as_slice())
    .bind(owner)
    .bind(now)
    .fetch_optional(db)
    .await?;
    Ok(match row {
        None => CancelOutcome::NotFound,
        Some((Some(_),)) => CancelOutcome::Used,
        Some((None,)) => CancelOutcome::Cancelled,
    })
}

/// An invite row with its (active) owner.
struct Row {
    id: Vec<u8>,
    owner: i64,
    owner_name: Username,
    owner_key: Vec<u8>,
    owner_cert: Vec<u8>,
    expires_at: i64,
    used: bool,
    cancelled: bool,
}

async fn find(
    conn: &mut PgConnection,
    hash: &[u8; 32],
    for_update: bool,
) -> Result<Option<Row>, ApiErr> {
    type Raw = (
        Vec<u8>,
        i64,
        String,
        Vec<u8>,
        Vec<u8>,
        i64,
        Option<i64>,
        Option<i64>,
    );
    let sql = format!(
        "SELECT i.id, i.owner_device, d.username, d.device_key, d.cert, i.expires_at,
                i.used_at, i.cancelled_at
         FROM invites i JOIN devices d ON d.id = i.owner_device AND d.released_at IS NULL
           AND d.status = 'approved'
         WHERE i.token_hash = $1{}",
        if for_update { " FOR UPDATE OF i" } else { "" }
    );
    let row: Option<Raw> = sqlx::query_as(&sql)
        .bind(hash.as_slice())
        .fetch_optional(&mut *conn)
        .await?;
    row.map(
        |(id, owner, name, owner_key, owner_cert, expires_at, used_at, cancelled)| {
            Ok(Row {
                id,
                owner,
                owner_name: decode_username(name)?,
                owner_key,
                owner_cert,
                expires_at,
                used: used_at.is_some(),
                cancelled: cancelled.is_some(),
            })
        },
    )
    .transpose()
}

/// Who an open invite connects to. Consumes nothing.
pub async fn preview(
    db: &PgPool,
    hash: &[u8; 32],
    now: i64,
) -> Result<Result<InvitePreview, InviteRefusal>, ApiErr> {
    let mut conn = db.acquire().await?;
    let Some(row) = find(&mut conn, hash, false).await? else {
        return Ok(Err(InviteRefusal::NotFound));
    };
    if row.cancelled {
        return Ok(Err(InviteRefusal::NotFound));
    }
    if row.used {
        return Ok(Err(InviteRefusal::Used));
    }
    if now >= row.expires_at {
        return Ok(Err(InviteRefusal::Expired));
    }
    Ok(Ok(InvitePreview {
        username: row.owner_name,
        device_key: DeviceKey::from_slice(&row.owner_key).map_err(|_| {
            tracing::error!("stored device key has the wrong length");
            ApiErr::internal()
        })?,
        cert: decode_cert(&row.owner_cert)?,
    }))
}

/// Accepts the invite as device `me`: in one transaction, connects `me` and the owner
/// and marks the invite used. If the two are already connected, nothing is consumed.
pub async fn accept(
    db: &PgPool,
    hash: &[u8; 32],
    me: i64,
    my_name: &Username,
    now: i64,
) -> Result<Result<Accepted, InviteRefusal>, ApiErr> {
    let mut tx = db.begin().await?;
    let Some(row) = find(&mut tx, hash, true).await? else {
        return Ok(Err(InviteRefusal::NotFound));
    };
    if row.cancelled {
        return Ok(Err(InviteRefusal::NotFound));
    }
    if row.owner == me {
        return Ok(Err(InviteRefusal::Own));
    }
    contacts::lock_pair(&mut tx, my_name, &row.owner_name).await?;
    if let Some(c) = contacts::connected_rows(&mut tx, me, Some(row.owner))
        .await?
        .pop()
    {
        tx.commit().await?;
        return Ok(Ok(Accepted::AlreadyConnected(c)));
    }
    if row.used {
        // Also when the caller used it and has removed the contact since.
        return Ok(Err(InviteRefusal::Used));
    }
    if now >= row.expires_at {
        return Ok(Err(InviteRefusal::Expired));
    }
    contacts::connect_pair(&mut tx, (me, my_name), (row.owner, &row.owner_name), now).await?;
    sqlx::query("UPDATE invites SET used_by = $2, used_at = $3 WHERE id = $1")
        .bind(&row.id)
        .bind(me)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    let contact = contacts::connected_rows(&mut tx, me, Some(row.owner))
        .await?
        .pop()
        .ok_or_else(|| {
            tracing::error!("pair not connected after invite accept");
            ApiErr::internal()
        })?;
    tx.commit().await?;
    Ok(Ok(Accepted::Connected(contact)))
}

/// Deletes invites that expired before `before` (used, cancelled, or not). Returns the
/// count.
pub async fn delete_expired(db: &PgPool, before: i64) -> Result<u64, sqlx::Error> {
    let r = sqlx::query("DELETE FROM invites WHERE expires_at < $1")
        .bind(before)
        .execute(db)
        .await?;
    Ok(r.rows_affected())
}
