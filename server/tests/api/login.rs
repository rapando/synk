use reqwest::StatusCode;
use synk_proto::api::{ApiErrorCode, ChallengeResponse, LoginRequest, SessionResponse, paths};

use crate::server;
use crate::support::TestDevice;

#[tokio::test]
async fn replayed_login_is_rejected() {
    let srv = server!();
    let dev = TestDevice::new();
    dev.register_ok(&srv, "replay").await;
    let ch = dev.login_challenge(&srv).await;
    let req = dev.login_request(&ch);
    srv.post(paths::LOGIN, Some(&req), None)
        .await
        .ok::<SessionResponse>();
    srv.post(paths::LOGIN, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}

#[tokio::test]
async fn concurrent_reuse_of_one_challenge_has_one_winner() {
    let srv = server!();
    let dev = TestDevice::new();
    dev.register_ok(&srv, "twice").await;
    let ch = dev.login_challenge(&srv).await;
    let req = dev.login_request(&ch);
    let (a, b) = tokio::join!(
        srv.post(paths::LOGIN, Some(&req), None),
        srv.post(paths::LOGIN, Some(&req), None),
    );
    assert_eq!(
        [a.status.is_success(), b.status.is_success()]
            .iter()
            .filter(|x| **x)
            .count(),
        1
    );
}

#[tokio::test]
async fn expired_login_challenge() {
    let srv = server!();
    let dev = TestDevice::new();
    dev.register_ok(&srv, "late").await;
    let ch = dev.login_challenge(&srv).await;
    srv.clock.advance(61);
    srv.post(paths::LOGIN, Some(&dev.login_request(&ch)), None)
        .await
        .assert_err(StatusCode::GONE, ApiErrorCode::Expired);
}

#[tokio::test]
async fn login_challenge_is_bound_to_the_transport_key() {
    let srv = server!();
    let alice = TestDevice::new();
    let bob = TestDevice::new();
    alice.register_ok(&srv, "alice").await;
    bob.register_ok(&srv, "bob").await;
    // Bob signs Alice's challenge with his own key.
    let ch = alice.login_challenge(&srv).await;
    let req = LoginRequest {
        challenge_id: ch.challenge_id,
        transport_key: bob.transport_key(),
        signature: bob.login_sign(&ch.nonce),
    };
    srv.post(paths::LOGIN, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}

#[tokio::test]
async fn register_challenge_cannot_log_in() {
    let srv = server!();
    let dev = TestDevice::new();
    dev.register_ok(&srv, "purpose").await;
    let other = TestDevice::new();
    let ch: ChallengeResponse = other.register_challenge(&srv, "someone").await.ok();
    let req = LoginRequest {
        challenge_id: ch.challenge_id,
        transport_key: dev.transport_key(),
        signature: dev.login_sign(&ch.nonce),
    };
    srv.post(paths::LOGIN, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}

#[tokio::test]
async fn bad_login_signature() {
    let srv = server!();
    let dev = TestDevice::new();
    dev.register_ok(&srv, "badsig").await;
    let ch = dev.login_challenge(&srv).await;
    let mut req = dev.login_request(&ch);
    req.signature.0[10] ^= 0x40;
    srv.post(paths::LOGIN, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}

#[tokio::test]
async fn unregistered_transport_key_cannot_log_in() {
    let srv = server!();
    let stranger = TestDevice::new();
    // The challenge is issued anyway (no enumeration), the login fails.
    stranger
        .login(&srv)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}

#[tokio::test]
async fn expired_session_is_rejected() {
    let srv = server!();
    let dev = TestDevice::new();
    let s = dev.register_ok(&srv, "sleepy").await;
    srv.post::<()>(paths::CERT_CHALLENGE, None, Some(&s.session))
        .await
        .ok::<ChallengeResponse>();
    srv.clock.advance(srv.state.config.session_ttl_secs);
    srv.post::<()>(paths::CERT_CHALLENGE, None, Some(&s.session))
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    // A new login gives a working session again.
    let s2: SessionResponse = dev.login(&srv).await.ok();
    srv.post::<()>(paths::CERT_CHALLENGE, None, Some(&s2.session))
        .await
        .ok::<ChallengeResponse>();
}

#[tokio::test]
async fn missing_or_garbage_session_is_rejected() {
    let srv = server!();
    srv.post::<()>(paths::CERT_CHALLENGE, None, None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    srv.post::<()>(
        paths::CERT_CHALLENGE,
        None,
        Some(&synk_proto::ids::SessionToken([1; 32])),
    )
    .await
    .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    srv.post_raw(
        paths::CERT_CHALLENGE,
        String::new(),
        &[
            (synk_proto::api::PROTOCOL_HEADER, "1"),
            ("authorization", "Bearer not-base64!"),
        ],
    )
    .await
    .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}
