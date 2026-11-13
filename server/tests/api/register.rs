use reqwest::StatusCode;
use synk_proto::api::{ApiErrorCode, ChallengeResponse, PROTOCOL_HEADER, SessionResponse, paths};
use synk_proto::identity::{HoldKey, TransportKey, registration_proof_bytes};
use synk_proto::username::Username;

use crate::server;
use crate::support::TestDevice;

#[tokio::test]
async fn register_then_login() {
    let srv = server!();
    let dev = TestDevice::new();
    let reg = dev.register_ok(&srv, "sam.r_1").await;
    assert_eq!(reg.username.as_str(), "sam.r_1");
    assert_eq!(reg.cert, dev.cert(1).clone_with_sig(&reg.cert));
    assert_eq!(
        reg.expires_at,
        srv.clock_now() + srv.state.config.session_ttl_secs
    );

    let login: SessionResponse = dev.login(&srv).await.ok();
    assert_eq!(login.username.as_str(), "sam.r_1");
    assert_eq!(login.cert, reg.cert);
    assert_ne!(login.session, reg.session);
}

#[tokio::test]
async fn duplicate_username_race_has_one_winner() {
    let srv = server!();
    let a = TestDevice::new();
    let b = TestDevice::new();
    // Both get a challenge before either registers.
    let ca: ChallengeResponse = a.register_challenge(&srv, "racer").await.ok();
    let cb: ChallengeResponse = b.register_challenge(&srv, "racer").await.ok();
    let ra = a.register_request(&ca, "racer");
    let rb = b.register_request(&cb, "racer");
    let (x, y) = tokio::join!(
        srv.post(paths::REGISTER, Some(&ra), None),
        srv.post(paths::REGISTER, Some(&rb), None),
    );
    let wins = [&x, &y].iter().filter(|r| r.status.is_success()).count();
    assert_eq!(wins, 1, "{} / {}", x.status, y.status);
    let loser = if x.status.is_success() { &y } else { &x };
    loser.assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);

    // Many at once: still exactly one.
    let devices: Vec<TestDevice> = (0..8).map(|_| TestDevice::new()).collect();
    let mut reqs = Vec::new();
    for d in &devices {
        let ch: ChallengeResponse = d.register_challenge(&srv, "crowd").await.ok();
        reqs.push(d.register_request(&ch, "crowd"));
    }
    let results = futures_join_all(&srv, reqs).await;
    assert_eq!(results.iter().filter(|s| s.is_success()).count(), 1);
    assert!(
        results
            .iter()
            .all(|s| s.is_success() || *s == StatusCode::CONFLICT)
    );
}

async fn futures_join_all(
    srv: &crate::support::TestServer,
    reqs: Vec<synk_proto::api::RegisterRequest>,
) -> Vec<StatusCode> {
    let mut set = tokio::task::JoinSet::new();
    for r in reqs {
        let http = srv.http.clone();
        let url = format!("{}{}", srv.base, paths::REGISTER);
        set.spawn(async move {
            http.post(url)
                .header(PROTOCOL_HEADER, "1")
                .json(&r)
                .send()
                .await
                .expect("request")
                .status()
        });
    }
    let mut out = Vec::new();
    while let Some(s) = set.join_next().await {
        out.push(s.expect("task"));
    }
    out
}

#[tokio::test]
async fn usernames_are_case_insensitive() {
    let srv = server!();
    TestDevice::new().register_ok(&srv, "casey").await;
    // "@Casey" normalises to "casey": taken.
    let other = TestDevice::new();
    other
        .register_challenge(&srv, "@CASEY")
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    // The wire form must already be normalised.
    let body = format!(
        r#"{{"username":"Casey","device_key":"{}"}}"#,
        other.device_key().to_base64()
    );
    srv.post_raw(
        paths::REGISTER_CHALLENGE,
        body,
        &[(PROTOCOL_HEADER, "1"), ("content-type", "application/json")],
    )
    .await
    .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
}

#[tokio::test]
async fn invalid_usernames_are_rejected() {
    let srv = server!();
    let dev = TestDevice::new();
    for bad in [
        "ab",
        "a234567890123456789012345",
        "sam-r",
        "sam r",
        "säm",
        "@sam",
        "Sam",
        "",
    ] {
        let body = serde_json::json!({
            "username": bad,
            "device_key": dev.device_key().to_base64(),
        });
        let r = srv
            .post_raw(
                paths::REGISTER_CHALLENGE,
                body.to_string(),
                &[(PROTOCOL_HEADER, "1"), ("content-type", "application/json")],
            )
            .await;
        r.assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    }
}

#[tokio::test]
async fn one_username_per_device_key() {
    let srv = server!();
    let dev = TestDevice::new();
    dev.register_ok(&srv, "first").await;
    dev.register_challenge(&srv, "second")
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
}

#[tokio::test]
async fn register_challenge_is_single_use() {
    let srv = server!();
    let dev = TestDevice::new();
    let ch: ChallengeResponse = dev.register_challenge(&srv, "once").await.ok();
    let req = dev.register_request(&ch, "once");
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .ok::<SessionResponse>();
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}

#[tokio::test]
async fn register_challenge_expires() {
    let srv = server!();
    let dev = TestDevice::new();
    let ch: ChallengeResponse = dev.register_challenge(&srv, "slow").await.ok();
    srv.clock.advance(srv.state.config.challenge_ttl_secs + 1);
    let req = dev.register_request(&ch, "slow");
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::GONE, ApiErrorCode::Expired);
    // And it is used up: a retry is unauthorized, not expired again.
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}

#[tokio::test]
async fn register_challenge_is_bound_to_username_and_device_key() {
    let srv = server!();
    let dev = TestDevice::new();
    let ch: ChallengeResponse = dev.register_challenge(&srv, "bound").await.ok();

    // Another username with the same challenge.
    let req = dev.register_request(&ch, "other");
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // Another device key with the same challenge.
    let thief = TestDevice::new();
    let req = thief.register_request(&ch, "bound");
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // A wrong subject does not burn the challenge: the owner can still use it.
    dev.register_request(&ch, "bound");
    srv.post(
        paths::REGISTER,
        Some(&dev.register_request(&ch, "bound")),
        None,
    )
    .await
    .ok::<SessionResponse>();
}

#[tokio::test]
async fn login_challenge_cannot_register() {
    let srv = server!();
    let dev = TestDevice::new();
    let ch = dev.login_challenge(&srv).await;
    let req = dev.register_request(&ch, "wrongpurpose");
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
}

#[tokio::test]
async fn bad_registration_proofs_are_rejected() {
    let srv = server!();
    let dev = TestDevice::new();
    let name = Username::parse("proofs").expect("valid");

    // Proof over the wrong nonce.
    let ch: ChallengeResponse = dev.register_challenge(&srv, "proofs").await.ok();
    let mut req = dev.register_request(&ch, "proofs");
    let mut wrong = ch.nonce;
    wrong.0[0] ^= 1;
    req.proof = dev.device_sign(&registration_proof_bytes(&wrong, &name, &req.cert));
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // Proof signed by another device key.
    let ch: ChallengeResponse = dev.register_challenge(&srv, "proofs").await.ok();
    let mut req = dev.register_request(&ch, "proofs");
    req.proof =
        TestDevice::new().device_sign(&registration_proof_bytes(&ch.nonce, &name, &req.cert));
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // Certificate whose transport key does not match what the device key signed.
    let ch: ChallengeResponse = dev.register_challenge(&srv, "proofs").await.ok();
    let mut req = dev.register_request(&ch, "proofs");
    req.cert.transport_key = TransportKey([7; 32]);
    req.proof = dev.device_sign(&registration_proof_bytes(&ch.nonce, &name, &req.cert));
    let e = srv
        .post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    assert!(e.message.contains("certificate"), "{}", e.message);

    // Same for the hold key.
    let ch: ChallengeResponse = dev.register_challenge(&srv, "proofs").await.ok();
    let mut req = dev.register_request(&ch, "proofs");
    req.cert.hold_key = HoldKey([7; 32]);
    req.proof = dev.device_sign(&registration_proof_bytes(&ch.nonce, &name, &req.cert));
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);

    // First certificate with generation 2.
    let ch: ChallengeResponse = dev.register_challenge(&srv, "proofs").await.ok();
    let mut req = dev.register_request(&ch, "proofs");
    req.cert = dev.cert(2);
    req.proof = dev.device_sign(&registration_proof_bytes(&ch.nonce, &name, &req.cert));
    srv.post(paths::REGISTER, Some(&req), None)
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);

    // None of that registered anything.
    dev.register_ok(&srv, "proofs").await;
}

trait CertExt {
    fn clone_with_sig(self, other: &synk_proto::identity::DeviceCert) -> Self;
}

impl CertExt for synk_proto::identity::DeviceCert {
    /// ECDSA signatures are randomised: compare every field but the signature.
    fn clone_with_sig(mut self, other: &synk_proto::identity::DeviceCert) -> Self {
        self.signature = other.signature.clone();
        self
    }
}

impl crate::support::TestServer {
    fn clock_now(&self) -> i64 {
        use synk_server::clock::Clock as _;
        self.clock.now()
    }
}
