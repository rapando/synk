//! Contacts (PROTOCOL §8.2, SPEC §5): add by username, list, remove.
//!
//! A one-sided add reveals nothing to the target, and `POST /v1/contacts` answers
//! `waiting` whether or not the username exists unless the add completes a mutual pair.

use axum::extract::State;
use axum::http::StatusCode;
use synk_proto::api::{
    AddContactRequest, AddContactResponse, ContactList, ContactState, RemoveContactRequest,
};
use synk_proto::username::Username;

use crate::auth::Authed;
use crate::client_ip::ClientIp;
use crate::db::contacts::{self, AddOutcome, RemoveOutcome};
use crate::error::{ApiErr, ApiJson};
use crate::state::AppState;

/// `GET /v1/contacts`.
pub(super) async fn list(
    State(state): State<AppState>,
    authed: Authed,
) -> Result<ApiJson<ContactList>, ApiErr> {
    limit_misc(&state, &authed)?;
    Ok(ApiJson(contacts::list(&state.db, authed.device_id).await?))
}

/// `POST /v1/contacts`.
pub(super) async fn add(
    State(state): State<AppState>,
    authed: Authed,
    ip: ClientIp,
    ApiJson(req): ApiJson<AddContactRequest>,
) -> Result<ApiJson<AddContactResponse>, ApiErr> {
    let limits = &state.config.rate_limits;
    let device = authed.device_id.to_be_bytes();
    state
        .limiter
        .check("contact_add_ip", limits.contact_add_ip, &ip.key())?;
    state
        .limiter
        .check("contact_add_hour", limits.contact_add_hour, &device)?;
    state
        .limiter
        .check("contact_add_day", limits.contact_add_day, &device)?;
    let me = caller_name(&state, &authed).await?;
    if req.username == me {
        return Err(ApiErr::bad_request("you cannot add yourself"));
    }
    let outcome =
        contacts::add(&state.db, authed.device_id, &me, &req.username, state.now()).await?;
    tracing::debug!(device_id = authed.device_id, target = %req.username, "contact add");
    Ok(ApiJson(match outcome {
        AddOutcome::Waiting => AddContactResponse {
            state: ContactState::Waiting,
            contact: None,
        },
        AddOutcome::Connected(c) => {
            on_connected(&state, authed.device_id, c.device_id);
            AddContactResponse {
                state: ContactState::Connected,
                contact: Some(c.contact),
            }
        }
    }))
}

/// `POST /v1/contacts/remove` → 204, also when there was nothing to remove.
pub(super) async fn remove(
    State(state): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<RemoveContactRequest>,
) -> Result<StatusCode, ApiErr> {
    limit_misc(&state, &authed)?;
    let me = caller_name(&state, &authed).await?;
    match contacts::remove(&state.db, authed.device_id, &me, &req.username).await? {
        RemoveOutcome::Disconnected(other) => on_removed(&state, authed.device_id, other),
        RemoveOutcome::Withdrawn | RemoveOutcome::Nothing => {}
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The caller's username (the session's device may have been released meanwhile).
pub(super) async fn caller_name(state: &AppState, authed: &Authed) -> Result<Username, ApiErr> {
    contacts::active_username(&state.db, authed.device_id)
        .await?
        .ok_or_else(|| ApiErr::unauthorized("session expired or unknown"))
}

/// The per-device limit shared by list, remove, invite list, and invite cancel.
pub(super) fn limit_misc(state: &AppState, authed: &Authed) -> Result<(), ApiErr> {
    state.limiter.check(
        "contacts_device",
        state.config.rate_limits.contacts_device,
        &authed.device_id.to_be_bytes(),
    )
}

/// Devices `a` and `b` just became connected (mutual add or invite accept).
pub(super) fn on_connected(_state: &AppState, a: i64, b: i64) {
    tracing::info!(device_a = a, device_b = b, "contacts connected");
    // TASK 8 HOOK: broadcast ServerEvent::ContactConnected to both devices, each with
    // the other's Contact (db::contacts::connected_contacts_of / connected_rows).
}

/// The connection between `a` and `b` was removed by `a`.
fn on_removed(_state: &AppState, a: i64, b: i64) {
    tracing::info!(device_a = a, device_b = b, "contacts disconnected");
    // TASK 8 HOOK: send ServerEvent::ContactRemoved { device_key of a } to `b`.
}
