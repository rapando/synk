//! Nothing secret reaches the logs during register, login, rotation, contacts,
//! invites, relay connections, presence, and events, even at TRACE level for our own
//! crate (the iroh crates are held at WARN by `relay::cap_dependency_logs`, as in
//! production); usernames appear only at DEBUG or below.
//!
//! Its own test binary: it installs a global subscriber (a thread-local one misses
//! events whose callsite interest another test thread cached first).

#[path = "api/support.rs"]
#[allow(dead_code)]
mod support;

#[path = "api/live.rs"]
#[allow(dead_code)]
mod live;

use std::io::Write;
use std::sync::{Arc, Mutex};

use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use reqwest::StatusCode;
use synk_proto::api::{
    AcceptInviteResponse, AddContactRequest, AddContactResponse, ChallengeResponse,
    CreateInviteResponse, InvitePreview, InviteTokenRequest, PROTOCOL_HEADER, PeerAddr,
    PresenceResponse, PublishPresenceRequest, RotateCertRequest, ServerEvent, SessionResponse,
    paths,
};
use synk_proto::identity::rotation_proof_bytes;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

use support::TestDevice;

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

#[tokio::test]
async fn register_login_rotate_logs_nothing_secret() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_env_filter(synk_server::relay::cap_dependency_logs(EnvFilter::new(
            "trace",
        )))
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("only test in this binary");

    let srv = server!(live::tls_relay);
    let mut dev = TestDevice::new();
    let name = "logwatcher";

    let reg_ch: ChallengeResponse = dev.register_challenge(&srv, name).await.ok();
    let reg_req = dev.register_request(&reg_ch, name);
    let reg: SessionResponse = srv.post(paths::REGISTER, Some(&reg_req), None).await.ok();

    let login_ch = dev.login_challenge(&srv).await;
    let login_req = dev.login_request(&login_ch);
    let login: SessionResponse = srv.post(paths::LOGIN, Some(&login_req), None).await.ok();

    let old_transport = dev.transport_key();
    dev.new_transport_key();
    let cert = dev.cert(2);
    let rot_ch: ChallengeResponse = srv
        .post::<()>(paths::CERT_CHALLENGE, None, Some(&login.session))
        .await
        .ok();
    let rot_req = RotateCertRequest {
        challenge_id: rot_ch.challenge_id,
        cert: cert.clone(),
        proof: dev.device_sign(&rotation_proof_bytes(&rot_ch.nonce, &cert)),
    };
    let r = srv
        .post(paths::CERT, Some(&rot_req), Some(&login.session))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    // A failure path too.
    let _ = dev.login(&srv).await;
    // The rotation ended the session that made it (security review F-3).
    let rotated: SessionResponse = dev.login(&srv).await.ok();

    // Contacts and invites, including refusals.
    let peer = TestDevice::new();
    let peer_name = "logpeer";
    let peer_reg = peer.register_ok(&srv, peer_name).await;
    let add = |name: &str| AddContactRequest {
        username: synk_proto::username::Username::parse(name).expect("username"),
    };
    srv.post(
        paths::CONTACTS,
        Some(&add("logghost")),
        Some(&rotated.session),
    )
    .await
    .ok::<AddContactResponse>();
    let invite: CreateInviteResponse = srv
        .post::<()>(paths::INVITES, None, Some(&rotated.session))
        .await
        .ok();
    let token_req = InviteTokenRequest {
        token: invite.token,
    };
    srv.post(
        paths::INVITE_PREVIEW,
        Some(&token_req),
        Some(&peer_reg.session),
    )
    .await
    .ok::<InvitePreview>();
    let _ = srv
        .post(
            paths::INVITE_ACCEPT,
            Some(&token_req),
            Some(&rotated.session),
        )
        .await;
    srv.post(
        paths::INVITE_ACCEPT,
        Some(&token_req),
        Some(&peer_reg.session),
    )
    .await
    .ok::<AcceptInviteResponse>();
    let _ = srv
        .post(
            paths::INVITE_PREVIEW,
            Some(&token_req),
            Some(&peer_reg.session),
        )
        .await;
    srv.post(paths::CONTACTS, Some(&add(name)), Some(&peer_reg.session))
        .await
        .ok::<AddContactResponse>();

    // Relay, presence, and events (task 8): the peer comes online, publishes an
    // address, the other side looks it up and listens; a stranger is refused.
    let relay = live::TestRelay::start(&srv).await;
    let (mut events, _) = live::EventClient::connect_ok(&srv, &rotated.session).await;
    let ep = relay.endpoint(peer.transport_seed()).await;
    live::wait_online(&ep).await;
    assert!(matches!(
        events.event().await,
        ServerEvent::ContactOnline { .. }
    ));
    let addr = PeerAddr {
        transport_key: peer.transport_key(),
        relay_url: Some(relay.url.clone()),
        direct_addrs: vec!["192.0.2.33:4433".into()],
    };
    let put = srv
        .http
        .put(format!("{}{}", srv.base, paths::PRESENCE))
        .header(PROTOCOL_HEADER, "1")
        .bearer_auth(peer_reg.session.to_base64())
        .json(&PublishPresenceRequest { addr: addr.clone() })
        .send()
        .await
        .expect("publish");
    assert_eq!(put.status(), StatusCode::NO_CONTENT);
    let presence_path =
        paths::CONTACT_PRESENCE.replace("{device_key}", &peer.device_key().to_base64());
    let seen: PresenceResponse = srv.get(&presence_path, &rotated.session).await.ok();
    assert_eq!(seen.addr, Some(addr));
    let stranger_seed = live::stranger_seed();
    let stranger = relay.endpoint(stranger_seed).await;
    live::wait_denied(&stranger).await;
    ep.close().await;
    assert!(matches!(
        events.event().await,
        ServerEvent::ContactOnline { .. } | ServerEvent::ContactOffline { .. }
    ));
    let stranger_key = iroh::SecretKey::from_bytes(&stranger_seed).public();

    let text = String::from_utf8(
        capture
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
    )
    .expect("utf-8 logs");
    assert!(text.contains("device registered"), "logs captured:\n{text}");
    assert!(text.contains("logged in"), "logs captured:\n{text}");
    assert!(text.contains("invite accepted"), "logs captured:\n{text}");
    assert!(
        text.contains("relay connection admitted"),
        "logs captured:\n{text}"
    );
    assert!(
        text.contains("event connection opened"),
        "logs captured:\n{text}"
    );

    let mut secrets: Vec<(&str, Vec<u8>)> = vec![
        ("device key", dev.device_key().0.to_vec()),
        ("old transport key", old_transport.0.to_vec()),
        ("new transport key", dev.transport_key().0.to_vec()),
        ("hold key", dev.hold.0.to_vec()),
        ("register nonce", reg_ch.nonce.0.to_vec()),
        ("login nonce", login_ch.nonce.0.to_vec()),
        ("rotate nonce", rot_ch.nonce.0.to_vec()),
        ("register session", reg.session.0.to_vec()),
        ("login session", login.session.0.to_vec()),
        ("rotated session", rotated.session.0.to_vec()),
        ("login signature", login_req.signature.0.to_vec()),
        ("register proof", reg_req.proof.as_der().to_vec()),
        ("cert signature", reg_req.cert.signature.as_der().to_vec()),
        ("rotation proof", rot_req.proof.as_der().to_vec()),
    ];
    secrets.push(("invite token", invite.token.0.to_vec()));
    secrets.push((
        "invite token hash",
        synk_server::db::invites::token_hash(&invite.token).to_vec(),
    ));
    secrets.push(("peer device key", peer.device_key().0.to_vec()));
    secrets.push(("peer transport key", peer.transport_key().0.to_vec()));
    secrets.push(("stranger transport key", stranger_key.as_bytes().to_vec()));
    secrets.push(("peer session", peer_reg.session.0.to_vec()));
    secrets.push((
        "session hash",
        synk_server::auth::token_hash(&login.session).to_vec(),
    ));
    secrets.push((
        "rotated session hash",
        synk_server::auth::token_hash(&rotated.session).to_vec(),
    ));
    for (what, bytes) in &secrets {
        let b64 = BASE64URL_NOPAD.encode(bytes);
        let hex = HEXLOWER.encode(bytes);
        // Key Debug output prints a 4-byte hex prefix, so check prefixes too.
        let hex_prefix = &hex[..8];
        let b64_prefix = &b64[..12];
        for needle in [b64.as_str(), b64_prefix, hex.as_str(), hex_prefix] {
            assert!(
                !text.contains(needle),
                "{what} appears in the logs ({needle}):\n{text}"
            );
        }
        // Rust's default byte-array Debug form, e.g. "[12, 200, ...".
        let debug_form = format!("{:?}", &bytes[..4]);
        let debug_form = debug_form.trim_end_matches(']');
        assert!(!text.contains(debug_form), "{what} appears in Debug form");
    }
    for line in text
        .lines()
        .filter(|l| l.contains(name) || l.contains(peer_name) || l.contains("logghost"))
    {
        assert!(
            line.contains("DEBUG") || line.contains("TRACE"),
            "username logged above debug: {line}"
        );
    }
}
