//! Two in-process engines over real QUIC on loopback (`docs/PROTOCOL.md` §4).
//!
//! Every successful case checks the received file against the source by BLAKE3 and that
//! no `.synkpart` is left. Fault cases use the sender-side [`TestHooks`].

use std::collections::HashSet;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use synk_proto::api::PeerAddr;
use synk_proto::chunking::LEAF_LOG2_V1;
use synk_proto::identity::DeviceKey;
use synk_proto::ids::TransferId;
use synk_proto::peer::ErrorCode;

use super::*;
use crate::contacts::MemoryDirectory;
use crate::events::{Direction, Route, TransferEvent, TransferState};
use crate::identity::{
    DeviceSigner, HoldSecret, LocalIdentity, SoftwareDeviceSigner, TransportSecret,
};
use crate::names::PART_SUFFIX;
use crate::store::MemoryStore;

const LEAF: u64 = 1 << LEAF_LOG2_V1;
const WAIT: Duration = Duration::from_secs(60);

/// A directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = u64::from_be_bytes(random_bytes().expect("rng"));
        let dir = std::env::temp_dir().join(format!("synk-{tag}-{n:016x}"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn identity() -> (SoftwareDeviceSigner, LocalIdentity) {
    let signer = SoftwareDeviceSigner::generate().expect("signer");
    let id = LocalIdentity::certify(
        &signer,
        TransportSecret::generate().expect("transport"),
        &HoldSecret::generate().expect("hold"),
        1,
        1_763_000_000,
    )
    .expect("certify");
    (signer, id)
}

struct Node {
    engine: Engine,
    events: EventReceiver,
    dir: Arc<MemoryDirectory>,
    store: Arc<MemoryStore>,
    hooks: Arc<TestHooks>,
    save: TempDir,
    device: DeviceKey,
}

impl Node {
    async fn start(tag: &str) -> Self {
        let (_, id) = identity();
        Self::start_with(tag, id, |_| {}).await
    }

    async fn start_with(
        tag: &str,
        id: LocalIdentity,
        tweak: impl FnOnce(&mut EngineConfig),
    ) -> Self {
        let dir = Arc::new(MemoryDirectory::new());
        let store = Arc::new(MemoryStore::new());
        let save = TempDir::new(tag);
        let device = id.device_key();
        let mut cfg = EngineConfig::new(id, dir.clone(), save.path().to_path_buf());
        cfg.store = store.clone();
        tweak(&mut cfg);
        let hooks = cfg.hooks.clone();
        let (engine, events) = Engine::start(cfg).await.expect("engine starts");
        Self {
            engine,
            events,
            dir,
            store,
            hooks,
            save,
            device,
        }
    }

    fn addr(&self) -> PeerAddr {
        self.engine.addr()
    }

    /// Makes `other` a contact of this node.
    fn knows(&self, other: &Node) {
        self.dir.insert(other.device, other.addr());
    }

    /// Waits until `id` reaches a terminal state; returns it and the events seen.
    async fn until_terminal(&mut self, id: TransferId) -> (TransferState, Vec<TransferEvent>) {
        let mut seen = Vec::new();
        loop {
            let ev = match tokio::time::timeout(WAIT, self.events.recv()).await {
                Ok(ev) => ev.expect("event stream open"),
                Err(_) => panic!("transfer did not finish in time; events so far: {seen:#?}"),
            };
            if event_id(&ev) != id {
                continue;
            }
            seen.push(ev.clone());
            if let TransferEvent::State { state, .. } = ev
                && state.is_terminal()
            {
                return (state, seen);
            }
        }
    }

    /// Collects events for `wait`, returning those seen.
    async fn drain(&mut self, wait: Duration) -> Vec<TransferEvent> {
        let mut seen = Vec::new();
        let deadline = tokio::time::Instant::now() + wait;
        while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, self.events.recv()).await {
            seen.push(ev);
        }
        seen
    }

    /// Entries in the save directory.
    fn saved_names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.save.path())
            .expect("read dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn assert_no_partials(&self) {
        let parts: Vec<String> = self
            .saved_names()
            .into_iter()
            .filter(|n| n.ends_with(PART_SUFFIX))
            .collect();
        assert!(parts.is_empty(), "partials left: {parts:?}");
    }

    /// Waits until the store holds no transfer (tombstones are dropped on `CancelAck`).
    async fn store_drains(&self) {
        for _ in 0..200 {
            if self.store.transfer_ids().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("store still holds {:?}", self.store.transfer_ids());
    }
}

fn event_id(ev: &TransferEvent) -> TransferId {
    ev.id()
}

async fn pair() -> (Node, Node) {
    let a = Node::start("a").await;
    let b = Node::start("b").await;
    a.knows(&b);
    b.knows(&a);
    (a, b)
}

/// Deterministic pseudo-random content (BLAKE3 output stream seeded by `seed`).
fn write_file(dir: &Path, name: &str, size: u64, seed: &str) -> PathBuf {
    let path = dir.join(name);
    let mut out = std::fs::File::create(&path).expect("create");
    let mut xof = blake3::Hasher::new().update(seed.as_bytes()).finalize_xof();
    let mut buf = vec![0u8; 1 << 16];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        xof.fill(&mut buf[..n]);
        out.write_all(&buf[..n]).expect("write");
        left -= n as u64;
    }
    path
}

fn file_hash(path: &Path) -> blake3::Hash {
    let mut h = blake3::Hasher::new();
    h.update_reader(std::fs::File::open(path).expect("open"))
        .expect("read");
    h.finalize()
}

/// Saved paths per file index, from the receiver's events.
fn saved_paths(events: &[TransferEvent]) -> Vec<(u32, PathBuf)> {
    let mut out: Vec<(u32, PathBuf)> = events
        .iter()
        .filter_map(|e| match e {
            TransferEvent::FileDone {
                file_index,
                path: Some(p),
                ..
            } => Some((*file_index, p.clone())),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

/// Sends `files` from `a` to `b` and checks a byte-identical, clean delivery.
async fn send_and_verify(a: &mut Node, b: &mut Node, files: &[PathBuf], note: Option<&str>) {
    let id = a
        .engine
        .send(b.device, files.to_vec(), note.map(str::to_string))
        .await
        .expect("send accepted");
    let (sent, sender_events) = a.until_terminal(id).await;
    let (received, receiver_events) = b.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered, "sender: {sender_events:?}");
    assert_eq!(
        received,
        TransferState::Saved,
        "receiver: {receiver_events:?}"
    );
    match receiver_events.first() {
        Some(TransferEvent::Added {
            direction,
            files: summaries,
            note: got_note,
            peer,
            ..
        }) => {
            assert_eq!(*direction, Direction::Incoming);
            assert_eq!(summaries.len(), files.len());
            assert_eq!(got_note.as_deref(), note);
            assert_eq!(*peer, a.device);
        }
        other => panic!("first receiver event was {other:?}"),
    }
    let saved = saved_paths(&receiver_events);
    assert_eq!(saved.len(), files.len());
    for (i, path) in saved {
        assert_eq!(file_hash(&files[i as usize]), file_hash(&path), "file {i}");
        assert_eq!(path.parent(), Some(b.save.path()));
    }
    let delivered = sender_events
        .iter()
        .filter(|e| matches!(e, TransferEvent::FileDone { path: None, .. }))
        .count();
    assert_eq!(delivered, files.len());
    assert!(
        sender_events.contains(&TransferEvent::Route {
            id,
            route: Route::Direct
        }),
        "route reported: {sender_events:?}"
    );
    let total: u64 = files
        .iter()
        .map(|f| f.metadata().expect("meta").len())
        .sum();
    assert!(
        receiver_events.contains(&TransferEvent::Progress {
            id,
            done: total,
            total
        }),
        "final progress on the receiver"
    );
    b.assert_no_partials();
    a.store_drains().await;
    b.store_drains().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edge_sizes_arrive_byte_identical() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    for (i, size) in [0, 1, LEAF - 1, LEAF, LEAF + 1, 5 * LEAF + 17]
        .into_iter()
        .enumerate()
    {
        let f = write_file(
            src.path(),
            &format!("size-{size}.bin"),
            size,
            &format!("s{i}"),
        );
        send_and_verify(&mut a, &mut b, &[f], None).await;
    }
    // The other direction reuses the same connection.
    let back = write_file(src.path(), "back.bin", 3 * LEAF, "back");
    send_and_verify(&mut b, &mut a, &[back], Some("from b")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_small_files_in_one_offer() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let files: Vec<PathBuf> = (0..300u64)
        .map(|i| {
            write_file(
                src.path(),
                &format!("f{i:03}.txt"),
                (i * 37) % 4000,
                &format!("{i}"),
            )
        })
        .collect();
    send_and_verify(&mut a, &mut b, &files, Some("three hundred files")).await;
    assert_eq!(b.saved_names().len(), 300);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn names_are_made_unique_on_the_receiver() {
    let (mut a, mut b) = pair().await;
    let src1 = TempDir::new("src1");
    let src2 = TempDir::new("src2");
    std::fs::write(b.save.path().join("report.pdf"), b"already here").expect("write");
    let f1 = write_file(src1.path(), "report.pdf", 10, "one");
    let f2 = write_file(src2.path(), "report.pdf", 20, "two");
    let f3 = write_file(src1.path(), ".hidden", 5, "three");
    let id = a
        .engine
        .send(b.device, vec![f1, f2, f3], None)
        .await
        .expect("send");
    let (state, events) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved);
    let names: HashSet<String> = saved_paths(&events)
        .into_iter()
        .map(|(_, p)| p.file_name().expect("name").to_string_lossy().into_owned())
        .collect();
    let expected: HashSet<String> = ["report (1).pdf", "report (2).pdf", "hidden"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(names, expected);
    assert_eq!(
        std::fs::read(b.save.path().join("report.pdf")).expect("read"),
        b"already here"
    );
    a.until_terminal(id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_requests_are_rejected_before_a_transfer_exists() {
    let (a, b) = pair().await;
    let src = TempDir::new("src");
    let f = write_file(src.path(), "x", 1, "x");
    assert!(matches!(
        a.engine.send(b.device, vec![], None).await,
        Err(EngineError::NoFiles)
    ));
    assert!(matches!(
        a.engine
            .send(b.device, vec![f.clone()], Some("a".repeat(501)))
            .await,
        Err(EngineError::Note(_))
    ));
    assert!(matches!(
        a.engine
            .send(b.device, vec![src.path().join("missing")], None)
            .await,
        Err(EngineError::Source { .. })
    ));
    assert!(matches!(
        a.engine
            .send(b.device, vec![src.path().to_path_buf()], None)
            .await,
        Err(EngineError::Source { .. })
    ));
    assert!(matches!(
        a.engine.cancel(TransferId([9; 16])),
        Err(EngineError::UnknownTransfer)
    ));
    assert!(
        a.engine
            .send(b.device, vec![f], Some("é".repeat(500)))
            .await
            .is_ok()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupted_leaf_is_requested_again() {
    let (mut a, mut b) = pair().await;
    lock(&a.hooks.corrupt).insert((0, 3), 1);
    lock(&a.hooks.corrupt).insert((0, 7), 3);
    let src = TempDir::new("src");
    let f = write_file(src.path(), "c.bin", 10 * LEAF + 5, "corrupt");
    send_and_verify(&mut a, &mut b, &[f], None).await;
    assert_eq!(lock(&a.hooks.corrupt).get(&(0, 3)), Some(&0));
    assert_eq!(lock(&a.hooks.corrupt).get(&(0, 7)), Some(&0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn persistent_corruption_fails_with_verification_failed() {
    let (mut a, mut b) = pair().await;
    lock(&a.hooks.corrupt).insert((0, 2), u32::MAX);
    let src = TempDir::new("src");
    let f = write_file(src.path(), "bad.bin", 6 * LEAF, "bad");
    let id = a.engine.send(b.device, vec![f], None).await.expect("send");
    let (r, _) = b.until_terminal(id).await;
    let (s, _) = a.until_terminal(id).await;
    assert_eq!(r, TransferState::Failed(ErrorCode::VerificationFailed));
    assert_eq!(s, TransferState::Failed(ErrorCode::VerificationFailed));
    // Sent once and re-requested three times.
    assert_eq!(lock(&a.hooks.corrupt).get(&(0, 2)), Some(&(u32::MAX - 4)));
    assert!(b.saved_names().is_empty(), "{:?}", b.saved_names());
    a.store_drains().await;
    b.store_drains().await;
}

/// Starts a 24-leaf send whose sender stops serving after `after` leaves. Returns once
/// the receiver has the offer and, if `after > 0`, has verified some data.
async fn held_send(a: &mut Node, b: &mut Node, src: &TempDir, after: u64) -> (TransferId, PathBuf) {
    *lock(&a.hooks.hold_after) = Some(after);
    let f = write_file(src.path(), "held.bin", 24 * LEAF, "held");
    let id = a
        .engine
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send");
    loop {
        let ev = tokio::time::timeout(WAIT, b.events.recv())
            .await
            .expect("offer and progress in time")
            .expect("events");
        match ev {
            TransferEvent::Added { .. } if after == 0 => break,
            TransferEvent::Progress { done, .. } if done > 0 => break,
            _ => {}
        }
    }
    while a.hooks.served.load(Ordering::SeqCst) < after {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    (id, f)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn source_changed_mid_transfer_fails_both_sides() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    // Nothing is served before the edit, so whichever leaf the edit hits is read after
    // it (the offer, and so the hashing, is complete).
    let (id, f) = held_send(&mut a, &mut b, &src, 0).await;
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&f)
            .expect("open");
        file.seek(SeekFrom::Start(20 * LEAF)).expect("seek");
        file.write_all(b"edited after sending").expect("edit");
    }
    a.hooks.gate.add_permits(1);
    let (s, _) = a.until_terminal(id).await;
    let (r, _) = b.until_terminal(id).await;
    assert_eq!(s, TransferState::Failed(ErrorCode::SourceChanged));
    assert_eq!(r, TransferState::Failed(ErrorCode::SourceChanged));
    assert!(b.saved_names().is_empty(), "{:?}", b.saved_names());
    a.store_drains().await;
    b.store_drains().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_cancels_mid_transfer() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, _) = held_send(&mut a, &mut b, &src, 4).await;
    a.engine.cancel(id).expect("cancel");
    let (s, _) = a.until_terminal(id).await;
    let (r, _) = b.until_terminal(id).await;
    assert_eq!(s, TransferState::Cancelled { by_peer: false });
    assert_eq!(r, TransferState::Cancelled { by_peer: true });
    assert!(b.saved_names().is_empty(), "{:?}", b.saved_names());
    a.hooks.gate.add_permits(1);
    a.store_drains().await;
    b.store_drains().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_cancels_mid_transfer() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, _) = held_send(&mut a, &mut b, &src, 4).await;
    b.engine.cancel(id).expect("cancel");
    let (r, _) = b.until_terminal(id).await;
    let (s, _) = a.until_terminal(id).await;
    assert_eq!(r, TransferState::Cancelled { by_peer: false });
    assert_eq!(s, TransferState::Cancelled { by_peer: true });
    assert!(b.saved_names().is_empty(), "{:?}", b.saved_names());
    a.hooks.gate.add_permits(1);
    a.store_drains().await;
    b.store_drains().await;
}

/// Sends one small file from `a` to `b`, expects the sender to fail with `code` and the
/// receiver to see and write nothing.
async fn expect_refused(mut a: Node, mut b: Node, code: ErrorCode) {
    let src = TempDir::new("src");
    let f = write_file(src.path(), "secret.txt", 1000, "secret");
    let id = a.engine.send(b.device, vec![f], None).await.expect("send");
    let (s, events) = a.until_terminal(id).await;
    assert_eq!(s, TransferState::Failed(code), "{events:?}");
    let seen = b.drain(Duration::from_millis(300)).await;
    assert!(seen.is_empty(), "receiver saw {seen:?}");
    assert!(b.saved_names().is_empty(), "{:?}", b.saved_names());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn non_contact_is_refused() {
    let a = Node::start("a").await;
    let b = Node::start("b").await;
    a.knows(&b);
    expect_refused(a, b, ErrorCode::NotContact).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_pinned_device_key_is_refused() {
    let a = Node::start("a").await;
    let b = Node::start("b").await;
    a.knows(&b);
    // `b` pinned some other device key for `a`'s transport key.
    let (other, _) = identity();
    b.dir.insert(other.device_key(), a.addr());
    expect_refused(a, b, ErrorCode::BadCertificate).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_with_wrong_pinned_key_is_refused_by_the_sender() {
    let a = Node::start("a").await;
    let b = Node::start("b").await;
    b.knows(&a);
    // `a` believes `b`'s address belongs to another device.
    let (other, _) = identity();
    a.dir.insert(other.device_key(), b.addr());
    let mut a = a;
    let src = TempDir::new("src");
    let f = write_file(src.path(), "x", 10, "x");
    let id = a
        .engine
        .send(other.device_key(), vec![f], None)
        .await
        .expect("send");
    let (s, _) = a.until_terminal(id).await;
    assert_eq!(s, TransferState::Failed(ErrorCode::BadCertificate));
    assert!(b.saved_names().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cert_for_another_transport_key_is_refused() {
    let (signer, honest) = identity();
    let other_transport = TransportSecret::generate().expect("transport");
    // The device key really signed this cert, but for a different transport key.
    let forged = LocalIdentity::mismatched_for_test(other_transport, honest.cert().clone());
    let a = Node::start_with("a", forged, |_| {}).await;
    let b = Node::start("b").await;
    a.knows(&b);
    // `b` knows `a`'s real device key and real endpoint id.
    b.dir.insert(signer.device_key(), a.addr());
    expect_refused(a, b, ErrorCode::BadCertificate).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deferred_offer_starts_on_accept() {
    #[derive(Debug)]
    struct DeferAll;
    impl AcceptPolicy for DeferAll {
        fn decide(&self, _: &DeviceKey, _: &synk_proto::peer::Offer) -> AcceptDecision {
            AcceptDecision::Defer(synk_proto::peer::DeferReason::WaitingForWifi)
        }
    }
    let a = Node::start("a").await;
    let (_, id_b) = identity();
    let mut b = Node::start_with("b", id_b, |c| c.accept_policy = Arc::new(DeferAll)).await;
    a.knows(&b);
    b.knows(&a);
    let mut a = a;
    let src = TempDir::new("src");
    let f = write_file(src.path(), "later.bin", 2 * LEAF, "later");
    let id = a
        .engine
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send");
    let deferred = TransferState::Paused(crate::events::PauseReason::Deferred(
        synk_proto::peer::DeferReason::WaitingForWifi,
    ));
    loop {
        let ev = tokio::time::timeout(WAIT, a.events.recv())
            .await
            .expect("time")
            .expect("ev");
        if ev
            == (TransferEvent::State {
                id,
                state: deferred,
            })
        {
            break;
        }
    }
    b.engine.accept(id).expect("accept");
    let (r, events) = b.until_terminal(id).await;
    assert_eq!(r, TransferState::Saved);
    assert_eq!(file_hash(&f), file_hash(&saved_paths(&events)[0].1));
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relayed_transfer_reports_relayed_route() {
    let relay = crate::net::tests::TestRelay::start().await;
    let relayed = |c: &mut EngineConfig| {
        c.relay_url = Some(relay.url());
        c.net_test.insecure_relay_tls = true;
        c.net_test.relay_only = true;
    };
    let (_, ia) = identity();
    let (_, ib) = identity();
    let mut a = Node::start_with("a", ia, relayed).await;
    let mut b = Node::start_with("b", ib, relayed).await;
    let b_addr = b.addr();
    assert!(
        b_addr.direct_addrs.is_empty() && b_addr.relay_url.is_some(),
        "{b_addr:?}"
    );
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    let f = write_file(src.path(), "relayed.bin", 3 * LEAF + 1, "relay");
    let id = a
        .engine
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send");
    let (s, events) = a.until_terminal(id).await;
    assert_eq!(s, TransferState::Delivered);
    assert!(
        events.contains(&TransferEvent::Route {
            id,
            route: Route::Relayed
        }),
        "{events:?}"
    );
    let (r, events) = b.until_terminal(id).await;
    assert_eq!(r, TransferState::Saved);
    assert_eq!(file_hash(&f), file_hash(&saved_paths(&events)[0].1));
}

/// Multi-GB sparse file (`just test-large`, release mode). Size in GiB from
/// `SYNK_LARGE_TEST_GIB` (default 3); the receiver needs that much free disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow, needs GiBs of free disk; run with `just test-large`"]
async fn large_sparse_file_arrives_byte_identical() {
    let gib: u64 = std::env::var("SYNK_LARGE_TEST_GIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let size = gib << 30;
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let path = src.path().join("sparse.img");
    {
        let mut f = std::fs::File::create(&path).expect("create");
        f.set_len(size).expect("set_len");
        for (i, offset) in [0u64, size / 2, size - 7].into_iter().enumerate() {
            f.seek(SeekFrom::Start(offset)).expect("seek");
            f.write_all(format!("mark{i}").as_bytes()).expect("mark");
        }
    }
    send_and_verify(&mut a, &mut b, &[path], None).await;
}

// ---- Compression (task 5) ----

/// Log-like text: compresses several times over, every leaf different.
fn write_log(dir: &Path, name: &str, size: u64, seed: u64) -> PathBuf {
    let path = dir.join(name);
    let mut out = std::io::BufWriter::new(std::fs::File::create(&path).expect("create"));
    let mut x = seed | 1;
    let mut written = 0u64;
    while written < size {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let line = format!(
            "2026-11-13T20:{:02}:{:02}Z INFO synk::engine transfer={:08x} leaf={} verified ok\n",
            (x >> 8) % 60,
            (x >> 16) % 60,
            x >> 32,
            x % 1000
        );
        let take = (size - written).min(line.len() as u64) as usize;
        out.write_all(&line.as_bytes()[..take]).expect("write");
        written += take as u64;
    }
    out.flush().expect("flush");
    path
}

fn served(node: &Node) -> (u64, u64, u64) {
    (
        node.hooks.served_bytes.load(Ordering::SeqCst),
        node.hooks.served_wire_bytes.load(Ordering::SeqCst),
        node.hooks.served_zstd.load(Ordering::SeqCst),
    )
}

/// The last `Compression` event among `events`.
fn last_compression(events: &[TransferEvent]) -> Option<(u64, u64)> {
    events.iter().rev().find_map(|e| match e {
        TransferEvent::Compression {
            raw_bytes,
            wire_bytes,
            ..
        } => Some((*raw_bytes, *wire_bytes)),
        _ => None,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compressible_payload_shrinks_on_the_wire() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let size = 12 * LEAF + 999;
    let f = write_log(src.path(), "app.log", size, 7);
    let id = a
        .engine
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send");
    let (s, sender_events) = a.until_terminal(id).await;
    let (r, receiver_events) = b.until_terminal(id).await;
    assert_eq!((s, r), (TransferState::Delivered, TransferState::Saved));
    assert_eq!(
        file_hash(&f),
        file_hash(&saved_paths(&receiver_events)[0].1)
    );
    let (raw, wire, zstd) = served(&a);
    assert_eq!(raw, size, "each leaf served once");
    assert_eq!(zstd, 13, "every leaf went compressed");
    assert!(wire * 2 < raw, "{wire} bytes on the wire for {raw}");
    // Both sides report the savings for Transfer details.
    let (r_raw, r_wire) = last_compression(&receiver_events).expect("receiver reports");
    assert_eq!((r_raw, r_wire), (raw, wire));
    let (s_raw, s_wire) = last_compression(&sender_events).expect("sender reports");
    assert!(s_raw <= raw && s_wire <= wire && s_wire < s_raw);
    b.assert_no_partials();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn incompressible_and_known_compressed_files_go_raw() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    // Random bytes: the sample does not shrink.
    let random = write_file(src.path(), "random.bin", 6 * LEAF + 3, "random");
    // Compressible content, but a known compressed type by name.
    let named = write_log(src.path(), "holiday.JPG", 3 * LEAF, 1);
    // Compressible content after PNG magic bytes, no extension.
    let magic = src.path().join("image");
    {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend(std::fs::read(write_log(src.path(), "x", LEAF / 2, 2)).expect("read"));
        std::fs::write(&magic, bytes).expect("write");
    }
    send_and_verify(&mut a, &mut b, &[random, named, magic], None).await;
    let (raw, wire, zstd) = served(&a);
    assert_eq!(zstd, 0, "nothing compressed");
    assert_eq!(raw, wire);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mixed_files_and_per_leaf_fallback() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let text = write_log(src.path(), "server.log", 6 * LEAF, 3);
    let random = write_file(src.path(), "noise.bin", 4 * LEAF, "noise");
    let video = write_log(src.path(), "clip.mp4", 2 * LEAF, 4);
    // Three compressible leaves, then three random ones: the file compresses, the
    // random leaves go raw.
    let half = src.path().join("half.dat");
    {
        let mut bytes = std::fs::read(write_log(src.path(), "t", 3 * LEAF, 5)).expect("read");
        bytes.extend(std::fs::read(write_file(src.path(), "r", 3 * LEAF, "r")).expect("read"));
        std::fs::write(&half, bytes).expect("write");
    }
    send_and_verify(&mut a, &mut b, &[text, random, video, half], None).await;
    let (raw, wire, zstd) = served(&a);
    assert_eq!(raw, 18 * LEAF);
    assert_eq!(zstd, 6 + 3, "the log and the text half of half.dat");
    assert!(wire < raw - 4 * LEAF, "{wire} of {raw}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compression_off_on_the_receiver_sends_raw() {
    let a = Node::start("a").await;
    let (_, ib) = identity();
    let mut b = Node::start_with("b", ib, |c| c.tuning.compression = false).await;
    a.knows(&b);
    b.knows(&a);
    let mut a = a;
    let src = TempDir::new("src");
    let f = write_log(src.path(), "app.log", 4 * LEAF, 9);
    send_and_verify(&mut a, &mut b, &[f], None).await;
    assert_eq!(served(&a).2, 0);
}

/// Sends a compressible file whose leaf 2 the sender answers `times` with `fault`.
/// Returns both nodes, the source (kept alive), and both terminal states.
async fn malformed(
    fault: send::WireFault,
    times: u32,
) -> (Node, Node, TempDir, PathBuf, TransferState, TransferState) {
    let (mut a, mut b) = pair().await;
    lock(&a.hooks.wire_faults).insert((0, 2), (fault, times));
    let src = TempDir::new("src");
    let f = write_log(src.path(), "app.log", 5 * LEAF + 10, 11);
    let id = a
        .engine
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send");
    let (r, _) = b.until_terminal(id).await;
    let (s, _) = a.until_terminal(id).await;
    (a, b, src, f, r, s)
}

const FAULTS: [send::WireFault; 7] = [
    send::WireFault::RawLenTooLarge,
    send::WireFault::Inflates,
    send::WireFault::Bomb,
    send::WireFault::WireLenOverBound,
    send::WireFault::Truncated,
    send::WireFault::RawLabelledZstd,
    send::WireFault::ZstdLabelledRaw,
];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_frames_are_refused_and_requested_again() {
    for fault in FAULTS {
        let (a, b, _src, f, r, s) = malformed(fault, 2).await;
        assert_eq!(r, TransferState::Saved, "{fault:?}");
        assert_eq!(s, TransferState::Delivered, "{fault:?}");
        assert_eq!(
            file_hash(&f),
            file_hash(&b.save.path().join("app.log")),
            "{fault:?}"
        );
        // Leaf 2 was served three times: two bad frames, then the good one.
        let log = lock(&a.hooks.served_log).clone();
        assert_eq!(log.iter().filter(|l| **l == (0, 2)).count(), 3, "{fault:?}");
        assert_eq!(
            lock(&a.hooks.wire_faults).get(&(0, 2)).map(|f| f.1),
            Some(0)
        );
        b.assert_no_partials();
        a.store_drains().await;
        b.store_drains().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn persistently_malformed_frames_fail_with_verification_failed() {
    for fault in FAULTS {
        let (a, b, _src, _f, r, s) = malformed(fault, u32::MAX).await;
        let failed = TransferState::Failed(ErrorCode::VerificationFailed);
        assert_eq!((r, s), (failed, failed), "{fault:?}");
        assert!(
            b.saved_names().is_empty(),
            "{fault:?}: {:?}",
            b.saved_names()
        );
        // Sent once and requested again three times.
        let left = lock(&a.hooks.wire_faults).get(&(0, 2)).map(|f| f.1);
        assert_eq!(left, Some(u32::MAX - 4), "{fault:?}");
        a.store_drains().await;
        b.store_drains().await;
    }
}
