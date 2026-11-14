//! The held route against the real server (task 10; `docs/PROTOCOL.md` §4.4 "Held
//! route", §7): PostgreSQL in Docker, the server's hold endpoints over a file store in
//! a temp directory, a fake clock for expiry, and engines that reach it only through
//! their server links. `just test-held`.
//!
//! A device is "offline" when its engine is not running (the server's presence is the
//! relay connection). "Killed" means the engine is dropped where it stands, without a
//! checkpoint, and a new one is started on the same state directory.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use synk_core::engine::HeldTuning;
use synk_core::link::{HoldRole, LinkEvent};
use synk_core::{PauseReason, RelayState, Retry, Route, TransferEvent, TransferState};
use synk_link_tests::{
    Device, EngineOpts, Fault, Proxy, ServerOpts, TestServer, connect_by_invite, held_server,
    wait_until, write_file,
};
use synk_proto::api::HoldState;
use synk_proto::ids::TransferId;
use synk_proto::peer::ErrorCode;

const MIB: usize = 1 << 20;
const LEAF: usize = 256 * 1024;
const DAY: i64 = 86_400;

fn opts() -> EngineOpts {
    EngineOpts {
        retry: Some(Retry {
            reconnect_min: Duration::from_millis(100),
            reconnect_max: Duration::from_secs(1),
            error_min: Duration::from_millis(100),
            error_max: Duration::from_secs(1),
        }),
        held: Some(HeldTuning {
            offline_grace: Duration::from_secs(4),
            ..HeldTuning::default()
        }),
        ..EngineOpts::default()
    }
}

/// Two registered, connected devices; neither runs an engine yet.
async fn pair(srv: &TestServer, base: &str, a: &str, b: &str) -> (Device, Device) {
    let relay = srv.relay_url();
    let alice = Device::new(a, base, &relay);
    alice.register().await;
    let bob = Device::new(b, base, &relay);
    bob.register().await;
    connect_by_invite(&alice, &bob).await;
    (alice, bob)
}

/// The device comes online: engine, relay, event stream.
async fn online(d: &mut Device, o: EngineOpts) {
    d.start_engine(o).await;
    d.link.start();
}

fn held(s: &TransferState) -> bool {
    matches!(s, TransferState::Held { .. })
}

fn saved(s: &TransferState) -> bool {
    *s == TransferState::Saved
}

fn delivered(s: &TransferState) -> bool {
    *s == TransferState::Delivered
}

fn paused_offline(s: &TransferState) -> bool {
    *s == TransferState::Paused(PauseReason::Offline)
}

fn routes(d: &Device, id: TransferId) -> Vec<Route> {
    d.transfer_events()
        .into_iter()
        .filter_map(|e| match e {
            TransferEvent::Route { id: i, route } if i == id => Some(route),
            _ => None,
        })
        .collect()
}

fn saved_path(d: &Device, id: TransferId, file: u32) -> PathBuf {
    d.transfer_events()
        .into_iter()
        .find_map(|e| match e {
            TransferEvent::FileDone {
                id: i,
                file_index,
                path: Some(p),
            } if i == id && file_index == file => Some(p),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{}: file {file} not saved", d.name))
}

fn same(a: &Path, b: &Path) {
    assert_eq!(
        blake3::hash(&std::fs::read(a).expect("read")),
        blake3::hash(&std::fs::read(b).expect("read")),
        "{} differs from {}",
        a.display(),
        b.display()
    );
}

fn never_failed(d: &Device, id: TransferId) {
    for s in d.states(id) {
        assert!(
            !matches!(
                s,
                TransferState::Failed(_) | TransferState::Cancelled { .. }
            ),
            "{}: {:?}",
            d.name,
            d.states(id)
        );
    }
}

fn no_partials(d: &Device) {
    let dir = d.dir.0.join("received");
    let left: Vec<String> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".synkpart"))
                .collect()
        })
        .unwrap_or_default();
    assert!(left.is_empty(), "{}: partial files left: {left:?}", d.name);
}

fn no_duplicates(v: &[(u32, u64)]) -> bool {
    let set: HashSet<&(u32, u64)> = v.iter().collect();
    set.len() == v.len()
}

/// The holds of `d`'s sends, as the server lists them.
async fn sender_holds(d: &Device) -> Vec<HoldState> {
    let mut session = d.link.session().await.expect("session");
    let list = match d.link.client().holds(&session, HoldRole::Sender).await {
        // The server's clock was moved past the session's life.
        Err(e) if e.is_unauthorized() => {
            d.link.login().await.expect("login");
            session = d.link.session().await.expect("session");
            d.link.client().holds(&session, HoldRole::Sender).await
        }
        other => other,
    };
    list.expect("list")
        .holds
        .into_iter()
        .map(|h| h.state)
        .collect()
}

async fn storage_empties(srv: &TestServer) {
    wait_until("the hold storage to be empty", || {
        srv.stored_objects().is_empty().then_some(())
    })
    .await;
}

async fn no_incoming(d: &Device, wait: Duration) {
    tokio::time::sleep(wait).await;
    let events = d.transfer_events();
    assert!(events.is_empty(), "{}: unexpected {events:#?}", d.name);
}

/// Sends `files` from `alice` (online) to offline `bob` and waits until they are held.
async fn hold(alice: &Device, bob: &Device, files: Vec<PathBuf>, note: Option<&str>) -> TransferId {
    let id = alice
        .engine()
        .send(
            bob.link.keys().device_key(),
            files,
            note.map(str::to_string),
        )
        .await
        .expect("send");
    alice.wait_state(id, "held", held).await;
    never_failed(alice, id);
    id
}

/// SPEC flow 4: the receiver is offline, the sender uploads, the send shows Held, the
/// receiver starts and downloads, the copies are byte-identical, the server's objects
/// are deleted, and the sender shows Delivered. What the server stored is ciphertext.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_files_reach_a_receiver_that_was_offline() {
    let srv = held_server!(ServerOpts::default());
    let base = srv.base();
    let (mut alice, mut bob) = pair(&srv, &base, "alice", "bob").await;
    online(&mut alice, opts()).await;
    let big = alice.dir.0.join("quarterly-secret-figures.bin");
    write_file(&big, 9 * MIB + 12_345, 1);
    let small = alice.dir.0.join("tiny.txt");
    write_file(&small, 77, 2);
    let id = hold(
        &alice,
        &bob,
        vec![big.clone(), small.clone()],
        Some("for your eyes only"),
    )
    .await;
    assert_eq!(routes(&alice, id).first(), Some(&Route::Held));
    assert!(alice.transfer_events().iter().any(|e| matches!(
        e,
        TransferEvent::HoldProgress { done, total, .. } if done == total && *total == (9 * MIB + 12_345 + 77) as u64
    )));
    assert_eq!(sender_holds(&alice).await, vec![HoldState::Ready; 2]);
    // Server side: ciphertext only. No content, no file name, no note; headers padded.
    let objects = srv.stored_objects();
    assert_eq!(
        objects.len(),
        2 + 3 + 1,
        "two headers, three + one segments"
    );
    let plain = std::fs::read(&big).expect("read");
    let mut headers = 0;
    for (path, bytes) in &objects {
        for at in [0, 5000, 4 * MIB + 1, plain.len() - 100] {
            let needle = &plain[at..at + 64];
            assert!(
                !bytes.windows(64).any(|w| w == needle),
                "plaintext in {}",
                path.display()
            );
        }
        for secret in ["quarterly-secret-figures", "for your eyes only", "tiny.txt"] {
            assert!(
                !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                "{secret:?} in {}",
                path.display()
            );
        }
        assert!(!bytes.windows(16).any(|w| w == id.0), "transfer id stored");
        if path.file_name().is_some_and(|n| n == "header") {
            headers += 1;
            let env: synk_proto::hold::HeldHeaderEnvelope =
                synk_proto::codec::from_cbor(bytes).expect("envelope");
            assert_eq!((env.sealed.len() - 16) % 4096, 0, "header padded");
        }
    }
    assert_eq!(headers, 2);
    // The receiver starts: both files arrive from the hold store.
    alice.stop_engine().await;
    online(&mut bob, opts()).await;
    bob.wait_state(id, "saved", saved).await;
    never_failed(&bob, id);
    assert_eq!(routes(&bob, id), vec![Route::Held]);
    same(&saved_path(&bob, id, 0), &big);
    same(&saved_path(&bob, id, 1), &small);
    no_partials(&bob);
    storage_empties(&srv).await;
    assert!(alice.counts.served.lock().unwrap().is_empty());
    let got = bob.counts.downloaded.lock().unwrap().clone();
    assert!(no_duplicates(&got));
    assert_eq!(got.len(), (9 * MIB + 12_345).div_ceil(LEAF) + 1);
    // The sender, back later, finds its holds delivered.
    online(&mut alice, opts()).await;
    alice.wait_state(id, "delivered", delivered).await;
    assert_eq!(sender_holds(&alice).await, vec![HoldState::Delivered; 2]);
}

/// The sender is killed mid-upload and restarted: only missing segments are uploaded.
/// The receiver is killed mid-download and restarted: verified leaves are kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kills_mid_upload_and_mid_download_resume() {
    let srv = held_server!(ServerOpts::default());
    let base = srv.base();
    let (mut alice, mut bob) = pair(&srv, &base, "alice", "bob").await;
    online(&mut alice, opts()).await;
    let src = alice.dir.0.join("resume.bin");
    write_file(&src, 32 * MIB + 5, 3);
    let segments = 9;
    let leaves = 32 * 4 + 1;
    srv.tamper.stall_puts_after(Some(4));
    let id = alice
        .engine()
        .send(bob.link.keys().device_key(), vec![src.clone()], None)
        .await
        .expect("send");
    wait_until("some segments on the server", || {
        (alice.counts.uploaded.lock().unwrap().len() >= 4).then_some(())
    })
    .await;
    alice.kill_engine().await;
    assert!(srv.tamper.segment_puts().len() < segments);
    srv.tamper.stall_puts_after(None);
    alice.clear_events();
    alice.start_engine(opts()).await;
    alice.wait_state(id, "held after the restart", held).await;
    never_failed(&alice, id);
    // Every segment is on the server, and the restarted engine uploaded only what was
    // missing: at most the segments that were in flight at the kill went twice.
    let puts = srv.tamper.segment_puts();
    let distinct: HashSet<u64> = puts.iter().map(|(_, s)| *s).collect();
    assert_eq!(distinct.len(), segments);
    assert!(puts.len() <= segments + 3, "{puts:?}");
    let uploaded = alice.counts.uploaded.lock().unwrap().len();
    assert!(
        uploaded <= segments + 3,
        "{uploaded} uploads for {segments} segments"
    );
    assert_eq!(sender_holds(&alice).await, vec![HoldState::Ready]);
    alice.stop_engine().await;

    srv.tamper.stall_gets_after(Some(3));
    online(&mut bob, opts()).await;
    wait_until("some leaves from the hold store", || {
        (bob.counts.downloaded.lock().unwrap().len() >= 40).then_some(())
    })
    .await;
    bob.kill_engine().await;
    srv.tamper.stall_gets_after(None);
    bob.clear_events();
    bob.start_engine(opts()).await;
    bob.wait_state(id, "saved", saved).await;
    never_failed(&bob, id);
    same(&saved_path(&bob, id, 0), &src);
    no_partials(&bob);
    let got = bob.counts.downloaded.lock().unwrap().clone();
    let distinct: HashSet<&(u32, u64)> = got.iter().collect();
    assert!(distinct.len() <= leaves);
    // Fetched twice: at most what was in flight (not yet checkpointed) at the kill.
    assert!(
        got.len() - distinct.len() <= 4 * 16,
        "{} fetched, {} distinct",
        got.len(),
        distinct.len()
    );
    storage_empties(&srv).await;
}

/// The server (API) becomes unreachable mid-upload and mid-download: Paused, never
/// Failed, and both continue when it is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_outages_pause_and_continue() {
    let srv = held_server!(ServerOpts::default());
    let proxy = Proxy::start(srv.api_addr()).await;
    let (mut alice, mut bob) = pair(&srv, &proxy.url, "alice", "bob").await;
    online(&mut alice, opts()).await;
    let src = alice.dir.0.join("outage.bin");
    write_file(&src, 24 * MIB, 4);
    srv.tamper.slow_puts(Some(Duration::from_millis(300)));
    let id = alice
        .engine()
        .send(bob.link.keys().device_key(), vec![src.clone()], None)
        .await
        .expect("send");
    wait_until("some segments on the server", || {
        (srv.tamper.segment_puts().len() >= 2).then_some(())
    })
    .await;
    proxy.cut();
    alice.wait_state(id, "paused", paused_offline).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    never_failed(&alice, id);
    assert!(!alice.states(id).iter().any(held));
    srv.tamper.slow_puts(None);
    proxy.restore();
    alice.wait_state(id, "held", held).await;
    never_failed(&alice, id);
    // (A segment whose upload was cut off and repeated may have been stored twice,
    // with the same bytes.)
    let puts = srv.tamper.segment_puts();
    let distinct: HashSet<u64> = puts.iter().map(|(_, s)| *s).collect();
    assert_eq!(distinct.len(), 6);
    assert!(puts.len() <= 6 + 3, "{puts:?}");
    alice.stop_engine().await;

    srv.tamper.stall_gets_after(Some(2));
    online(&mut bob, opts()).await;
    wait_until("some leaves from the hold store", || {
        (bob.counts.downloaded.lock().unwrap().len() >= 20).then_some(())
    })
    .await;
    bob.clear_events();
    proxy.cut();
    srv.tamper.stall_gets_after(None);
    bob.wait_state(id, "paused", paused_offline).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    proxy.restore();
    bob.wait_state(id, "saved", saved).await;
    never_failed(&bob, id);
    same(&saved_path(&bob, id, 0), &src);
    assert!(no_duplicates(&bob.counts.downloaded.lock().unwrap()));
    storage_empties(&srv).await;
}

/// The receiver comes online mid-upload: the rest goes direct, the unfinished hold is
/// deleted, and no leaf is fetched twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_coming_online_mid_upload_gets_the_rest_direct() {
    let srv = held_server!(ServerOpts::default());
    let base = srv.base();
    let (mut alice, mut bob) = pair(&srv, &base, "alice", "bob").await;
    online(&mut alice, opts()).await;
    let src = alice.dir.0.join("appear.bin");
    write_file(&src, 24 * MIB + 9, 5);
    srv.tamper.stall_puts_after(Some(2));
    let id = alice
        .engine()
        .send(bob.link.keys().device_key(), vec![src.clone()], None)
        .await
        .expect("send");
    wait_until("some segments on the server", || {
        (srv.tamper.segment_puts().len() >= 2).then_some(())
    })
    .await;
    assert_eq!(routes(&alice, id), vec![Route::Held]);
    online(&mut bob, opts()).await;
    bob.wait_state(id, "saved", saved).await;
    alice.wait_state(id, "delivered", delivered).await;
    never_failed(&alice, id);
    never_failed(&bob, id);
    same(&saved_path(&bob, id, 0), &src);
    assert!(
        routes(&alice, id)
            .iter()
            .any(|r| matches!(r, Route::Direct | Route::Relayed))
    );
    assert!(!alice.states(id).iter().any(held), "{:?}", alice.states(id));
    // Everything came over the connection, each leaf once; nothing from the hold store.
    assert!(bob.counts.downloaded.lock().unwrap().is_empty());
    let served = alice.counts.served.lock().unwrap().clone();
    assert_eq!(served.len(), 24 * 4 + 1);
    assert!(no_duplicates(&served));
    srv.tamper.stall_puts_after(None);
    wait_until("the hold to be cancelled", || {
        srv.stored_objects().is_empty().then_some(())
    })
    .await;
    assert_eq!(sender_holds(&alice).await, vec![HoldState::Cancelled]);
    assert!(srv.tamper.segment_puts().len() < 7);
}

/// The sender comes online while the receiver downloads from the hold store: the rest
/// goes direct. The sender goes offline again: the receiver continues from the hold
/// store. (Network-testing fault cases 6 and 7 for the held route.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn routes_switch_during_a_download_from_the_hold_store() {
    let srv = held_server!(ServerOpts::default());
    let base = srv.base();
    let (mut alice, mut bob) = pair(&srv, &base, "alice", "bob").await;
    online(&mut alice, opts()).await;
    let src = alice.dir.0.join("switch.bin");
    write_file(&src, 40 * MIB + 3, 6);
    let leaves = 40 * 4 + 1;
    let id = hold(&alice, &bob, vec![src.clone()], None).await;
    alice.stop_engine().await;

    srv.tamper.stall_gets_after(Some(2));
    online(&mut bob, opts()).await;
    wait_until("some leaves from the hold store", || {
        (bob.counts.downloaded.lock().unwrap().len() >= 16).then_some(())
    })
    .await;
    assert_eq!(routes(&bob, id), vec![Route::Held]);
    // The sender comes online and serves slowly.
    alice
        .start_engine(EngineOpts {
            serve_delay: Some(Duration::from_millis(40)),
            ..opts()
        })
        .await;
    wait_until("the direct route", || {
        routes(&bob, id)
            .iter()
            .any(|r| matches!(r, Route::Direct | Route::Relayed))
            .then_some(())
    })
    .await;
    let from_hold_first = bob.counts.downloaded.lock().unwrap().len();
    wait_until("some leaves direct", || {
        (alice.counts.served.lock().unwrap().len() >= 24).then_some(())
    })
    .await;
    // No download from the hold store runs beside the connection.
    let held_during_direct = bob.counts.downloaded.lock().unwrap().len();
    assert!(
        held_during_direct <= from_hold_first + 4,
        "{held_during_direct}"
    );
    // The sender goes away again.
    srv.tamper.stall_gets_after(None);
    alice.kill_engine().await;
    bob.wait_state(id, "saved", saved).await;
    never_failed(&bob, id);
    same(&saved_path(&bob, id, 0), &src);
    let r = routes(&bob, id);
    assert_eq!(r.first(), Some(&Route::Held), "{r:?}");
    assert_eq!(r.last(), Some(&Route::Held), "{r:?}");
    // No verified leaf was fetched again by the other route: what both routes
    // delivered can only have been in flight when the connection went (32 at most).
    let from_hold = bob.counts.downloaded.lock().unwrap().clone();
    assert!(no_duplicates(&from_hold));
    assert!(from_hold.len() < leaves);
    let served: HashSet<(u32, u64)> = alice
        .counts
        .served
        .lock()
        .unwrap()
        .iter()
        .copied()
        .collect();
    let both = from_hold.iter().filter(|l| served.contains(l)).count();
    assert!(both <= 32, "{both} leaves by both routes");
    storage_empties(&srv).await;
    alice.clear_events();
    alice.start_engine(opts()).await;
    alice.wait_state(id, "delivered", delivered).await;
}

/// SPEC flow 6: unclaimed for 24 h, the sender shows Expired; a receiver that starts
/// afterwards gets nothing and shows nothing. And a download that is under way when
/// the time runs out stops cleanly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn holds_expire_after_24_hours() {
    let srv = held_server!(ServerOpts::default());
    let base = srv.base();
    let (mut alice, mut bob) = pair(&srv, &base, "alice", "bob").await;
    online(&mut alice, opts()).await;
    let src = alice.dir.0.join("expire.bin");
    write_file(&src, 5 * MIB, 7);
    let id = hold(&alice, &bob, vec![src.clone()], None).await;
    let Some(TransferState::Held { expires_at }) = alice.states(id).into_iter().find(held) else {
        panic!("not held");
    };
    // The server's (fake) clock decides: 24 h after the upload completed.
    let now = synk_server::clock::Clock::now(&*srv.clock);
    assert_eq!(expires_at, now + DAY, "expires 24 h after completion");
    assert_eq!(synk_core::events::held_hours_left(expires_at, now), 24);
    assert_eq!(
        synk_core::events::held_hours_left(expires_at, now + 3601),
        23
    );
    // Not yet.
    srv.clock.advance(DAY - 300);
    srv.sweep().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!alice.states(id).iter().any(TransferState::is_terminal));
    srv.clock.advance(600);
    srv.sweep().await;
    alice
        .wait_state(id, "expired", |s| *s == TransferState::Expired)
        .await;
    assert!(srv.stored_objects().is_empty());
    assert_eq!(sender_holds(&alice).await, vec![HoldState::Expired]);
    online(&mut bob, opts()).await;
    no_incoming(&bob, Duration::from_secs(3)).await;
    no_partials(&bob);

    // A second send; this time the receiver is downloading when the time runs out.
    let src2 = alice.dir.0.join("expire-2.bin");
    write_file(&src2, 16 * MIB, 8);
    bob.stop_engine().await;
    wait_until("bob offline", || {
        alice
            .link
            .contact("bob")
            .is_some_and(|c| !c.online)
            .then_some(())
    })
    .await;
    let id2 = hold(&alice, &bob, vec![src2], None).await;
    alice.stop_engine().await;
    srv.tamper.stall_gets_after(Some(2));
    bob.clear_events();
    bob.start_engine(opts()).await;
    wait_until("some leaves from the hold store", || {
        (bob.counts.downloaded.lock().unwrap().len() >= 8).then_some(())
    })
    .await;
    srv.clock.advance(DAY + 60);
    srv.sweep().await;
    srv.tamper.stall_gets_after(None);
    bob.wait_state(id2, "expired", |s| *s == TransferState::Expired)
        .await;
    assert!(
        !bob.states(id2)
            .iter()
            .any(|s| matches!(s, TransferState::Failed(_)))
    );
    no_partials(&bob);
    assert!(
        !bob.transfer_events()
            .iter()
            .any(|e| matches!(e, TransferEvent::FileDone { .. }))
    );
    alice.clear_events();
    alice.start_engine(opts()).await;
    alice
        .wait_state(id2, "expired", |s| *s == TransferState::Expired)
        .await;
}

/// The server's limits (small ones here) fail a send with the quota code: a file over
/// the limit per file, and a send that would put the sender over its total.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quotas_fail_the_send_with_a_clear_code() {
    let srv = held_server!(ServerOpts {
        max_file_bytes: Some(2 * MIB as u64),
        max_sender_bytes: Some(3 * MIB as u64),
        ..ServerOpts::default()
    });
    let base = srv.base();
    let (mut alice, bob) = pair(&srv, &base, "alice", "bob").await;
    online(&mut alice, opts()).await;
    let peer = bob.link.keys().device_key();
    let big = alice.dir.0.join("too-big.bin");
    write_file(&big, 2 * MIB + 1, 9);
    let id = alice
        .engine()
        .send(peer, vec![big], None)
        .await
        .expect("send");
    let state = alice
        .wait_state(id, "a terminal state", TransferState::is_terminal)
        .await;
    assert_eq!(state, TransferState::Failed(ErrorCode::QuotaExceeded));
    assert!(sender_holds(&alice).await.is_empty());
    // Two files of 2 MiB: the second would exceed the sender's 3 MiB.
    let one = alice.dir.0.join("one.bin");
    write_file(&one, 2 * MIB, 10);
    let two = alice.dir.0.join("two.bin");
    write_file(&two, 2 * MIB, 11);
    let first = hold(&alice, &bob, vec![one], None).await;
    let second = alice
        .engine()
        .send(peer, vec![two], None)
        .await
        .expect("send");
    let state = alice
        .wait_state(second, "a terminal state", TransferState::is_terminal)
        .await;
    assert_eq!(state, TransferState::Failed(ErrorCode::QuotaExceeded));
    assert!(!alice.states(first).iter().any(TransferState::is_terminal));
    assert_eq!(sender_holds(&alice).await, vec![HoldState::Ready]);
}

/// Cancel while Held: the hold is deleted and the receiver never sees it. Cancel by
/// the receiver mid-download: partial data goes, the hold is not fetched again, and
/// the sender learns of it when the two connect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancels_on_either_side() {
    let srv = held_server!(ServerOpts::default());
    let base = srv.base();
    let (mut alice, mut bob) = pair(&srv, &base, "alice", "bob").await;
    online(&mut alice, opts()).await;
    let src = alice.dir.0.join("cancel.bin");
    write_file(&src, 6 * MIB, 12);
    let id = hold(&alice, &bob, vec![src.clone()], None).await;
    alice.engine().cancel(id).expect("cancel");
    alice
        .wait_state(id, "cancelled", |s| {
            *s == TransferState::Cancelled { by_peer: false }
        })
        .await;
    storage_empties(&srv).await;
    assert_eq!(sender_holds(&alice).await, vec![HoldState::Cancelled]);
    alice.stop_engine().await;
    online(&mut bob, opts()).await;
    no_incoming(&bob, Duration::from_secs(3)).await;
    bob.stop_engine().await;

    // Second send: the receiver cancels while downloading.
    alice.clear_events();
    alice.start_engine(opts()).await;
    wait_until("bob offline", || {
        alice
            .link
            .contact("bob")
            .is_some_and(|c| !c.online)
            .then_some(())
    })
    .await;
    let src2 = alice.dir.0.join("cancel-2.bin");
    write_file(&src2, 16 * MIB, 13);
    let id2 = hold(&alice, &bob, vec![src2], None).await;
    alice.stop_engine().await;
    srv.tamper.stall_gets_after(Some(2));
    bob.clear_events();
    bob.start_engine(opts()).await;
    wait_until("some leaves from the hold store", || {
        (bob.counts.downloaded.lock().unwrap().len() >= 8).then_some(())
    })
    .await;
    bob.engine().cancel(id2).expect("cancel");
    bob.wait_state(id2, "cancelled", |s| {
        *s == TransferState::Cancelled { by_peer: false }
    })
    .await;
    srv.tamper.stall_gets_after(None);
    no_partials(&bob);
    // Not fetched again, not even by a new engine.
    bob.kill_engine().await;
    bob.clear_events();
    let gets = srv.tamper.segment_gets();
    bob.start_engine(opts()).await;
    no_incoming(&bob, Duration::from_secs(3)).await;
    assert_eq!(srv.tamper.segment_gets(), gets);
    // The sender comes back: it hears of the cancel and deletes its hold.
    alice.clear_events();
    alice.start_engine(opts()).await;
    alice
        .wait_state(id2, "cancelled by the receiver", |s| {
            *s == TransferState::Cancelled { by_peer: true }
        })
        .await;
    storage_empties(&srv).await;
}

/// A malicious or broken store: flipped bits, swapped segments, a truncated object,
/// another hold's segments, an old header. Nothing of it is ever saved; the transfer
/// does not fail either: it waits for its sender and then arrives intact.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tampering_store_gets_nothing_saved() {
    let srv = held_server!(ServerOpts::default());
    let base = srv.base();
    let mut old_header: Option<Vec<u8>> = None;
    for case in 0..5 {
        let (mut alice, mut bob) =
            pair(&srv, &base, &format!("alice{case}"), &format!("bob{case}")).await;
        online(&mut alice, opts()).await;
        let src = alice.dir.0.join("tamper.bin");
        write_file(&src, 9 * MIB, 20 + case as u8);
        let puts_before = srv.tamper.puts().len();
        let first = hold(&alice, &bob, vec![src.clone()], None).await;
        let mut second = None;
        let header = srv
            .stored_objects()
            .into_iter()
            .find(|(p, _)| p.file_name().is_some_and(|n| n == "header"))
            .expect("header object")
            .1;
        let fault = match case {
            0 => Fault::Flip { segment: 1 },
            1 => Fault::Swap {
                segment: 0,
                with: 1,
            },
            2 => Fault::Truncate { segment: 2 },
            3 => {
                // A second send of the same size: the first hold's segments are served
                // for both holds. The first send arrives; the second must not.
                let other = alice.dir.0.join("other.bin");
                write_file(&other, 9 * MIB, 99);
                second = Some(hold(&alice, &bob, vec![other], None).await);
                Fault::OtherHold {
                    from: srv.tamper.puts()[puts_before].0,
                }
            }
            _ => Fault::Header(old_header.clone().expect("an older header")),
        };
        old_header.get_or_insert(header);
        // The send whose download is falsified.
        let id = second.unwrap_or(first);
        alice.stop_engine().await;
        srv.tamper.add(fault.clone());
        online(&mut bob, opts()).await;
        if matches!(fault, Fault::Header(_)) {
            // A header that was signed for another hold: there is no transfer at all.
            no_incoming(&bob, Duration::from_secs(3)).await;
        } else {
            // The download starts, bad leaves are refused, and the hold store is given
            // up: the transfer waits for its sender.
            wait_until("the hold store to be given up", || {
                let states = bob.states(id);
                let received = states.iter().position(|s| *s == TransferState::Receiving)?;
                states[received..].iter().any(paused_offline).then_some(())
            })
            .await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            never_failed(&bob, id);
            assert!(!bob.states(id).iter().any(saved), "{fault:?}");
        }
        let finals: Vec<String> = std::fs::read_dir(bob.dir.0.join("received"))
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| !n.ends_with(".synkpart"))
                    .collect()
            })
            .unwrap_or_default();
        if second.is_some() {
            // Only the send that was served its own segments is there.
            bob.wait_state(first, "the genuine send saved", saved).await;
            same(&saved_path(&bob, first, 0), &src);
        } else {
            assert!(finals.is_empty(), "{fault:?}: saved {finals:?}");
        }
        // The sender returns (the store still lies): the file arrives intact, direct.
        alice.clear_events();
        alice.start_engine(opts()).await;
        bob.wait_state(id, "saved", saved).await;
        never_failed(&bob, id);
        let saved_file = saved_path(&bob, id, 0);
        let source = if second.is_some() {
            alice.dir.0.join("other.bin")
        } else {
            src.clone()
        };
        same(&saved_file, &source);
        alice.wait_state(id, "delivered", delivered).await;
        if second.is_some() {
            alice.wait_state(first, "delivered", delivered).await;
        }
        srv.tamper.clear();
        storage_empties(&srv).await;
        alice.stop_engine().await;
        bob.stop_engine().await;
    }
}

/// A hold from someone who is not (any longer) a contact is not a transfer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hold_from_a_removed_contact_is_ignored() {
    let srv = held_server!(ServerOpts::default());
    let base = srv.base();
    let (mut mallory, mut bob) = pair(&srv, &base, "mallory", "bob").await;
    online(&mut mallory, opts()).await;
    let src = mallory.dir.0.join("unwanted.bin");
    write_file(&src, 2 * MIB, 30);
    hold(&mallory, &bob, vec![src], None).await;
    // Bob removes the contact before he comes online.
    bob.link.remove_contact("mallory").await.expect("remove");
    online(&mut bob, opts()).await;
    no_incoming(&bob, Duration::from_secs(3)).await;
    let received = bob.dir.0.join("received");
    let names: Vec<_> = std::fs::read_dir(&received)
        .map(|d| d.flatten().collect())
        .unwrap_or_default();
    assert!(names.is_empty(), "{names:?}");
}

/// A send of several files is partly delivered direct, then the receiver goes
/// offline: only the undelivered files are held, and it fetches exactly those.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_undelivered_files_of_a_send_are_held() {
    let srv = held_server!(ServerOpts::default());
    let base = srv.base();
    let (mut alice, mut bob) = pair(&srv, &base, "alice", "bob").await;
    alice
        .start_engine(EngineOpts {
            serve_delay: Some(Duration::from_millis(60)),
            ..opts()
        })
        .await;
    alice.link.start();
    online(&mut bob, opts()).await;
    // The send starts once Alice sees Bob online: with Bob still offline to her, it
    // would go to the hold store at once and the first file would arrive held, not
    // direct (the scenario here is a receiver that leaves mid-send).
    alice
        .wait_link("bob online", |e| {
            matches!(e, LinkEvent::ContactOnline { username, .. } if username.as_str() == "bob")
        })
        .await;
    let files: Vec<PathBuf> = [(2 * MIB, 40u8), (6 * MIB, 41), (3 * MIB + 1, 42)]
        .iter()
        .enumerate()
        .map(|(i, (len, seed))| {
            let p = alice.dir.0.join(format!("part-{i}.bin"));
            write_file(&p, *len, *seed);
            p
        })
        .collect();
    let id = alice
        .engine()
        .send(bob.link.keys().device_key(), files.clone(), None)
        .await
        .expect("send");
    wait_until("the first file to be delivered", || {
        alice
            .transfer_events()
            .iter()
            .any(|e| matches!(e, TransferEvent::FileDone { id: i, file_index: 0, .. } if *i == id))
            .then_some(())
    })
    .await;
    // The receiver goes offline in the middle of the second file.
    bob.kill_engine().await;
    alice.wait_state(id, "held", held).await;
    never_failed(&alice, id);
    assert_eq!(sender_holds(&alice).await, vec![HoldState::Ready; 2]);
    assert!(
        alice
            .counts
            .uploaded
            .lock()
            .unwrap()
            .iter()
            .all(|(file, _)| *file != 0),
        "the delivered file was uploaded"
    );
    alice.stop_engine().await;
    bob.clear_events();
    bob.start_engine(opts()).await;
    bob.wait_state(id, "saved", saved).await;
    never_failed(&bob, id);
    for (i, f) in files.iter().enumerate().skip(1) {
        same(&saved_path(&bob, id, i as u32), f);
    }
    let first = bob.dir.0.join("received").join("part-0.bin");
    same(&first, &files[0]);
    no_partials(&bob);
    let got = bob.counts.downloaded.lock().unwrap().clone();
    assert!(got.iter().all(|(file, _)| *file != 0));
    assert!(no_duplicates(&got));
    storage_empties(&srv).await;
    alice.clear_events();
    alice.start_engine(opts()).await;
    alice.wait_state(id, "delivered", delivered).await;
}

/// Starting the engine does not depend on the server: with the server down it starts
/// and connects to the relay when the server is back; a relay that refuses the device
/// is a state, not a start failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_engine_starts_whatever_the_relay_says() {
    let srv = held_server!(ServerOpts::default());
    let base = srv.base();
    let (alice, _bob) = pair(&srv, &base, "alice", "bob").await;
    srv.stop().await;
    let mut cfg = alice.engine_config(&opts());
    cfg.relay_wait = Duration::from_secs(1);
    let (engine, _events) = synk_core::Engine::start(cfg)
        .await
        .expect("the engine starts while the server is down");
    alice.link.attach(engine.control());
    alice.link.start();
    let status = engine.control().net_status().expect("status");
    assert_ne!(status.relay, RelayState::Connected);
    srv.restart().await;
    // iroh dials the relay again with a backoff of up to 16 s (plus jitter).
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    while !alice
        .link_events()
        .contains(&LinkEvent::Relay(RelayState::Connected))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "no relay connection after the server came back: {:?}",
            alice.link_events()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    engine.shutdown().await;

    // A relay that does not know this device (another server's): refused, reported.
    let Some(other) = TestServer::start_with(ServerOpts::default()).await else {
        return;
    };
    let mut cfg = alice.engine_config(&opts());
    cfg.relay_url = Some(other.relay_url());
    cfg.relay_wait = Duration::from_secs(10);
    let started = std::time::Instant::now();
    let (engine, _events) = synk_core::Engine::start(cfg)
        .await
        .expect("the engine starts although the relay refuses the device");
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "an explicit refusal ends the wait"
    );
    wait_until("the refusal to be reported", || {
        match engine.control().net_status().map(|s| s.relay) {
            Some(RelayState::Refused(reason)) => {
                assert!(reason.contains("not a registered device"), "{reason}");
                Some(())
            }
            _ => None,
        }
    })
    .await;
    engine.shutdown().await;
}
