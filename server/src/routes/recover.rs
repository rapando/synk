//! Username recovery (PROTOCOL §3.3 "Recover username"): a device that lost its key
//! asks the administrator to give it its username. No session exists for the asker, so
//! every call is rate limited by IP; the claim token is the credential of status and
//! cancel. Approval is the administrator's, in the dashboard (`admin`).

use axum::extract::State;
use axum::http::StatusCode;
use synk_proto::api::{
    ChallengeResponse, RecoverClaim, RecoverRequest, RecoverResponse, RecoverStatusResponse,
    RegisterChallengeRequest,
};
use synk_proto::ids::{RecoveryId, RecoveryToken};
use synk_proto::verify::verify_registration;

use crate::client_ip::ClientIp;
use crate::crypto;
use crate::db::challenges::{self, Purpose, Subject};
use crate::db::devices::DeviceMeta;
use crate::db::recovery::{self, CreateOutcome, NewRequest};
use crate::error::{ApiErr, ApiJson};
use crate::state::AppState;

fn rng_failed(e: anyhow::Error) -> ApiErr {
    tracing::error!(error = %e, "recovery id generation failed");
    ApiErr::internal()
}

/// `POST /v1/recover/challenge`.
pub(super) async fn challenge(
    State(state): State<AppState>,
    ip: ClientIp,
    ApiJson(req): ApiJson<RegisterChallengeRequest>,
) -> Result<ApiJson<ChallengeResponse>, ApiErr> {
    state.limiter.check(
        "recover_challenge_ip",
        state.config.rate_limits.recover_challenge_ip,
        &ip.key(),
    )?;
    // A free username is not recoverable: the app registers it instead.
    if !recovery::has_owner(&state.db, &req.username).await? {
        return Err(ApiErr::not_found());
    }
    let res = challenges::create(
        &state.db,
        Purpose::Recover,
        Subject::recover(&req.username, &req.device_key),
        state.now(),
        state.config.challenge_ttl_secs,
    )
    .await?;
    tracing::debug!(username = %req.username, "recovery challenge issued");
    Ok(ApiJson(res))
}

/// `POST /v1/recover`.
pub(super) async fn recover(
    State(state): State<AppState>,
    ip: ClientIp,
    ApiJson(req): ApiJson<RecoverRequest>,
) -> Result<ApiJson<RecoverResponse>, ApiErr> {
    state
        .limiter
        .check("recover_ip", state.config.rate_limits.recover_ip, &ip.key())?;
    let now = state.now();
    // Checked before the challenge is consumed, so a client can fix and retry.
    let meta = DeviceMeta::from_wire(&req.device)?;
    let nonce = challenges::consume(
        &state.db,
        &req.challenge_id,
        Purpose::Recover,
        Subject::recover(&req.username, &req.cert.device_key),
        now,
    )
    .await?;
    if req.cert.generation != 1 {
        return Err(ApiErr::bad_request(
            "the first certificate must have generation 1",
        ));
    }
    verify_registration(&nonce, &req.username, &req.cert, &req.proof).map_err(|e| {
        tracing::info!(reason = %e, "recovery proof rejected");
        ApiErr::unauthorized(e.to_string())
    })?;
    let id = RecoveryId(crypto::random().map_err(rng_failed)?);
    let token = RecoveryToken(crypto::random().map_err(rng_failed)?);
    let expires_at = now + state.config.recovery_ttl_days * 86_400;
    let outcome = recovery::create(
        &state.db,
        &NewRequest {
            id: &id,
            token_hash: recovery::token_hash(&token),
            username: &req.username,
            cert: &req.cert,
            meta: &meta,
            now,
            expires_at,
            max_open: state.config.recovery_max_open_per_username,
        },
    )
    .await?;
    match outcome {
        CreateOutcome::Created => {}
        CreateOutcome::NoOwner => return Err(ApiErr::not_found()),
        CreateOutcome::KeyInUse => {
            return Err(ApiErr::conflict("this device already has a username"));
        }
        CreateOutcome::TooMany => {
            return Err(ApiErr::conflict(
                "too many open recovery requests for this username",
            ));
        }
        CreateOutcome::Duplicate => {
            return Err(ApiErr::conflict(
                "a recovery request is already being stored",
            ));
        }
    }
    tracing::info!("recovery requested");
    tracing::debug!(username = %req.username, recovery = ?id, "recovery requested");
    Ok(ApiJson(RecoverResponse {
        recovery_id: id,
        token,
        expires_at,
    }))
}

/// `POST /v1/recover/status`. A wrong id and a wrong token are the same 404.
pub(super) async fn status(
    State(state): State<AppState>,
    ip: ClientIp,
    ApiJson(req): ApiJson<RecoverClaim>,
) -> Result<ApiJson<RecoverStatusResponse>, ApiErr> {
    state.limiter.check(
        "recover_status_ip",
        state.config.rate_limits.recover_status_ip,
        &ip.key(),
    )?;
    let status = recovery::claim(&state.db, &req.recovery_id, &req.token, state.now())
        .await?
        .ok_or_else(ApiErr::not_found)?;
    Ok(ApiJson(RecoverStatusResponse { status }))
}

/// `POST /v1/recover/cancel`: withdraws an open request; idempotent.
pub(super) async fn cancel(
    State(state): State<AppState>,
    ip: ClientIp,
    ApiJson(req): ApiJson<RecoverClaim>,
) -> Result<StatusCode, ApiErr> {
    state.limiter.check(
        "recover_status_ip",
        state.config.rate_limits.recover_status_ip,
        &ip.key(),
    )?;
    let now = state.now();
    recovery::claim(&state.db, &req.recovery_id, &req.token, now)
        .await?
        .ok_or_else(ApiErr::not_found)?;
    recovery::cancel(&state.db, &req.recovery_id, now).await?;
    tracing::info!("recovery request cancelled");
    Ok(StatusCode::NO_CONTENT)
}
