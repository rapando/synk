use reqwest::StatusCode;
use reqwest::header::RETRY_AFTER;
use synk_proto::api::{ApiErrorCode, ChallengeResponse, PROTOCOL_HEADER, paths};
use synk_server::rate_limit::Limit;

use crate::server;
use crate::support::TestDevice;

const JSON: (&str, &str) = ("content-type", "application/json");

#[tokio::test]
async fn health_check() {
    let srv = server!();
    let r = srv
        .http
        .get(format!("{}/healthz", srv.base))
        .send()
        .await
        .expect("request");
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers()
            .get(PROTOCOL_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
}

#[tokio::test]
async fn protocol_header_is_required_and_checked() {
    let srv = server!();
    let body =
        serde_json::json!({ "transport_key": TestDevice::new().transport_key() }).to_string();
    srv.post_raw(paths::LOGIN_CHALLENGE, body.clone(), &[JSON])
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    srv.post_raw(
        paths::LOGIN_CHALLENGE,
        body.clone(),
        &[JSON, (PROTOCOL_HEADER, "2")],
    )
    .await
    .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::UnsupportedVersion);
    srv.post_raw(
        paths::LOGIN_CHALLENGE,
        body.clone(),
        &[JSON, (PROTOCOL_HEADER, "x")],
    )
    .await
    .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::UnsupportedVersion);
    let ok = srv
        .post_raw(
            paths::LOGIN_CHALLENGE,
            body,
            &[JSON, (PROTOCOL_HEADER, "1")],
        )
        .await;
    ok.ok::<ChallengeResponse>();
}

#[tokio::test]
async fn errors_are_api_errors() {
    let srv = server!();
    // Unknown path.
    srv.post_raw("/v1/nope", String::new(), &[(PROTOCOL_HEADER, "1")])
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    // Wrong method.
    let r = srv
        .http
        .get(format!("{}{}", srv.base, paths::LOGIN))
        .header(PROTOCOL_HEADER, "1")
        .send()
        .await
        .expect("request");
    assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
    let e: synk_proto::api::ApiError = r.json().await.expect("ApiError");
    assert_eq!(e.code, ApiErrorCode::BadRequest);
    // Malformed JSON, missing content type, wrong field types.
    srv.post_raw(
        paths::LOGIN_CHALLENGE,
        "{".into(),
        &[JSON, (PROTOCOL_HEADER, "1")],
    )
    .await
    .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    srv.post_raw(
        paths::LOGIN_CHALLENGE,
        "{}".into(),
        &[(PROTOCOL_HEADER, "1")],
    )
    .await
    .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    srv.post_raw(
        paths::LOGIN_CHALLENGE,
        r#"{"transport_key":"AAAA"}"#.into(),
        &[JSON, (PROTOCOL_HEADER, "1")],
    )
    .await
    .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
}

#[tokio::test]
async fn oversized_bodies_are_refused() {
    let srv = server!(|c| c.max_body_bytes = 1024);
    let big = format!(r#"{{"transport_key":"{}"}}"#, "A".repeat(4096));
    srv.post_raw(paths::LOGIN_CHALLENGE, big, &[JSON, (PROTOCOL_HEADER, "1")])
        .await
        .assert_err(StatusCode::PAYLOAD_TOO_LARGE, ApiErrorCode::PayloadTooLarge);
}

#[tokio::test]
async fn register_challenge_is_rate_limited_per_ip() {
    let srv = server!(|c| c.rate_limits.register_challenge_ip = Limit::per_minute(5));
    for i in 0..5 {
        TestDevice::new()
            .register_challenge(&srv, &format!("user{i}"))
            .await
            .ok::<ChallengeResponse>();
    }
    let r = TestDevice::new().register_challenge(&srv, "user5").await;
    let e = r.assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    let retry = e.retry_after_secs.expect("retry_after_secs");
    assert!((1..=60).contains(&retry), "{retry}");
    assert_eq!(
        r.headers.get(RETRY_AFTER).and_then(|v| v.to_str().ok()),
        Some(retry.to_string().as_str())
    );
    // The window passes (fake clock): allowed again.
    srv.clock.advance(i64::from(retry));
    TestDevice::new()
        .register_challenge(&srv, "user6")
        .await
        .ok::<ChallengeResponse>();
}

#[tokio::test]
async fn login_is_rate_limited_per_transport_key() {
    let srv = server!(|c| c.rate_limits.login_key = Limit::per_minute(3));
    let dev = TestDevice::new();
    dev.register_ok(&srv, "eager").await;
    for _ in 0..3 {
        dev.login_challenge(&srv).await;
    }
    let req = synk_proto::api::LoginChallengeRequest {
        transport_key: dev.transport_key(),
    };
    srv.post(paths::LOGIN_CHALLENGE, Some(&req), None)
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    // Another key is not affected.
    TestDevice::new().login_challenge(&srv).await;
}
