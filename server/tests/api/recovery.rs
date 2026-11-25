//! Username recovery (PROTOCOL §3.3 "Recover username"): device info at registration,
//! the request, the administrator's approval in the dashboard, and what approval
//! replaces and deletes.

use reqwest::StatusCode;
use synk_proto::api::{
    ApiErrorCode, DeviceInfo, RecoverClaim, RecoverResponse, RecoverStatusResponse, RecoveryStatus,
    SessionResponse, paths,
};
use synk_proto::ids::{DeviceFingerprint, RecoveryId, RecoveryToken};
use synk_server::clock::Clock;
use synk_server::db::contacts;
use synk_server::jobs;
use synk_server::rate_limit::Limit;

use crate::admin::{Browser, Page, admin_open};
use crate::contacts::{User, device_id};
use crate::holds::{Held, objects, pair};
use crate::server;
use crate::support::{TestDevice, TestServer};

const DAY: i64 = 86_400;

fn setup(c: &mut synk_server::config::Config) {
    admin_open(c);
    // Sessions outlive the days some tests skip.
    c.session_ttl_secs = 60 * DAY;
}

fn info(fp: u8, model: &str, name: &str) -> DeviceInfo {
    DeviceInfo {
        fingerprint: DeviceFingerprint([fp; 32]),
        platform: "android".into(),
        model: model.into(),
        os: "Android 15".into(),
        name: name.into(),
    }
}

fn hex(id: &RecoveryId) -> String {
    data_encoding::HEXLOWER.encode(id.as_bytes())
}

/// A user registered with device info.
async fn owner(srv: &TestServer, name: &'static str, fp: u8) -> User {
    let dev = TestDevice::new();
    let reg: SessionResponse = dev
        .register_with(srv, name, info(fp, "Pixel 8", "Old phone"))
        .await
        .ok();
    User { dev, reg, name }
}

async fn request(srv: &TestServer, name: &str, fp: u8) -> (TestDevice, RecoverResponse) {
    let dev = TestDevice::new();
    let res: RecoverResponse = dev
        .recover(srv, name, info(fp, "Pixel 9", "New phone"))
        .await
        .ok();
    (dev, res)
}

async fn status(srv: &TestServer, r: &RecoverResponse) -> RecoveryStatus {
    let claim = RecoverClaim {
        recovery_id: r.recovery_id,
        token: r.token,
    };
    let res: RecoverStatusResponse = srv
        .post(paths::RECOVER_STATUS, Some(&claim), None)
        .await
        .ok();
    res.status
}

/// Opens the confirm page and approves, as the administrator does.
async fn approve(b: &mut Browser<'_>, id: &RecoveryId) -> Page {
    let h = hex(id);
    let confirm = b
        .get(&format!("/admin/recoveries/{h}/confirm-approve"))
        .await;
    if confirm.status != StatusCode::OK {
        // No longer open: there is no form to submit.
        return confirm;
    }
    let csrf = confirm.csrf();
    b.post(
        &format!("/admin/recoveries/{h}/approve"),
        &[("csrf", &csrf)],
    )
    .await
}

async fn reject(b: &mut Browser<'_>, id: &RecoveryId) -> Page {
    let page = b.get("/admin?tab=recoveries").await;
    let csrf = page.csrf();
    b.post(
        &format!("/admin/recoveries/{}/reject", hex(id)),
        &[("csrf", &csrf)],
    )
    .await
}

async fn db_status(srv: &TestServer, id: &RecoveryId) -> String {
    sqlx::query_scalar("SELECT status FROM recovery_requests WHERE id = $1")
        .bind(id.as_bytes().as_slice())
        .fetch_one(&srv.state.db)
        .await
        .expect("query")
}

#[tokio::test]
async fn registration_stores_device_info_and_works_without_it() {
    let srv = server!();
    let a = TestDevice::new();
    let mut i = info(1, "  Pixel 8  ", "Sam's phone");
    i.platform = "Windows".into();
    a.register_with(&srv, "withinfo", i)
        .await
        .ok::<SessionResponse>();
    let fp: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT fingerprint FROM devices WHERE username = 'withinfo'")
            .fetch_one(&srv.state.db)
            .await
            .expect("row");
    assert_eq!(fp.as_deref(), Some([1u8; 32].as_slice()));
    let text: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT platform, model || '|' || os || '|' || device_name FROM devices
         WHERE username = 'withinfo'",
    )
    .fetch_one(&srv.state.db)
    .await
    .expect("row");
    assert_eq!(
        (text.0.as_deref(), text.1.as_deref()),
        (Some("other"), Some("Pixel 8|Android 15|Sam's phone")),
        "trimmed; an unknown platform is 'other'"
    );
    let mut ios = info(2, "iPhone", "x");
    ios.platform = "iOS".into();
    TestDevice::new()
        .register_with(&srv, "iosuser", ios)
        .await
        .ok::<SessionResponse>();
    let p: Option<String> =
        sqlx::query_scalar("SELECT platform FROM devices WHERE username = 'iosuser'")
            .fetch_one(&srv.state.db)
            .await
            .expect("row");
    assert_eq!(p.as_deref(), Some("ios"));

    // An old client sends no device: everything stays NULL.
    TestDevice::new().register_ok(&srv, "noinfo").await;
    let row: (Option<Vec<u8>>, Option<String>) =
        sqlx::query_as("SELECT fingerprint, platform FROM devices WHERE username = 'noinfo'")
            .fetch_one(&srv.state.db)
            .await
            .expect("row");
    assert_eq!(row, (None, None));

    // Too long, or control characters: refused, and the challenge is not used up.
    let d = TestDevice::new();
    for bad in [
        "x".repeat(65),
        "bad\u{7}name".to_owned(),
        "line\nbreak".to_owned(),
    ] {
        d.register_with(&srv, "badinfo", info(3, "m", &bad))
            .await
            .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    }
    let ok = "x".repeat(64);
    d.register_with(&srv, "badinfo", info(3, "m", &ok))
        .await
        .ok::<SessionResponse>();
}

#[tokio::test]
async fn recovery_end_to_end() {
    let srv = server!(setup);
    let (sender, receiver) = pair(&srv).await;
    let receiver_id = receiver.id(&srv).await;
    assert!(crate::contacts::connected(&srv, &sender, &receiver).await);
    // A file held for the receiver (sealed for its old keys).
    let held = Held::new(3, 1 << 20);
    let hold = held.create_ok(&srv, &sender, &receiver).await;
    held.upload_all(&srv, &hold, &sender).await;
    assert!(!objects(&srv, &hold).await.is_empty());

    // The device was wiped: a new one asks for the username.
    let (new, rr) = request(&srv, receiver.name, 9).await;
    assert_eq!(status(&srv, &rr).await, RecoveryStatus::Pending);
    assert_eq!(rr.expires_at, srv.clock.now() + 14 * DAY);
    new.login(&srv)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    // Until approval nothing changed for the owner.
    let _: SessionResponse = receiver.dev.login(&srv).await.ok();

    let mut admin = Browser::new(&srv);
    admin.login_ok().await;
    let r = approve(&mut admin, &rr.recovery_id).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(status(&srv, &rr).await, RecoveryStatus::Approved);

    // The username belongs to the new key: it logs in as usual.
    let login: SessionResponse = new.login(&srv).await.ok();
    assert_eq!(login.username.as_str(), receiver.name);
    assert_eq!(login.cert.device_key, new.device_key());
    assert_eq!(login.cert.generation, 1);
    assert_eq!(
        crate::approval::me(&srv, &login.session).await.status,
        synk_proto::api::AccountStatus::Approved
    );
    // The old key and its sessions are dead.
    receiver
        .dev
        .login(&srv)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    srv.get(paths::CONTACTS, receiver.s())
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // The row, its contact edges and the username stayed.
    assert_eq!(device_id(&srv, receiver.name).await, Some(receiver_id));
    assert!(
        contacts::are_connected(&srv.state.db, sender.id(&srv).await, receiver_id)
            .await
            .expect("query")
    );
    let list = sender.list(&srv).await;
    assert_eq!(list.contacts.len(), 1);
    assert_eq!(list.contacts[0].device_key, new.device_key());
    // The new session sees the same contact.
    let mine: synk_proto::api::ContactList = srv.get(paths::CONTACTS, &login.session).await.ok();
    assert_eq!(mine.contacts.len(), 1);
    assert_eq!(mine.contacts[0].username.as_str(), sender.name);

    // Held files addressed to the old key are gone, rows and objects.
    assert!(objects(&srv, &hold).await.is_empty());
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM held_files WHERE receiver_device = $1")
        .bind(receiver_id)
        .fetch_one(&srv.state.db)
        .await
        .expect("count");
    assert_eq!(n, 0);
    srv.get(&format!("/v1/holds/{}", hold.to_base64()), sender.s())
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
}

#[tokio::test]
async fn approval_drops_push_tokens_and_closes_other_requests() {
    let srv = server!(setup);
    let a = owner(&srv, "pushowner", 1).await;
    sqlx::query(
        "INSERT INTO push_tokens (device_id, platform, token_hash, token, updated_at)
         VALUES ($1, 'android_fcm', sha256('tok'::bytea), 'tok', 0)",
    )
    .bind(a.id(&srv).await)
    .execute(&srv.state.db)
    .await
    .expect("push token");
    let (_n1, r1) = request(&srv, "pushowner", 2).await;
    let (n2, r2) = request(&srv, "pushowner", 3).await;
    let mut admin = Browser::new(&srv);
    admin.login_ok().await;
    approve(&mut admin, &r2.recovery_id).await;
    assert_eq!(status(&srv, &r2).await, RecoveryStatus::Approved);
    assert_eq!(status(&srv, &r1).await, RecoveryStatus::Closed);
    let tokens: i64 = sqlx::query_scalar("SELECT count(*) FROM push_tokens")
        .fetch_one(&srv.state.db)
        .await
        .expect("count");
    assert_eq!(tokens, 0);
    // The device info of the new device replaced the old one.
    let (model, fp): (String, Vec<u8>) =
        sqlx::query_as("SELECT model, fingerprint FROM devices WHERE username = 'pushowner'")
            .fetch_one(&srv.state.db)
            .await
            .expect("row");
    assert_eq!((model.as_str(), fp), ("Pixel 9", vec![3u8; 32]));
    let _: SessionResponse = n2.login(&srv).await.ok();
    // Approving again, or rejecting, a decided request does nothing.
    let again = approve(&mut admin, &r2.recovery_id).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn reject_leaves_the_owner_alone() {
    let srv = server!(setup);
    let a = owner(&srv, "rejectme", 1).await;
    let (n, r) = request(&srv, "rejectme", 2).await;
    let mut admin = Browser::new(&srv);
    admin.login_ok().await;
    let res = reject(&mut admin, &r.recovery_id).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    assert_eq!(status(&srv, &r).await, RecoveryStatus::Rejected);
    n.login(&srv)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    let _: SessionResponse = a.dev.login(&srv).await.ok();
    // A decided request cannot be decided again.
    assert_eq!(
        reject(&mut admin, &r.recovery_id).await.status,
        StatusCode::CONFLICT
    );
    let page = admin.get("/admin?tab=recoveries").await;
    assert!(page.body.contains("Rejected") && page.body.contains("History"));
}

#[tokio::test]
async fn a_free_username_cannot_be_recovered() {
    let srv = server!(setup);
    let d = TestDevice::new();
    d.recover_challenge(&srv, "nobodyhere")
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    // The owner disappears between the challenge and the request.
    let a = owner(&srv, "vanishing", 1).await;
    let ch: synk_proto::api::ChallengeResponse = d.recover_challenge(&srv, "vanishing").await.ok();
    let req = d.recover_request(&ch, "vanishing", info(2, "m", "n"));
    let id = a.id(&srv).await;
    sqlx::query("DELETE FROM devices WHERE id = $1")
        .bind(id)
        .execute(&srv.state.db)
        .await
        .expect("delete");
    srv.post(paths::RECOVER, Some(&req), None)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
}

#[tokio::test]
async fn an_active_device_cannot_ask_for_another_username() {
    let srv = server!(setup);
    owner(&srv, "firstuser", 1).await;
    let busy = owner(&srv, "seconduser", 2).await;
    // `busy` already owns a username: its keys are an active device's.
    let ch: synk_proto::api::ChallengeResponse =
        busy.dev.recover_challenge(&srv, "firstuser").await.ok();
    let req = busy
        .dev
        .recover_request(&ch, "firstuser", info(2, "m", "n"));
    srv.post(paths::RECOVER, Some(&req), None)
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
}

#[tokio::test]
async fn challenges_are_single_use_and_bound_to_the_request() {
    let srv = server!(setup);
    owner(&srv, "replayed", 1).await;
    let d = TestDevice::new();
    let ch: synk_proto::api::ChallengeResponse = d.recover_challenge(&srv, "replayed").await.ok();
    let req = d.recover_request(&ch, "replayed", info(2, "m", "n"));
    srv.post(paths::RECOVER, Some(&req), None)
        .await
        .ok::<RecoverResponse>();
    srv.post(paths::RECOVER, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // A registration challenge does not open a recovery (and the other way round).
    let other = TestDevice::new();
    let reg_ch: synk_proto::api::ChallengeResponse =
        other.register_challenge(&srv, "freename").await.ok();
    let mut bad = other.recover_request(&reg_ch, "replayed", info(3, "m", "n"));
    bad.challenge_id = reg_ch.challenge_id;
    srv.post(paths::RECOVER, Some(&bad), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    let rec_ch: synk_proto::api::ChallengeResponse =
        other.recover_challenge(&srv, "replayed").await.ok();
    let mut reg = other.register_request(&rec_ch, "freename");
    reg.challenge_id = rec_ch.challenge_id;
    srv.post(paths::REGISTER, Some(&reg), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // A proof for a different nonce does not verify.
    let third = TestDevice::new();
    let c1: synk_proto::api::ChallengeResponse =
        third.recover_challenge(&srv, "replayed").await.ok();
    let c2: synk_proto::api::ChallengeResponse =
        third.recover_challenge(&srv, "replayed").await.ok();
    let mut mixed = third.recover_request(&c1, "replayed", info(4, "m", "n"));
    mixed.challenge_id = c2.challenge_id;
    srv.post(paths::RECOVER, Some(&mixed), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}

#[tokio::test]
async fn status_and_cancel_need_the_token() {
    let srv = server!(setup);
    owner(&srv, "claimcheck", 1).await;
    let (_n, r) = request(&srv, "claimcheck", 2).await;
    let wrong_token = RecoverClaim {
        recovery_id: r.recovery_id,
        token: RecoveryToken([7; 32]),
    };
    let wrong_id = RecoverClaim {
        recovery_id: RecoveryId([7; 16]),
        token: r.token,
    };
    for path in [paths::RECOVER_STATUS, paths::RECOVER_CANCEL] {
        let a = srv.post(path, Some(&wrong_token), None).await;
        let b = srv.post(path, Some(&wrong_id), None).await;
        a.assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
        b.assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
        assert_eq!(a.body, b.body, "a wrong id and a wrong token look the same");
    }
    assert_eq!(status(&srv, &r).await, RecoveryStatus::Pending);
    // Only the hash is stored.
    let stored: Vec<u8> = sqlx::query_scalar("SELECT token_hash FROM recovery_requests")
        .fetch_one(&srv.state.db)
        .await
        .expect("row");
    assert_ne!(stored.as_slice(), r.token.as_bytes().as_slice());
    // Cancel, twice (idempotent), then the request reads as closed.
    let claim = RecoverClaim {
        recovery_id: r.recovery_id,
        token: r.token,
    };
    for _ in 0..2 {
        let res = srv.post(paths::RECOVER_CANCEL, Some(&claim), None).await;
        assert_eq!(res.status, StatusCode::NO_CONTENT);
    }
    assert_eq!(status(&srv, &r).await, RecoveryStatus::Closed);
    let mut admin = Browser::new(&srv);
    admin.login_ok().await;
    assert_eq!(
        approve(&mut admin, &r.recovery_id).await.status,
        StatusCode::NOT_FOUND,
        "a withdrawn request cannot be approved"
    );
}

#[tokio::test]
async fn the_same_key_replaces_its_open_request() {
    let srv = server!(setup);
    owner(&srv, "again", 1).await;
    let d = TestDevice::new();
    let first: RecoverResponse = d.recover(&srv, "again", info(2, "m", "first")).await.ok();
    let second: RecoverResponse = d.recover(&srv, "again", info(2, "m", "second")).await.ok();
    assert_ne!(first.recovery_id, second.recovery_id);
    assert_eq!(status(&srv, &first).await, RecoveryStatus::Closed);
    assert_eq!(status(&srv, &second).await, RecoveryStatus::Pending);
    let mut admin = Browser::new(&srv);
    let page = admin.login_ok().await;
    assert!(page.body.contains("Recoveries<span class=\"n\">1</span>"));
}

#[tokio::test]
async fn open_requests_per_username_are_capped() {
    let srv = server!(|c: &mut synk_server::config::Config| {
        setup(c);
        c.recovery_max_open_per_username = 2;
    });
    owner(&srv, "capped", 1).await;
    owner(&srv, "uncapped", 1).await;
    let (_a, _ra) = request(&srv, "capped", 2).await;
    let (_b, rb) = request(&srv, "capped", 3).await;
    let c = TestDevice::new();
    c.recover(&srv, "capped", info(4, "m", "n"))
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    // Another username has its own budget.
    request(&srv, "uncapped", 5).await;
    // Withdrawing one makes room.
    let claim = RecoverClaim {
        recovery_id: rb.recovery_id,
        token: rb.token,
    };
    srv.post(paths::RECOVER_CANCEL, Some(&claim), None).await;
    c.recover(&srv, "capped", info(4, "m", "n"))
        .await
        .ok::<RecoverResponse>();
}

#[tokio::test]
async fn unanswered_requests_expire_with_the_clock() {
    let srv = server!(|c: &mut synk_server::config::Config| {
        setup(c);
        c.recovery_max_open_per_username = 1;
    });
    owner(&srv, "slowadmin", 1).await;
    let (n, r) = request(&srv, "slowadmin", 2).await;
    assert_eq!(status(&srv, &r).await, RecoveryStatus::Pending);
    // The cap counts it while it is open.
    TestDevice::new()
        .recover(&srv, "slowadmin", info(3, "m", "n"))
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);

    srv.clock.advance(14 * DAY + 1);
    assert_eq!(status(&srv, &r).await, RecoveryStatus::Closed);
    let mut admin = Browser::new(&srv);
    let page = admin.login_ok().await;
    assert!(page.body.contains("Recoveries<span class=\"n\">0</span>"));
    let page = admin.get("/admin?tab=recoveries").await;
    assert!(page.body.contains("No recovery requests are open."));
    // Approving an expired request does nothing.
    let res = approve(&mut admin, &r.recovery_id).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    n.login(&srv)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    // The cap no longer counts it, and the maintenance job closes it for good.
    assert_eq!(db_status(&srv, &r.recovery_id).await, "pending");
    assert_eq!(
        jobs::run_once(&srv.state)
            .await
            .expect("job")
            .recoveries_closed,
        1
    );
    assert_eq!(db_status(&srv, &r.recovery_id).await, "closed");
    TestDevice::new()
        .recover(&srv, "slowadmin", info(3, "m", "n"))
        .await
        .ok::<RecoverResponse>();
}

#[tokio::test]
async fn the_dashboard_compares_the_devices() {
    let srv = server!(setup);
    owner(&srv, "samedev", 5).await;
    owner(&srv, "otherdev", 6).await;
    TestDevice::new().register_ok(&srv, "nodev").await;
    let (_s, rs) = request(&srv, "samedev", 5).await;
    let hostile = TestDevice::new();
    let mut evil = info(7, "\"><img src=x>", "<script>alert(1)</script>");
    evil.os = "Android & <b>15</b>".into();
    let ro: RecoverResponse = hostile.recover(&srv, "otherdev", evil).await.ok();
    let (_n, rn) = request(&srv, "nodev", 8).await;

    let mut admin = Browser::new(&srv);
    admin.login_ok().await;
    let page = admin.get("/admin?tab=recoveries").await;
    assert_eq!(page.status, StatusCode::OK);
    let b = &page.body;
    assert!(b.contains("Recoveries<span class=\"n\">3</span>"));
    for name in ["@samedev", "@otherdev", "@nodev"] {
        assert!(b.contains(name), "{name}");
    }
    // (a) equal fingerprints: a quiet note, nothing alarming for that username.
    assert!(b.contains("verdict same"));
    // (b) different: the rose warning, with the username.
    assert!(b.contains(
        "Different device \u{2014} the fingerprint does not match the one stored when \
         @otherdev registered. Approve only if you know this is the same person."
    ));
    assert_eq!(b.matches("verdict different").count(), 1);
    // (c) the owner has no fingerprint on record: amber.
    assert!(b.contains("No fingerprint on record, cannot compare."));
    assert_eq!(b.matches("verdict unknown").count(), 1);
    // The first 8 hex characters of each fingerprint, both devices.
    for fp in ["05050505", "06060606", "07070707", "08080808"] {
        assert!(b.contains(fp), "{fp}");
    }
    assert!(!b.contains("0505050505050505"), "only a short prefix");
    // Everything user-controlled is escaped.
    assert!(!b.contains("<script>alert(1)") && !b.contains("<img src=x>") && !b.contains("<b>15"));
    assert!(b.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(b.contains("Android &amp; &lt;b&gt;15&lt;/b&gt;"));
    // Both devices side by side: owner and requester details, registered, last login.
    for label in [
        "Current owner",
        "Requesting device",
        "Registered",
        "Last login",
        "Pixel 8",
    ] {
        assert!(b.contains(label), "{label}");
    }
    assert!(b.contains(&format!(
        "/admin/recoveries/{}/confirm-approve",
        hex(&ro.recovery_id)
    )));
    assert!(b.contains(&format!(
        "/admin/recoveries/{}/reject",
        hex(&rs.recovery_id)
    )));

    // The confirm page repeats the warning for (b) and (c), and not for (a).
    let confirm = |id: &RecoveryId| format!("/admin/recoveries/{}/confirm-approve", hex(id));
    let c = admin.get(&confirm(&ro.recovery_id)).await;
    assert!(
        c.body
            .contains("Different device \u{2014} the fingerprint does not match")
    );
    assert!(c.body.contains("&lt;script&gt;") && !c.body.contains("<script>alert"));
    assert!(c.body.contains("action=\"/admin/recoveries/"));
    let c = admin.get(&confirm(&rn.recovery_id)).await;
    assert!(c.body.contains("No fingerprint on record, cannot compare."));
    let c = admin.get(&confirm(&rs.recovery_id)).await;
    assert!(!c.body.contains("Different device") && !c.body.contains("No fingerprint on record"));
    assert!(c.body.contains("Same device"));

    // The history lists decisions.
    approve(&mut admin, &rs.recovery_id).await;
    reject(&mut admin, &ro.recovery_id).await;
    let page = admin.get("/admin?tab=recoveries").await;
    assert!(page.body.contains("Approved") && page.body.contains("Rejected"));
    assert!(page.body.contains("Recoveries<span class=\"n\">1</span>"));
}

#[tokio::test]
async fn approval_is_refused_when_nothing_is_left_to_recover() {
    let srv = server!(setup);
    // The owner was deleted after the request.
    let a = owner(&srv, "goneowner", 1).await;
    let (_n, r) = request(&srv, "goneowner", 2).await;
    let mut admin = Browser::new(&srv);
    let page = admin.login_ok().await;
    admin.act(&page, a.id(&srv).await, "delete").await;
    let res = approve(&mut admin, &r.recovery_id).await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert!(res.body.contains("no owner any more"), "{}", res.body);
    assert_eq!(db_status(&srv, &r.recovery_id).await, "pending");

    // The requesting keys were registered as another account meanwhile.
    owner(&srv, "keyowner", 1).await;
    let (n2, r2) = request(&srv, "keyowner", 3).await;
    n2.register_ok(&srv, "someoneelse").await;
    let res = approve(&mut admin, &r2.recovery_id).await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert!(
        res.body.contains("belong to another account"),
        "{}",
        res.body
    );
    assert_eq!(db_status(&srv, &r2.recovery_id).await, "pending");
    // Nothing of the owner changed.
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM devices WHERE username = 'keyowner' AND fingerprint = $1",
    )
    .bind([1u8; 32].as_slice())
    .fetch_one(&srv.state.db)
    .await
    .expect("count");
    assert_eq!(n, 1);
}

#[tokio::test]
async fn recovery_posts_need_the_admin_session_and_csrf() {
    let srv = server!(setup);
    owner(&srv, "guarded", 1).await;
    let (_n, r) = request(&srv, "guarded", 2).await;
    let path = format!("/admin/recoveries/{}/approve", hex(&r.recovery_id));
    // No session: back to the login form, nothing changes.
    let mut anon = Browser::new(&srv);
    let res = anon.post(&path, &[("csrf", "x")]).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
    let mut admin = Browser::new(&srv);
    admin.login_ok().await;
    let res = admin.post(&path, &[("csrf", "wrong")]).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(admin.post(&path, &[]).await.status, StatusCode::FORBIDDEN);
    assert_eq!(db_status(&srv, &r.recovery_id).await, "pending");
    // Unknown ids and actions.
    let page = admin.get("/admin?tab=recoveries").await;
    let csrf = page.csrf();
    for bad in ["zz", "00"] {
        let res = admin
            .post(
                &format!("/admin/recoveries/{bad}/approve"),
                &[("csrf", &csrf)],
            )
            .await;
        assert_eq!(res.status, StatusCode::NOT_FOUND);
    }
    let res = admin
        .post(
            &format!("/admin/recoveries/{}/frobnicate", hex(&r.recovery_id)),
            &[("csrf", &csrf)],
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    // The confirm page needs a session too.
    let res = anon
        .get(&format!(
            "/admin/recoveries/{}/confirm-approve",
            hex(&r.recovery_id)
        ))
        .await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn recovery_calls_are_rate_limited_by_ip() {
    let srv = server!(|c: &mut synk_server::config::Config| {
        setup(c);
        c.rate_limits.recover_challenge_ip = Limit::per_minute(2);
        c.rate_limits.recover_status_ip = Limit::per_minute(2);
    });
    owner(&srv, "limited", 1).await;
    let d = TestDevice::new();
    d.recover_challenge(&srv, "limited")
        .await
        .ok::<synk_proto::api::ChallengeResponse>();
    d.recover_challenge(&srv, "limited")
        .await
        .ok::<synk_proto::api::ChallengeResponse>();
    d.recover_challenge(&srv, "limited")
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    let claim = RecoverClaim {
        recovery_id: RecoveryId([1; 16]),
        token: RecoveryToken([1; 32]),
    };
    for _ in 0..2 {
        srv.post(paths::RECOVER_STATUS, Some(&claim), None)
            .await
            .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    }
    srv.post(paths::RECOVER_STATUS, Some(&claim), None)
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    srv.post(paths::RECOVER_CANCEL, Some(&claim), None)
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
}
