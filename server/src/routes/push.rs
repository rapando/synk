//! Push tokens (PROTOCOL §8.2 "Push", task 18): `PUT /v1/push-token` stores or replaces
//! the caller's token, `DELETE /v1/push-token` removes it. The token is a secret: it
//! travels only in the body and is never logged.

use axum::extract::State;
use axum::http::StatusCode;
use synk_proto::api::PushTokenRequest;

use crate::auth::{AnyStatus, Authed};
use crate::db;
use crate::error::{ApiErr, ApiJson};
use crate::state::AppState;

/// Longest token accepted (FCM tokens are about 150–200 bytes).
pub const MAX_TOKEN_LEN: usize = 4096;

fn limit(state: &AppState, authed: &Authed) -> Result<(), ApiErr> {
    state.limiter.check(
        "push_token_device",
        state.config.rate_limits.push_token_device,
        &authed.device_id.to_be_bytes(),
    )
}

/// `PUT /v1/push-token` → 204.
pub(super) async fn put(
    State(state): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<PushTokenRequest>,
) -> Result<StatusCode, ApiErr> {
    limit(&state, &authed)?;
    let ok = !req.token.is_empty()
        && req.token.len() <= MAX_TOKEN_LEN
        && req.token.chars().all(|c| c.is_ascii_graphic());
    if !ok {
        return Err(ApiErr::bad_request(
            "token must be 1 to 4096 printable ASCII characters",
        ));
    }
    db::push_tokens::upsert(
        &state.db,
        authed.device_id,
        req.platform,
        &req.token,
        state.now(),
    )
    .await?;
    tracing::debug!(device_id = authed.device_id, "push token stored");
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /v1/push-token` → 204 (idempotent; no body). Open to accounts of every
/// status, so a device that is not approved can still stop being woken.
pub(super) async fn delete(
    State(state): State<AppState>,
    AnyStatus(authed): AnyStatus,
) -> Result<StatusCode, ApiErr> {
    limit(&state, &authed)?;
    db::push_tokens::delete(&state.db, authed.device_id).await?;
    tracing::debug!(device_id = authed.device_id, "push token removed");
    Ok(StatusCode::NO_CONTENT)
}
