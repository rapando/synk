//! The admin dashboard at `/admin` (PROTOCOL §8.2 "Admin dashboard"): approve or
//! reject new accounts, disable or enable approved ones, delete accounts, approve or
//! reject username-recovery requests (tab `recoveries`), and see a few counts.
//!
//! - **Enabled** only when `SYNK_ADMIN_PASSWORD` is set; otherwise the routes are not
//!   mounted and answer 404. The password is hashed with Argon2id at start-up
//!   ([`AdminPassword`]); only the hash stays in memory, and logins are checked with
//!   Argon2 verify. The username is fixed: `admin`.
//! - **Pages** are server-rendered HTML with no scripts and no external resources,
//!   served with a strict CSP (`default-src 'none'; style-src 'self'; font-src 'self';
//!   img-src 'self'; form-action 'self'; frame-ancestors 'none'`), one stylesheet,
//!   `/admin/admin.css`, one icon, `/admin/favicon.svg`, and four woff2 fonts under
//!   `/admin/fonts/`. The dashboard has tabs (`?tab=waiting|approved|disabled|rejected|recoveries`)
//!   and a Delete button per account (a confirm page first); `/admin/transfers` lists
//!   the transfer reports apps sent.
//! - **Sessions**: a random 256-bit token in the `synk_admin` cookie (`HttpOnly; Secure;
//!   SameSite=Strict; Path=/admin`, 8 hours), stored as SHA-256 only. `Secure` is left
//!   out only for plain http to a loopback host with no proxy in between (development).
//! - **CSRF**: every form carries a token, checked on every POST. Logged in, it is
//!   derived from the session token (SHA-256 with a label); the login form uses a
//!   double-submit token (`synk_admin_pre` cookie, 1 hour).
//! - **Rate limit**: login attempts per IP (`SYNK_RATE_ADMIN_LOGIN_PER_IP`, 5/min).
//!   Failed attempts are logged without the password or the client IP.

mod page;

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::Router;
use axum::extract::{ConnectInfo, Form, Path, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, COOKIE, HOST, LOCATION, REFERRER_POLICY,
    SET_COOKIE, X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use data_encoding::BASE64URL_NOPAD;
use serde::Deserialize;
use synk_proto::api::AccountStatus;

use crate::client_ip::ClientIp;
use crate::crypto;
use crate::db;
use crate::db::admin::StatusChange;
use crate::db::recovery::Approval;
use crate::state::AppState;

/// The fixed dashboard username.
pub const ADMIN_USERNAME: &str = "admin";
/// Session cookie.
pub const SESSION_COOKIE: &str = "synk_admin";
/// Login-form CSRF cookie.
pub const PRE_COOKIE: &str = "synk_admin_pre";
/// Dashboard session lifetime (8 hours).
pub const SESSION_SECS: i64 = 8 * 3600;
/// Login-form CSRF cookie lifetime.
const PRE_SECS: i64 = 3600;
/// The page's Content-Security-Policy.
pub const CSP: &str = "default-src 'none'; style-src 'self'; font-src 'self'; \
     img-src 'self'; form-action 'self'; frame-ancestors 'none'";

const STYLESHEET: &str = include_str!("admin.css");
/// The small Synk icon (assets/brand/synk-icon-small.svg, copied here by
/// scripts/brand/render-icons.sh): the tab icon and the header mark.
const FAVICON: &[u8] = include_bytes!("favicon.svg");
/// Latin subsets of Inter and IBM Plex Mono (SIL OFL; licenses in `fonts/`), served at
/// `/admin/fonts/<name>`.
const FONTS: [(&str, &[u8]); 4] = [
    (
        "Inter-Regular.woff2",
        include_bytes!("fonts/Inter-Regular.woff2"),
    ),
    (
        "Inter-SemiBold.woff2",
        include_bytes!("fonts/Inter-SemiBold.woff2"),
    ),
    (
        "IBMPlexMono-400.woff2",
        include_bytes!("fonts/IBMPlexMono-400.woff2"),
    ),
    (
        "IBMPlexMono-500.woff2",
        include_bytes!("fonts/IBMPlexMono-500.woff2"),
    ),
];

/// The dashboard password as kept in memory: its Argon2id hash (PHC string), never the
/// password. `Debug` shows neither.
#[derive(Clone)]
pub struct AdminPassword {
    phc: String,
}

impl fmt::Debug for AdminPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdminPassword(..)")
    }
}

impl AdminPassword {
    /// Hashes `password` with Argon2id (default parameters) and a random salt.
    pub fn new(password: &str) -> anyhow::Result<Self> {
        let salt = SaltString::encode_b64(&crypto::random::<16>()?)
            .map_err(|_| anyhow::anyhow!("encoding the password salt"))?;
        let phc = Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map_err(|_| anyhow::anyhow!("hashing the admin password"))?
            .to_string();
        Ok(Self { phc })
    }

    /// Argon2 verify of `candidate` against the stored hash.
    pub fn verify(&self, candidate: &str) -> bool {
        PasswordHash::new(&self.phc).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(candidate.as_bytes(), &hash)
                .is_ok()
        })
    }
}

/// The dashboard routes. Mounted by [`crate::routes::router`] only when a password is
/// configured.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin", get(dashboard))
        .route("/admin/", get(dashboard))
        .route("/admin/admin.css", get(stylesheet))
        .route("/admin/favicon.svg", get(favicon))
        .route("/admin/fonts/{name}", get(font))
        .route("/admin/login", post(login))
        .route("/admin/logout", post(logout))
        .route("/admin/transfers", get(transfers))
        .route("/admin/accounts/{id}/confirm-delete", get(confirm_delete))
        .route("/admin/accounts/{id}/{action}", post(account_action))
        .route(
            "/admin/recoveries/{id}/confirm-approve",
            get(confirm_approve_recovery),
        )
        .route("/admin/recoveries/{id}/{action}", post(recovery_action))
        .layer(from_fn(security_headers))
}

/// Headers on every dashboard response.
async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    h.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    // Static fonts set their own long cache header; everything else is never cached.
    h.entry(CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    res
}

async fn stylesheet() -> Response {
    (
        [(
            CONTENT_TYPE,
            HeaderValue::from_static("text/css; charset=utf-8"),
        )],
        STYLESHEET,
    )
        .into_response()
}

async fn favicon() -> Response {
    (
        [(CONTENT_TYPE, HeaderValue::from_static("image/svg+xml"))],
        FAVICON,
    )
        .into_response()
}

async fn font(Path(name): Path<String>) -> Response {
    match FONTS.iter().find(|(n, _)| *n == name) {
        Some((_, bytes)) => (
            [
                (CONTENT_TYPE, HeaderValue::from_static("font/woff2")),
                (
                    CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=31536000, immutable"),
                ),
            ],
            *bytes,
        )
            .into_response(),
        None => page::error(StatusCode::NOT_FOUND, "Not found."),
    }
}

/// The `tab` value of a query string, if any.
fn tab_param(query: Option<&str>) -> Option<&str> {
    query?.split('&').find_map(|kv| kv.strip_prefix("tab="))
}

/// What the request's connection tells about cookie security.
#[derive(Debug, Clone, Copy)]
struct Transport {
    /// Plain http straight from a loopback client to a loopback host (development):
    /// cookies without `Secure`.
    insecure_dev: bool,
}

impl Transport {
    fn of(headers: &HeaderMap, peer: Option<IpAddr>) -> Self {
        let proxied = ["x-forwarded-for", "x-forwarded-proto", "forwarded"]
            .iter()
            .any(|h| headers.contains_key(*h));
        let host_loopback = headers
            .get(HOST)
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_loopback_host);
        Self {
            insecure_dev: !proxied && host_loopback && peer.is_some_and(|ip| ip.is_loopback()),
        }
    }

    fn cookie(self, name: &str, value: &str, max_age: i64) -> HeaderValue {
        let secure = if self.insecure_dev { "" } else { "; Secure" };
        let text = format!(
            "{name}={value}; HttpOnly{secure}; SameSite=Strict; Path=/admin; Max-Age={max_age}"
        );
        HeaderValue::from_str(&text).unwrap_or_else(|_| HeaderValue::from_static(""))
    }

    fn clear(self, name: &str) -> HeaderValue {
        self.cookie(name, "", 0)
    }
}

/// `localhost`, `127.0.0.1`, `[::1]`, with or without a port.
fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    name.eq_ignore_ascii_case("localhost")
        || name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn peer_ip(req_ext: Option<&ConnectInfo<SocketAddr>>) -> Option<IpAddr> {
    req_ext.map(|ConnectInfo(a)| a.ip())
}

/// The value of cookie `name` in the request, if any.
fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim().to_owned())
}

/// The dashboard session could not be checked (database error, already logged).
#[derive(Debug)]
struct Unavailable;

fn unavailable() -> Response {
    page::error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong. Try again.",
    )
}

/// A valid dashboard session from the request's cookie: the raw token.
async fn session(state: &AppState, headers: &HeaderMap) -> Result<Option<[u8; 32]>, Unavailable> {
    let Some(text) = cookie(headers, SESSION_COOKIE) else {
        return Ok(None);
    };
    let Ok(bytes) = BASE64URL_NOPAD.decode(text.as_bytes()) else {
        return Ok(None);
    };
    let Ok(token) = <[u8; 32]>::try_from(bytes.as_slice()) else {
        return Ok(None);
    };
    match db::admin::session_valid(&state.db, &session_hash(&token), state.now()).await {
        Ok(true) => Ok(Some(token)),
        Ok(false) => Ok(None),
        Err(_) => Err(Unavailable),
    }
}

fn session_hash(token: &[u8; 32]) -> [u8; 32] {
    crypto::sha256(&[b"synk/admin-session\0", token])
}

/// The CSRF token of the forms of a logged-in page.
fn csrf_for(token: &[u8; 32]) -> String {
    BASE64URL_NOPAD.encode(&crypto::sha256(&[b"synk/admin-csrf\0", token]))
}

/// Constant-time comparison of two strings of the same length.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn see_other(to: &'static str) -> Response {
    (
        StatusCode::SEE_OTHER,
        [(LOCATION, HeaderValue::from_static(to))],
    )
        .into_response()
}

fn csrf_failed() -> Response {
    tracing::info!("admin form refused: CSRF token missing or wrong");
    page::error(
        StatusCode::FORBIDDEN,
        "This form has expired. Go back, reload the page, and try again.",
    )
}

/// `GET /admin`: the login form, or the dashboard.
async fn dashboard(State(state): State<AppState>, req: Request) -> Response {
    let headers = req.headers().clone();
    let transport = Transport::of(&headers, peer_ip(req.extensions().get()));
    let Ok(token) = session(&state, &headers).await else {
        return unavailable();
    };
    let Some(token) = token else {
        return login_page(transport, StatusCode::OK, None);
    };
    let tab = page::Tab::parse(tab_param(req.uri().query()));
    match render_dashboard(&state, &token, tab).await {
        Ok(html) => page::html(StatusCode::OK, html),
        Err(_) => unavailable(),
    }
}

async fn render_dashboard(
    state: &AppState,
    token: &[u8; 32],
    tab: page::Tab,
) -> Result<String, crate::error::ApiErr> {
    let now = state.now();
    let rows = if tab == page::Tab::Recoveries {
        Vec::new()
    } else {
        db::admin::accounts(&state.db, &[tab.status()]).await?
    };
    let counts = db::admin::counts(&state.db).await?;
    let open_count = db::recovery::open_count(&state.db, now).await?;
    let lists = if tab == page::Tab::Recoveries {
        Some((
            db::recovery::list_open(&state.db, now).await?,
            db::recovery::history(&state.db).await?,
        ))
    } else {
        None
    };
    let recoveries = lists
        .as_ref()
        .map(|(open, history)| page::Recoveries { open, history });
    Ok(page::dashboard(
        &csrf_for(token),
        &counts,
        tab,
        &rows,
        open_count,
        recoveries.as_ref(),
        state.config.public_domain.as_deref(),
        now,
    ))
}

/// The login form with a fresh double-submit CSRF token.
fn login_page(transport: Transport, status: StatusCode, message: Option<&str>) -> Response {
    let Ok(pre) = crypto::random::<32>() else {
        tracing::error!("admin CSRF token generation failed");
        return unavailable();
    };
    let pre = BASE64URL_NOPAD.encode(&pre);
    let mut res = page::html(status, page::login(&pre, message));
    res.headers_mut()
        .append(SET_COOKIE, transport.cookie(PRE_COOKIE, &pre, PRE_SECS));
    res
}

#[derive(Debug, Deserialize)]
struct LoginForm {
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    csrf: String,
}

/// `POST /admin/login`.
async fn login(
    State(state): State<AppState>,
    ip: ClientIp,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    form: Result<Form<LoginForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let transport = Transport::of(&headers, Some(peer.ip()));
    if let Err(e) = state.limiter.check(
        "admin_login_ip",
        state.config.rate_limits.admin_login_ip,
        &ip.key(),
    ) {
        tracing::warn!("admin login rate limited");
        let secs = e.body.retry_after_secs.unwrap_or(60);
        let mut res = login_page(
            transport,
            StatusCode::TOO_MANY_REQUESTS,
            Some(&format!("Too many attempts. Try again in {secs} seconds.")),
        );
        res.headers_mut()
            .insert(axum::http::header::RETRY_AFTER, HeaderValue::from(secs));
        return res;
    }
    let Ok(Form(form)) = form else {
        return csrf_failed();
    };
    let pre = cookie(&headers, PRE_COOKIE).unwrap_or_default();
    if pre.is_empty() || !same(&pre, &form.csrf) {
        return csrf_failed();
    }
    let Some(admin) = state.config.admin.clone() else {
        return page::error(StatusCode::NOT_FOUND, "Not found.");
    };
    let username_ok = form.username == ADMIN_USERNAME;
    let password = form.password;
    let password_ok = tokio::task::spawn_blocking(move || admin.verify(&password))
        .await
        .unwrap_or(false);
    if !(username_ok && password_ok) {
        tracing::warn!("admin login failed");
        return login_page(
            transport,
            StatusCode::UNAUTHORIZED,
            Some("Wrong username or password."),
        );
    }
    let Ok(token) = crypto::random::<32>() else {
        tracing::error!("admin session token generation failed");
        return unavailable();
    };
    let now = state.now();
    if db::admin::insert_session(&state.db, &session_hash(&token), now, now + SESSION_SECS)
        .await
        .is_err()
    {
        return unavailable();
    }
    tracing::info!("admin logged in");
    let mut res = see_other("/admin");
    let h = res.headers_mut();
    h.append(
        SET_COOKIE,
        transport.cookie(
            SESSION_COOKIE,
            &BASE64URL_NOPAD.encode(&token),
            SESSION_SECS,
        ),
    );
    h.append(SET_COOKIE, transport.clear(PRE_COOKIE));
    res
}

#[derive(Debug, Deserialize)]
struct CsrfForm {
    #[serde(default)]
    csrf: String,
}

/// The session behind a logged-in POST whose CSRF token matches, or the response to
/// send instead.
async fn checked_post(
    state: &AppState,
    headers: &HeaderMap,
    form: Result<Form<CsrfForm>, axum::extract::rejection::FormRejection>,
) -> Result<[u8; 32], Box<Response>> {
    let Ok(token) = session(state, headers).await else {
        return Err(Box::new(unavailable()));
    };
    let Some(token) = token else {
        return Err(Box::new(see_other("/admin")));
    };
    match form {
        Ok(Form(f)) if same(&f.csrf, &csrf_for(&token)) => Ok(token),
        _ => Err(Box::new(csrf_failed())),
    }
}

/// `POST /admin/logout`.
async fn logout(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    form: Result<Form<CsrfForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let transport = Transport::of(&headers, Some(peer.ip()));
    let token = match checked_post(&state, &headers, form).await {
        Ok(t) => t,
        Err(res) => return *res,
    };
    if db::admin::delete_session(&state.db, &session_hash(&token))
        .await
        .is_err()
    {
        return unavailable();
    }
    tracing::info!("admin logged out");
    let mut res = see_other("/admin");
    res.headers_mut()
        .append(SET_COOKIE, transport.clear(SESSION_COOKIE));
    res
}

/// `GET /admin/transfers`: reported transfers, newest first (`?user=&size=&page=`).
async fn transfers(State(state): State<AppState>, req: Request) -> Response {
    let headers = req.headers().clone();
    let token = match session(&state, &headers).await {
        Ok(Some(t)) => t,
        Ok(None) => return see_other("/admin"),
        Err(_) => return unavailable(),
    };
    let q = page::TransferQuery::parse(req.uri().query());
    let user = (!q.user.is_empty()).then_some(q.user.as_str());
    let Ok(mut rows) =
        db::transfer_reports::list(&state.db, user, q.size + 1, q.page * q.size).await
    else {
        return unavailable();
    };
    let more = rows.len() as i64 > q.size;
    rows.truncate(usize::try_from(q.size).unwrap_or(0));
    page::html(
        StatusCode::OK,
        page::transfers(
            &csrf_for(&token),
            &q,
            &rows,
            more,
            state.config.public_domain.as_deref(),
            state.now(),
        ),
    )
}

/// `GET /admin/accounts/{id}/confirm-delete`: the second step of deleting an account.
async fn confirm_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let token = match session(&state, &headers).await {
        Ok(Some(t)) => t,
        Ok(None) => return see_other("/admin"),
        Err(_) => return unavailable(),
    };
    let Ok(id) = id.parse::<i64>() else {
        return page::error(StatusCode::NOT_FOUND, "Not found.");
    };
    match db::devices::account_of(&state.db, id).await {
        Ok(Some((name, status))) => page::html(
            StatusCode::OK,
            page::confirm_delete(
                &csrf_for(&token),
                id,
                name.as_str(),
                status,
                state.config.public_domain.as_deref(),
            ),
        ),
        Ok(None) => page::error(StatusCode::NOT_FOUND, "That account does not exist."),
        Err(_) => unavailable(),
    }
}

/// Deletes the account (see [`db::admin::delete_account`]), then closes its
/// connections and removes its held objects from storage (best effort).
async fn delete_account(state: &AppState, id: i64) -> Response {
    match db::admin::delete_account(&state.db, id).await {
        Ok(Some(done)) => {
            tracing::info!(
                device_id = id,
                sessions_revoked = done.sessions_revoked,
                holds = done.holds.len(),
                "account deleted by admin"
            );
            crate::events::devices_released(state, std::slice::from_ref(&done.gone));
            for hold in done.holds {
                if let Err(e) = state.hold_storage.delete_hold(hold).await {
                    tracing::warn!(hold = ?hold, error = %e, "deleting hold objects of a deleted account failed");
                }
            }
            see_other("/admin")
        }
        Ok(None) => page::error(StatusCode::NOT_FOUND, "That account does not exist."),
        Err(_) => unavailable(),
    }
}

/// `POST /admin/accounts/{id}/{approve|reject|disable|enable|delete}`.
async fn account_action(
    State(state): State<AppState>,
    Path((id, action)): Path<(String, String)>,
    headers: HeaderMap,
    form: Result<Form<CsrfForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    if let Err(res) = checked_post(&state, &headers, form).await {
        return *res;
    }
    if action == "delete" {
        let Ok(id) = id.parse::<i64>() else {
            return page::error(StatusCode::NOT_FOUND, "Not found.");
        };
        return delete_account(&state, id).await;
    }
    let (from, to) = match action.as_str() {
        "approve" => (AccountStatus::Pending, AccountStatus::Approved),
        "reject" => (AccountStatus::Pending, AccountStatus::Rejected),
        "disable" => (AccountStatus::Approved, AccountStatus::Disabled),
        "enable" => (AccountStatus::Disabled, AccountStatus::Approved),
        _ => return page::error(StatusCode::NOT_FOUND, "Not found."),
    };
    let Ok(id) = id.parse::<i64>() else {
        return page::error(StatusCode::NOT_FOUND, "Not found.");
    };
    match db::admin::set_status(&state.db, id, from, to, state.now()).await {
        Ok(StatusChange::Changed { sessions_revoked }) => {
            tracing::info!(
                device_id = id,
                status = to.as_str(),
                sessions_revoked,
                "account status changed by admin"
            );
            crate::events::account_status_changed(&state, id, to);
        }
        Ok(StatusChange::NotApplicable) => {
            tracing::info!(device_id = id, action = %action, "admin action did not apply");
        }
        Err(_) => {
            return unavailable();
        }
    }
    see_other("/admin")
}

/// A recovery id from a path segment (32 lowercase hex characters).
fn recovery_id(text: &str) -> Option<synk_proto::ids::RecoveryId> {
    let bytes = data_encoding::HEXLOWER.decode(text.as_bytes()).ok()?;
    synk_proto::ids::RecoveryId::from_slice(&bytes).ok()
}

/// `GET /admin/recoveries/{id}/confirm-approve`: the second step of approving a
/// recovery; repeats the verdict.
async fn confirm_approve_recovery(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let token = match session(&state, &headers).await {
        Ok(Some(t)) => t,
        Ok(None) => return see_other("/admin"),
        Err(_) => return unavailable(),
    };
    let Some(id) = recovery_id(&id) else {
        return page::error(StatusCode::NOT_FOUND, "Not found.");
    };
    match db::recovery::get_open(&state.db, &id, state.now()).await {
        Ok(Some(row)) => page::html(
            StatusCode::OK,
            page::confirm_approve(
                &csrf_for(&token),
                &row,
                state.config.public_domain.as_deref(),
            ),
        ),
        Ok(None) => page::error(StatusCode::NOT_FOUND, "That request is no longer open."),
        Err(_) => unavailable(),
    }
}

/// `POST /admin/recoveries/{id}/{approve|reject}`.
async fn recovery_action(
    State(state): State<AppState>,
    Path((id, action)): Path<(String, String)>,
    headers: HeaderMap,
    form: Result<Form<CsrfForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    if let Err(res) = checked_post(&state, &headers, form).await {
        return *res;
    }
    let Some(id) = recovery_id(&id) else {
        return page::error(StatusCode::NOT_FOUND, "Not found.");
    };
    let now = state.now();
    let done = match action.as_str() {
        "approve" => match db::recovery::approve(&state.db, &id, now).await {
            Ok(Approval::Approved(done)) => {
                tracing::info!(
                    device_id = done.device_id,
                    sessions_revoked = done.sessions_revoked,
                    holds = done.holds.len(),
                    "username recovery approved by admin"
                );
                crate::events::recovery_approved(&state, &done).await;
                for hold in done.holds {
                    if let Err(e) = state.hold_storage.delete_hold(hold).await {
                        tracing::warn!(hold = ?hold, error = %e, "deleting hold objects after a recovery failed");
                    }
                }
                true
            }
            Ok(Approval::NotOpen) => false,
            Ok(Approval::NoOwner) => {
                return page::error(
                    StatusCode::CONFLICT,
                    "This username has no owner any more (the account was deleted or released), \
                     so there is nothing to recover. The request stays open: reject it.",
                );
            }
            Ok(Approval::KeysInUse) => {
                return page::error(
                    StatusCode::CONFLICT,
                    "The requesting device's keys now belong to another account, so this request \
                     cannot be approved. It stays open: reject it.",
                );
            }
            Err(_) => return unavailable(),
        },
        "reject" => match db::recovery::reject(&state.db, &id, now).await {
            Ok(done) => {
                if done {
                    tracing::info!("username recovery rejected by admin");
                }
                done
            }
            Err(_) => return unavailable(),
        },
        _ => return page::error(StatusCode::NOT_FOUND, "Not found."),
    };
    if !done {
        tracing::info!(action = %action, "admin recovery action did not apply");
        return page::error(
            StatusCode::CONFLICT,
            "That request is no longer open (it was decided, withdrawn or expired).",
        );
    }
    see_other("/admin?tab=recoveries")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_verifies_only_the_password() {
        let p = AdminPassword::new("s3cret pass").expect("hash");
        assert!(p.phc.starts_with("$argon2id$"));
        assert!(!p.phc.contains("s3cret"));
        assert!(p.verify("s3cret pass"));
        assert!(!p.verify("s3cret pas"));
        assert!(!p.verify(""));
        assert_eq!(format!("{p:?}"), "AdminPassword(..)");
    }

    #[test]
    fn loopback_hosts() {
        for h in [
            "localhost",
            "localhost:8080",
            "127.0.0.1:8080",
            "[::1]:8080",
            "[::1]",
        ] {
            assert!(is_loopback_host(h), "{h}");
        }
        for h in ["api.example.com", "10.0.0.1:8080", "[2001:db8::1]:443", ""] {
            assert!(!is_loopback_host(h), "{h}");
        }
    }

    #[test]
    fn secure_unless_plain_loopback_development() {
        let local = IpAddr::from([127, 0, 0, 1]);
        let mut h = HeaderMap::new();
        h.insert(HOST, HeaderValue::from_static("127.0.0.1:8080"));
        assert!(Transport::of(&h, Some(local)).insecure_dev);
        // Through a proxy, from elsewhere, or for a public host: Secure.
        assert!(!Transport::of(&h, Some(IpAddr::from([10, 0, 0, 2]))).insecure_dev);
        let mut proxied = h.clone();
        proxied.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert!(!Transport::of(&proxied, Some(local)).insecure_dev);
        let mut public = HeaderMap::new();
        public.insert(HOST, HeaderValue::from_static("api.example.com"));
        assert!(!Transport::of(&public, Some(local)).insecure_dev);
        let c = Transport::of(&public, Some(local)).cookie(SESSION_COOKIE, "abc", 60);
        assert_eq!(
            c.to_str().expect("ascii"),
            "synk_admin=abc; HttpOnly; Secure; SameSite=Strict; Path=/admin; Max-Age=60"
        );
    }

    #[test]
    fn cookie_parsing_and_csrf() {
        let mut h = HeaderMap::new();
        h.insert(COOKIE, HeaderValue::from_static("a=1; synk_admin=tok; b=2"));
        assert_eq!(cookie(&h, SESSION_COOKIE).as_deref(), Some("tok"));
        assert_eq!(cookie(&h, PRE_COOKIE), None);
        let t1 = [1u8; 32];
        let t2 = [2u8; 32];
        assert_ne!(csrf_for(&t1), csrf_for(&t2));
        assert!(same(&csrf_for(&t1), &csrf_for(&t1)));
        assert!(!same(&csrf_for(&t1), &csrf_for(&t2)));
        assert!(!same("", "x"));
    }

    #[tokio::test]
    async fn favicon_is_the_svg_icon() {
        let res = favicon().await;
        assert_eq!(
            res.headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("image/svg+xml")
        );
        let body = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .expect("body");
        assert!(body.starts_with(b"<svg "));
        assert!(!body.windows(7).any(|w| w == b"<script"));
        assert!(CSP.contains("img-src 'self'"));
        assert!(CSP.starts_with(
            "default-src 'none'; style-src 'self'; font-src 'self'; img-src 'self'; form-action"
        ));
        assert!(!CSP.contains("script-src") && !CSP.contains("unsafe"));
    }

    #[tokio::test]
    async fn fonts_are_served_as_woff2_and_unknown_names_404() {
        for (name, _) in FONTS {
            let res = font(Path(name.to_owned())).await;
            assert_eq!(res.status(), StatusCode::OK);
            assert_eq!(res.headers()[CONTENT_TYPE], "font/woff2");
            assert!(
                res.headers()[CACHE_CONTROL]
                    .to_str()
                    .expect("ascii")
                    .contains("immutable")
            );
            let body = axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .expect("body");
            assert!(body.starts_with(b"wOF2"), "{name}");
        }
        assert_eq!(
            font(Path("x.woff2".to_owned())).await.status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn tab_query_parsing() {
        assert_eq!(tab_param(None), None);
        assert_eq!(tab_param(Some("tab=approved")), Some("approved"));
        assert_eq!(tab_param(Some("x=1&tab=disabled")), Some("disabled"));
        assert_eq!(tab_param(Some("x=1")), None);
        assert_eq!(
            page::Tab::parse(tab_param(Some("tab=nope"))),
            page::Tab::Waiting
        );
        assert_eq!(
            page::Tab::parse(tab_param(Some("tab=recoveries"))),
            page::Tab::Recoveries
        );
    }

    #[test]
    fn recovery_ids_are_32_hex_characters() {
        let id = "00112233445566778899aabbccddeeff";
        assert!(recovery_id(id).is_some());
        for bad in ["", "00", "zz112233445566778899aabbccddeeff", &id[..30]] {
            assert!(recovery_id(bad).is_none(), "{bad}");
        }
    }
}
