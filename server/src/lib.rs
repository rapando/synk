//! Synk server (PROTOCOL.md §3.3, §8; synk-server skill).
//!
//! Task 6: username registry, login, sessions, certificate rotation, rate limits, and
//! the 90-day release job. Task 7: contacts (mutual add) and invites. Plain HTTP; TLS is
//! terminated by the reverse proxy.
//!
//! Layout, so later tasks slot in:
//! - [`config`]: environment configuration;
//! - [`clock`]: injectable time;
//! - [`state`]: [`state::AppState`] shared by handlers;
//! - [`error`]: [`error::ApiErr`] (every non-2xx is an `ApiError`) and `ApiJson`;
//! - [`auth`]: sessions and the [`auth::Authed`] bearer extractor;
//! - [`rate_limit`], [`client_ip`]: per-IP / per-key limits;
//! - [`db`]: one module per table group, runtime-checked queries;
//! - [`routes`]: one module per API area;
//! - [`jobs`]: background maintenance.
//! - [`holds`], [`storage`]: the hold store (task 9): notifier hook, sweeper, and
//!   object storage (S3-compatible or local directory).
//! - [`relay`], [`presence`], [`events`]: the in-process iroh relay with device-key
//!   access, presence, and the server-event bus (task 8).
//! - [`push`]: push tokens and the held-file wake-up (task 18).
//! - [`admin`]: the admin dashboard at `/admin` (account approval).

pub mod admin;
pub mod auth;
pub mod client_ip;
pub mod clock;
pub mod config;
pub mod crypto;
pub mod db;
pub mod error;
pub mod events;
pub mod holds;
pub mod jobs;
pub mod presence;
pub mod push;
pub mod rate_limit;
pub mod relay;
pub mod routes;
pub mod state;
pub mod storage;

use std::future::Future;
use std::net::SocketAddr;

pub use routes::router;
pub use state::AppState;

/// Serves the API on `listener` until `shutdown` completes, then finishes in-flight
/// requests.
pub async fn serve(
    listener: tokio::net::TcpListener,
    state: AppState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}
