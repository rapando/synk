//! Transfer reports (PROTOCOL §8.2 "Transfer reports"): `POST /v1/transfers/report`
//! (auth, approval, validation, rate limit, dedupe, reporter from the session),
//! retention by the maintenance job, and the admin Transfers page.

use reqwest::StatusCode;
use synk_proto::api::{
    ApiErrorCode, ReportDirection, ReportOutcome, ReportRoute, TransferReportRequest, paths,
};
use synk_proto::ids::TransferId;
use synk_proto::username::Username;
use synk_server::db::transfer_reports::{self, NewReport};
use synk_server::jobs;
use synk_server::rate_limit::Limit;

use crate::admin::{Browser, admin_open, with_admin};
use crate::contacts::User;
use crate::server;
use crate::support::{Resp, TestServer};

const DAY: i64 = 86_400;

fn req(srv: &TestServer, n: u8, peer: Option<&str>) -> TransferReportRequest {
    let now = srv.state.now();
    TransferReportRequest {
        transfer_id: TransferId([n; 16]),
        direction: ReportDirection::Sent,
        peer: peer.map(|p| Username::parse(p).expect("username")),
        file_name: "Holiday.JPG".into(),
        size_bytes: 5_000_000,
        route: ReportRoute::Relayed,
        started_at: now - 10,
        finished_at: now,
        duration_ms: 10_000,
        avg_bytes_per_sec: None,
        outcome: ReportOutcome::Delivered,
    }
}

async fn send(srv: &TestServer, body: &TransferReportRequest, u: &User) -> Resp {
    srv.post(paths::TRANSFER_REPORT, Some(body), Some(u.s()))
        .await
}

async fn rows(srv: &TestServer) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM transfer_reports")
        .fetch_one(&srv.state.db)
        .await
        .expect("count")
}

#[tokio::test]
async fn reports_need_an_approved_session() {
    let srv = server!(with_admin);
    let p = User::new(&srv, "reppending").await;
    let body = req(&srv, 1, None);
    srv.post(paths::TRANSFER_REPORT, Some(&body), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    send(&srv, &body, &p)
        .await
        .assert_err(StatusCode::FORBIDDEN, ApiErrorCode::NotApproved);
    assert_eq!(rows(&srv).await, 0);
}

#[tokio::test]
async fn reports_are_validated() {
    let srv = server!();
    let u = User::new(&srv, "repvalid").await;
    let bad = |f: &dyn Fn(&mut TransferReportRequest)| {
        let mut r = req(&srv, 2, None);
        f(&mut r);
        r
    };
    for (what, body) in [
        ("empty name", bad(&|r| r.file_name = String::new())),
        ("256 chars", bad(&|r| r.file_name = "a".repeat(256))),
        ("newline", bad(&|r| r.file_name = "a\nb.txt".into())),
        ("bell", bad(&|r| r.file_name = "a\u{7}.txt".into())),
        ("nul", bad(&|r| r.file_name = "a\0.txt".into())),
        (
            "ends before it starts",
            bad(&|r| r.finished_at = r.started_at - 1),
        ),
        (
            "ends in the far future",
            bad(&|r| r.finished_at = r.started_at + 10 * DAY),
        ),
        ("negative start", bad(&|r| r.started_at = -1)),
        ("size over i64", bad(&|r| r.size_bytes = u64::MAX)),
        ("absurd duration", bad(&|r| r.duration_ms = u64::MAX)),
    ] {
        send(&srv, &body, &u)
            .await
            .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
        assert_eq!(rows(&srv).await, 0, "{what}");
    }
    // Wire-level problems: unknown route, missing field, a bad peer username.
    for json in [
        r#"{"transfer_id":"AAAAAAAAAAAAAAAAAAAAAA","direction":"sent","file_name":"a","size_bytes":1,"route":"teleport","started_at":1,"finished_at":2,"duration_ms":1,"outcome":"saved"}"#,
        r#"{"transfer_id":"AAAAAAAAAAAAAAAAAAAAAA","direction":"sent","file_name":"a"}"#,
        r#"{"transfer_id":"AAAA","direction":"sent","file_name":"a","size_bytes":1,"route":"direct","started_at":1,"finished_at":2,"duration_ms":1,"outcome":"saved"}"#,
        r#"{"transfer_id":"AAAAAAAAAAAAAAAAAAAAAA","direction":"sent","peer":"x","file_name":"a","size_bytes":1,"route":"direct","started_at":1,"finished_at":2,"duration_ms":1,"outcome":"saved"}"#,
    ] {
        let r = srv
            .http
            .post(format!("{}{}", srv.base, paths::TRANSFER_REPORT))
            .header("synk-protocol", "1")
            .header("content-type", "application/json")
            .bearer_auth(u.s().to_base64())
            .body(json)
            .send()
            .await
            .expect("request");
        let r = Resp::from(r).await;
        assert!(r.status.is_client_error(), "{json}: {}", r.status);
    }
    assert_eq!(rows(&srv).await, 0);
    // Limits themselves are fine: 255 multibyte characters.
    let ok = bad(&|r| r.file_name = "é".repeat(255));
    assert_eq!(send(&srv, &ok, &u).await.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn reports_are_stored_once_per_transfer_and_reporter() {
    let srv = server!();
    let a = User::new(&srv, "repsender").await;
    let b = User::new(&srv, "repreceiver").await;
    let a_id = a.id(&srv).await;
    let b_id = b.id(&srv).await;

    // The wire shape the apps use; the body cannot name the reporter (an extra field
    // is ignored), and an unknown peer is stored as no peer.
    let json = format!(
        r#"{{"transfer_id":"{}","direction":"sent","peer":"repreceiver","file_name":"Holiday.JPG","size_bytes":5000000,"route":"held","started_at":{},"finished_at":{},"duration_ms":10000,"outcome":"delivered","reporter_device":{b_id}}}"#,
        TransferId([9; 16]).to_base64(),
        srv.state.now() - 10,
        srv.state.now(),
    );
    let post_json = |body: String, who: &User| {
        let req = srv
            .http
            .post(format!("{}{}", srv.base, paths::TRANSFER_REPORT))
            .header("synk-protocol", "1")
            .header("content-type", "application/json")
            .bearer_auth(who.s().to_base64())
            .body(body);
        async move { Resp::from(req.send().await.expect("request")).await }
    };
    assert_eq!(
        post_json(json.clone(), &a).await.status,
        StatusCode::NO_CONTENT
    );
    // The same transfer from the receiver's side is a second row.
    let mut theirs = req(&srv, 9, Some("repsender"));
    theirs.direction = ReportDirection::Received;
    assert_eq!(send(&srv, &theirs, &b).await.status, StatusCode::NO_CONTENT);
    // A repeat from either side changes nothing.
    assert_eq!(post_json(json, &a).await.status, StatusCode::NO_CONTENT);
    assert_eq!(send(&srv, &theirs, &b).await.status, StatusCode::NO_CONTENT);
    assert_eq!(rows(&srv).await, 2);

    type Stored = (
        i64,
        Option<i64>,
        String,
        String,
        String,
        i64,
        i64,
        String,
        String,
    );
    let stored: Vec<Stored> = sqlx::query_as(
        "SELECT reporter_device, peer_device, direction, file_name, file_ext,
                duration_ms, avg_bytes_per_sec, route, outcome
         FROM transfer_reports ORDER BY id",
    )
    .fetch_all(&srv.state.db)
    .await
    .expect("rows");
    assert_eq!(
        stored[0],
        (
            a_id,
            Some(b_id),
            "sent".into(),
            "Holiday.JPG".into(),
            "jpg".into(),
            10_000,
            500_000,
            "held".into(),
            "delivered".into()
        )
    );
    assert_eq!((stored[1].0, stored[1].1), (b_id, Some(a_id)));
    assert_eq!(stored[1].2, "received");

    // Unknown peers and the reporter's own name resolve to nothing.
    let lost = req(&srv, 10, Some("nobodyhere"));
    assert_eq!(send(&srv, &lost, &a).await.status, StatusCode::NO_CONTENT);
    let own = req(&srv, 11, Some("repsender"));
    assert_eq!(send(&srv, &own, &a).await.status, StatusCode::NO_CONTENT);
    let unresolved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM transfer_reports WHERE peer_device IS NULL")
            .fetch_one(&srv.state.db)
            .await
            .expect("count");
    assert_eq!(unresolved, 2);
}

#[tokio::test]
async fn reports_are_rate_limited_per_device() {
    let srv = server!(|c| c.rate_limits.transfer_report_device = Limit::per_minute(2));
    let a = User::new(&srv, "replimit").await;
    let other = User::new(&srv, "replimit2").await;
    for n in 1..=2 {
        let body = req(&srv, n, None);
        assert_eq!(send(&srv, &body, &a).await.status, StatusCode::NO_CONTENT);
    }
    let body = req(&srv, 3, None);
    send(&srv, &body, &a)
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    assert_eq!(
        send(&srv, &body, &other).await.status,
        StatusCode::NO_CONTENT
    );
    srv.clock.advance(61);
    assert_eq!(send(&srv, &body, &a).await.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn the_maintenance_job_deletes_old_reports() {
    let srv = server!(|c| {
        c.transfer_report_retention_days = 30;
        c.session_ttl_secs = 90 * DAY;
        c.release_after_days = 365;
    });
    let a = User::new(&srv, "repretain").await;
    assert_eq!(
        send(&srv, &req(&srv, 1, None), &a).await.status,
        StatusCode::NO_CONTENT
    );
    srv.clock.advance(20 * DAY);
    assert_eq!(
        send(&srv, &req(&srv, 2, None), &a).await.status,
        StatusCode::NO_CONTENT
    );
    srv.clock.advance(9 * DAY);
    assert_eq!(
        jobs::run_once(&srv.state)
            .await
            .expect("job")
            .reports_deleted,
        0
    );
    assert_eq!(rows(&srv).await, 2);
    srv.clock.advance(2 * DAY);
    // 31 days after the first, 11 after the second.
    assert_eq!(
        jobs::run_once(&srv.state)
            .await
            .expect("job")
            .reports_deleted,
        1
    );
    assert_eq!(rows(&srv).await, 1);
    // Idempotent.
    assert_eq!(
        jobs::run_once(&srv.state)
            .await
            .expect("job")
            .reports_deleted,
        0
    );
    srv.clock.advance(20 * DAY);
    assert_eq!(
        jobs::run_once(&srv.state)
            .await
            .expect("job")
            .reports_deleted,
        1
    );
    assert_eq!(rows(&srv).await, 0);
}

#[tokio::test]
async fn the_transfers_page_lists_newest_first_and_escapes_names() {
    let srv = server!(admin_open);
    let a = User::new(&srv, "pgsender").await;
    let b = User::new(&srv, "pgreceiver").await;
    let c = User::new(&srv, "pgother").await;
    let mut anon = Browser::new(&srv);
    let r = anon.get("/admin/transfers").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "login first");

    let mut first = req(&srv, 1, Some("pgreceiver"));
    first.file_name = "<script>alert(1)</script>.PNG".into();
    assert_eq!(send(&srv, &first, &a).await.status, StatusCode::NO_CONTENT);
    srv.clock.advance(60);
    let mut second = req(&srv, 2, Some("pgsender"));
    second.direction = ReportDirection::Received;
    second.file_name = "second \"quoted\" & <b>.txt".into();
    second.route = ReportRoute::Held;
    second.outcome = ReportOutcome::Saved;
    assert_eq!(send(&srv, &second, &b).await.status, StatusCode::NO_CONTENT);
    srv.clock.advance(60);
    let third = req(&srv, 3, None);
    assert_eq!(send(&srv, &third, &c).await.status, StatusCode::NO_CONTENT);

    let mut br = Browser::new(&srv);
    let dash = br.login_ok().await;
    let page = br.get("/admin/transfers").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("<h1>Transfers</h1>"));
    assert!(
        page.body.contains("appears only if a device"),
        "says reports are optional"
    );
    assert!(page.body.contains("never sent to the server"));
    // Escaped, never raw.
    assert!(!page.body.contains("<script>"), "{}", page.body);
    assert!(
        page.body
            .contains("&lt;script&gt;alert(1)&lt;/script&gt;.PNG")
    );
    assert!(
        page.body
            .contains("second &quot;quoted&quot; &amp; &lt;b&gt;.txt")
    );
    assert!(!page.body.contains("<b>"));
    // Newest first, with sender and receiver in the right columns.
    let at = |s: &str| page.body.find(s).expect(s);
    assert!(at("@pgother") < at("second &quot;") && at("second &quot;") < at("&lt;script&gt;"));
    assert!(page.body.contains("<td class=\"user\">@pgsender</td><td class=\"user\">@pgreceiver</td><td class=\"name\">&lt;script"));
    assert!(page.body.contains("<td class=\"user\">@pgsender</td><td class=\"user\">@pgreceiver</td><td class=\"name\">second"));
    assert!(
        page.body
            .contains("<td class=\"user\">@pgother</td><td class=\"user\">unknown</td>")
    );
    assert!(page.body.contains(">png<"), "lowercase type");
    assert!(page.body.contains("5.0 MB"));
    assert!(page.body.contains("10 s"));
    assert!(page.body.contains("500 KB/s"));
    assert!(page.body.contains("relayed") && page.body.contains("held"));
    assert!(page.body.contains("delivered") && page.body.contains("saved"));
    // Filters.
    let only = br.get("/admin/transfers?user=%40PGOther").await;
    assert!(only.body.contains("@pgother") && !only.body.contains("&lt;script"));
    let both = br.get("/admin/transfers?user=pgreceiver").await;
    assert!(both.body.contains("&lt;script") && both.body.contains("second &quot;"));
    assert!(!both.body.contains("@pgother</td>"));
    let none = br.get("/admin/transfers?user=nobody").await;
    assert!(none.body.contains("No reported transfers match."));
    // The filter value is escaped in the form.
    let xss = br.get("/admin/transfers?user=%22%3E%3Cscript%3E").await;
    assert!(!xss.body.contains("<script>"));
    // Per-account counts on the dashboard.
    let approved = br.get("/admin?tab=approved").await;
    assert!(
        approved
            .body
            .contains("/admin/transfers?user=pgsender\">1</a>")
    );
    assert!(
        approved
            .body
            .contains("/admin/transfers?user=pgother\">1</a>")
    );
    assert!(dash.body.contains("href=\"/admin/transfers\""));
}

#[tokio::test]
async fn the_transfers_page_pages_by_size() {
    let srv = server!(admin_open);
    let a = User::new(&srv, "pgpager").await;
    let a_id = a.id(&srv).await;
    let now = srv.state.now();
    for n in 0..27u8 {
        let r = NewReport {
            transfer_id: TransferId([n; 16]),
            reporter: a_id,
            peer: None,
            direction: ReportDirection::Sent,
            file_name: format!("file-{n:02}.bin"),
            file_ext: "bin".into(),
            size_bytes: 1,
            route: ReportRoute::Direct,
            started_at: now,
            finished_at: now,
            duration_ms: 0,
            avg_bytes_per_sec: 0,
            outcome: ReportOutcome::Saved,
            reported_at: now + i64::from(n),
        };
        assert!(
            transfer_reports::insert(&srv.state.db, &r)
                .await
                .expect("insert")
        );
    }
    let mut br = Browser::new(&srv);
    br.login_ok().await;
    let p0 = br.get("/admin/transfers?size=25").await;
    assert!(p0.body.contains("file-26.bin") && p0.body.contains("file-02.bin"));
    assert!(!p0.body.contains("file-01.bin"));
    assert!(p0.body.contains("page=1\">Older"));
    assert!(!p0.body.contains(">Newer<"));
    let p1 = br.get("/admin/transfers?size=25&page=1").await;
    assert!(p1.body.contains("file-01.bin") && p1.body.contains("file-00.bin"));
    assert!(!p1.body.contains("file-02.bin"));
    assert!(p1.body.contains("page=0\">Newer") && !p1.body.contains(">Older<"));
    // Unknown sizes fall back to the default (50): everything on one page.
    let all = br.get("/admin/transfers?size=7").await;
    assert!(all.body.contains("file-00.bin") && !all.body.contains(">Older<"));
}
