//! `GET /v1/me` (PROTOCOL §8.2 "Account approval"): the caller's username and account
//! status. Open to accounts of every status, so a pending device can show where it
//! stands.

use axum::extract::State;
use synk_proto::api::MeResponse;

use crate::auth::AnyStatus;
use crate::db;
use crate::error::{ApiErr, ApiJson};
use crate::state::AppState;

/// `GET /v1/me`.
pub(super) async fn get(
    State(state): State<AppState>,
    AnyStatus(authed): AnyStatus,
) -> Result<ApiJson<MeResponse>, ApiErr> {
    state.limiter.check(
        "me_device",
        state.config.rate_limits.me_device,
        &authed.device_id.to_be_bytes(),
    )?;
    let (username, status) = db::devices::account_of(&state.db, authed.device_id)
        .await?
        .ok_or_else(|| ApiErr::unauthorized("session expired or unknown"))?;
    Ok(ApiJson(MeResponse { username, status }))
}
