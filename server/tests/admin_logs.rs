//! Nothing secret reaches the logs while the admin dashboard is used (failed and
//! successful logins, an approval, logout), even at TRACE level: no password, no
//! session cookie or its hash, no CSRF token. A failed login is logged, without the
//! password.
//!
//! Its own test binary: it installs a global subscriber (see `tests/logs.rs`).

#[path = "api/support.rs"]
#[allow(dead_code)]
mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, SET_COOKIE};
use synk_server::admin::AdminPassword;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

use support::TestDevice;

const PASSWORD: &str = "log-watch Pa55word!";
const WRONG: &str = "not-the-Pa55word";

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|c| c.strip_prefix(&format!("{name}=")))
        .map(|rest| rest.split(';').next().unwrap_or("").to_owned())
}

fn csrf(body: &str) -> String {
    let marker = "name=\"csrf\" value=\"";
    let at = body.find(marker).expect("CSRF field") + marker.len();
    body[at..at + body[at..].find('"').expect("quote")].to_owned()
}

fn form(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(k, v)| {
            let v: String = v
                .bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                        (b as char).to_string()
                    }
                    _ => format!("%{b:02X}"),
                })
                .collect();
            format!("{k}={v}")
        })
        .collect::<Vec<_>>()
        .join("&")
}

#[tokio::test]
async fn admin_dashboard_logs_nothing_secret() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_env_filter(synk_server::relay::cap_dependency_logs(EnvFilter::new(
            "trace",
        )))
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("only test in this binary");

    let srv = server!(|c: &mut synk_server::config::Config| {
        c.require_approval = true;
        c.admin = Some(AdminPassword::new(PASSWORD).expect("hash"));
    });
    let dev = TestDevice::new();
    dev.register_ok(&srv, "adminlogwatch").await;
    let id: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE username = 'adminlogwatch'")
        .fetch_one(&srv.state.db)
        .await
        .expect("query");

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let url = |p: &str| format!("{}{p}", srv.base);
    let post = |path: String, cookie: String, body: String| {
        http.post(path)
            .header("cookie", cookie)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
    };

    // A failed login, then a good one.
    let mut tokens: Vec<String> = Vec::new();
    let mut session = String::new();
    for password in [WRONG, PASSWORD] {
        let page = http.get(url("/admin")).send().await.expect("form");
        let pre = cookie(page.headers(), "synk_admin_pre").expect("pre cookie");
        let token = csrf(&page.text().await.expect("body"));
        tokens.push(pre.clone());
        let r = post(
            url("/admin/login"),
            format!("synk_admin_pre={pre}"),
            form(&[
                ("csrf", &token),
                ("username", "admin"),
                ("password", password),
            ]),
        )
        .await
        .expect("login");
        if password == PASSWORD {
            assert_eq!(r.status(), StatusCode::SEE_OTHER);
            session = cookie(r.headers(), "synk_admin").expect("session cookie");
        } else {
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
    }
    let page = http
        .get(url("/admin"))
        .header("cookie", format!("synk_admin={session}"))
        .send()
        .await
        .expect("dashboard")
        .text()
        .await
        .expect("body");
    let page_csrf = csrf(&page);
    let r = post(
        url(&format!("/admin/accounts/{id}/approve")),
        format!("synk_admin={session}"),
        form(&[("csrf", &page_csrf)]),
    )
    .await
    .expect("approve");
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    // A username recovery by a second device, approved by the administrator: neither the
    // claim token nor the fingerprints reach the logs.
    let fingerprint = synk_proto::ids::DeviceFingerprint([0xab; 32]);
    let new_device = TestDevice::new();
    let recovery: synk_proto::api::RecoverResponse = new_device
        .recover(
            &srv,
            "adminlogwatch",
            synk_proto::api::DeviceInfo {
                fingerprint,
                platform: "android".into(),
                model: "Pixel 9".into(),
                os: "Android 15".into(),
                name: "Recovered".into(),
            },
        )
        .await
        .ok();
    let recovery_hex = HEXLOWER.encode(recovery.recovery_id.as_bytes());
    let r = post(
        url(&format!("/admin/recoveries/{recovery_hex}/approve")),
        format!("synk_admin={session}"),
        form(&[("csrf", &page_csrf)]),
    )
    .await
    .expect("approve recovery");
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(new_device.login(&srv).await.status, StatusCode::OK);
    let r = post(
        url("/admin/logout"),
        format!("synk_admin={session}"),
        form(&[("csrf", &page_csrf)]),
    )
    .await
    .expect("logout");
    assert_eq!(r.status(), StatusCode::SEE_OTHER);

    let text = String::from_utf8(
        capture
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
    )
    .expect("utf-8 logs");
    assert!(
        text.contains("admin login failed"),
        "logs captured:\n{text}"
    );
    assert!(text.contains("admin logged in"), "logs captured:\n{text}");
    assert!(
        text.contains("account status changed by admin"),
        "logs captured:\n{text}"
    );
    for needle in [PASSWORD, WRONG, "Pa55word", "$argon2"] {
        assert!(
            !text.contains(needle),
            "{needle} appears in the logs:\n{text}"
        );
    }
    let raw = BASE64URL_NOPAD.decode(session.as_bytes()).expect("token");
    let hash = synk_server::crypto::sha256(&[b"synk/admin-session\0", &raw]);
    let mut secrets: Vec<Vec<u8>> = vec![raw, hash.to_vec()];
    for t in tokens.iter().chain([&page_csrf]) {
        secrets.push(BASE64URL_NOPAD.decode(t.as_bytes()).expect("token"));
    }
    secrets.push(recovery.token.as_bytes().to_vec());
    secrets.push(synk_server::db::recovery::token_hash(&recovery.token).to_vec());
    secrets.push(fingerprint.as_bytes().to_vec());
    assert!(
        text.contains("username recovery approved by admin"),
        "logs captured:\n{text}"
    );
    for bytes in &secrets {
        let b64 = BASE64URL_NOPAD.encode(bytes);
        let hex = HEXLOWER.encode(bytes);
        for needle in [b64.as_str(), &b64[..12], hex.as_str(), &hex[..8]] {
            assert!(
                !text.contains(needle),
                "a token appears in the logs:\n{text}"
            );
        }
    }
}
