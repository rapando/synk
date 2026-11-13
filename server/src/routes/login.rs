//! Login by transport key (PROTOCOL §3.3): no prompt, so background work can log in.

use axum::extract::State;
use synk_proto::api::{ChallengeResponse, LoginChallengeRequest, LoginRequest, SessionResponse};
use synk_proto::verify::verify_login;

use crate::auth;
use crate::client_ip::ClientIp;
use crate::db::challenges::{self, Purpose, Subject};
use crate::db::devices;
use crate::error::{ApiErr, ApiJson};
use crate::state::AppState;

/// `POST /v1/login/challenge`. Answers the same whether or not the key is registered.
pub(super) async fn challenge(
    State(state): State<AppState>,
    ip: ClientIp,
    ApiJson(req): ApiJson<LoginChallengeRequest>,
) -> Result<ApiJson<ChallengeResponse>, ApiErr> {
    let limits = &state.config.rate_limits;
    state
        .limiter
        .check("login_ip", limits.login_ip, &ip.key())?;
    state
        .limiter
        .check("login_key", limits.login_key, req.transport_key.as_bytes())?;
    let res = challenges::create(
        &state.db,
        Purpose::Login,
        Subject::login(&req.transport_key),
        state.now(),
        state.config.challenge_ttl_secs,
    )
    .await?;
    Ok(ApiJson(res))
}

/// `POST /v1/login`. The key must be the current certified transport key of an active
/// (not released) device.
pub(super) async fn login(
    State(state): State<AppState>,
    ip: ClientIp,
    ApiJson(req): ApiJson<LoginRequest>,
) -> Result<ApiJson<SessionResponse>, ApiErr> {
    let limits = &state.config.rate_limits;
    state
        .limiter
        .check("login_ip", limits.login_ip, &ip.key())?;
    state
        .limiter
        .check("login_key", limits.login_key, req.transport_key.as_bytes())?;
    let now = state.now();
    let nonce = challenges::consume(
        &state.db,
        &req.challenge_id,
        Purpose::Login,
        Subject::login(&req.transport_key),
        now,
    )
    .await?;
    verify_login(&nonce, &req.transport_key, &req.signature).map_err(|e| {
        tracing::info!(reason = %e, "login signature rejected");
        ApiErr::unauthorized(e.to_string())
    })?;
    let Some(device) = devices::touch_login(&state.db, &req.transport_key, now).await? else {
        tracing::info!("login by a key that is not a current transport key");
        return Err(ApiErr::unauthorized(
            "not the current transport key of a registered device",
        ));
    };
    let (session, expires_at) = auth::issue_session(&state, device.id).await?;
    tracing::info!(device_id = device.id, "logged in");
    Ok(ApiJson(SessionResponse {
        session,
        expires_at,
        username: device.username,
        cert: device.cert,
    }))
}
