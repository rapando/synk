//! `push_tokens`: one platform push token per device (task 18). The token is a secret:
//! it is stored because it is needed to send, and never logged.

use sqlx::PgPool;
use synk_proto::api::PushPlatform;

use crate::crypto;

/// A stored token.
#[derive(Clone)]
pub struct PushTokenRow {
    /// Platform.
    pub platform: PushPlatform,
    /// The token (secret).
    pub token: String,
}

impl std::fmt::Debug for PushTokenRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushTokenRow")
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

/// `'android_fcm'` etc.: the platform's JSON name.
pub fn platform_name(p: PushPlatform) -> String {
    match serde_json::to_value(p) {
        Ok(serde_json::Value::String(s)) => s,
        _ => String::new(),
    }
}

fn platform_from(name: &str) -> Option<PushPlatform> {
    serde_json::from_value(serde_json::Value::String(name.to_owned())).ok()
}

fn hash(token: &str) -> [u8; 32] {
    crypto::sha256(&[token.as_bytes()])
}

/// Stores `token` as `device`'s token, replacing its previous one. The same token held
/// by another device moves to this one.
pub async fn upsert(
    db: &PgPool,
    device: i64,
    platform: PushPlatform,
    token: &str,
    now: i64,
) -> Result<(), sqlx::Error> {
    let h = hash(token);
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM push_tokens WHERE token_hash = $1 AND device_id <> $2")
        .bind(h.as_slice())
        .bind(device)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO push_tokens (device_id, platform, token_hash, token, updated_at)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (device_id) DO UPDATE
         SET platform = EXCLUDED.platform, token_hash = EXCLUDED.token_hash,
             token = EXCLUDED.token, updated_at = EXCLUDED.updated_at",
    )
    .bind(device)
    .bind(platform_name(platform))
    .bind(h.as_slice())
    .bind(token)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// Removes `device`'s token (idempotent).
pub async fn delete(db: &PgPool, device: i64) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM push_tokens WHERE device_id = $1")
        .bind(device)
        .execute(db)
        .await?;
    Ok(())
}

/// Removes this exact token (the push service said it is no longer valid). A newer
/// token the device registered meanwhile is kept.
pub async fn delete_token(db: &PgPool, device: i64, token: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM push_tokens WHERE device_id = $1 AND token_hash = $2")
        .bind(device)
        .bind(hash(token).as_slice())
        .execute(db)
        .await?;
    Ok(())
}

/// `device`'s token, if it has one and the device is active.
pub async fn of_device(db: &PgPool, device: i64) -> Result<Option<PushTokenRow>, sqlx::Error> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT p.platform, p.token FROM push_tokens p
         JOIN devices d ON d.id = p.device_id AND d.released_at IS NULL
         WHERE p.device_id = $1",
    )
    .bind(device)
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|(platform, token)| {
        Some(PushTokenRow {
            platform: platform_from(&platform)?,
            token,
        })
    }))
}
