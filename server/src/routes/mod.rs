//! HTTP routes (PROTOCOL §8.2). One module per area, registered in [`router`].

mod certs;
mod contacts;
mod events;
mod health;
mod holds;
mod invites;
mod login;
mod me;
mod presence;
mod push;
mod recover;
mod register;
mod transfers;

use std::time::Instant;

use axum::Router;
use axum::extract::{DefaultBodyLimit, MatchedPath, Request};
use axum::http::HeaderValue;
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use synk_proto::api::{PROTOCOL_HEADER, paths};
use synk_proto::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};

use crate::error::ApiErr;
use crate::state::AppState;

/// The full API.
pub fn router(state: AppState) -> Router {
    let v1 = Router::new()
        .route(paths::REGISTER_CHALLENGE, post(register::challenge))
        .route(paths::REGISTER, post(register::register))
        .route(paths::RECOVER_CHALLENGE, post(recover::challenge))
        .route(paths::RECOVER, post(recover::recover))
        .route(paths::RECOVER_STATUS, post(recover::status))
        .route(paths::RECOVER_CANCEL, post(recover::cancel))
        .route(paths::LOGIN_CHALLENGE, post(login::challenge))
        .route(paths::LOGIN, post(login::login))
        .route(paths::CERT_CHALLENGE, post(certs::challenge))
        .route(paths::CERT, post(certs::rotate))
        .route(paths::CONTACTS, get(contacts::list).post(contacts::add))
        .route(paths::CONTACT_REMOVE, post(contacts::remove))
        .route(paths::INVITES, get(invites::list).post(invites::create))
        .route(paths::INVITE, delete(invites::cancel))
        .route(paths::INVITE_PREVIEW, post(invites::preview))
        .route(paths::INVITE_ACCEPT, post(invites::accept))
        // Hold store (task 9). Bodies are read by the handlers with exact-length limits.
        .route(paths::HOLDS, get(holds::list).post(holds::create))
        .route(paths::HOLD, get(holds::status).delete(holds::cancel))
        .route(
            paths::HOLD_HEADER,
            get(holds::get_header).put(holds::put_header),
        )
        .route(
            paths::HOLD_CHUNK,
            get(holds::get_chunk).put(holds::put_chunk),
        )
        .route(paths::HOLD_COMPLETE, post(holds::complete))
        .route(paths::HOLD_DELIVERED, post(holds::delivered))
        // Presence and events (task 8).
        .route(paths::PRESENCE, put(presence::publish))
        .route(paths::CONTACT_PRESENCE, get(presence::get))
        .route(paths::EVENTS, get(events::connect))
        // Push tokens (task 18).
        .route(paths::PUSH_TOKEN, put(push::put).delete(push::delete))
        // Account approval: the caller's status, for every status.
        .route(paths::ME, get(me::get))
        // Transfer reports for the admin dashboard.
        .route(paths::TRANSFER_REPORT, post(transfers::report))
        .route_layer(from_fn(require_protocol_header))
        .route_layer(from_fn(log_request));
    let ops = Router::new()
        .route("/healthz", get(health::healthz))
        .route_layer(from_fn(log_request));
    let mut app = Router::new().merge(v1).merge(ops);
    // The admin dashboard exists only with a password configured; otherwise `/admin`
    // falls through to the 404 below.
    if state.config.admin.is_some() {
        app = app.merge(crate::admin::router().route_layer(from_fn(log_request)));
    }
    app.fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(DefaultBodyLimit::max(state.config.max_body_bytes))
        .layer(from_fn(add_protocol_header))
        .with_state(state)
}

/// `synk-protocol` must name a version this server speaks.
async fn require_protocol_header(req: Request, next: Next) -> Response {
    let Some(value) = req.headers().get(PROTOCOL_HEADER) else {
        return ApiErr::bad_request(format!("missing {PROTOCOL_HEADER} header")).into_response();
    };
    let version = value
        .to_str()
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok());
    match version {
        Some(v) if (MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&v) => next.run(req).await,
        _ => ApiErr::unsupported_version(format!(
            "this server speaks {PROTOCOL_HEADER} {MIN_PROTOCOL_VERSION} to {PROTOCOL_VERSION}"
        ))
        .into_response(),
    }
}

async fn add_protocol_header(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    res.headers_mut()
        .insert(PROTOCOL_HEADER, HeaderValue::from(PROTOCOL_VERSION));
    res
}

/// One line per request: method, route template (never the raw path, which may hold
/// keys in later endpoints), status, latency. No headers, bodies, or client IPs.
async fn log_request(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    let started = Instant::now();
    let res = next.run(req).await;
    let status = res.status().as_u16();
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if res.status().is_server_error() {
        tracing::warn!(%method, %route, status, latency_ms, "request");
    } else {
        tracing::info!(%method, %route, status, latency_ms, "request");
    }
    res
}

async fn not_found() -> ApiErr {
    tracing::debug!("no route");
    ApiErr::not_found()
}

async fn method_not_allowed() -> ApiErr {
    ApiErr::new(
        axum::http::StatusCode::METHOD_NOT_ALLOWED,
        synk_proto::api::ApiErrorCode::BadRequest,
        "method not allowed",
    )
}
