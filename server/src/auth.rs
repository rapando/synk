//! Sessions: issuing bearer tokens and the extractors authenticated endpoints take.
//!
//! [`Authed`] admits only an **approved** account; any other status (pending, rejected,
//! disabled) is refused with `403 not_approved` (PROTOCOL §8.2 "Account approval").
//! [`AnyStatus`] admits every status and is used only by `GET /v1/me`, certificate
//! rotation, the event stream, and `DELETE /v1/push-token`.

use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use synk_proto::FromBase64;
use synk_proto::api::AccountStatus;
use synk_proto::identity::DeviceKey;
use synk_proto::ids::SessionToken;

use crate::crypto;
use crate::db;
use crate::error::ApiErr;
use crate::state::AppState;

/// SHA-256 of a session token: the only form that is stored or compared.
pub fn token_hash(token: &SessionToken) -> [u8; 32] {
    crypto::sha256(&[token.as_bytes()])
}

/// Creates a session for `device_id`: a random 256-bit token, stored hashed, expiring
/// after the configured session lifetime. Returns the token and its expiry.
pub async fn issue_session(
    state: &AppState,
    device_id: i64,
) -> Result<(SessionToken, i64), ApiErr> {
    let token = SessionToken(crypto::random().map_err(|e| {
        tracing::error!(error = %e, "session token generation failed");
        ApiErr::internal()
    })?);
    let now = state.now();
    let expires_at = now + state.config.session_ttl_secs;
    db::sessions::insert(&state.db, &token_hash(&token), device_id, now, expires_at).await?;
    Ok((token, expires_at))
}

/// A request with a valid `Authorization: Bearer <session>` for an active device whose
/// account is approved.
#[derive(Debug, Clone)]
pub struct Authed {
    /// `devices.id`.
    pub device_id: i64,
    /// The device key behind the session.
    pub device_key: DeviceKey,
    /// Hash of the presented token (binds rotation challenges to the session).
    pub session_hash: [u8; 32],
    /// The account's status when the request arrived.
    pub status: AccountStatus,
}

/// A request with a valid session for an active device, whatever its account status.
#[derive(Debug, Clone)]
pub struct AnyStatus(pub Authed);

impl FromRequestParts<AppState> for AnyStatus {
    type Rejection = ApiErr;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiErr> {
        let token = bearer(parts).ok_or_else(|| ApiErr::unauthorized("session required"))?;
        let hash = token_hash(&token);
        let found = db::sessions::lookup(&state.db, &hash, state.now())
            .await?
            .ok_or_else(|| ApiErr::unauthorized("session expired or unknown"))?;
        Ok(Self(Authed {
            device_id: found.device_id,
            device_key: found.device_key,
            session_hash: hash,
            status: found.status,
        }))
    }
}

impl FromRequestParts<AppState> for Authed {
    type Rejection = ApiErr;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiErr> {
        let AnyStatus(authed) = AnyStatus::from_request_parts(parts, state).await?;
        if authed.status != AccountStatus::Approved {
            tracing::debug!(
                device_id = authed.device_id,
                "request from an account that is not approved"
            );
            return Err(ApiErr::not_approved());
        }
        Ok(authed)
    }
}

fn bearer(parts: &Parts) -> Option<SessionToken> {
    let value = parts.headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    SessionToken::from_base64(token.trim()).ok()
}
