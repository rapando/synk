//! `challenges`: single-use nonces bound to a purpose and a subject.

use sqlx::PgPool;
use synk_proto::api::ChallengeResponse;
use synk_proto::identity::{DeviceKey, TransportKey};
use synk_proto::ids::{ChallengeId, Nonce};
use synk_proto::username::Username;

use crate::crypto;
use crate::error::ApiErr;

/// What a challenge may be used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// `POST /v1/register`.
    Register,
    /// `POST /v1/login`.
    Login,
    /// `POST /v1/certs`.
    Rotate,
    /// `POST /v1/recover`.
    Recover,
}

impl Purpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::Register => "register",
            Self::Login => "login",
            Self::Rotate => "rotate",
            Self::Recover => "recover",
        }
    }
}

/// SHA-256 digest of what a challenge is bound to, with a per-purpose prefix.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Subject([u8; 32]);

impl std::fmt::Debug for Subject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Subject(..)")
    }
}

impl Subject {
    /// Registration: the username and the device key that will own it.
    pub fn register(username: &Username, device_key: &DeviceKey) -> Self {
        let name = username.as_str().as_bytes();
        let len = [u8::try_from(name.len()).unwrap_or(u8::MAX)];
        Self(crypto::sha256(&[
            b"register\0",
            device_key.as_bytes(),
            &len,
            name,
        ]))
    }

    /// Recovery: the username and the new device key that will own it (its own prefix,
    /// so a registration challenge never fits a recovery).
    pub fn recover(username: &Username, device_key: &DeviceKey) -> Self {
        let name = username.as_str().as_bytes();
        let len = [u8::try_from(name.len()).unwrap_or(u8::MAX)];
        Self(crypto::sha256(&[
            b"recover\0",
            device_key.as_bytes(),
            &len,
            name,
        ]))
    }

    /// Login: the transport key.
    pub fn login(transport_key: &TransportKey) -> Self {
        Self(crypto::sha256(&[b"login\0", transport_key.as_bytes()]))
    }

    /// Rotation: the session (by its token hash).
    pub fn rotate(session_hash: &[u8; 32]) -> Self {
        Self(crypto::sha256(&[b"rotate\0", session_hash]))
    }
}

/// Creates a challenge valid for `ttl_secs` from `now`.
pub async fn create(
    db: &PgPool,
    purpose: Purpose,
    subject: Subject,
    now: i64,
    ttl_secs: i64,
) -> Result<ChallengeResponse, ApiErr> {
    let id = ChallengeId(crypto::random().map_err(internal)?);
    let nonce = Nonce(crypto::random().map_err(internal)?);
    let expires_at = now + ttl_secs;
    sqlx::query(
        "INSERT INTO challenges (id, nonce, purpose, subject, created_at, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id.as_bytes().as_slice())
    .bind(nonce.as_bytes().as_slice())
    .bind(purpose.as_str())
    .bind(subject.0.as_slice())
    .bind(now)
    .bind(expires_at)
    .execute(db)
    .await?;
    Ok(ChallengeResponse {
        challenge_id: id,
        nonce,
        expires_at,
    })
}

/// Marks the challenge used and returns its nonce. Atomic: of two concurrent uses, one
/// wins. A challenge that is unknown, already used, for another purpose, or bound to
/// another subject is `unauthorized` (a wrong purpose or subject does not consume it);
/// one used after `expires_at` is consumed and `expired`.
pub async fn consume(
    db: &PgPool,
    id: &ChallengeId,
    purpose: Purpose,
    subject: Subject,
    now: i64,
) -> Result<Nonce, ApiErr> {
    let row: Option<(Vec<u8>, i64)> = sqlx::query_as(
        "UPDATE challenges SET used_at = $4
         WHERE id = $1 AND purpose = $2 AND subject = $3 AND used_at IS NULL
         RETURNING nonce, expires_at",
    )
    .bind(id.as_bytes().as_slice())
    .bind(purpose.as_str())
    .bind(subject.0.as_slice())
    .bind(now)
    .fetch_optional(db)
    .await?;
    let Some((nonce, expires_at)) = row else {
        return Err(ApiErr::unauthorized("unknown or used challenge"));
    };
    if now > expires_at {
        return Err(ApiErr::expired("challenge expired"));
    }
    Nonce::from_slice(&nonce).map_err(|_| {
        tracing::error!("stored nonce has the wrong length");
        ApiErr::internal()
    })
}

/// Deletes challenges that expired before `before`. Returns the count.
pub async fn delete_expired(db: &PgPool, before: i64) -> Result<u64, sqlx::Error> {
    let r = sqlx::query("DELETE FROM challenges WHERE expires_at < $1")
        .bind(before)
        .execute(db)
        .await?;
    Ok(r.rows_affected())
}

fn internal(e: anyhow::Error) -> ApiErr {
    tracing::error!(error = %e, "challenge generation failed");
    ApiErr::internal()
}
