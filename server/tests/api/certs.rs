use reqwest::StatusCode;
use synk_proto::api::{ApiErrorCode, ChallengeResponse, RotateCertRequest, SessionResponse, paths};
use synk_proto::identity::rotation_proof_bytes;

use crate::server;
use crate::support::TestDevice;

#[tokio::test]
async fn rotation_replaces_the_login_key() {
    let srv = server!();
    let mut dev = TestDevice::new();
    let s = dev.register_ok(&srv, "rotor").await;
    let old = dev.duplicate();

    dev.new_transport_key();
    let r = dev.rotate(&srv, &s.session, dev.cert(2)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);

    // The old transport key is no longer the current certified key.
    old.login(&srv)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // The new one logs in and gets the generation-2 certificate.
    let login: SessionResponse = dev.login(&srv).await.ok();
    assert_eq!(login.cert.generation, 2);
    assert_eq!(login.cert.transport_key, dev.transport_key());

    // Sessions are per device, so the session from before the rotation still works.
    srv.post::<()>(paths::CERT_CHALLENGE, None, Some(&s.session))
        .await
        .ok::<ChallengeResponse>();
}

/// Security review L5: a rotation ends every other session of the device (one an
/// attacker opened with a stolen key store, here a second login), and their event
/// connections; the session that proved the rotation stays.
#[tokio::test]
async fn rotation_revokes_the_devices_other_sessions() {
    use synk_proto::api::{ContactList, event_close};

    use crate::live::EventClient;

    let srv = server!();
    let mut dev = TestDevice::new();
    let s = dev.register_ok(&srv, "revoker").await;
    let stolen: SessionResponse = dev.duplicate().login(&srv).await.ok();
    let (mut stolen_events, _) = EventClient::connect_ok(&srv, &stolen.session).await;
    srv.get(paths::CONTACTS, &stolen.session)
        .await
        .ok::<ContactList>();

    dev.new_transport_key();
    let r = dev.rotate(&srv, &s.session, dev.cert(2)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);

    // The other session is gone, for requests and for its event stream.
    srv.get(paths::CONTACTS, &stolen.session)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    assert_eq!(
        stolen_events.closed().await,
        Some(event_close::SESSION_ENDED)
    );
    assert!(
        EventClient::connect(&srv, Some(&stolen.session))
            .await
            .is_err()
    );
    // The caller's session goes on; the new key logs in.
    srv.get(paths::CONTACTS, &s.session)
        .await
        .ok::<ContactList>();
    let login: SessionResponse = dev.login(&srv).await.ok();
    assert_eq!(login.cert.generation, 2);
}

#[tokio::test]
async fn rotation_needs_generation_plus_one() {
    let srv = server!();
    let mut dev = TestDevice::new();
    let s = dev.register_ok(&srv, "gens").await;
    dev.new_transport_key();
    for generation in [1, 3, 0] {
        dev.rotate(&srv, &s.session, dev.cert(generation))
            .await
            .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    }
    let r = dev.rotate(&srv, &s.session, dev.cert(2)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    // Replaying generation 2 is now stale.
    dev.rotate(&srv, &s.session, dev.cert(2))
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
}

#[tokio::test]
async fn rotation_proof_and_binding() {
    let srv = server!();
    let mut dev = TestDevice::new();
    let s = dev.register_ok(&srv, "binder").await;
    let before = dev.duplicate();
    let s2: SessionResponse = before.login(&srv).await.ok();
    dev.new_transport_key();
    let cert = dev.cert(2);

    // Proof by another device key.
    let ch: ChallengeResponse = srv
        .post::<()>(paths::CERT_CHALLENGE, None, Some(&s.session))
        .await
        .ok();
    let req = RotateCertRequest {
        challenge_id: ch.challenge_id,
        cert: cert.clone(),
        proof: TestDevice::new().device_sign(&rotation_proof_bytes(&ch.nonce, &cert)),
    };
    srv.post(paths::CERT, Some(&req), Some(&s.session))
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // A certificate under another device key.
    let other = TestDevice::new();
    other
        .rotate(&srv, &s.session, other.cert(2))
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);

    // A rotation challenge from another session of the same device does not fit.
    let ch: ChallengeResponse = srv
        .post::<()>(paths::CERT_CHALLENGE, None, Some(&s2.session))
        .await
        .ok();
    let req = RotateCertRequest {
        challenge_id: ch.challenge_id,
        cert: cert.clone(),
        proof: dev.device_sign(&rotation_proof_bytes(&ch.nonce, &cert)),
    };
    srv.post(paths::CERT, Some(&req), Some(&s.session))
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // A login challenge cannot be used for a rotation.
    let ch = dev.login_challenge(&srv).await;
    let req = RotateCertRequest {
        challenge_id: ch.challenge_id,
        cert: cert.clone(),
        proof: dev.device_sign(&rotation_proof_bytes(&ch.nonce, &cert)),
    };
    srv.post(paths::CERT, Some(&req), Some(&s.session))
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // Still at generation 1: the honest rotation works.
    let r = dev.rotate(&srv, &s.session, cert).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn rotation_to_another_devices_transport_key_conflicts() {
    let srv = server!();
    let a = TestDevice::new();
    let b = TestDevice::new();
    let sa = a.register_ok(&srv, "owner_a").await;
    b.register_ok(&srv, "owner_b").await;
    let mut a_with_b = a.duplicate();
    a_with_b.take_transport_from(&b);
    a_with_b
        .rotate(&srv, &sa.session, a_with_b.cert(2))
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
}
