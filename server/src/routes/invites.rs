//! Invites (PROTOCOL §8.2, SPEC §5): create, list, cancel, preview, accept.
//!
//! The token is 256 random bits, returned once by `create`, stored only as a hash, and
//! accepted only in request bodies. It is never logged.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use synk_proto::FromBase64;
use synk_proto::api::{
    AcceptInviteResponse, CreateInviteResponse, InviteList, InvitePreview, InviteTokenRequest,
};
use synk_proto::ids::{InviteId, InviteToken};

use super::contacts::{caller_name, limit_misc, on_connected};
use crate::auth::Authed;
use crate::client_ip::ClientIp;
use crate::crypto;
use crate::db::invites::{self, Accepted, CancelOutcome};
use crate::error::{ApiErr, ApiJson};
use crate::state::AppState;

/// `POST /v1/invites` (empty body).
pub(super) async fn create(
    State(state): State<AppState>,
    authed: Authed,
) -> Result<ApiJson<CreateInviteResponse>, ApiErr> {
    state.limiter.check(
        "invite_create_device",
        state.config.rate_limits.invite_create_device,
        &authed.device_id.to_be_bytes(),
    )?;
    let rng_failed = |e: anyhow::Error| {
        tracing::error!(error = %e, "invite generation failed");
        ApiErr::internal()
    };
    let token = InviteToken(crypto::random().map_err(rng_failed)?);
    let invite_id = InviteId(crypto::random().map_err(rng_failed)?);
    let now = state.now();
    let expires_at = now + state.config.invite_ttl_secs;
    invites::insert(
        &state.db,
        &invite_id,
        &invites::token_hash(&token),
        authed.device_id,
        now,
        expires_at,
    )
    .await?;
    tracing::info!(device_id = authed.device_id, "invite created");
    let text = token.to_base64();
    Ok(ApiJson(CreateInviteResponse {
        invite_id,
        expires_at,
        link: state
            .config
            .public_domain
            .as_ref()
            .map(|d| format!("https://{d}/i/{text}")),
        app_link: format!("synk://i/{text}"),
        token,
    }))
}

/// `GET /v1/invites`: the caller's open invites, without tokens.
pub(super) async fn list(
    State(state): State<AppState>,
    authed: Authed,
) -> Result<ApiJson<InviteList>, ApiErr> {
    limit_misc(&state, &authed)?;
    let invites = invites::list_open(&state.db, authed.device_id, state.now()).await?;
    Ok(ApiJson(InviteList { invites }))
}

/// `DELETE /v1/invites/{invite_id}` → 204. Another device's invite is 404.
pub(super) async fn cancel(
    State(state): State<AppState>,
    authed: Authed,
    Path(invite_id): Path<String>,
) -> Result<StatusCode, ApiErr> {
    limit_misc(&state, &authed)?;
    let id = InviteId::from_base64(&invite_id).map_err(|_| ApiErr::not_found())?;
    match invites::cancel(&state.db, &id, authed.device_id, state.now()).await? {
        CancelOutcome::Cancelled => Ok(StatusCode::NO_CONTENT),
        CancelOutcome::NotFound => Err(ApiErr::not_found()),
        CancelOutcome::Used => Err(ApiErr::conflict("invite already used")),
    }
}

/// `POST /v1/invites/preview`. Consumes nothing.
pub(super) async fn preview(
    State(state): State<AppState>,
    authed: Authed,
    ip: ClientIp,
    ApiJson(req): ApiJson<InviteTokenRequest>,
) -> Result<ApiJson<InvitePreview>, ApiErr> {
    limit_use(&state, &authed, &ip)?;
    let hash = invites::token_hash(&req.token);
    match invites::preview(&state.db, &hash, state.now()).await? {
        Ok(p) => Ok(ApiJson(p)),
        Err(refusal) => {
            tracing::info!(?refusal, "invite preview refused");
            Err(refusal.into_api())
        }
    }
}

/// `POST /v1/invites/accept`. Connects both sides and uses the invite in one
/// transaction; if the two are already connected, reports the contact and leaves the
/// invite unused.
pub(super) async fn accept(
    State(state): State<AppState>,
    authed: Authed,
    ip: ClientIp,
    ApiJson(req): ApiJson<InviteTokenRequest>,
) -> Result<ApiJson<AcceptInviteResponse>, ApiErr> {
    limit_use(&state, &authed, &ip)?;
    let me = caller_name(&state, &authed).await?;
    let hash = invites::token_hash(&req.token);
    match invites::accept(&state.db, &hash, authed.device_id, &me, state.now()).await? {
        Ok(Accepted::Connected(c)) => {
            tracing::info!(device_id = authed.device_id, "invite accepted");
            on_connected(&state, authed.device_id, c.device_id).await;
            Ok(ApiJson(AcceptInviteResponse { contact: c.contact }))
        }
        Ok(Accepted::AlreadyConnected(c)) => {
            Ok(ApiJson(AcceptInviteResponse { contact: c.contact }))
        }
        Err(refusal) => {
            tracing::info!(?refusal, "invite accept refused");
            Err(refusal.into_api())
        }
    }
}

/// Preview and accept share one limit per device and one per IP.
fn limit_use(state: &AppState, authed: &Authed, ip: &ClientIp) -> Result<(), ApiErr> {
    let limits = &state.config.rate_limits;
    state
        .limiter
        .check("invite_use_ip", limits.invite_use_ip, &ip.key())?;
    state.limiter.check(
        "invite_use_device",
        limits.invite_use_device,
        &authed.device_id.to_be_bytes(),
    )
}
