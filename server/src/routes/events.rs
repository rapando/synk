//! `GET /v1/events`: the server-event WebSocket (PROTOCOL §8.1, §8.2 "Events").
//!
//! Authentication: the session token goes in the upgrade request's
//! `Authorization: Bearer` header, with the `synk-protocol` header, like every other
//! call. It is never put in the URL (no query token), so it cannot reach access logs.
//! Native clients (Dart `WebSocket.connect(headers:)`, tokio-tungstenite) set headers on
//! the upgrade; browsers are not clients. A missing or expired session is refused
//! before the upgrade with 401 `unauthorized`.
//!
//! The first frame is `PresenceSnapshot`; then events as they happen, one JSON text
//! frame each. The server pings every `SYNK_EVENTS_PING_SECS` and re-checks the
//! session at the same time: two unanswered pings, a write that takes longer than
//! `SYNK_EVENTS_WRITE_TIMEOUT_SECS`, or a full queue end the connection. Close codes:
//! `event_close::SESSION_ENDED` (log in again), `TOO_SLOW` (reconnect), `REPLACED`
//! (a newer connection of this device took over). Frames from the client other than
//! pong and close are ignored.
//!
//! Accounts of every status may connect (PROTOCOL §8.2 "Account approval"): a pending
//! device hears `AccountStatus` here when it is approved. Its snapshot is empty while
//! it is not approved.

use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use synk_proto::api::{AccountStatus, ServerEvent};

use crate::auth::{AnyStatus, Authed};
use crate::db;
use crate::error::ApiErr;
use crate::events::CloseReason;
use crate::presence;
use crate::state::AppState;

/// Largest frame accepted from a client (they send nothing but control frames).
const MAX_CLIENT_FRAME: usize = 4096;

/// Close code for an internal error (RFC 6455).
const INTERNAL_ERROR: u16 = 1011;

/// `GET /v1/events`.
pub(super) async fn connect(
    State(state): State<AppState>,
    AnyStatus(authed): AnyStatus,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiErr> {
    let upgrade = upgrade.map_err(|_| ApiErr::bad_request("expected a WebSocket upgrade"))?;
    state.limiter.check(
        "events_connect_device",
        state.config.rate_limits.events_connect_device,
        &authed.device_id.to_be_bytes(),
    )?;
    Ok(upgrade
        .max_message_size(MAX_CLIENT_FRAME)
        .max_frame_size(MAX_CLIENT_FRAME)
        .on_upgrade(move |socket| async move {
            let device = authed.device_id;
            tracing::info!(device_id = device, "event connection opened");
            let reason = serve(state, authed, socket).await;
            tracing::info!(device_id = device, reason, "event connection closed");
        }))
}

/// Runs one event connection; returns why it ended (for the log).
async fn serve(state: AppState, authed: Authed, mut socket: WebSocket) -> &'static str {
    let settings = &state.config.presence;
    // Subscribe before reading the snapshot, so nothing that happens in between is lost.
    let mut sub = state.events.subscribe(authed.device_id);
    let contacts = if authed.status == AccountStatus::Approved {
        match db::contacts::connected_contacts_of(&state.db, authed.device_id).await {
            Ok(c) => c,
            Err(_) => {
                close(&mut socket, INTERNAL_ERROR, "internal error", &state).await;
                return "database error";
            }
        }
    } else {
        Vec::new()
    };
    let snapshot = ServerEvent::PresenceSnapshot {
        contacts: presence::snapshot(&state, &contacts),
    };
    drop(contacts);
    if send_event(&mut socket, &snapshot, &state).await.is_err() {
        return "write failed";
    }

    let mut tick = tokio::time::interval(settings.ping_interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    let mut unanswered_pings = 0u32;
    loop {
        tokio::select! {
            event = sub.recv() => match event {
                Some(event) => {
                    if send_event(&mut socket, &event, &state).await.is_err() {
                        return "write failed";
                    }
                }
                None => {
                    let reason = sub.close_reason().unwrap_or(CloseReason::TooSlow);
                    close(&mut socket, reason.code(), reason.text(), &state).await;
                    return reason.text();
                }
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Pong(_))) => unanswered_pings = 0,
                Some(Ok(Message::Close(_))) | None => return "client closed",
                Some(Err(_)) => return "read failed",
                // Text, binary, and pings (answered by the WebSocket layer) are ignored.
                Some(Ok(_)) => {}
            },
            _ = tick.tick() => {
                match db::sessions::lookup(&state.db, &authed.session_hash, state.now()).await {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        let reason = CloseReason::SessionEnded;
                        close(&mut socket, reason.code(), reason.text(), &state).await;
                        return reason.text();
                    }
                    // Logged by the error conversion; checked again at the next tick.
                    Err(_) => {}
                }
                if unanswered_pings >= 2 {
                    return "client stopped answering";
                }
                unanswered_pings += 1;
                if write(&mut socket, Message::Ping(Default::default()), &state).await.is_err() {
                    return "write failed";
                }
            }
        }
    }
}

async fn send_event(
    socket: &mut WebSocket,
    event: &ServerEvent,
    state: &AppState,
) -> Result<(), ()> {
    let text = serde_json::to_string(event).map_err(|_| {
        tracing::error!("event encoding failed");
    })?;
    write(socket, Message::Text(text.into()), state).await
}

/// One write, bounded by the write timeout so a client that stopped reading cannot
/// hold the connection open.
async fn write(socket: &mut WebSocket, msg: Message, state: &AppState) -> Result<(), ()> {
    match tokio::time::timeout(state.config.presence.write_timeout, socket.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}

async fn close(socket: &mut WebSocket, code: u16, reason: &'static str, state: &AppState) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    let _ = write(socket, Message::Close(Some(frame)), state).await;
}
