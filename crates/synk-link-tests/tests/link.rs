//! Engine ↔ server integration (task 22): devices that know only the server URL
//! register, connect, find each other, and transfer.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use synk_core::link::{AddOutcome, ContactStatus, LinkError, LinkEvent, LinkState};
use synk_core::{
    ContactPolicy, DeviceSigner, MemorySecretStore, PeerStatus, Retry, Route, SecretStore,
    SignError, SignFuture, SignPurpose, SoftwareDeviceSigner, TransferEvent, TransferState,
};
use synk_link_tests::{
    Device, EngineOpts, Proxy, TempDir, connect_by_invite, server, wait_until, write_file,
};
use synk_proto::api::ApiErrorCode;
use synk_proto::peer::ErrorCode;

fn delivered(s: &TransferState) -> bool {
    *s == TransferState::Delivered
}

fn saved(s: &TransferState) -> bool {
    *s == TransferState::Saved
}

fn routes(d: &Device, id: synk_proto::ids::TransferId) -> Vec<Route> {
    d.transfer_events()
        .into_iter()
        .filter_map(|e| match e {
            TransferEvent::Route { id: i, route } if i == id => Some(route),
            _ => None,
        })
        .collect()
}

/// Waits until `a`'s presence view shows contact `b` online (`true`) or offline.
/// A send to a contact the engine sees offline goes to the hold store at once, so
/// tests about direct and relayed routes start once the receiver is seen online.
async fn sees(a: &Device, b: &str, online: bool) {
    let what = format!("{b} {}", if online { "online" } else { "offline" });
    wait_until(&format!("{}: {what}", a.name), || {
        a.link
            .contact(b)
            .is_some_and(|c| c.online == online)
            .then_some(())
    })
    .await;
}

/// Sends `len` bytes from `a` to `b` by username and checks the copy.
async fn send_and_check(
    a: &Device,
    b: &Device,
    len: usize,
    seed: u8,
) -> (synk_proto::ids::TransferId, Vec<Route>) {
    let src = a.dir.0.join(format!("file-{seed}.bin"));
    write_file(&src, len, seed);
    let peer = a.link.device_of(&b.name).expect("contact");
    let id = a
        .engine()
        .send(peer, vec![src.clone()], Some(format!("note {seed}")))
        .await
        .expect("send");
    a.wait_state(id, "delivered", delivered).await;
    b.wait_state(id, "saved", saved).await;
    let path = b
        .transfer_events()
        .into_iter()
        .find_map(|e| match e {
            TransferEvent::FileDone {
                id: i,
                path: Some(p),
                ..
            } if i == id => Some(p),
            _ => None,
        })
        .expect("saved path");
    assert_eq!(
        std::fs::read(&path).expect("read copy"),
        std::fs::read(&src).expect("read source"),
        "byte-identical"
    );
    (id, routes(a, id))
}

async fn device(name: &str, base: &str, relay: &str) -> Device {
    let d = Device::new(name, base, relay);
    d.register().await;
    d
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invites_and_mutual_adds_connect_with_pinned_keys_and_one_sided_adds_grant_nothing() {
    let srv = server!();
    let (base, relay) = (srv.base(), srv.relay_url());
    let alice = device("alice", &base, &relay).await;
    let bob = device("bob", &base, &relay).await;
    let carol = device("carol", &base, &relay).await;
    let dave = device("dave", &base, &relay).await;
    alice.link.start();

    // Invite: preview shows the inviter's real key; accepting connects both sides.
    let inv = alice.link.create_invite().await.expect("invite");
    assert_eq!(alice.link.invites().await.expect("list").len(), 1);
    let preview = bob.link.preview_invite(&inv.token).await.expect("preview");
    assert_eq!(preview.username.as_str(), "alice");
    assert_eq!(preview.device_key, alice.link.keys().device_key());
    let c = bob.link.accept_invite(&inv.token).await.expect("accept");
    assert_eq!(c.device_key, alice.link.keys().device_key());
    assert_eq!(c.status, ContactStatus::Connected);
    // Alice learns of it from the event stream, pinned to bob's key.
    alice
        .wait_link("bob connected", |e| *e == LinkEvent::ContactsChanged)
        .await;
    wait_until("alice sees bob", || {
        alice
            .link
            .contact("bob")
            .filter(|c| c.device_key == bob.link.keys().device_key())
    })
    .await;
    assert!(alice.link.invites().await.expect("list").is_empty());
    // The pin is on disk.
    assert!(alice.dir.0.join("link/contacts.cbor").exists());

    // Mutual add.
    assert_eq!(
        alice.link.add_contact("carol").await.expect("add"),
        AddOutcome::Waiting
    );
    assert_eq!(
        alice
            .link
            .contacts()
            .waiting
            .iter()
            .map(|w| w.username.to_string())
            .collect::<Vec<_>>(),
        vec!["carol".to_string()]
    );
    // Carol sees nothing of the one-sided add, and alice is no contact of hers.
    let view = carol.link.refresh_contacts().await.expect("list");
    assert!(view.contacts.is_empty() && view.waiting.is_empty());
    let carol_dir = carol.link.directory();
    assert_eq!(
        carol_dir.peer_status(&alice.link.keys().device_key()),
        PeerStatus::NotContact
    );
    match carol.link.add_contact("alice").await.expect("add back") {
        AddOutcome::Connected(c) => assert_eq!(c.device_key, alice.link.keys().device_key()),
        AddOutcome::Waiting => panic!("mutual add must connect"),
    }
    wait_until("alice sees carol", || alice.link.contact("carol")).await;

    // One-sided add by dave: nothing granted, no presence, no connection.
    assert_eq!(
        dave.link.add_contact("alice").await.expect("add"),
        AddOutcome::Waiting
    );
    let session = dave.link.session().await.expect("session");
    let err = dave
        .link
        .client()
        .presence(&session, &alice.link.keys().device_key())
        .await
        .expect_err("not a contact");
    assert_eq!(err.code(), Some(ApiErrorCode::NotFound));
    assert!(alice.link.contact("dave").is_none());
    let dave_transport = dave.link.keys().transport_key().expect("tk");
    let alice_dir = alice.link.directory();
    assert_eq!(alice_dir.check_transport(&dave_transport).await, None);
    assert!(matches!(
        dave.link.device_of("alice"),
        Err(LinkError::NotAContact(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_by_username_goes_direct_and_relayed_through_the_servers_relay() {
    let srv = server!();
    let (base, relay) = (srv.base(), srv.relay_url());
    let mut alice = device("alice", &base, &relay).await;
    let mut bob = device("bob", &base, &relay).await;
    connect_by_invite(&alice, &bob).await;
    for d in [&mut alice, &mut bob] {
        d.link.start();
        d.start_engine(EngineOpts::default()).await;
    }
    // No address was exchanged out of band: B is found through presence.
    sees(&alice, "bob", true).await;
    let (_, r) = send_and_check(&alice, &bob, 3 * 256 * 1024 + 17, 1).await;
    assert!(r.contains(&Route::Direct), "direct route: {r:?}");

    // Direct paths blocked on both sides: through the server's relay. The restart
    // takes bob off the relay; the send starts once alice has seen him leave and
    // come back (otherwise it may go to the hold store first, PROTOCOL §4.4).
    for d in [&mut alice, &mut bob] {
        d.stop_engine().await;
    }
    sees(&alice, "bob", false).await;
    for d in [&mut alice, &mut bob] {
        d.start_engine(EngineOpts {
            relay_only: true,
            ..EngineOpts::default()
        })
        .await;
    }
    sees(&alice, "bob", true).await;
    let (_, r) = send_and_check(&alice, &bob, 2 * 256 * 1024 + 3, 2).await;
    assert!(
        !r.is_empty() && r.iter().all(|r| *r == Route::Relayed),
        "relayed: {r:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn contact_coming_online_starts_the_waiting_transfer_without_backoff() {
    let srv = server!();
    let (base, relay) = (srv.base(), srv.relay_url());
    let mut alice = device("alice", &base, &relay).await;
    let mut bob = device("bob", &base, &relay).await;
    connect_by_invite(&alice, &bob).await;
    alice.link.start();
    // A long reconnect backoff: only `ContactOnline` can make this quick.
    alice
        .start_engine(EngineOpts {
            retry: Some(Retry {
                reconnect_min: Duration::from_secs(20),
                reconnect_max: Duration::from_secs(60),
                ..Retry::default()
            }),
            ..EngineOpts::default()
        })
        .await;
    let src = alice.dir.0.join("waiting.bin");
    write_file(&src, 300_000, 3);
    let id = alice
        .engine()
        .send(bob.link.keys().device_key(), vec![src], None)
        .await
        .expect("send");
    alice
        .wait_state(id, "paused offline", |s| {
            *s == TransferState::Paused(synk_core::PauseReason::Offline)
        })
        .await;
    // Let the first dial fail so the loop is in its 20 s wait.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let started = Instant::now();
    bob.link.start();
    bob.start_engine(EngineOpts::default()).await;
    alice.wait_state(id, "delivered", delivered).await;
    let took = started.elapsed();
    assert!(
        took < Duration::from_secs(12),
        "delivered {took:?} after bob came online (backoff was 20 s)"
    );
    alice
        .wait_link("bob online", |e| {
            matches!(e, LinkEvent::ContactOnline { username, .. } if username.as_str() == "bob")
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn non_contacts_cannot_connect_and_a_removed_contact_is_cut_off() {
    let srv = server!();
    let (base, relay) = (srv.base(), srv.relay_url());
    let mut alice = device("alice", &base, &relay).await;
    let mut bob = device("bob", &base, &relay).await;
    let mut mallory = device("mallory", &base, &relay).await;
    connect_by_invite(&alice, &bob).await;
    for d in [&mut alice, &mut bob, &mut mallory] {
        d.link.start();
    }
    alice
        .start_engine(EngineOpts {
            serve_delay: Some(Duration::from_millis(40)),
            ..EngineOpts::default()
        })
        .await;
    bob.start_engine(EngineOpts::default()).await;
    mallory.start_engine(EngineOpts::default()).await;

    // Mallory knows alice's device key but is no contact: refused before any dial.
    let src = mallory.dir.0.join("spam.bin");
    write_file(&src, 1000, 9);
    let id = mallory
        .engine()
        .send(alice.link.keys().device_key(), vec![src], None)
        .await
        .expect("send call");
    mallory
        .wait_state(id, "failed", |s| {
            *s == TransferState::Failed(ErrorCode::NotContact)
        })
        .await;
    // Alice refuses mallory's transport key at the connection hooks.
    let alice_dir = alice.link.directory();
    let mt = mallory.link.keys().transport_key().expect("tk");
    assert_eq!(alice_dir.check_transport(&mt).await, None);

    // A transfer in progress, then alice removes bob: the connection is closed at once
    // and both sides end Failed(NotContact) (decision: cut off now, not on next use).
    let big = alice.dir.0.join("big.bin");
    write_file(&big, 120 * 256 * 1024, 4);
    let id = alice
        .engine()
        .send(bob.link.keys().device_key(), vec![big], None)
        .await
        .expect("send");
    wait_until("bytes moving", || {
        bob.transfer_events()
            .iter()
            .any(|e| matches!(e, TransferEvent::Progress { id: i, done, .. } if *i == id && *done > 0))
            .then_some(())
    })
    .await;
    alice.link.remove_contact("bob").await.expect("remove");
    alice
        .wait_state(id, "sender failed", |s| {
            *s == TransferState::Failed(ErrorCode::NotContact)
        })
        .await;
    bob.wait_state(id, "receiver failed", |s| {
        matches!(s, TransferState::Failed(ErrorCode::NotContact))
    })
    .await;
    assert!(alice.link.contact("bob").is_none(), "pin forgotten");
    bob.wait_link("alice removed", |e| *e == LinkEvent::ContactsChanged)
        .await;
    wait_until("bob no longer sees alice as connected", || {
        (bob.link.contact("alice").map(|c| c.status) == Some(ContactStatus::Removed)).then_some(())
    })
    .await;
    assert!(bob.link.device_of("alice").is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rotation_is_learned_and_transfers_continue_and_a_new_device_key_is_blocked() {
    let srv = server!();
    let (base, relay) = (srv.base(), srv.relay_url());
    let mut alice = device("alice", &base, &relay).await;
    let mut bob = device("bob", &base, &relay).await;
    connect_by_invite(&alice, &bob).await;
    for d in [&mut alice, &mut bob] {
        d.link.start();
    }
    alice
        .start_engine(EngineOpts {
            serve_delay: Some(Duration::from_millis(30)),
            ..EngineOpts::default()
        })
        .await;
    bob.start_engine(EngineOpts::default()).await;

    // A transfer in progress while bob rotates and restarts with the new key.
    let src = alice.dir.0.join("across-rotation.bin");
    write_file(&src, 80 * 256 * 1024, 5);
    let id = alice
        .engine()
        .send(bob.link.keys().device_key(), vec![src.clone()], None)
        .await
        .expect("send");
    wait_until("bytes moving", || {
        bob.transfer_events()
            .iter()
            .any(|e| matches!(e, TransferEvent::Progress { id: i, done, .. } if *i == id && *done > 0))
            .then_some(())
    })
    .await;
    let old_tk = bob.link.keys().transport_key().expect("tk");
    let old_session = bob.link.keys().session().map(|s| s.token);
    let cert = bob.link.rotate_keys().await.expect("rotate");
    assert_eq!(cert.generation, 2);
    assert_ne!(cert.transport_key, old_tk);
    // Security review L5: the session from before is not used again; the next call logs
    // in with the new key.
    assert_ne!(bob.link.keys().session().map(|s| s.token), old_session);
    bob.wait_link("rotated", |e| {
        *e == LinkEvent::KeysRotated { generation: 2 }
    })
    .await;
    bob.stop_engine().await;
    bob.start_engine(EngineOpts::default()).await;
    // Alice learns the new certificate (event) and the transfer completes.
    wait_until("alice has generation 2", || {
        alice
            .link
            .contact("bob")
            .filter(|c| c.cert.generation == 2 && c.cert.transport_key == cert.transport_key)
    })
    .await;
    alice.wait_state(id, "delivered", delivered).await;
    bob.wait_state(id, "saved", saved).await;

    // Release bob (90 days without login), and a new device registers "bob". Bob's
    // device is gone (it would log in again otherwise).
    bob.stop_engine().await;
    bob.link.shutdown().await;
    srv.clock.advance(91 * 86_400);
    alice
        .link
        .login()
        .await
        .expect("alice logs in (keeps her account)");
    let released = srv
        .run(|state| async move { synk_server::jobs::run_once(&state).await })
        .await
        .expect("maintenance");
    assert_eq!(released.released, 1);
    alice
        .wait_link("bob removed", |e| *e == LinkEvent::ContactsChanged)
        .await;
    wait_until("bob removed for alice", || {
        (alice.link.contact("bob").map(|c| c.status) == Some(ContactStatus::Removed)).then_some(())
    })
    .await;
    let bob2 = device("bob", &base, &relay).await;
    assert_ne!(bob2.link.keys().device_key(), bob.link.keys().device_key());
    assert_eq!(
        bob2.link.add_contact("alice").await.expect("add"),
        AddOutcome::Waiting
    );
    let err = alice.link.add_contact("bob").await.expect_err("blocked");
    assert_eq!(err, LinkError::KeyChanged("bob".into()));
    alice
        .wait_link("key changed", |e| {
            matches!(e, LinkEvent::KeyChanged { username, pinned, presented }
                if username.as_str() == "bob"
                    && *pinned == bob.link.keys().device_key()
                    && *presented == bob2.link.keys().device_key())
        })
        .await;
    let c = alice.link.contact("bob").expect("still pinned");
    assert_eq!(c.device_key, bob.link.keys().device_key());
    assert!(matches!(c.status, ContactStatus::KeyChanged { .. }));
    let dir = alice.link.directory();
    assert_eq!(
        dir.peer_status(&bob.link.keys().device_key()),
        PeerStatus::KeyChanged
    );
    assert_eq!(
        dir.peer_status(&bob2.link.keys().device_key()),
        PeerStatus::NotContact
    );
    assert_eq!(
        alice.link.device_of("bob"),
        Err(LinkError::KeyChanged("bob".into()))
    );
    // A send to the old key is refused with the key warning.
    let f = alice.dir.0.join("blocked.bin");
    write_file(&f, 10, 6);
    let id = alice
        .engine()
        .send(bob.link.keys().device_key(), vec![f], None)
        .await
        .expect("send call");
    alice
        .wait_state(id, "blocked", |s| {
            *s == TransferState::Failed(ErrorCode::BadCertificate)
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rotated_certificate_is_learned_from_hello_without_server_events() {
    let srv = server!();
    let (base, relay) = (srv.base(), srv.relay_url());
    let mut alice = device("alice", &base, &relay).await;
    let mut bob = device("bob", &base, &relay).await;
    connect_by_invite(&alice, &bob).await;
    // Alice runs no event stream: presence comes from GET /v1/presence on demand, and
    // nothing tells her about the rotation.
    alice.start_engine(EngineOpts::default()).await;
    bob.link.start();
    let cert = bob.link.rotate_keys().await.expect("rotate");
    bob.start_engine(EngineOpts::default()).await;
    wait_until("bob online", || {
        bob.link_events()
            .contains(&LinkEvent::Relay(synk_core::RelayState::Connected))
            .then_some(())
    })
    .await;
    assert_eq!(
        alice.link.contact("bob").expect("pinned").cert.generation,
        1
    );
    // Bob's presence (new transport key) must be published before alice looks.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (_, _) = send_and_check(&alice, &bob, 70_000, 7).await;
    let c = alice.link.contact("bob").expect("pinned");
    assert_eq!(c.cert.generation, 2, "learned from Hello");
    assert_eq!(c.cert.transport_key, cert.transport_key);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_sessions_log_in_again_and_a_server_restart_resumes_the_transfer() {
    let srv = server!();
    let (base, relay) = (srv.base(), srv.relay_url());
    let mut alice = device("alice", &base, &relay).await;
    let mut bob = device("bob", &base, &relay).await;
    connect_by_invite(&alice, &bob).await;
    for d in [&mut alice, &mut bob] {
        d.link.start();
    }
    alice
        .wait_link("online", |e| *e == LinkEvent::State(LinkState::Online))
        .await;

    // Session expiry: calls log in again transparently; the event stream is closed
    // with SESSION_ENDED and comes back.
    let before = alice.link.keys().session().expect("session").token;
    srv.clock.advance(13 * 3600);
    alice.clear_events();
    alice
        .link
        .refresh_contacts()
        .await
        .expect("refresh after expiry");
    let after = alice.link.keys().session().expect("session").token;
    assert_ne!(before, after, "logged in again");
    alice
        .wait_link("back online", |e| *e == LinkEvent::State(LinkState::Online))
        .await;

    // A relayed transfer in progress when the server restarts. The sender stops after 20
    // of the 60 leaves until the server is back: the receiver reports progress only
    // from its first checkpoint (1 s), by when a fast sender had served nearly the whole
    // file, so the restart could come after delivery, and `clear_events` then dropped
    // the `Delivered` the test waits for (CI: "states of the transfer: []").
    alice
        .start_engine(EngineOpts {
            relay_only: true,
            serve_delay: Some(Duration::from_millis(30)),
            hold_serving_after: Some(20),
            ..EngineOpts::default()
        })
        .await;
    bob.start_engine(EngineOpts {
        relay_only: true,
        ..EngineOpts::default()
    })
    .await;
    let src = alice.dir.0.join("restart.bin");
    write_file(&src, 60 * 256 * 1024, 8);
    let id = alice
        .engine()
        .send(bob.link.keys().device_key(), vec![src.clone()], None)
        .await
        .expect("send");
    wait_until("bytes moving", || {
        bob.transfer_events()
            .iter()
            .any(|e| matches!(e, TransferEvent::Progress { id: i, done, .. } if *i == id && *done > 0))
            .then_some(())
    })
    .await;
    assert!(
        !alice.states(id).iter().any(TransferState::is_terminal),
        "the transfer is still under way at the restart"
    );
    alice.clear_events();
    bob.clear_events();
    srv.restart().await;
    alice.release_serving();
    // Links reconnect, re-read contacts, re-publish presence; the transfer continues.
    alice
        .wait_link("online after restart", |e| {
            *e == LinkEvent::State(LinkState::Online)
        })
        .await;
    bob.wait_link("online after restart", |e| {
        *e == LinkEvent::State(LinkState::Online)
    })
    .await;
    alice.wait_state(id, "delivered", delivered).await;
    bob.wait_state(id, "saved", saved).await;
    let copy = bob.dir.0.join("received/restart.bin");
    assert_eq!(
        std::fs::read(copy).expect("copy"),
        std::fs::read(src).expect("src")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_event_stream_reconnects_and_resyncs() {
    let srv = server!();
    let (base, relay) = (srv.base(), srv.relay_url());
    let proxy = Proxy::start(srv.api_addr()).await;
    // Alice reaches the API only through the proxy.
    let alice = device("alice", &proxy.url, &relay).await;
    let mut bob = device("bob", &base, &relay).await;
    let carol = device("carol", &base, &relay).await;
    connect_by_invite(&alice, &bob).await;
    alice.link.start();
    bob.link.start();
    bob.start_engine(EngineOpts::default()).await;
    wait_until("alice sees bob online", || {
        alice.link.contact("bob").filter(|c| c.online)
    })
    .await;
    let inv = alice.link.create_invite().await.expect("invite");

    // The stream drops and cannot reconnect while things change.
    proxy.cut();
    alice
        .wait_link("offline", |e| *e == LinkEvent::State(LinkState::Offline))
        .await;
    carol.link.accept_invite(&inv.token).await.expect("accept");
    bob.stop_engine().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        alice.link.contact("carol").is_none(),
        "missed while offline"
    );
    alice.clear_events();
    proxy.restore();
    alice
        .wait_link("online again", |e| {
            *e == LinkEvent::State(LinkState::Online)
        })
        .await;
    // Snapshot + contact list: carol connected, bob offline.
    wait_until("carol after resync", || alice.link.contact("carol")).await;
    wait_until("bob offline after resync", || {
        alice.link.contact("bob").filter(|c| !c.online)
    })
    .await;
}

/// A device signer whose unlock the person can cancel.
#[derive(Debug)]
struct CancellableSigner {
    inner: SoftwareDeviceSigner,
    cancel: AtomicBool,
}

impl DeviceSigner for CancellableSigner {
    fn device_key(&self) -> synk_proto::identity::DeviceKey {
        self.inner.device_key()
    }

    fn sign(&self, purpose: SignPurpose, messages: Vec<Vec<u8>>) -> SignFuture<'_> {
        if self.cancel.load(Ordering::SeqCst) {
            return Box::pin(async {
                // A prompt that was on screen for a moment.
                tokio::time::sleep(Duration::from_millis(50)).await;
                Err(SignError::Cancelled)
            });
        }
        self.inner.sign(purpose, messages)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_unlock_fails_cleanly_and_leaves_no_half_written_keys() {
    let srv = server!();
    let secrets = Arc::new(MemorySecretStore::new());
    let signer = Arc::new(CancellableSigner {
        inner: SoftwareDeviceSigner::generate().expect("signer"),
        cancel: AtomicBool::new(true),
    });
    let dir = TempDir::new("cancel");
    let d = Device::with_signer(
        "erin",
        dir,
        secrets.clone(),
        signer.clone(),
        &srv.base(),
        &srv.relay_url(),
    );
    let tk = d.link.keys().transport_key().expect("tk");
    let snapshot = |s: &MemorySecretStore| {
        s.names()
            .into_iter()
            .map(|n| (n.clone(), s.read(&n).unwrap().unwrap().as_bytes().to_vec()))
            .collect::<Vec<_>>()
    };
    let before = snapshot(&secrets);

    let err = d
        .link
        .register("erin", &Default::default())
        .await
        .expect_err("cancelled");
    assert_eq!(err, LinkError::Signer(SignError::Cancelled));
    assert!(!d.link.keys().is_registered());
    assert_eq!(snapshot(&secrets), before, "nothing written");
    // Invalid and taken usernames are refused before any signature.
    assert!(matches!(
        d.link.register("X", &Default::default()).await,
        Err(LinkError::InvalidUsername(_))
    ));

    signer.cancel.store(false, Ordering::SeqCst);
    assert_eq!(
        d.link
            .register("erin", &Default::default())
            .await
            .expect("register")
            .as_str(),
        "erin"
    );
    assert_eq!(d.link.keys().transport_key().expect("tk"), tk);
    let other = Device::new("other", &srv.base(), &srv.relay_url());
    assert_eq!(
        other.link.register("erin", &Default::default()).await,
        Err(LinkError::UsernameTaken("erin".into()))
    );

    // A cancelled rotation leaves the current keys and nothing pending.
    let registered = snapshot(&secrets);
    signer.cancel.store(true, Ordering::SeqCst);
    let err = d.link.rotate_keys().await.expect_err("cancelled");
    assert_eq!(err, LinkError::Signer(SignError::Cancelled));
    assert_eq!(d.link.keys().cert().expect("cert").generation, 1);
    assert_eq!(d.link.keys().transport_key().expect("tk"), tk);
    let after: Vec<_> = snapshot(&secrets)
        .into_iter()
        .filter(|(n, _)| n != "session")
        .collect();
    let registered: Vec<_> = registered
        .into_iter()
        .filter(|(n, _)| n != "session")
        .collect();
    assert_eq!(after, registered, "identity unchanged");
    // And the login still works with the unchanged keys.
    d.link.login().await.expect("login");
}
