use reqwest::StatusCode;
use synk_proto::api::{ApiErrorCode, ChallengeResponse, SessionResponse, paths};
use synk_server::jobs;

use crate::server;
use crate::support::TestDevice;

const DAY: i64 = 86_400;

#[tokio::test]
async fn username_is_released_after_90_days_without_login() {
    let srv = server!();
    let old = TestDevice::new();
    let s = old.register_ok(&srv, "wanderer").await;

    // 89 days: nothing happens.
    srv.clock.advance(89 * DAY);
    let r = jobs::run_once(&srv.state).await.expect("job");
    assert_eq!(r.released, 0);

    // A login resets the clock.
    old.login(&srv).await.ok::<SessionResponse>();
    srv.clock.advance(89 * DAY);
    assert_eq!(jobs::run_once(&srv.state).await.expect("job").released, 0);

    // 90 days and a bit after the last login: released, once.
    srv.clock.advance(DAY + 1);
    assert_eq!(jobs::run_once(&srv.state).await.expect("job").released, 1);
    assert_eq!(jobs::run_once(&srv.state).await.expect("job").released, 0);

    // The old device can no longer log in, and its sessions are gone.
    old.login(&srv)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    srv.post::<()>(paths::CERT_CHALLENGE, None, Some(&s.session))
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // The username is free for someone else.
    let new = TestDevice::new();
    let reg = new.register_ok(&srv, "wanderer").await;
    srv.post::<()>(paths::CERT_CHALLENGE, None, Some(&reg.session))
        .await
        .ok::<ChallengeResponse>();
    // ...and the old device still cannot log in (its row stays released).
    old.login(&srv)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}

#[tokio::test]
async fn release_job_is_safe_to_run_concurrently() {
    let srv = server!();
    for i in 0..5 {
        TestDevice::new()
            .register_ok(&srv, &format!("idle{i}"))
            .await;
    }
    srv.clock.advance(91 * DAY);
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..4 {
        let state = srv.state.clone();
        set.spawn(async move { jobs::run_once(&state).await });
    }
    let mut total = 0;
    while let Some(r) = set.join_next().await {
        total += r.expect("task").expect("job").released;
    }
    assert_eq!(total, 5);
}

#[tokio::test]
async fn job_deletes_expired_sessions_and_old_challenges() {
    let srv = server!();
    let dev = TestDevice::new();
    dev.register_ok(&srv, "tidy").await;
    dev.login_challenge(&srv).await;
    srv.clock.advance(2 * DAY);
    let r = jobs::run_once(&srv.state).await.expect("job");
    assert_eq!(r.released, 0);
    assert_eq!(r.sessions_deleted, 1);
    assert_eq!(r.challenges_deleted, 2);
}
