//! Certificate rotation (PROTOCOL §3.3): new transport and/or hold key, same device
//! key, generation + 1, proven by the device key. Open to accounts of every status
//! (a pending device keeps its keys healthy while it waits).

use axum::extract::State;
use axum::http::StatusCode;
use synk_proto::api::{ChallengeResponse, RotateCertRequest};
use synk_proto::verify::verify_rotation;

use crate::auth::AnyStatus;
use crate::db::challenges::{self, Purpose, Subject};
use crate::db::devices::{self, RotateOutcome};
use crate::error::{ApiErr, ApiJson};
use crate::state::AppState;

/// `POST /v1/certs/challenge` (empty body). Bound to the caller's session.
pub(super) async fn challenge(
    State(state): State<AppState>,
    AnyStatus(authed): AnyStatus,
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
    AnyStatus(authed): AnyStatus,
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
    match devices::rotate(&state.db, authed.device_id, &req.cert).await? {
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
            // Security review L5 and F-3: every session of the device, the caller's
            // included, was deleted with the rotation; every event connection of the
            // device ends now with `SESSION_ENDED` (the client logs in again with the
            // new key and reconnects).
            state
                .events
                .close_device(authed.device_id, crate::events::CloseReason::SessionEnded);
            Ok(StatusCode::NO_CONTENT)
        }
        RotateOutcome::StaleGeneration => Err(ApiErr::conflict(
            "certificate generation must be the current generation + 1",
        )),
        RotateOutcome::Taken(taken) => Err(taken.into_api()),
    }
}
