//! Registration (PROTOCOL §3.3): challenge bound to username + device key, then the
//! device-key proof and the generation-1 certificate.

use axum::extract::State;
use synk_proto::api::{
    AccountStatus, ChallengeResponse, RegisterChallengeRequest, RegisterRequest, SessionResponse,
};
use synk_proto::verify::verify_registration;

use crate::auth;
use crate::client_ip::ClientIp;
use crate::db::challenges::{self, Purpose, Subject};
use crate::db::devices::{self, DeviceMeta};
use crate::error::{ApiErr, ApiJson};
use crate::state::AppState;

/// `POST /v1/register/challenge`.
pub(super) async fn challenge(
    State(state): State<AppState>,
    ip: ClientIp,
    ApiJson(req): ApiJson<RegisterChallengeRequest>,
) -> Result<ApiJson<ChallengeResponse>, ApiErr> {
    let limits = &state.config.rate_limits;
    state.limiter.check(
        "register_challenge_ip",
        limits.register_challenge_ip,
        &ip.key(),
    )?;
    if let Some(taken) = devices::check_available(&state.db, &req.username, &req.device_key).await?
    {
        tracing::debug!(username = %req.username, ?taken, "registration refused early");
        return Err(taken.into_api());
    }
    let res = challenges::create(
        &state.db,
        Purpose::Register,
        Subject::register(&req.username, &req.device_key),
        state.now(),
        state.config.challenge_ttl_secs,
    )
    .await?;
    tracing::debug!(username = %req.username, "registration challenge issued");
    Ok(ApiJson(res))
}

/// `POST /v1/register`.
pub(super) async fn register(
    State(state): State<AppState>,
    ip: ClientIp,
    ApiJson(req): ApiJson<RegisterRequest>,
) -> Result<ApiJson<SessionResponse>, ApiErr> {
    let limits = &state.config.rate_limits;
    state
        .limiter
        .check("register_ip", limits.register_ip, &ip.key())?;
    let now = state.now();
    // Checked before the challenge is consumed, so a client can fix and retry.
    let meta = req.device.as_ref().map(DeviceMeta::from_wire).transpose()?;
    // The subject uses the certificate's device key: a certificate for any other key
    // than the one in the challenge request does not match.
    let nonce = challenges::consume(
        &state.db,
        &req.challenge_id,
        Purpose::Register,
        Subject::register(&req.username, &req.cert.device_key),
        now,
    )
    .await?;
    if req.cert.generation != 1 {
        return Err(ApiErr::bad_request(
            "the first certificate must have generation 1",
        ));
    }
    verify_registration(&nonce, &req.username, &req.cert, &req.proof).map_err(|e| {
        tracing::info!(reason = %e, "registration proof rejected");
        ApiErr::unauthorized(e.to_string())
    })?;
    // Account approval (PROTOCOL §8.2): a new device waits for the administrator unless
    // approval is switched off. Either way it gets a session, so the app can show its
    // status (`GET /v1/me`).
    let status = if state.config.require_approval {
        AccountStatus::Pending
    } else {
        AccountStatus::Approved
    };
    let device_id = devices::insert(
        &state.db,
        &req.username,
        &req.cert,
        status,
        meta.as_ref(),
        now,
    )
    .await?
    .map_err(|taken| {
        tracing::debug!(username = %req.username, ?taken, "registration conflict");
        taken.into_api()
    })?;
    let (session, expires_at) = auth::issue_session(&state, device_id).await?;
    tracing::info!(device_id, status = status.as_str(), "device registered");
    tracing::debug!(device_id, username = %req.username, "device registered");
    Ok(ApiJson(SessionResponse {
        session,
        expires_at,
        username: req.username,
        cert: req.cert,
    }))
}
