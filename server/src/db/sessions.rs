//! `sessions`: bearer sessions, stored as SHA-256 of the token.

use sqlx::PgPool;
use synk_proto::identity::DeviceKey;

use crate::error::ApiErr;

/// The device behind a live session.
#[derive(Debug, Clone)]
pub struct SessionDevice {
    /// `devices.id`.
    pub device_id: i64,
    /// Its device key.
    pub device_key: DeviceKey,
}

/// Stores a session.
pub async fn insert(
    db: &PgPool,
    token_hash: &[u8; 32],
    device_id: i64,
    now: i64,
    expires_at: i64,
) -> Result<(), ApiErr> {
    sqlx::query(
        "INSERT INTO sessions (token_hash, device_id, created_at, expires_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(token_hash.as_slice())
    .bind(device_id)
    .bind(now)
    .bind(expires_at)
    .execute(db)
    .await?;
    Ok(())
}

/// The device for an unexpired session of an active device.
pub async fn lookup(
    db: &PgPool,
    token_hash: &[u8; 32],
    now: i64,
) -> Result<Option<SessionDevice>, ApiErr> {
    let row: Option<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT d.id, d.device_key FROM sessions s JOIN devices d ON d.id = s.device_id
         WHERE s.token_hash = $1 AND s.expires_at > $2 AND d.released_at IS NULL",
    )
    .bind(token_hash.as_slice())
    .bind(now)
    .fetch_optional(db)
    .await?;
    row.map(|(device_id, key)| {
        let device_key = DeviceKey::from_slice(&key).map_err(|_| {
            tracing::error!("stored device key has the wrong length");
            ApiErr::internal()
        })?;
        Ok(SessionDevice {
            device_id,
            device_key,
        })
    })
    .transpose()
}

/// Deletes sessions that expired at or before `now`. Returns the count.
pub async fn delete_expired(db: &PgPool, now: i64) -> Result<u64, sqlx::Error> {
    let r = sqlx::query("DELETE FROM sessions WHERE expires_at <= $1")
        .bind(now)
        .execute(db)
        .await?;
    Ok(r.rows_affected())
}
