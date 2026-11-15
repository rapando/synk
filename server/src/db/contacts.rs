//! `contact_edges`: one-way adds, and the mutual-connection rule (SPEC §5 "Contacts").
//!
//! Two devices are **connected** when each has an edge to the other, both edges are
//! bound to the other device, and both devices are active (not released). A one-sided
//! edge is the adder's waiting entry; the other side sees nothing of it.
//!
//! Every write that can connect or disconnect a pair takes a transaction-scoped advisory
//! lock on the pair of usernames ([`lock_pair`]), so concurrent mutual adds, invite
//! accepts, and removes between the same two people are serialised and cannot both miss
//! each other.
//!
//! Internal query API for other server areas (presence in task 8, holds in task 9):
//! [`are_connected`] and [`connected_contacts_of`].

use sqlx::{PgConnection, PgPool};
use synk_proto::api::{Contact, ContactList, WaitingAdd};
use synk_proto::identity::DeviceKey;
use synk_proto::username::Username;

use super::devices::{decode_cert, decode_username};
use crate::crypto;
use crate::error::ApiErr;

/// A connected contact with its row id, for server-internal use.
#[derive(Debug, Clone)]
pub struct ConnectedContact {
    /// `devices.id` of the contact.
    pub device_id: i64,
    /// What the API returns for it.
    pub contact: Contact,
    /// Its account is approved (a disabled contact stays connected but is invisible in
    /// presence).
    pub approved: bool,
}

/// Result of [`add`].
#[derive(Debug, Clone)]
pub enum AddOutcome {
    /// The caller's edge exists; the other side has not added back (or does not exist).
    Waiting,
    /// The pair is connected (now or already).
    Connected(Box<ConnectedContact>),
}

/// Result of [`remove`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveOutcome {
    /// The caller had no edge to that username.
    Nothing,
    /// A waiting add was withdrawn.
    Withdrawn,
    /// A connected pair was removed (both edges); holds the other `devices.id`.
    Disconnected(i64),
}

/// True when devices `a` and `b` are connected. Released devices are never connected.
pub async fn are_connected(db: &PgPool, a: i64, b: i64) -> Result<bool, ApiErr> {
    let mut conn = db.acquire().await?;
    Ok(connected_rows(&mut conn, a, Some(b))
        .await?
        .into_iter()
        .next()
        .is_some())
}

/// Every connected contact of `device`, by username. Empty for a released device.
pub async fn connected_contacts_of(
    db: &PgPool,
    device: i64,
) -> Result<Vec<ConnectedContact>, ApiErr> {
    let mut conn = db.acquire().await?;
    connected_rows(&mut conn, device, None).await
}

/// `devices.id` of `me`'s connected contact whose device key is `key`, or `None` when
/// there is none: unknown key, released or not approved device, one-sided add, or a
/// stranger all look the same. One indexed query either way (presence lookups must not reveal more).
pub async fn connected_contact_by_key(
    db: &PgPool,
    me: i64,
    key: &DeviceKey,
) -> Result<Option<i64>, ApiErr> {
    Ok(sqlx::query_scalar(
        "SELECT d.id FROM devices d
         JOIN contact_edges e ON e.from_device = $1 AND e.to_device = d.id
         JOIN contact_edges r ON r.from_device = d.id AND r.to_device = $1
         JOIN devices m ON m.id = $1 AND m.released_at IS NULL
         WHERE d.device_key = $2 AND d.released_at IS NULL AND d.status = 'approved'",
    )
    .bind(me)
    .bind(key.as_bytes().as_slice())
    .fetch_optional(db)
    .await?)
}

/// The caller's connected contacts and their own waiting adds (username only).
pub async fn list(db: &PgPool, me: i64) -> Result<ContactList, ApiErr> {
    let mut conn = db.acquire().await?;
    let contacts = connected_rows(&mut conn, me, None)
        .await?
        .into_iter()
        .map(|c| c.contact)
        .collect();
    // Waiting: the caller's edges that do not have an active, bound reverse edge.
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT e.to_username, e.created_at FROM contact_edges e
         WHERE e.from_device = $1 AND NOT EXISTS (
             SELECT 1 FROM contact_edges r
             JOIN devices d ON d.id = r.from_device AND d.released_at IS NULL
             WHERE e.to_device IS NOT NULL
               AND r.from_device = e.to_device AND r.to_device = e.from_device)
         ORDER BY e.created_at, e.to_username",
    )
    .bind(me)
    .fetch_all(&mut *conn)
    .await?;
    let waiting = rows
        .into_iter()
        .map(|(name, since)| {
            Ok(WaitingAdd {
                username: decode_username(name)?,
                since,
            })
        })
        .collect::<Result<_, ApiErr>>()?;
    Ok(ContactList { contacts, waiting })
}

/// Adds `target` for device `me`. Does the same database work whether or not the
/// username exists, so the waiting answer and its timing do not reveal it. A username
/// whose account is not approved counts as not existing: the edge stays unbound and is
/// bound later, when either side adds again after the approval. The caller
/// rejects self-adds before calling.
pub async fn add(
    db: &PgPool,
    me: i64,
    my_name: &Username,
    target: &Username,
    now: i64,
) -> Result<AddOutcome, ApiErr> {
    let mut tx = db.begin().await?;
    lock_pair(&mut tx, my_name, target).await?;
    let target_id: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM devices
             WHERE username = $1 AND released_at IS NULL AND status = 'approved'",
    )
    .bind(target.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    // The caller's edge; idempotent. A previously unbound edge is bound once the
    // username has an owner.
    sqlx::query(
        "INSERT INTO contact_edges (from_device, to_username, to_device, created_at)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (from_device, to_username)
         DO UPDATE SET to_device = COALESCE(contact_edges.to_device, EXCLUDED.to_device)",
    )
    .bind(me)
    .bind(target.as_str())
    .bind(target_id)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    // The reverse edge, if the target added the caller's username (bound or not yet).
    // With no target this matches nothing but still runs.
    let reverse: Option<i64> = sqlx::query_scalar(
        "UPDATE contact_edges SET to_device = $2
         WHERE from_device = $1 AND to_username = $3
           AND (to_device IS NULL OR to_device = $2)
         RETURNING from_device",
    )
    .bind(target_id)
    .bind(me)
    .bind(my_name.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    let outcome = match (reverse, target_id) {
        (Some(_), Some(other)) => match connected_rows(&mut tx, me, Some(other)).await?.pop() {
            Some(c) => AddOutcome::Connected(Box::new(c)),
            None => AddOutcome::Waiting,
        },
        _ => AddOutcome::Waiting,
    };
    tx.commit().await?;
    Ok(outcome)
}

/// Removes the caller's edge to `target`. If the pair was connected, the other side's
/// edge is deleted too, so both lose the contact.
pub async fn remove(
    db: &PgPool,
    me: i64,
    my_name: &Username,
    target: &Username,
) -> Result<RemoveOutcome, ApiErr> {
    let mut tx = db.begin().await?;
    lock_pair(&mut tx, my_name, target).await?;
    let mine: Option<Option<i64>> = sqlx::query_scalar(
        "DELETE FROM contact_edges WHERE from_device = $1 AND to_username = $2
         RETURNING to_device",
    )
    .bind(me)
    .bind(target.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    let outcome = match mine {
        None => RemoveOutcome::Nothing,
        Some(None) => RemoveOutcome::Withdrawn,
        Some(Some(other)) => {
            let r = sqlx::query(
                "DELETE FROM contact_edges
                 WHERE from_device = $1
                   AND (to_device = $2 OR (to_device IS NULL AND to_username = $3))",
            )
            .bind(other)
            .bind(me)
            .bind(my_name.as_str())
            .execute(&mut *tx)
            .await?;
            if r.rows_affected() > 0 {
                RemoveOutcome::Disconnected(other)
            } else {
                RemoveOutcome::Withdrawn
            }
        }
    };
    tx.commit().await?;
    Ok(outcome)
}

/// Inside a transaction that holds [`lock_pair`]: makes `a` and `b` connected by
/// creating or binding both edges. Existing edges keep their `created_at`.
pub(crate) async fn connect_pair(
    conn: &mut PgConnection,
    a: (i64, &Username),
    b: (i64, &Username),
    now: i64,
) -> Result<(), ApiErr> {
    for ((from, _), (to, to_name)) in [(a, b), (b, a)] {
        sqlx::query(
            "INSERT INTO contact_edges (from_device, to_username, to_device, created_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (from_device, to_username) DO UPDATE SET to_device = EXCLUDED.to_device",
        )
        .bind(from)
        .bind(to_name.as_str())
        .bind(to)
        .bind(now)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Connected contacts of `me` (all, or only `other`), by username.
pub(crate) async fn connected_rows(
    conn: &mut PgConnection,
    me: i64,
    other: Option<i64>,
) -> Result<Vec<ConnectedContact>, ApiErr> {
    /// `devices.id`, username, device key, cert (CBOR), since.
    type Raw = (i64, String, Vec<u8>, Vec<u8>, i64, bool);
    let rows: Vec<Raw> = sqlx::query_as(
        "SELECT d.id, d.username, d.device_key, d.cert, GREATEST(e.created_at, r.created_at),
                d.status = 'approved'
         FROM contact_edges e
         JOIN contact_edges r ON r.from_device = e.to_device AND r.to_device = e.from_device
         JOIN devices d ON d.id = e.to_device AND d.released_at IS NULL
         JOIN devices m ON m.id = e.from_device AND m.released_at IS NULL
         WHERE e.from_device = $1 AND ($2::BIGINT IS NULL OR e.to_device = $2)
         ORDER BY d.username",
    )
    .bind(me)
    .bind(other)
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter()
        .map(|(device_id, name, key, cert, since, approved)| {
            Ok(ConnectedContact {
                device_id,
                contact: Contact {
                    username: decode_username(name)?,
                    device_key: DeviceKey::from_slice(&key).map_err(|_| {
                        tracing::error!("stored device key has the wrong length");
                        ApiErr::internal()
                    })?,
                    cert: decode_cert(&cert)?,
                    since,
                },
                approved,
            })
        })
        .collect()
}

/// The username of active device `id`, or `None` if it was released.
pub async fn active_username(db: &PgPool, id: i64) -> Result<Option<Username>, ApiErr> {
    let name: Option<String> =
        sqlx::query_scalar("SELECT username FROM devices WHERE id = $1 AND released_at IS NULL")
            .bind(id)
            .fetch_optional(db)
            .await?;
    name.map(decode_username).transpose()
}

/// Transaction-scoped advisory lock on an unordered pair of usernames. Keyed by name,
/// not by row id, so it works the same whether or not a username is registered.
pub(crate) async fn lock_pair(
    conn: &mut PgConnection,
    a: &Username,
    b: &Username,
) -> Result<(), ApiErr> {
    let (lo, hi) = if a.as_str() <= b.as_str() {
        (a, b)
    } else {
        (b, a)
    };
    let digest = crypto::sha256(&[
        b"synk/contact-pair\0",
        lo.as_str().as_bytes(),
        b"\0",
        hi.as_str().as_bytes(),
    ]);
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(first))
        .execute(&mut *conn)
        .await?;
    Ok(())
}
