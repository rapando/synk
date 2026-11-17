//! The admin dashboard (PROTOCOL §8.2 "Admin dashboard"): off without a password, login
//! with Argon2 verify and a per-IP limit, cookie flags, CSRF on every POST, and the
//! approve / reject / disable / enable flows.

use reqwest::StatusCode;
use reqwest::header::{CONTENT_SECURITY_POLICY, LOCATION, SET_COOKIE};
use synk_proto::api::{AccountStatus, ApiErrorCode, ServerEvent, event_close, paths};
use synk_server::admin::{AdminPassword, CSP};
use synk_server::rate_limit::Limit;

use crate::approval::me;
use crate::contacts::User;
use crate::live::EventClient;
use crate::server;
use crate::support::TestServer;

pub const PASSWORD: &str = "correct horse battery staple";

pub fn with_admin(c: &mut synk_server::config::Config) {
    c.require_approval = true;
    c.admin = Some(AdminPassword::new(PASSWORD).expect("hash"));
    c.rate_limits.admin_login_ip = Limit::per_minute(5);
}

/// A response with its body as text.
#[derive(Debug)]
pub struct Page {
    pub status: StatusCode,
    pub headers: reqwest::header::HeaderMap,
    pub body: String,
}

impl Page {
    fn set_cookies(&self) -> Vec<String> {
        self.headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok().map(str::to_owned))
            .collect()
    }

    /// The `Set-Cookie` line for `name`.
    pub fn set_cookie(&self, name: &str) -> Option<String> {
        self.set_cookies()
            .into_iter()
            .find(|c| c.starts_with(&format!("{name}=")))
    }

    /// The value of the first `name="csrf"` hidden input.
    pub fn csrf(&self) -> String {
        let at = self
            .body
            .find("name=\"csrf\" value=\"")
            .expect("a CSRF field");
        let rest = &self.body[at + "name=\"csrf\" value=\"".len()..];
        rest[..rest.find('"').expect("closing quote")].to_owned()
    }

    fn location(&self) -> Option<&str> {
        self.headers.get(LOCATION).and_then(|v| v.to_str().ok())
    }
}

fn cookie_value(set_cookie: &str) -> String {
    let first = set_cookie.split(';').next().expect("pair");
    first.split_once('=').expect("name=value").1.to_owned()
}

/// A browser without redirects or a cookie store: cookies are passed explicitly.
pub struct Browser<'a> {
    srv: &'a TestServer,
    http: reqwest::Client,
    /// `synk_admin_pre` and `synk_admin`, as the browser would send them.
    pub pre: Option<String>,
    pub session: Option<String>,
    /// Extra headers on every request (e.g. what a TLS proxy adds).
    pub extra: Vec<(&'static str, &'static str)>,
}

impl<'a> Browser<'a> {
    pub fn new(srv: &'a TestServer) -> Self {
        Self {
            srv,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("client"),
            pre: None,
            session: None,
            extra: Vec::new(),
        }
    }

    fn cookie_header(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(p) = &self.pre {
            parts.push(format!("synk_admin_pre={p}"));
        }
        if let Some(s) = &self.session {
            parts.push(format!("synk_admin={s}"));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Page {
        let mut req = req;
        if let Some(c) = self.cookie_header() {
            req = req.header("cookie", c);
        }
        for (k, v) in &self.extra {
            req = req.header(*k, *v);
        }
        let res = req.send().await.expect("request");
        Page {
            status: res.status(),
            headers: res.headers().clone(),
            body: res.text().await.expect("body"),
        }
    }

    pub async fn get(&mut self, path: &str) -> Page {
        let page = self
            .send(self.http.get(format!("{}{path}", self.srv.base)))
            .await;
        if let Some(c) = page.set_cookie("synk_admin_pre") {
            self.pre = Some(cookie_value(&c));
        }
        page
    }

    /// `POST` an urlencoded form.
    pub async fn post(&mut self, path: &str, fields: &[(&str, &str)]) -> Page {
        let body = fields
            .iter()
            .map(|(k, v)| format!("{k}={}", urlencode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let page = self
            .send(
                self.http
                    .post(format!("{}{path}", self.srv.base))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(body),
            )
            .await;
        if let Some(c) = page.set_cookie("synk_admin") {
            let v = cookie_value(&c);
            self.session = (!v.is_empty()).then_some(v);
        }
        page
    }

    /// Opens the login form and logs in with `password`.
    pub async fn login(&mut self, password: &str) -> Page {
        let form = self.get("/admin").await;
        let csrf = form.csrf();
        self.post(
            "/admin/login",
            &[
                ("csrf", &csrf),
                ("username", "admin"),
                ("password", password),
            ],
        )
        .await
    }

    /// Logs in and returns the dashboard.
    pub async fn login_ok(&mut self) -> Page {
        let r = self.login(PASSWORD).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
        let page = self.get("/admin").await;
        assert!(page.body.contains("<h1>Accounts</h1>"), "{}", page.body);
        page
    }

    /// Runs a dashboard action with the page's CSRF token.
    pub async fn act(&mut self, page: &Page, id: i64, action: &str) -> Page {
        let csrf = page.csrf();
        self.post(
            &format!("/admin/accounts/{id}/{action}"),
            &[("csrf", &csrf)],
        )
        .await
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tokio::test]
async fn dashboard_is_absent_without_a_password() {
    let srv = server!(|c| c.require_approval = true);
    let mut b = Browser::new(&srv);
    for path in ["/admin", "/admin/admin.css", "/admin/favicon.svg"] {
        assert_eq!(b.get(path).await.status, StatusCode::NOT_FOUND, "{path}");
    }
    let r = b
        .post("/admin/login", &[("username", "admin"), ("password", "x")])
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn login_checks_the_password_and_is_rate_limited() {
    let srv = server!(with_admin);
    let mut b = Browser::new(&srv);
    let form = b.get("/admin").await;
    assert_eq!(form.status, StatusCode::OK);
    assert_eq!(
        form.headers
            .get(CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some(CSP)
    );
    assert!(form.body.contains("action=\"/admin/login\""));
    assert!(!form.body.contains("<script"));
    let css = b.get("/admin/admin.css").await;
    assert_eq!(css.status, StatusCode::OK);
    assert!(css.body.contains("#f8f8f5"));
    let icon = b.get("/admin/favicon.svg").await;
    assert_eq!(icon.status, StatusCode::OK);
    assert!(icon.body.starts_with("<svg "));

    for _ in 0..4 {
        let r = b.login("wrong password").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert!(r.set_cookie("synk_admin").is_none());
        assert!(b.session.is_none());
    }
    // The username is fixed.
    let form = b.get("/admin").await;
    let csrf = form.csrf();
    let r = b
        .post(
            "/admin/login",
            &[
                ("csrf", &csrf),
                ("username", "root"),
                ("password", PASSWORD),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // The sixth attempt within the minute is refused, even with the right password.
    let r = b.login(PASSWORD).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.contains_key("retry-after"));
    assert!(b.session.is_none());
    srv.clock.advance(61);
    let r = b.login(PASSWORD).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), Some("/admin"));
    assert!(b.session.is_some());
    let page = b.get("/admin").await;
    assert!(page.body.contains("<h1>Accounts</h1>"));
    assert!(page.body.contains("Log out"));
}

#[tokio::test]
async fn cookies_are_http_only_strict_and_secure_behind_tls() {
    let srv = server!(with_admin);
    // Plain http to loopback (development): no Secure.
    let mut dev = Browser::new(&srv);
    let r = dev.login(PASSWORD).await;
    let c = r.set_cookie("synk_admin").expect("session cookie");
    assert!(c.contains("; HttpOnly"), "{c}");
    assert!(c.contains("; SameSite=Strict"), "{c}");
    assert!(c.contains("; Path=/admin"), "{c}");
    assert!(c.contains("; Max-Age=28800"), "{c}");
    assert!(!c.contains("Secure"), "{c}");
    // Through the TLS proxy: Secure, on both cookies.
    let mut prod = Browser::new(&srv);
    prod.extra = vec![("x-forwarded-proto", "https"), ("host", "api.synk.test")];
    let form = prod.get("/admin").await;
    let pre = form.set_cookie("synk_admin_pre").expect("pre cookie");
    assert!(
        pre.contains("; Secure") && pre.contains("; HttpOnly"),
        "{pre}"
    );
    let csrf = form.csrf();
    let r = prod
        .post(
            "/admin/login",
            &[
                ("csrf", &csrf),
                ("username", "admin"),
                ("password", PASSWORD),
            ],
        )
        .await;
    let c = r.set_cookie("synk_admin").expect("session cookie");
    assert!(c.contains("; Secure") && c.contains("; HttpOnly"), "{c}");
    assert!(c.contains("; SameSite=Strict; Path=/admin"), "{c}");
    // The token is 256 random bits, and only its hash is stored.
    let token = cookie_value(&c);
    assert_eq!(token.len(), 43);
    let stored: Vec<Vec<u8>> = sqlx::query_scalar("SELECT token_hash FROM admin_sessions")
        .fetch_all(&srv.state.db)
        .await
        .expect("query");
    assert_eq!(stored.len(), 2);
    let raw = data_encoding::BASE64URL_NOPAD
        .decode(token.as_bytes())
        .expect("base64url");
    assert!(stored.iter().all(|h| h != &raw));
}

#[tokio::test]
async fn every_post_needs_the_csrf_token() {
    let srv = server!(with_admin);
    let p = User::new(&srv, "csrfpending").await;
    let p_id = p.id(&srv).await;

    // Login without the pre-login cookie, or with a token that does not match it.
    let mut b = Browser::new(&srv);
    let form = b.get("/admin").await;
    let csrf = form.csrf();
    b.pre = None;
    let r = b
        .post(
            "/admin/login",
            &[
                ("csrf", &csrf),
                ("username", "admin"),
                ("password", PASSWORD),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    b.get("/admin").await;
    let r = b
        .post(
            "/admin/login",
            &[
                ("csrf", &csrf),
                ("username", "admin"),
                ("password", PASSWORD),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "a stale token");
    assert!(b.session.is_none());

    let page = b.login_ok().await;
    for fields in [vec![], vec![("csrf", "nope")]] {
        let r = b
            .post(&format!("/admin/accounts/{p_id}/approve"), &fields)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    assert_eq!(me(&srv, p.s()).await.status, AccountStatus::Pending);
    let r = b.post("/admin/logout", &[]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Another session's token does not work either.
    let mut other = Browser::new(&srv);
    let other_page = other.login_ok().await;
    let r = b
        .post(
            &format!("/admin/accounts/{p_id}/approve"),
            &[("csrf", &other_page.csrf())],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Without a session at all: back to the login form.
    let mut anon = Browser::new(&srv);
    let r = anon
        .post(
            &format!("/admin/accounts/{p_id}/approve"),
            &[("csrf", &page.csrf())],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(me(&srv, p.s()).await.status, AccountStatus::Pending);
}

#[tokio::test]
async fn approve_reject_disable_enable() {
    let srv = server!(with_admin);
    let p = User::new(&srv, "flowpending").await;
    let q = User::new(&srv, "flowother").await;
    let (p_id, q_id) = (p.id(&srv).await, q.id(&srv).await);
    let mut b = Browser::new(&srv);
    let page = b.login_ok().await;
    assert!(page.body.contains("@flowpending"), "{}", page.body);
    assert!(page.body.contains("@flowother"));
    assert!(page.body.contains("2 waiting · 0 approved · 0 disabled"));
    assert!(
        page.body
            .contains(&format!("/admin/accounts/{p_id}/approve"))
    );
    assert!(
        page.body
            .contains(&format!("/admin/accounts/{q_id}/reject"))
    );

    let (mut events, _) = EventClient::connect_ok(&srv, p.s()).await;
    let r = b.act(&page, p_id, "approve").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), Some("/admin"));
    assert_eq!(
        events.event().await,
        ServerEvent::AccountStatus {
            status: AccountStatus::Approved
        }
    );
    assert_eq!(me(&srv, p.s()).await.status, AccountStatus::Approved);
    let r = b.act(&page, q_id, "reject").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(me(&srv, q.s()).await.status, AccountStatus::Rejected);
    // A stale action (approve the rejected account) changes nothing.
    b.act(&page, q_id, "approve").await;
    assert_eq!(me(&srv, q.s()).await.status, AccountStatus::Rejected);

    let page = b.get("/admin").await;
    assert!(page.body.contains("No one is waiting."));
    assert!(
        page.body
            .contains("0 waiting · 1 approved · 0 disabled · 1 rejected")
    );
    assert!(
        !page.body.contains("@flowother"),
        "rejected accounts are not listed"
    );
    let page = b.get("/admin?tab=approved").await;
    assert!(
        page.body
            .contains(&format!("/admin/accounts/{p_id}/disable"))
    );
    assert!(
        !page.body.contains("@flowother"),
        "rejected accounts are not listed"
    );

    let r = b.act(&page, p_id, "disable").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    srv.get(paths::CONTACTS, p.s())
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    let page = b.get("/admin?tab=disabled").await;
    assert!(page.body.contains("Disabled"));
    assert!(
        page.body
            .contains(&format!("/admin/accounts/{p_id}/enable"))
    );
    b.act(&page, p_id, "enable").await;
    let again: synk_proto::api::SessionResponse = p.dev.login(&srv).await.ok();
    assert_eq!(
        me(&srv, &again.session).await.status,
        AccountStatus::Approved
    );
    let (by,): (Option<String>,) =
        sqlx::query_as("SELECT status_changed_by FROM devices WHERE id = $1")
            .bind(p_id)
            .fetch_one(&srv.state.db)
            .await
            .expect("query");
    assert_eq!(by.as_deref(), Some("admin"));

    // Unknown actions and ids.
    let page = b.get("/admin").await;
    assert_eq!(
        b.act(&page, p_id, "frobnicate").await.status,
        StatusCode::NOT_FOUND
    );

    // Logout ends the session.
    let csrf = page.csrf();
    let r = b.post("/admin/logout", &[("csrf", &csrf)]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let cleared = r.set_cookie("synk_admin").expect("cleared cookie");
    assert!(cleared.contains("Max-Age=0"));
    let page = b.get("/admin").await;
    assert!(page.body.contains("action=\"/admin/login\""));
}

/// Dashboard with approval off, so accounts can use holds right away.
pub fn admin_open(c: &mut synk_server::config::Config) {
    with_admin(c);
    c.require_approval = false;
}

#[tokio::test]
async fn delete_needs_a_session_and_the_csrf_token() {
    let srv = server!(with_admin);
    let p = User::new(&srv, "delguard").await;
    let id = p.id(&srv).await;
    let mut anon = Browser::new(&srv);
    let r = anon
        .get(&format!("/admin/accounts/{id}/confirm-delete"))
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(!r.body.contains("delguard"));
    let mut b = Browser::new(&srv);
    let page = b.login_ok().await;
    for fields in [vec![], vec![("csrf", "nope")]] {
        let r = b
            .post(&format!("/admin/accounts/{id}/delete"), &fields)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    let r = anon
        .post(
            &format!("/admin/accounts/{id}/delete"),
            &[("csrf", &page.csrf())],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(p.id(&srv).await, id, "nothing was deleted");
}

#[tokio::test]
async fn delete_removes_an_account_of_any_status() {
    let srv = server!(with_admin);
    let p = User::new(&srv, "delpending").await;
    let id = p.id(&srv).await;
    let mut b = Browser::new(&srv);
    let page = b.login_ok().await;
    assert!(
        page.body
            .contains(&format!("/admin/accounts/{id}/confirm-delete"))
    );
    let confirm = b.get(&format!("/admin/accounts/{id}/confirm-delete")).await;
    assert_eq!(confirm.status, StatusCode::OK);
    assert!(confirm.body.contains("Delete @delpending?"));
    assert!(confirm.body.contains("cannot be undone"));
    assert!(
        confirm
            .body
            .contains(&format!("action=\"/admin/accounts/{id}/delete\""))
    );
    // Rejected accounts have a tab, and a Delete link.
    b.act(&page, id, "reject").await;
    let rejected = b.get("/admin?tab=rejected").await;
    assert!(rejected.body.contains("@delpending"), "{}", rejected.body);
    let r = b.act(&confirm, id, "delete").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), Some("/admin"));
    srv.get(paths::ME, p.s())
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    assert!(
        crate::contacts::device_id(&srv, "delpending")
            .await
            .is_none()
    );
}

#[tokio::test]
async fn delete_unknown_ids_are_404() {
    let srv = server!(with_admin);
    let mut b = Browser::new(&srv);
    let page = b.login_ok().await;
    assert_eq!(
        b.act(&page, 999_999, "delete").await.status,
        StatusCode::NOT_FOUND
    );
    let r = b.get("/admin/accounts/999999/confirm-delete").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = b.get("/admin/accounts/abc/confirm-delete").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        b.post("/admin/accounts/abc/delete", &[("csrf", &page.csrf())])
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn delete_cascades_and_frees_the_username() {
    let srv = server!(admin_open);
    let (a, bob) = crate::holds::pair(&srv).await;
    let c = User::new(&srv, "carol").await;
    a.add_ok(&srv, "carol").await;
    c.add_ok(&srv, "sender").await;
    // An add from someone the account never added back.
    let d = User::new(&srv, "dave").await;
    d.add_ok(&srv, "sender").await;
    // A hold with objects on both ends, a push token, an invite, a report.
    let held = crate::holds::Held::new(7, 2 * 1024 * 1024);
    let hold = held.create_ok(&srv, &a, &bob).await;
    held.upload_all(&srv, &hold, &a).await;
    assert!(!crate::holds::objects(&srv, &hold).await.is_empty());
    a.invite(&srv).await;
    let report = synk_proto::api::TransferReportRequest {
        transfer_id: synk_proto::ids::TransferId([1; 16]),
        direction: synk_proto::api::ReportDirection::Sent,
        peer: Some(synk_proto::username::Username::parse("receiver").expect("name")),
        file_name: "a.txt".into(),
        size_bytes: 10,
        route: synk_proto::api::ReportRoute::Direct,
        started_at: srv.state.now() - 5,
        finished_at: srv.state.now(),
        duration_ms: 5000,
        avg_bytes_per_sec: None,
        outcome: synk_proto::api::ReportOutcome::Delivered,
    };
    let r = srv
        .post(paths::TRANSFER_REPORT, Some(&report), Some(a.s()))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    // bob's own report about a stays, with the peer cleared.
    let back = synk_proto::api::TransferReportRequest {
        direction: synk_proto::api::ReportDirection::Received,
        peer: Some(synk_proto::username::Username::parse("sender").expect("name")),
        ..report.clone()
    };
    let r = srv
        .post(paths::TRANSFER_REPORT, Some(&back), Some(bob.s()))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    let a_id = a.id(&srv).await;
    let (mut a_events, _) = EventClient::connect_ok(&srv, a.s()).await;
    let (mut bob_events, _) = EventClient::connect_ok(&srv, bob.s()).await;
    let mut b = Browser::new(&srv);
    let page = b.login_ok().await;
    let r = b.act(&page, a_id, "delete").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);

    // Sessions are dead, the event stream is closed, the others forget the account.
    srv.get(paths::CONTACTS, a.s())
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    assert_eq!(a_events.closed().await, Some(event_close::SESSION_ENDED));
    assert_eq!(
        bob_events.event().await,
        ServerEvent::ContactRemoved {
            device_key: a.dev.device_key()
        }
    );
    bob.assert_list(&srv, &[], &[]).await;
    c.assert_list(&srv, &[], &[]).await;
    // Rows are gone, except bob's report (peer cleared).
    let count = |sql: &'static str| {
        let db = srv.state.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&db)
                .await
                .expect("count")
        }
    };
    assert_eq!(count("SELECT count(*) FROM held_files").await, 0);
    assert_eq!(count("SELECT count(*) FROM sessions s JOIN devices d ON d.id = s.device_id WHERE d.username = 'sender'").await, 0);
    assert_eq!(count("SELECT count(*) FROM invites").await, 0);
    assert_eq!(
        count("SELECT count(*) FROM contact_edges WHERE to_username = 'sender'").await,
        0,
        "adds that named the account went with it"
    );
    assert_eq!(
        count("SELECT count(*) FROM transfer_reports WHERE peer_device IS NULL").await,
        1
    );
    assert_eq!(count("SELECT count(*) FROM transfer_reports").await, 1);
    assert!(crate::holds::objects(&srv, &hold).await.is_empty());
    // The username is free at once: the same name registers again, as a new account
    // that nobody is connected to.
    let again = User::new(&srv, "sender").await;
    assert_ne!(again.id(&srv).await, a_id);
    again.assert_list(&srv, &[], &[]).await;
    bob.assert_list(&srv, &[], &[]).await;
    d.assert_list(&srv, &[], &[]).await;
}
