//! Certificate rotation (PROTOCOL §3.3): new transport and/or hold key, same device
//! key, generation + 1, proven by the device key.

use axum::extract::State;
use axum::http::StatusCode;
use synk_proto::api::{ChallengeResponse, RotateCertRequest};
use synk_proto::verify::verify_rotation;

use crate::auth::Authed;
use crate::db::challenges::{self, Purpose, Subject};
use crate::db::devices::{self, RotateOutcome};
use crate::error::{ApiErr, ApiJson};
use crate::state::AppState;

/// `POST /v1/certs/challenge` (empty body). Bound to the caller's session.
pub(super) async fn challenge(
    State(state): State<AppState>,
    authed: Authed,
) -> Result<ApiJson<ChallengeResponse>, ApiErr> {
    state.limiter.check(
        "certs_device",
        state.config.rate_limits.certs_device,
        &authed.device_id.to_be_bytes(),
    )?;
    let res = challenges::create(
        &state.db,
        Purpose::Rotate,
        Subject::rotate(&authed.session_hash),
        state.now(),
        state.config.challenge_ttl_secs,
    )
    .await?;
    Ok(ApiJson(res))
}

/// `POST /v1/certs` → 204.
pub(super) async fn rotate(
    State(state): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<RotateCertRequest>,
) -> Result<StatusCode, ApiErr> {
    state.limiter.check(
        "certs_device",
        state.config.rate_limits.certs_device,
        &authed.device_id.to_be_bytes(),
    )?;
    let nonce = challenges::consume(
        &state.db,
        &req.challenge_id,
        Purpose::Rotate,
        Subject::rotate(&authed.session_hash),
        state.now(),
    )
    .await?;
    if req.cert.device_key != authed.device_key {
        return Err(ApiErr::bad_request(
            "the certificate must be signed by this device's key",
        ));
    }
    verify_rotation(&nonce, &req.cert, &req.proof).map_err(|e| {
        tracing::info!(reason = %e, "rotation proof rejected");
        ApiErr::unauthorized(e.to_string())
    })?;
    match devices::rotate(&state.db, authed.device_id, &req.cert, &authed.session_hash).await? {
        RotateOutcome::Done { sessions_revoked } => {
            tracing::info!(
                device_id = authed.device_id,
                generation = req.cert.generation,
                sessions_revoked,
                "certificate rotated"
            );
            // Task 8: ContactCertRotated to connected contacts; the old key's address
            // and relay connections are dropped.
            crate::events::cert_rotated(&state, authed.device_id, &req.cert).await;
            // Security review L5: the other sessions were deleted with the rotation;
            // their event connections end now (the bus does not know which connection
            // belongs to which session, so every one of the device's closes with
            // `SESSION_ENDED`: the caller's own client logs in again and reconnects).
            if sessions_revoked > 0 {
                state
                    .events
                    .close_device(authed.device_id, crate::events::CloseReason::SessionEnded);
            }
            Ok(StatusCode::NO_CONTENT)
        }
        RotateOutcome::StaleGeneration => Err(ApiErr::conflict(
            "certificate generation must be the current generation + 1",
        )),
        RotateOutcome::Taken(taken) => Err(taken.into_api()),
    }
}
