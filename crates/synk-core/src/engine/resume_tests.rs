//! Durable resume (`docs/PROTOCOL.md` §4.4 "Interruption", §6): two in-process engines
//! over real QUIC on loopback, each with a [`FileStore`] in its own state directory.
//!
//! A "kill" here stops an engine's tasks where they are, without a checkpoint, and a
//! "restart" is a new engine on the same state and save directories with a new
//! endpoint (a new port, like a restarted app). The same cases with real processes and
//! `SIGKILL` are in `crates/synk-cli/tests/resume.rs`.
//!
//! Every case that should deliver ends with: the saved file hashing like the source,
//! exactly one file in the save directory (nothing delivered twice, no `.synkpart`),
//! both state directories empty, and bytes served by the sender within the bound of
//! the network-testing skill: after `n` interruptions at most `n × lanes × pipeline
//! depth × leaves per request` leaves more than the file.

use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use synk_proto::api::PeerAddr;
use synk_proto::chunking::{IndexSet, LEAF_LOG2_V1};
use synk_proto::identity::DeviceKey;
use synk_proto::ids::TransferId;
use synk_proto::peer::{DeferReason, ErrorCode};

use super::*;
use crate::contacts::MemoryDirectory;
use crate::events::{PauseReason, TransferEvent, TransferState};
use crate::files::WriteQuota;
use crate::identity::{
    DeviceSigner, HoldSecret, LocalIdentity, SoftwareDeviceSigner, TransportSecret,
};
use crate::names::PART_SUFFIX;
use crate::net::NetFaults;
use crate::store::{FaultHook, FileStore, StoredTransfer, TransferStore, WriteStep, tmp_path};

const LEAF: u64 = 1 << LEAF_LOG2_V1;
const WAIT: Duration = Duration::from_secs(60);
/// Leaves that can be in flight when a connection or process dies: the default
/// `Tuning` of 4 lanes × pipeline depth 2 × 4 leaves per request.
const IN_FLIGHT_LEAVES: u64 = 4 * 2 * 4;

/// A directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = u64::from_be_bytes(random_bytes().expect("rng"));
        let dir = std::env::temp_dir().join(format!("synk-resume-{tag}-{n:016x}"));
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

/// Small, deterministic random numbers for the randomized cases.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

/// One device: an identity, a state directory, a save directory, and (while running)
/// an engine. Everything but the engine survives a kill.
struct Peer {
    tag: &'static str,
    signer: SoftwareDeviceSigner,
    transport: TransportSecret,
    hold: HoldSecret,
    generation: u32,
    device: DeviceKey,
    state: TempDir,
    save: TempDir,
    dir: Arc<MemoryDirectory>,
    hooks: Arc<TestHooks>,
    faults: Arc<NetFaults>,
    policy: Option<Arc<dyn AcceptPolicy>>,
    /// Set at a kill: lets a frozen store write return (to nobody).
    released: Arc<AtomicBool>,
    /// Longest silence tolerated while waiting for an event.
    patience: Duration,
    /// Checkpoint sizing other than the tests' default.
    checkpoint: Option<Checkpointing>,
    /// Tuning other than the default.
    tuning: Option<Tuning>,
    /// `EngineConfig::delivered_ack_wait` other than the default.
    ack_wait: Option<Duration>,
    engine: Option<Engine>,
    events: Option<EventReceiver>,
}

impl Peer {
    fn new(tag: &'static str) -> Self {
        let signer = SoftwareDeviceSigner::generate().expect("signer");
        let device = signer.device_key();
        Self {
            tag,
            signer,
            transport: TransportSecret::generate().expect("transport"),
            hold: HoldSecret::generate().expect("hold"),
            generation: 1,
            device,
            state: TempDir::new(tag),
            save: TempDir::new(tag),
            dir: Arc::new(MemoryDirectory::new()),
            hooks: Arc::new(TestHooks::default()),
            faults: Arc::new(NetFaults::default()),
            policy: None,
            released: Arc::new(AtomicBool::new(false)),
            patience: WAIT,
            checkpoint: None,
            tuning: None,
            ack_wait: None,
            engine: None,
            events: None,
        }
    }

    fn identity(&self) -> LocalIdentity {
        LocalIdentity::certify(
            &self.signer,
            self.transport.clone(),
            &self.hold,
            self.generation,
            1_763_000_000,
        )
        .expect("certify")
    }

    async fn start(&mut self) {
        self.start_with(None).await;
    }

    /// Starts (or restarts) the engine on this device's directories, optionally with a
    /// fault hook in the store's atomic writes.
    async fn start_with(&mut self, fault: Option<FaultHook>) {
        assert!(self.engine.is_none(), "{} already runs", self.tag);
        let mut store = FileStore::open(self.state.path()).expect("store opens");
        if let Some(hook) = fault {
            store = store.with_fault_hook(hook);
        }
        let mut cfg = EngineConfig::new(
            self.identity(),
            self.dir.clone(),
            self.save.path().to_path_buf(),
        );
        cfg.store = Arc::new(store);
        // Small windows and frequent checkpoints, so a few MiB cross many of them.
        cfg.checkpoint = self.checkpoint.unwrap_or(Checkpointing {
            interval: Duration::from_millis(40),
            bytes: 1 << 20,
            reserve_window: 2 << 20,
        });
        cfg.retry = Retry {
            reconnect_min: Duration::from_millis(20),
            reconnect_max: Duration::from_millis(200),
            error_min: Duration::from_millis(40),
            error_max: Duration::from_millis(200),
        };
        cfg.hooks = self.hooks.clone();
        cfg.net_test.faults = Some(self.faults.clone());
        if let Some(policy) = &self.policy {
            cfg.accept_policy = policy.clone();
        }
        if let Some(tuning) = self.tuning {
            cfg.tuning = tuning;
        }
        if let Some(wait) = self.ack_wait {
            cfg.delivered_ack_wait = wait;
        }
        let (engine, events) = Engine::start(cfg).await.expect("engine starts");
        self.engine = Some(engine);
        self.events = Some(events);
    }

    fn engine(&self) -> &Engine {
        self.engine.as_ref().expect("engine runs")
    }

    /// Stops the engine like a process kill: no checkpoint, and a store write frozen
    /// by a fault hook never completes as far as the engine can tell.
    async fn kill(&mut self) {
        self.events = None;
        let released = self.released.clone();
        self.engine
            .take()
            .expect("engine runs")
            .kill(move || released.store(true, Ordering::SeqCst))
            .await;
    }

    /// Stops the engine gracefully (final checkpoint).
    async fn shutdown(&mut self) {
        self.events = None;
        self.engine.take().expect("engine runs").shutdown().await;
    }

    /// Tells this device where `other` is now (the role of presence).
    fn knows(&self, other: &Peer) {
        self.dir.insert(other.device, other.engine().addr());
    }

    /// Waits for an event of `id` that satisfies `want`; returns the events of `id`
    /// seen on the way, the match included.
    async fn until(
        &mut self,
        id: TransferId,
        mut want: impl FnMut(&TransferEvent) -> bool,
    ) -> Vec<TransferEvent> {
        let mut seen = Vec::new();
        loop {
            let events = self.events.as_mut().expect("engine runs");
            let ev = match tokio::time::timeout(self.patience, events.recv()).await {
                Ok(ev) => ev.expect("event stream open"),
                Err(_) => panic!(
                    "{}: waited {:?}; events so far: {seen:#?}",
                    self.tag, self.patience
                ),
            };
            if ev.id() != id {
                continue;
            }
            let hit = want(&ev);
            seen.push(ev);
            if hit {
                return seen;
            }
        }
    }

    async fn until_state(&mut self, id: TransferId, state: TransferState) -> Vec<TransferEvent> {
        self.until(
            id,
            |ev| matches!(ev, TransferEvent::State { state: s, .. } if *s == state),
        )
        .await
    }

    async fn until_terminal(&mut self, id: TransferId) -> (TransferState, Vec<TransferEvent>) {
        let seen = self
            .until(
                id,
                |ev| matches!(ev, TransferEvent::State { state, .. } if state.is_terminal()),
            )
            .await;
        match seen.last() {
            Some(TransferEvent::State { state, .. }) => (*state, seen),
            other => panic!("no terminal state: {other:?}"),
        }
    }

    /// Waits until the receiver reported at least `bytes` of durable progress.
    async fn until_progress(&mut self, id: TransferId, bytes: u64) -> Vec<TransferEvent> {
        self.until(
            id,
            |ev| matches!(ev, TransferEvent::Progress { done, .. } if *done >= bytes),
        )
        .await
    }

    /// Events already queued, without waiting.
    fn drain(&mut self) -> Vec<TransferEvent> {
        let mut out = Vec::new();
        if let Some(events) = self.events.as_mut() {
            while let Ok(ev) = events.try_recv() {
                out.push(ev);
            }
        }
        out
    }

    fn saved_names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.save.path())
            .expect("read dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn part(&self, name: &str) -> PathBuf {
        self.save.path().join(format!("{name}{PART_SUFFIX}"))
    }

    fn store(&self) -> FileStore {
        FileStore::open(self.state.path()).expect("store opens")
    }

    /// Transfer directories in the state directory.
    fn stored_ids(&self) -> Vec<TransferId> {
        self.store().transfer_ids()
    }

    /// The stored transfers (only while the engine is stopped: loading cleans up).
    fn stored(&self) -> Vec<StoredTransfer> {
        assert!(self.engine.is_none(), "load only while stopped");
        self.store().load().expect("load")
    }

    /// Waits until the state directory holds no transfer.
    async fn store_drains(&self) {
        for _ in 0..400 {
            if self.stored_ids().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "{}: state directory still holds {:?}; saved {:?}",
            self.tag,
            self.stored_ids(),
            self.saved_names()
        );
    }

    fn served_bytes(&self) -> u64 {
        self.hooks.served_bytes.load(Ordering::SeqCst)
    }

    /// Makes the sender stop serving once `leaves` were served, until [`Peer::release`].
    fn hold_after(&self, leaves: u64) {
        *lock(&self.hooks.hold_after) = Some(leaves);
    }

    fn release(&self) {
        *lock(&self.hooks.hold_after) = None;
        self.hooks.gate.add_permits(64);
    }

    /// Releases the hold and waits until the serve tasks that were waiting at it have
    /// gone on (to a connection that is closed by now: what they still put on their
    /// lanes is counted as served but arrives nowhere). Returns the position in the
    /// log of served leaves from which a later run counts.
    async fn release_and_settle(&self) -> usize {
        self.release();
        self.quiet().await;
        lock(&self.hooks.served_log).len()
    }

    /// Waits until this sender has served nothing for a while (however loaded the
    /// machine is); returns the bytes served up to then.
    async fn quiet(&self) -> u64 {
        let mut last = self.served_bytes();
        let mut since = tokio::time::Instant::now();
        let deadline = since + WAIT;
        loop {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let now = self.served_bytes();
            if now != last {
                last = now;
                since = tokio::time::Instant::now();
            } else if since.elapsed() >= Duration::from_millis(300) {
                return now;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{}: still serving",
                self.tag
            );
        }
    }

    /// Leaves of file 0 served since `mark`.
    fn served_since(&self, mark: usize) -> Vec<u64> {
        lock(&self.hooks.served_log)[mark..]
            .iter()
            .map(|(_, leaf)| *leaf)
            .collect()
    }

    async fn until_served(&self, leaves: u64) {
        for _ in 0..2400 {
            if self.hooks.served.load(Ordering::SeqCst) >= leaves {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("{}: fewer than {leaves} leaves served", self.tag);
    }
}

/// Two started devices that are each other's contact.
async fn pair() -> (Peer, Peer) {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    a.start().await;
    b.start().await;
    a.knows(&b);
    b.knows(&a);
    (a, b)
}

/// Restarts `peer` and tells `other` its new address.
async fn restart(peer: &mut Peer, other: &Peer) {
    peer.start().await;
    if other.engine.is_some() {
        other.knows(peer);
        peer.knows(other);
    }
}

/// Deterministic pseudo-random content, seeded by `seed` (a word generator: these
/// files are tens of MiB and the tests are not optimised builds).
fn write_file(dir: &Path, name: &str, size: u64, seed: &str) -> PathBuf {
    let path = dir.join(name);
    let mut out = std::fs::File::create(&path).expect("create");
    let mut word = [0u8; 8];
    word.copy_from_slice(&blake3::hash(seed.as_bytes()).as_bytes()[..8]);
    let mut x = u64::from_le_bytes(word) | 1;
    let mut buf = vec![0u8; 1 << 16];
    let mut left = size;
    while left > 0 {
        for chunk in buf.as_chunks_mut::<8>().0 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *chunk = x.to_le_bytes();
        }
        let n = left.min(buf.len() as u64) as usize;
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

/// Overwrites `len` bytes at `offset` with bytes that differ from what is there.
fn corrupt(path: &Path, offset: u64, len: usize) {
    use std::os::unix::fs::FileExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .expect("open");
    let mut buf = vec![0u8; len];
    file.read_exact_at(&mut buf, offset).expect("read");
    for b in &mut buf {
        *b = !*b;
    }
    file.write_all_at(&buf, offset).expect("write");
    file.sync_all().expect("sync");
}

/// The end every delivering case must reach: one saved file with the source's content,
/// no partial file, nothing left in either state directory, and no more bytes served
/// than the interruptions allow.
async fn assert_delivered(a: &Peer, b: &Peer, source: &Path, interruptions: u64) {
    let name = source
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    assert_eq!(b.saved_names(), vec![name.clone()], "exactly the one file");
    assert_eq!(
        file_hash(source),
        file_hash(&b.save.path().join(&name)),
        "byte-identical"
    );
    a.store_drains().await;
    b.store_drains().await;
    let size = source.metadata().expect("meta").len();
    let served = a.served_bytes();
    let allowed = size + interruptions * IN_FLIGHT_LEAVES * LEAF;
    assert!(
        served >= size && served <= allowed,
        "served {served} bytes for a file of {size} after {interruptions} interruption(s); \
         at most {allowed} allowed"
    );
}

/// Starts a send of `leaves` leaves from `a` to `b`.
async fn start_send(a: &Peer, b: &Peer, src: &TempDir, leaves: u64) -> (TransferId, PathBuf) {
    let f = write_file(src.path(), "data.bin", leaves * LEAF + 4321, "resume");
    let id = a
        .engine()
        .send(b.device, vec![f.clone()], Some("resume me".into()))
        .await
        .expect("send accepted");
    (id, f)
}

/// Starts a send that the sender stops serving after `after` leaves, and waits until
/// the receiver made at least one leaf durable (so state exists on both sides).
async fn held_send(
    a: &mut Peer,
    b: &mut Peer,
    src: &TempDir,
    leaves: u64,
    after: u64,
) -> (TransferId, PathBuf) {
    a.hold_after(after);
    let (id, f) = start_send(a, b, src, leaves).await;
    a.until_served(after).await;
    b.until_progress(id, LEAF).await;
    (id, f)
}

fn assert_never_failed(events: &[TransferEvent]) {
    for ev in events {
        assert!(
            !matches!(
                ev,
                TransferEvent::State {
                    state: TransferState::Failed(_) | TransferState::Cancelled { .. },
                    ..
                }
            ),
            "an interruption must pause, never fail: {ev:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_connection_drops_at_random_offsets() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let leaves = 96;
    let size = leaves * LEAF + 4321;
    // Ten offsets in what the receiver reads, spread over the transfer.
    let mut rng = Rng::new(u64::from_be_bytes(random_bytes().expect("rng")));
    let step = size / 11;
    let cuts: Vec<u64> = (1..=10).map(|i| i * step + rng.below(step / 2)).collect();
    b.faults.cut_at(cuts.clone());
    let (id, f) = start_send(&a, &b, &src, leaves).await;
    let (received, receiver_events) = b.until_terminal(id).await;
    let (sent, sender_events) = a.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "cuts at {cuts:?}");
    assert_eq!(sent, TransferState::Delivered, "cuts at {cuts:?}");
    assert_eq!(b.faults.cuts_done(), 10, "all ten cuts happened: {cuts:?}");
    assert_never_failed(&receiver_events);
    assert_never_failed(&sender_events);
    let offline = TransferState::Paused(PauseReason::Offline);
    for (who, events) in [("receiver", &receiver_events), ("sender", &sender_events)] {
        assert!(
            events.contains(&TransferEvent::State { id, state: offline }),
            "{who} paused while the connection was down"
        );
    }
    assert_delivered(&a, &b, &f, 10).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_killed_and_restarted_resumes() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f) = held_send(&mut a, &mut b, &src, 64, 24).await;
    b.kill().await;
    a.until_state(id, TransferState::Paused(PauseReason::Offline))
        .await;
    a.release();
    restart(&mut b, &a).await;
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{events:#?}");
    // Announced again after the restart, paused until the sender is back.
    assert!(matches!(events.first(), Some(TransferEvent::Added { .. })));
    assert_never_failed(&events);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_delivered(&a, &b, &f, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_killed_and_restarted_resumes() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f) = held_send(&mut a, &mut b, &src, 64, 24).await;
    a.kill().await;
    b.until_state(id, TransferState::Paused(PauseReason::Offline))
        .await;
    a.release();
    restart(&mut a, &b).await;
    let (sent, events) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered, "{events:#?}");
    assert!(matches!(events.first(), Some(TransferEvent::Added { .. })));
    assert_never_failed(&events);
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_delivered(&a, &b, &f, 1).await;
}

/// Both sides die; they come back in either order.
async fn both_killed(receiver_first: bool) {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f) = held_send(&mut a, &mut b, &src, 64, 24).await;
    a.kill().await;
    b.kill().await;
    a.release();
    if receiver_first {
        b.start().await;
        // The receiver is up alone for a while and must stay paused, not fail.
        b.until_state(id, TransferState::Paused(PauseReason::Offline))
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        restart(&mut a, &b).await;
    } else {
        a.start().await;
        a.until_state(id, TransferState::Paused(PauseReason::Offline))
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        restart(&mut b, &a).await;
    }
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{events:#?}");
    assert_never_failed(&events);
    let (sent, events) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered, "{events:#?}");
    assert_never_failed(&events);
    // Two processes died, each with requests in flight.
    assert_delivered(&a, &b, &f, 2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_killed_receiver_back_first() {
    both_killed(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_killed_sender_back_first() {
    both_killed(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn graceful_shutdown_checkpoints_everything_received() {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    // No checkpoint by time or volume: only reservations and the shutdown write state.
    b.checkpoint = Some(Checkpointing {
        interval: Duration::from_secs(3600),
        bytes: u64::MAX / 2,
        reserve_window: 2 << 20,
    });
    a.start().await;
    b.start().await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    a.hold_after(24);
    let (id, f) = start_send(&a, &b, &src, 64).await;
    a.until_served(24).await;
    // Let the leaves on their way land, then stop the receiver properly.
    a.quiet().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    b.shutdown().await;
    let verified: u64 = match b.stored().as_slice() {
        [
            StoredTransfer::Incoming {
                state: Some(state), ..
            },
        ] => state.files[0].verified.count(),
        other => panic!("one incoming transfer expected: {other:?}"),
    };
    let served = a.hooks.served.load(Ordering::SeqCst);
    assert_eq!(
        verified, served,
        "every leaf the sender served is in the receiver's last checkpoint"
    );
    a.until_state(id, TransferState::Paused(PauseReason::Offline))
        .await;
    a.release();
    restart(&mut b, &a).await;
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    // Only what the sender was about to put on its lanes when the receiver left (one
    // leaf per lane) is counted twice.
    let size = f.metadata().expect("meta").len();
    assert!(
        a.served_bytes() <= size + 4 * LEAF,
        "served {} for {size}",
        a.served_bytes()
    );
    assert_delivered(&a, &b, &f, 1).await;
}

/// What a store fault does to the file system at the step where the "kill" happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Damage {
    /// The file system is exactly as the completed system calls left it.
    None,
    /// The temp file was only partly written (kill or power loss during the write).
    TornTemp,
    /// The rename was not durable: after the "reboot" the old file is back.
    RenameLost,
}

/// A fault hook that stops the process, as far as the store can tell, at `step` of
/// the `nth` write of `state.cbor`: that write and every later one freeze where they
/// are until the peer is killed (`released`), so the engine sees neither success nor
/// failure, exactly as a killed process would not. `tripped` tells the test when it
/// happened.
fn state_write_fault(
    step: WriteStep,
    nth: usize,
    damage: Damage,
    released: Arc<AtomicBool>,
) -> (FaultHook, Arc<AtomicBool>) {
    let tripped = Arc::new(AtomicBool::new(false));
    let writes = Arc::new(AtomicUsize::new(0));
    let previous: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let flag = tripped.clone();
    let hook: FaultHook = Arc::new(move |path: &Path, at: WriteStep| {
        let dead = || {
            while !released.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            std::io::Error::other("injected kill")
        };
        if flag.load(Ordering::SeqCst) {
            return Err(dead());
        }
        if path.file_name().is_none_or(|n| n != "state.cbor") {
            return Ok(());
        }
        if at == WriteStep::TempWritten {
            writes.fetch_add(1, Ordering::SeqCst);
            // What `state.cbor` holds before this write replaces it.
            *lock(&previous) = std::fs::read(path).ok();
        }
        if at != step || writes.load(Ordering::SeqCst) != nth {
            return Ok(());
        }
        match damage {
            Damage::None => {}
            Damage::TornTemp => {
                let tmp = tmp_path(path);
                let len = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
                let file = std::fs::OpenOptions::new().write(true).open(&tmp)?;
                file.set_len(len / 2)?;
            }
            Damage::RenameLost => match lock(&previous).take() {
                Some(old) => std::fs::write(path, old)?,
                None => std::fs::remove_file(path)?,
            },
        }
        flag.store(true, Ordering::SeqCst);
        Err(dead())
    });
    (hook, tripped)
}

async fn until_tripped(flag: &AtomicBool) {
    for _ in 0..2400 {
        if flag.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the store fault never triggered");
}

fn no_temp_files(peer: &Peer) {
    let mut stack = vec![peer.state.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                assert!(
                    !path.to_string_lossy().ends_with(".tmp"),
                    "temp file left behind: {}",
                    path.display()
                );
            }
        }
    }
}

/// Largest progress value among `events`.
fn last_progress(events: &[TransferEvent]) -> u64 {
    events
        .iter()
        .filter_map(|ev| match ev {
            TransferEvent::Progress { done, .. } => Some(*done),
            _ => None,
        })
        .next_back()
        .unwrap_or(0)
}

/// Bytes the stored state of the (single) incoming transfer claims as verified;
/// `None` when the transfer is finished and forgotten.
fn stored_verified_bytes(peer: &Peer) -> Option<u64> {
    match peer.stored().as_slice() {
        [StoredTransfer::Incoming { record, state, .. }] => {
            let file = &record.offer.files[0];
            let layout =
                synk_proto::chunking::LeafLayout::new(file.size, file.leaf_log2).expect("layout");
            Some(match state.as_ref().map(|s| &s.files[0]) {
                Some(f) if f.saved.is_some() => file.size,
                Some(f) => send::verified_bytes(&layout, &f.verified),
                None => 0,
            })
        }
        [] => None,
        other => panic!("one incoming transfer expected: {other:?}"),
    }
}

/// The receiver is "killed" inside a write of its `state.cbor`, at `step`.
async fn receiver_dies_in_state_write(step: WriteStep, damage: Damage) {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    // The third state write is a checkpoint in the middle of the transfer.
    let (hook, tripped) = state_write_fault(step, 3, damage, b.released.clone());
    a.start().await;
    b.start_with(Some(hook)).await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    a.hold_after(40);
    let (id, f) = start_send(&a, &b, &src, 64).await;
    until_tripped(&tripped).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let reported = last_progress(&b.drain());
    b.kill().await;
    // Whatever was shown before the kill is still there (SPEC invariant 3).
    let durable = stored_verified_bytes(&b).expect("transfer is stored");
    assert!(
        reported <= durable,
        "{step:?}/{damage:?}: reported {reported} but only {durable} is durable"
    );
    a.release();
    restart(&mut b, &a).await;
    no_temp_files(&b);
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(
        received,
        TransferState::Saved,
        "{step:?}/{damage:?}: {events:#?}"
    );
    let recovered = events
        .iter()
        .find_map(|ev| match ev {
            TransferEvent::Progress { done, .. } => Some(*done),
            _ => None,
        })
        .expect("progress after the restart");
    assert!(
        reported <= recovered,
        "{step:?}/{damage:?}: reported {reported}, recovery found {recovered}"
    );
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_delivered(&a, &b, &f, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_killed_during_state_write_at_every_step() {
    for step in WriteStep::ALL {
        receiver_dies_in_state_write(step, Damage::None).await;
    }
    receiver_dies_in_state_write(WriteStep::TempWritten, Damage::TornTemp).await;
    receiver_dies_in_state_write(WriteStep::Renamed, Damage::RenameLost).await;
}

/// The sender is "killed" inside a write of its `state.cbor`, at `step`.
async fn sender_dies_in_state_write(step: WriteStep, damage: Damage, nth: usize) {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    let (hook, tripped) = state_write_fault(step, nth, damage, a.released.clone());
    a.start_with(Some(hook)).await;
    b.start().await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    let (id, f) = start_send(&a, &b, &src, 64).await;
    until_tripped(&tripped).await;
    a.kill().await;
    restart(&mut a, &b).await;
    no_temp_files(&a);
    let (sent, events) = a.until_terminal(id).await;
    assert_eq!(
        sent,
        TransferState::Delivered,
        "{step:?}/{damage:?}/{nth}: {events:#?}"
    );
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_delivered(&a, &b, &f, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_killed_during_state_write_at_every_step() {
    // Write 2 records the receiver's `Accept`, write 3 its first `Progress`.
    for step in WriteStep::ALL {
        sender_dies_in_state_write(step, Damage::None, 3).await;
    }
    sender_dies_in_state_write(WriteStep::TempWritten, Damage::TornTemp, 2).await;
    sender_dies_in_state_write(WriteStep::Renamed, Damage::RenameLost, 2).await;
    sender_dies_in_state_write(WriteStep::Renamed, Damage::RenameLost, 3).await;
}

/// A sender killed while it creates the transfer (the very first state write): either
/// the send exists after the restart and is delivered, or it does not exist at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_killed_while_creating_the_transfer() {
    for step in WriteStep::ALL {
        let mut a = Peer::new("a");
        let mut b = Peer::new("b");
        let (hook, tripped) = state_write_fault(step, 1, Damage::None, a.released.clone());
        a.start_with(Some(hook)).await;
        b.start().await;
        a.knows(&b);
        b.knows(&a);
        let src = TempDir::new("src");
        let (id, f) = start_send(&a, &b, &src, 8).await;
        until_tripped(&tripped).await;
        a.kill().await;
        restart(&mut a, &b).await;
        no_temp_files(&a);
        // The record (`offer.cbor`) was written before the state: the send survives.
        let (sent, events) = a.until_terminal(id).await;
        assert_eq!(sent, TransferState::Delivered, "{step:?}: {events:#?}");
        assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
        assert_delivered(&a, &b, &f, 1).await;
    }
}

/// A sender killed while it was still hashing (no offer existed yet) finds the send's
/// intent at the next start, hashes the files again, and delivers them (PROTOCOL §6
/// "Sender").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_killed_while_hashing_sends_after_restart() {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    // The first file's manifest is written after it was hashed and before the second
    // file is: the process "dies" there.
    let tripped = Arc::new(AtomicBool::new(false));
    let (flag, released) = (tripped.clone(), a.released.clone());
    let hook: FaultHook = Arc::new(move |path: &Path, _: WriteStep| {
        if flag.load(Ordering::SeqCst) || path.file_name().is_some_and(|n| n == "m0.cvs") {
            flag.store(true, Ordering::SeqCst);
            while !released.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            return Err(std::io::Error::other("injected kill"));
        }
        Ok(())
    });
    a.start_with(Some(hook)).await;
    b.start().await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    let one = write_file(src.path(), "one.bin", 3 * LEAF + 5, "first");
    let two = write_file(src.path(), "two.bin", 2 * LEAF + 7, "second");
    let id = a
        .engine()
        .send(
            b.device,
            vec![one.clone(), two.clone()],
            Some("hashed twice".into()),
        )
        .await
        .expect("send accepted");
    until_tripped(&tripped).await;
    a.kill().await;
    match a.stored().as_slice() {
        [StoredTransfer::Preparing { id: stored, intent }] => {
            assert_eq!(*stored, id);
            assert_eq!(intent.peer, b.device);
            assert_eq!(intent.sources.len(), 2);
        }
        other => panic!("the send's intent, and nothing else, expected: {other:?}"),
    }
    restart(&mut a, &b).await;
    let (sent, events) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered, "{events:#?}");
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            TransferEvent::Added { note: Some(n), files, .. }
                if n == "hashed twice" && files.len() == 2
        )),
        "announced again with its files and note: {events:#?}"
    );
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_eq!(
        b.saved_names(),
        vec!["one.bin".to_string(), "two.bin".to_string()]
    );
    for f in [&one, &two] {
        let name = f.file_name().expect("name");
        assert_eq!(file_hash(f), file_hash(&b.save.path().join(name)));
    }
    a.store_drains().await;
    b.store_drains().await;
}

/// A refused name rejects the whole send before anything is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_name_rejects_the_send() {
    let (a, b) = pair().await;
    let src = TempDir::new("src");
    let f = write_file(src.path(), "data.bin", 100, "n");
    let err = a
        .engine()
        .send_named(b.device, vec![(f, Some("data.txt".into()))], None)
        .await
        .expect_err("extension changed");
    assert!(matches!(
        err,
        EngineError::FileName(FileNameError::Extension)
    ));
}

/// A name chosen by the sender survives a kill while hashing (the intent) and a kill
/// after the offer (the record), and the receiver saves the file under it; the file on
/// the sender's disk keeps its own name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chosen_name_survives_sender_kill_before_and_after_the_offer() {
    // Before the offer: killed while the second file is hashed.
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    let tripped = Arc::new(AtomicBool::new(false));
    let (flag, released) = (tripped.clone(), a.released.clone());
    let hook: FaultHook = Arc::new(move |path: &Path, _: WriteStep| {
        if flag.load(Ordering::SeqCst) || path.file_name().is_some_and(|n| n == "m0.cvs") {
            flag.store(true, Ordering::SeqCst);
            while !released.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            return Err(std::io::Error::other("injected kill"));
        }
        Ok(())
    });
    a.start_with(Some(hook)).await;
    b.start().await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    let one = write_file(src.path(), "one.bin", 3 * LEAF + 5, "first");
    let two = write_file(src.path(), "two.bin", 2 * LEAF + 7, "second");
    let id = a
        .engine()
        .send_named(
            b.device,
            vec![
                (one.clone(), Some("Holiday.bin".into())),
                (two.clone(), None),
            ],
            None,
        )
        .await
        .expect("send accepted");
    until_tripped(&tripped).await;
    a.kill().await;
    match a.stored().as_slice() {
        [StoredTransfer::Preparing { intent, .. }] => {
            assert_eq!(intent.sources[0].name.as_deref(), Some("Holiday.bin"));
            assert_eq!(intent.sources[1].name, None);
        }
        other => panic!("the send's intent expected: {other:?}"),
    }
    restart(&mut a, &b).await;
    let (sent, events) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered, "{events:#?}");
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            TransferEvent::Added { files, .. }
                if files[0].name == "Holiday.bin" && files[1].name == "two.bin"
        )),
        "announced again under the chosen name: {events:#?}"
    );
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_eq!(
        b.saved_names(),
        vec!["Holiday.bin".to_string(), "two.bin".to_string()]
    );
    assert_eq!(
        file_hash(&one),
        file_hash(&b.save.path().join("Holiday.bin"))
    );
    assert!(one.exists(), "the source keeps its own name");
    a.store_drains().await;
    b.store_drains().await;

    // After the offer: killed mid-transfer, resumed from the record.
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src2");
    let f = write_file(src.path(), "data.bin", 24 * LEAF + 4321, "resume");
    a.hold_after(8);
    let id = a
        .engine()
        .send_named(
            b.device,
            vec![(f.clone(), Some("Renamed.bin".into()))],
            None,
        )
        .await
        .expect("send accepted");
    a.until_served(8).await;
    b.until_progress(id, LEAF).await;
    a.kill().await;
    b.until_state(id, TransferState::Paused(PauseReason::Offline))
        .await;
    a.release();
    restart(&mut a, &b).await;
    let (sent, events) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered, "{events:#?}");
    assert!(events.iter().any(|ev| matches!(
        ev,
        TransferEvent::Added { files, .. } if files[0].name == "Renamed.bin"
    )));
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_eq!(b.saved_names(), vec!["Renamed.bin".to_string()]);
    assert_eq!(file_hash(&f), file_hash(&b.save.path().join("Renamed.bin")));
}

/// A receiver whose files are saved waits for the sender's `DeliveredAck` only so
/// long (counted from the save, across restarts); then it drops the transfer's state
/// (PROTOCOL §6 "Receiver"). The saved files stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_stops_waiting_for_an_absent_sender() {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    b.ack_wait = Some(Duration::from_secs(3));
    a.start().await;
    b.start().await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    b.hooks.cut_before_delivered.store(true, Ordering::SeqCst);
    let (id, f) = start_send(&a, &b, &src, 4).await;
    b.until(id, |ev| matches!(ev, TransferEvent::Added { .. }))
        .await;
    // Neither side can reach the other again once the connection is cut.
    let nowhere = |peer: &Peer| PeerAddr {
        transport_key: peer.engine().addr().transport_key,
        relay_url: None,
        direct_addrs: vec!["127.0.0.1:9".into()],
    };
    a.dir.insert(b.device, nowhere(&b));
    b.dir.insert(a.device, nowhere(&a));
    let (received, _) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved);
    assert_eq!(b.stored_ids(), vec![id], "waiting for the acknowledgement");
    // Both stop; the wait goes on from the save, not from the next start.
    b.kill().await;
    a.kill().await;
    tokio::time::sleep(Duration::from_millis(3200)).await;
    b.start().await;
    let restarted = tokio::time::Instant::now();
    while !b.stored_ids().is_empty() {
        assert!(
            restarted.elapsed() < Duration::from_millis(2000),
            "the state outlived the wait"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(b.saved_names(), vec!["data.bin".to_string()]);
    assert_eq!(file_hash(&f), file_hash(&b.save.path().join("data.bin")));
}

/// One side's copy of the connection timed out while the other's did not (a path that
/// died one way; an address change the peer never saw): its reconnect names the old
/// session as given up and replaces it on the peer at once, whoever dialled first and
/// whatever the transport keys say (PROTOCOL §4.1). Before, the peer kept the stale
/// connection (it was dialled by the lower key, as in a simultaneous dial) and refused
/// every reconnect until its own copy timed out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_replaces_a_connection_only_the_peer_still_holds() {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    // The sender dials and has the lower key: the simultaneous-dial rule alone would
    // keep its connection.
    while a.transport.public().expect("key") > b.transport.public().expect("key") {
        a.transport = TransportSecret::generate().expect("transport");
    }
    a.start().await;
    b.start().await;
    a.knows(&b);
    b.knows(&a);
    b.patience = Duration::from_secs(20);
    let src = TempDir::new("src");
    let (id, f) = held_send(&mut a, &mut b, &src, 64, 16).await;
    // b's copy dies; a's lives on (b's endpoint still answers its keep-alives).
    b.engine().lose_connections_one_way();
    a.release();
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{events:#?}");
    assert_never_failed(&events);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_delivered(&a, &b, &f, 1).await;
}

/// The accepting side of a connection lost a local address (it left a network): only
/// a dialling side can move a QUIC connection to a new address, so it dials the peer
/// and the new connection replaces the old one on both devices (PROTOCOL §4.1). The
/// transfer goes on at once, with at most the requests in flight sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepting_side_that_lost_its_address_dials_and_replaces() {
    let (mut a, mut b) = pair().await;
    b.patience = Duration::from_secs(20);
    let src = TempDir::new("src");
    let (id, f) = held_send(&mut a, &mut b, &src, 64, 16).await;
    assert_eq!(
        b.engine().dialled_session_with(&a.device),
        Some(false),
        "the sender dialled"
    );
    b.engine().address_lost();
    let mut moved = false;
    for _ in 0..400 {
        if b.engine().dialled_session_with(&a.device) == Some(true) {
            moved = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(moved, "the receiver dialled a replacement");
    assert_eq!(a.engine().dialled_session_with(&b.device), Some(false));
    a.release();
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{events:#?}");
    assert_never_failed(&events);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_delivered(&a, &b, &f, 1).await;
}

/// Waits until both transfers reached a terminal state on `p`; returns the states in
/// the order of `ids` and the events seen on the way.
async fn until_both_terminal(
    p: &mut Peer,
    ids: [TransferId; 2],
) -> ([TransferState; 2], Vec<TransferEvent>) {
    let mut states: [Option<TransferState>; 2] = [None, None];
    let mut seen = Vec::new();
    while states.iter().any(Option::is_none) {
        let events = p.events.as_mut().expect("engine runs");
        let ev = match tokio::time::timeout(p.patience, events.recv()).await {
            Ok(ev) => ev.expect("event stream open"),
            Err(_) => panic!(
                "{}: waited {:?}; events so far: {seen:#?}",
                p.tag, p.patience
            ),
        };
        if let TransferEvent::State { id, state } = &ev
            && state.is_terminal()
            && let Some(i) = ids.iter().position(|x| x == id)
        {
            states[i] = Some(*state);
        }
        seen.push(ev);
    }
    (states.map(|s| s.expect("terminal")), seen)
}

/// Counts the writes of `peers/<key>.cbor` and holds the first of them for `hold`, so
/// a second connection to the same device gets to the same record while the first
/// write is still under way.
fn peer_generation_write_counter(hold: Duration) -> (FaultHook, Arc<AtomicUsize>) {
    let writes = Arc::new(AtomicUsize::new(0));
    let counted = writes.clone();
    let hook: FaultHook = Arc::new(move |path: &Path, at: WriteStep| {
        let in_peers = path.parent().and_then(Path::file_name) == Some("peers".as_ref());
        if in_peers && at == WriteStep::TempWritten && counted.fetch_add(1, Ordering::SeqCst) == 0 {
            std::thread::sleep(hold);
        }
        Ok(())
    });
    (hook, writes)
}

/// Both devices dial each other at the same time (the usual case when a peer comes
/// back), so each engine establishes two connections with the same device at once and
/// both want to record the peer's certificate generation (`peers/<key>.cbor`). Before,
/// both writes went through the same temporary file, one rename failed with ENOENT, and
/// a connection whose `Hello` had succeeded was dropped. The store serialises the
/// write and the second connection finds the generation recorded: one write per device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_dials_record_the_peer_generation_once() {
    // `a`'s first write is slow, `b`'s is quick: `b` answers `a`'s `Hello` while `a` is
    // still recording the generation it saw on `b`'s connection, so `a`'s dialled
    // connection reaches the record at the same time.
    let (hook_a, writes_a) = peer_generation_write_counter(Duration::from_millis(400));
    let (hook_b, writes_b) = peer_generation_write_counter(Duration::ZERO);
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    a.start_with(Some(hook_a)).await;
    b.start_with(Some(hook_b)).await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    let fa = write_file(src.path(), "a-to-b.bin", LEAF + 1, "a-to-b");
    let fb = write_file(src.path(), "b-to-a.bin", LEAF + 1, "b-to-a");
    let id_a = a
        .engine()
        .send(b.device, vec![fa.clone()], None)
        .await
        .expect("send a");
    let id_b = b
        .engine()
        .send(a.device, vec![fb.clone()], None)
        .await
        .expect("send b");
    // One pass per device: a wait for one id would drop the other's events.
    let (states_a, events_a) = until_both_terminal(&mut a, [id_a, id_b]).await;
    assert_eq!(
        states_a,
        [TransferState::Delivered, TransferState::Saved],
        "{events_a:#?}"
    );
    let (states_b, events_b) = until_both_terminal(&mut b, [id_b, id_a]).await;
    assert_eq!(
        states_b,
        [TransferState::Delivered, TransferState::Saved],
        "{events_b:#?}"
    );
    assert_eq!(file_hash(&fa), file_hash(&b.save.path().join("a-to-b.bin")));
    assert_eq!(file_hash(&fb), file_hash(&a.save.path().join("b-to-a.bin")));
    assert_eq!(
        (
            writes_a.load(Ordering::SeqCst),
            writes_b.load(Ordering::SeqCst)
        ),
        (1, 1),
        "each device records the other's generation once"
    );
    a.store_drains().await;
    b.store_drains().await;
    no_temp_files(&a);
    no_temp_files(&b);
}

/// The receiver's store refuses the record of an offer once (disk or store trouble: a
/// reason it may get over, PROTOCOL §4.5 `internal`). Before, the receiver answered
/// `Decline{internal}`, the sender showed Failed and forgot the send, and nothing was
/// delivered or cancelled: a send was lost. Now the sender shows Paused, offers again
/// after a delay, and the file arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn store_trouble_while_accepting_does_not_lose_the_send() {
    let tripped = Arc::new(AtomicBool::new(false));
    let flag = tripped.clone();
    let hook: FaultHook = Arc::new(move |path: &Path, at: WriteStep| {
        let record = path.file_name().is_some_and(|n| n == "offer.cbor");
        if record && at == WriteStep::TempWritten && !flag.swap(true, Ordering::SeqCst) {
            return Err(std::io::Error::other("injected store trouble"));
        }
        Ok(())
    });
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    a.start().await;
    b.start_with(Some(hook)).await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    let f = write_file(src.path(), "trouble.bin", 3 * LEAF + 5, "trouble");
    let id = a
        .engine()
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send accepted");
    let (sent, sender_events) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered, "{sender_events:#?}");
    assert!(tripped.load(Ordering::SeqCst), "the fault was hit");
    assert!(
        sender_events.iter().any(|ev| matches!(
            ev,
            TransferEvent::State {
                state: TransferState::Paused(PauseReason::Error(ErrorCode::Internal)),
                ..
            }
        )),
        "the sender showed Paused while the receiver could not accept: {sender_events:#?}"
    );
    assert_never_failed(&sender_events);
    let (received, receiver_events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{receiver_events:#?}");
    assert_never_failed(&receiver_events);
    assert_delivered(&a, &b, &f, 0).await;
    no_temp_files(&b);
}

/// The receiver is too slow to answer `Hello` once (a stalled process), so its side
/// gives the connection up after the `Hello` timeout. Before, it closed with code 3
/// (bad `Hello`), which the sender took for a refused certificate (a Block code): the
/// send ended Failed and was forgotten, the receiver's copy of it with it. A `Hello`
/// that does not complete is a lost connection: both sides retry, and the file arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hello_that_times_out_is_retried_not_failed() {
    let (mut a, mut b) = pair().await;
    *lock(&b.hooks.hello_timeout) = Some(Duration::from_millis(300));
    *lock(&b.hooks.hello_stall) = Some(Duration::from_secs(2));
    let src = TempDir::new("src");
    let f = write_file(src.path(), "slow-hello.bin", 2 * LEAF + 9, "slow-hello");
    let id = a
        .engine()
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send accepted");
    let (sent, sender_events) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered, "{sender_events:#?}");
    assert_never_failed(&sender_events);
    assert!(
        lock(&b.hooks.hello_stall).is_none(),
        "the stalled Hello happened"
    );
    let (received, receiver_events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{receiver_events:#?}");
    assert_never_failed(&receiver_events);
    assert_delivered(&a, &b, &f, 0).await;
}

/// Where a leaf of the partial file is, in terms of the receiver's stored state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Region {
    /// Recorded as verified: trusted until the whole-file check.
    Verified,
    /// Requested, not recorded: read back and verified after a restart.
    ReservedOnly,
    /// Never requested: never read.
    Unreserved,
}

/// Kills the receiver mid-transfer and returns the leaf sets of its stored state.
async fn interrupted_receiver(
    a: &mut Peer,
    b: &mut Peer,
    src: &TempDir,
) -> (TransferId, PathBuf, IndexSet, IndexSet) {
    let (id, f) = held_send(a, b, src, 160, 24).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    b.kill().await;
    let (verified, reserved) = match b.stored().as_slice() {
        [
            StoredTransfer::Incoming {
                state: Some(state), ..
            },
        ] => (
            state.files[0].verified.clone(),
            state.files[0].reserved.clone(),
        ),
        other => panic!("one incoming transfer with state expected: {other:?}"),
    };
    (id, f, verified, reserved)
}

async fn corrupted_partial_is_repaired(region: Region) {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f, verified, reserved) = interrupted_receiver(&mut a, &mut b, &src).await;
    let leaves = 161;
    let leaf = match region {
        Region::Verified => verified.ranges().first().map(|r| r.start + 1),
        Region::ReservedOnly => reserved
            .ranges()
            .iter()
            .flat_map(|r| r.clone())
            .find(|i| !verified.contains(*i)),
        Region::Unreserved => reserved.missing(leaves).first().map(|r| r.start + 1),
    }
    .unwrap_or_else(|| {
        panic!("no leaf in {region:?}: verified {verified:?}, reserved {reserved:?}")
    });
    corrupt(&b.part("data.bin"), leaf * LEAF + 1000, 4096);
    let before = a.release_and_settle().await;
    restart(&mut b, &a).await;
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{region:?}: {events:#?}");
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    // One interruption, plus the one leaf that had to be sent a second time when the
    // corruption was inside the verified set.
    let extra = u64::from(region == Region::Verified);
    assert_delivered(&a, &b, &f, 1 + extra).await;
    // After the restart no leaf that was recorded as verified is sent again, except
    // the one the whole-file check found damaged.
    let again = a.served_since(before);
    for served in &again {
        assert!(
            !verified.contains(*served) || (region == Region::Verified && *served == leaf),
            "{region:?}: verified leaf {served} was sent again (damaged leaf: {leaf})"
        );
    }
    if region == Region::Verified {
        assert!(
            again.contains(&leaf),
            "the damaged leaf {leaf} was repaired"
        );
    }
    let budget = leaves - verified.count() + extra + IN_FLIGHT_LEAVES;
    assert!(
        again.len() as u64 <= budget,
        "{region:?}: {} leaves served after the restart with {} verified before it",
        again.len(),
        verified.count()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupted_leaf_inside_verified_is_repaired() {
    corrupted_partial_is_repaired(Region::Verified).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupted_leaf_inside_reserved_is_not_trusted() {
    corrupted_partial_is_repaired(Region::ReservedOnly).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupted_leaf_outside_reserved_is_never_read() {
    corrupted_partial_is_repaired(Region::Unreserved).await;
}

/// Leaves that reached the disk but not the state are recovered from the disk: after a
/// kill the sender serves only what the receiver does not hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unrecorded_leaves_on_disk_are_recovered_without_the_network() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f, verified, reserved) = interrupted_receiver(&mut a, &mut b, &src).await;
    // Put the right bytes of two requested-but-unrecorded leaves into the partial
    // file, as if they had arrived just before the kill.
    let plant: Vec<u64> = reserved
        .ranges()
        .iter()
        .flat_map(|r| r.clone())
        .filter(|i| !verified.contains(*i))
        .take(2)
        .collect();
    assert_eq!(
        plant.len(),
        2,
        "verified {verified:?}, reserved {reserved:?}"
    );
    {
        use std::os::unix::fs::FileExt;
        let source = std::fs::File::open(&f).expect("source");
        let part = std::fs::OpenOptions::new()
            .write(true)
            .open(b.part("data.bin"))
            .expect("part");
        let mut buf = vec![0u8; LEAF as usize];
        for leaf in &plant {
            source.read_exact_at(&mut buf, leaf * LEAF).expect("read");
            part.write_all_at(&buf, leaf * LEAF).expect("write");
        }
    }
    let before = a.release_and_settle().await;
    restart(&mut b, &a).await;
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved);
    // The first progress after the restart already counts the planted leaves.
    let recovered = events
        .iter()
        .find_map(|ev| match ev {
            TransferEvent::Progress { done, .. } => Some(*done),
            _ => None,
        })
        .expect("progress");
    assert!(
        recovered >= (verified.count() + 2) * LEAF,
        "recovered {recovered} bytes, {} leaves were recorded",
        verified.count()
    );
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    // Neither the recorded leaves nor the two found on disk travel again.
    let again = a.served_since(before);
    for served in &again {
        assert!(
            !verified.contains(*served) && !plant.contains(served),
            "leaf {served} was sent again (planted {plant:?})"
        );
    }
    assert!(
        again.len() as u64 <= 161 - verified.count() - 2 + IN_FLIGHT_LEAVES,
        "{} leaves served after the restart",
        again.len()
    );
    assert_delivered(&a, &b, &f, 1).await;
}

/// What is damaged between two runs of the receiver.
#[derive(Debug, Clone, Copy)]
enum Loss {
    TruncatedPart,
    DeletedPart,
    DeletedState,
    DeletedManifest,
    GarbageState,
}

async fn receiver_recovers_from(loss: Loss) {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f, verified, _) = interrupted_receiver(&mut a, &mut b, &src).await;
    assert!(verified.count() > 0);
    let part = b.part("data.bin");
    let dir = b.store().transfer_dir(id);
    match loss {
        Loss::TruncatedPart => {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&part)
                .expect("part");
            // Cuts into the verified leaves.
            file.set_len(3 * LEAF + 17).expect("truncate");
        }
        Loss::DeletedPart => std::fs::remove_file(&part).expect("remove part"),
        Loss::DeletedState => std::fs::remove_file(dir.join("state.cbor")).expect("remove"),
        Loss::DeletedManifest => std::fs::remove_file(dir.join("m0.cvs")).expect("remove"),
        Loss::GarbageState => std::fs::write(dir.join("state.cbor"), b"not cbor").expect("write"),
    }
    a.release();
    restart(&mut b, &a).await;
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{loss:?}: {events:#?}");
    assert_never_failed(&events);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    // Whatever was lost is sent again; nothing wrong is ever delivered.
    let name = "data.bin".to_string();
    assert_eq!(b.saved_names(), vec![name.clone()], "{loss:?}");
    assert_eq!(
        file_hash(&f),
        file_hash(&b.save.path().join(name)),
        "{loss:?}"
    );
    a.store_drains().await;
    b.store_drains().await;
    let size = f.metadata().expect("meta").len();
    assert!(
        a.served_bytes() <= 2 * size + IN_FLIGHT_LEAVES * LEAF,
        "{loss:?}: at most the whole file once more"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn truncated_partial_file_is_recovered() {
    receiver_recovers_from(Loss::TruncatedPart).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleted_partial_file_restarts_the_file() {
    receiver_recovers_from(Loss::DeletedPart).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleted_state_restarts_cleanly() {
    receiver_recovers_from(Loss::DeletedState).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleted_manifest_is_fetched_again() {
    receiver_recovers_from(Loss::DeletedManifest).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undecodable_state_is_not_trusted() {
    receiver_recovers_from(Loss::GarbageState).await;
}

/// The sender's state file is lost between runs: the receiver's `Resume` brings the
/// transfer back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_recovers_without_its_state_file() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f) = held_send(&mut a, &mut b, &src, 64, 24).await;
    a.kill().await;
    let dir = a.store().transfer_dir(id);
    std::fs::remove_file(dir.join("state.cbor")).expect("remove state");
    std::fs::remove_file(dir.join("m0.cvs")).expect("remove manifest");
    a.release();
    restart(&mut a, &b).await;
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_delivered(&a, &b, &f, 1).await;
}

/// How the source differs when the sender comes back.
#[derive(Debug, Clone, Copy)]
enum SourceEdit {
    /// Same size, other bytes in a part the receiver already holds.
    Content,
    Size,
    Deleted,
}

async fn source_changed_between_runs(edit: SourceEdit) {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f) = held_send(&mut a, &mut b, &src, 64, 24).await;
    a.kill().await;
    b.until_state(id, TransferState::Paused(PauseReason::Offline))
        .await;
    match edit {
        SourceEdit::Content => {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&f)
                .expect("open");
            file.seek(SeekFrom::Start(LEAF + 5)).expect("seek");
            file.write_all(b"edited between runs").expect("edit");
        }
        SourceEdit::Size => {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&f)
                .expect("open");
            file.write_all(b"longer now").expect("append");
        }
        SourceEdit::Deleted => std::fs::remove_file(&f).expect("remove"),
    }
    a.release();
    restart(&mut a, &b).await;
    let (sent, events) = a.until_terminal(id).await;
    assert_eq!(
        sent,
        TransferState::Failed(ErrorCode::SourceChanged),
        "{edit:?}: {events:#?}"
    );
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(
        received,
        TransferState::Failed(ErrorCode::SourceChanged),
        "{edit:?}: {events:#?}"
    );
    assert!(
        b.saved_names().is_empty(),
        "{edit:?}: {:?}",
        b.saved_names()
    );
    a.store_drains().await;
    b.store_drains().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn source_content_changed_between_runs_fails_both_sides() {
    source_changed_between_runs(SourceEdit::Content).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn source_size_changed_between_runs_fails_both_sides() {
    source_changed_between_runs(SourceEdit::Size).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn source_deleted_between_runs_fails_both_sides() {
    source_changed_between_runs(SourceEdit::Deleted).await;
}

/// Only the modification time changed (the file was rewritten with the same bytes):
/// the sender re-hashes, finds the offered content, and delivers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn touched_source_is_rehashed_and_still_delivered() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f) = held_send(&mut a, &mut b, &src, 64, 24).await;
    a.kill().await;
    let bytes = std::fs::read(&f).expect("read");
    tokio::time::sleep(Duration::from_millis(20)).await;
    std::fs::write(&f, bytes).expect("rewrite");
    a.release();
    restart(&mut a, &b).await;
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_delivered(&a, &b, &f, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_cancels_while_disconnected() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, _) = held_send(&mut a, &mut b, &src, 64, 24).await;
    b.kill().await;
    a.until_state(id, TransferState::Paused(PauseReason::Offline))
        .await;
    a.engine().cancel(id).expect("cancel");
    let (sent, _) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Cancelled { by_peer: false });
    // The tombstone stays until the receiver confirms.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        a.stored_ids(),
        vec![id],
        "tombstone kept while unacknowledged"
    );
    a.release();
    restart(&mut b, &a).await;
    let (received, _) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Cancelled { by_peer: true });
    assert!(b.saved_names().is_empty(), "{:?}", b.saved_names());
    // `CancelAck` clears the tombstone.
    a.store_drains().await;
    b.store_drains().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_cancels_while_disconnected() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, _) = held_send(&mut a, &mut b, &src, 64, 24).await;
    a.kill().await;
    b.until_state(id, TransferState::Paused(PauseReason::Offline))
        .await;
    b.engine().cancel(id).expect("cancel");
    let (received, _) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Cancelled { by_peer: false });
    assert!(b.saved_names().is_empty(), "{:?}", b.saved_names());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        b.stored_ids(),
        vec![id],
        "tombstone kept while unacknowledged"
    );
    a.release();
    restart(&mut a, &b).await;
    let (sent, _) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Cancelled { by_peer: true });
    a.store_drains().await;
    b.store_drains().await;
}

/// The canceller itself restarts before the peer hears of it: the tombstone is on
/// disk and is delivered by the next process.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_tombstone_survives_a_restart() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, _) = held_send(&mut a, &mut b, &src, 64, 24).await;
    b.kill().await;
    a.until_state(id, TransferState::Paused(PauseReason::Offline))
        .await;
    a.engine().cancel(id).expect("cancel");
    a.until_terminal(id).await;
    a.kill().await;
    a.release();
    a.start().await;
    // Not announced again: it ended before the restart.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(a.drain().is_empty());
    restart(&mut b, &a).await;
    let (received, _) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Cancelled { by_peer: true });
    assert!(b.saved_names().is_empty());
    a.store_drains().await;
    b.store_drains().await;
}

/// The connection dies right after the file was moved to its final name: `Delivered`
/// never reaches the sender. After the reconnect the sender still reaches Delivered and
/// nothing is downloaded again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delivered_lost_is_sent_again_after_reconnect() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    b.hooks.cut_before_delivered.store(true, Ordering::SeqCst);
    let (id, f) = start_send(&a, &b, &src, 16).await;
    let (received, _) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved);
    let (sent, events) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered, "{events:#?}");
    assert!(
        events.contains(&TransferEvent::State {
            id,
            state: TransferState::Paused(PauseReason::Offline)
        }),
        "the sender saw the connection drop before it heard of the delivery: {events:#?}"
    );
    assert!(!b.hooks.cut_before_delivered.load(Ordering::SeqCst));
    assert_delivered(&a, &b, &f, 0).await;
}

/// The same, with the receiver killed right after the rename and before any
/// acknowledgement: the next process finds the file under its final name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_killed_after_rename_does_not_download_again() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    b.hooks.cut_before_delivered.store(true, Ordering::SeqCst);
    let (id, f) = start_send(&a, &b, &src, 16).await;
    b.until(id, |ev| matches!(ev, TransferEvent::FileDone { .. }))
        .await;
    b.kill().await;
    let served = a.served_bytes();
    restart(&mut b, &a).await;
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{events:#?}");
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_eq!(a.served_bytes(), served, "nothing served after the restart");
    assert_delivered(&a, &b, &f, 0).await;
}

/// A kill between recording the final name and moving the file there, and between the
/// move and recording it as saved: both are recognised at the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_move_to_the_final_name_is_recognised() {
    for moved in [false, true] {
        let (mut a, mut b) = pair().await;
        let src = TempDir::new("src");
        let (id, f, _, _) = interrupted_receiver(&mut a, &mut b, &src).await;
        // Rebuild the state a kill in the middle of saving leaves behind: the whole
        // file on disk, every leaf verified, the final name recorded as intended.
        std::fs::copy(&f, b.part("data.bin")).expect("complete the partial file");
        let store = b.store();
        let mut state = match b.stored().into_iter().next() {
            Some(StoredTransfer::Incoming {
                state: Some(state), ..
            }) => state,
            other => panic!("incoming transfer expected: {other:?}"),
        };
        state.files[0].verified = IndexSet::full(161);
        state.files[0].reserved = IndexSet::full(161);
        state.files[0].saving_as = Some("data.bin".into());
        store.save_incoming_state(id, &state).expect("save state");
        if moved {
            std::fs::rename(b.part("data.bin"), b.save.path().join("data.bin")).expect("move");
        }
        a.release_and_settle().await;
        let served = a.served_bytes();
        restart(&mut b, &a).await;
        let (received, events) = b.until_terminal(id).await;
        assert_eq!(received, TransferState::Saved, "moved={moved}: {events:#?}");
        assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
        assert_eq!(
            a.served_bytes(),
            served,
            "moved={moved}: nothing is sent again"
        );
        assert_eq!(b.saved_names(), vec!["data.bin".to_string()]);
        assert_eq!(file_hash(&f), file_hash(&b.save.path().join("data.bin")));
        a.store_drains().await;
        b.store_drains().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disk_full_pauses_then_continues() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    // Room for ten leaves of a 48-leaf file.
    let quota = Arc::new(WriteQuota::new(10 * LEAF));
    *lock(&b.hooks.disk) = Some(quota.clone());
    let (id, f) = start_send(&a, &b, &src, 48).await;
    let full = TransferState::Paused(PauseReason::Error(ErrorCode::StorageFull));
    let events = b.until_state(id, full).await;
    assert_never_failed(&events);
    // The sender shows the same clear state.
    a.until_state(id, full).await;
    // Still full: it keeps retrying and stays paused, nothing is saved.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(b.saved_names(), vec![format!("data.bin{PART_SUFFIX}")]);
    let retries = b.drain();
    assert_never_failed(&retries);
    quota.add(1 << 30);
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{events:#?}");
    assert_never_failed(&events);
    let (sent, events) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered);
    assert!(
        events.contains(&TransferEvent::State {
            id,
            state: TransferState::Sending
        }),
        "the sender went back to Sending: {events:#?}"
    );
    let name = "data.bin".to_string();
    assert_eq!(b.saved_names(), vec![name.clone()]);
    assert_eq!(file_hash(&f), file_hash(&b.save.path().join(name)));
    a.store_drains().await;
    b.store_drains().await;
}

/// While the disk stays full the receiver asks for nothing: a retry into a full disk
/// would fetch the requests in flight again and drop them (PROTOCOL §4.5). It polls
/// free space and goes on once the next reservation window fits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disk_full_requests_nothing_until_there_is_room() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let quota = Arc::new(WriteQuota::new(10 * LEAF));
    *lock(&b.hooks.disk) = Some(quota.clone());
    let (id, f) = start_send(&a, &b, &src, 48).await;
    let full = TransferState::Paused(PauseReason::Error(ErrorCode::StorageFull));
    b.until_state(id, full).await;
    // What was in flight when the disk filled up may still arrive; then nothing.
    let served = a.quiet().await;
    // Several retry periods of the tests' retry timing (40 ms doubling to 200 ms).
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        a.served_bytes(),
        served,
        "nothing is fetched again while the disk is full"
    );
    // Room for less than one reservation window (2 MiB here) is not enough either.
    quota.add(LEAF);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(a.served_bytes(), served, "still too little room");
    assert_never_failed(&b.drain());
    quota.add(1 << 30);
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{events:#?}");
    assert_never_failed(&events);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    // One interruption's worth of requests in flight, at most.
    assert_delivered(&a, &b, &f, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_pause_and_resume() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f) = held_send(&mut a, &mut b, &src, 64, 24).await;
    b.engine().pause(id).expect("pause");
    b.until_state(id, TransferState::Paused(PauseReason::User))
        .await;
    a.until_state(
        id,
        TransferState::Paused(PauseReason::Error(ErrorCode::Paused)),
    )
    .await;
    // Paused means paused: once the sender's waiting serve tasks have gone on (to
    // lanes the receiver closed), nothing more is served.
    let before = a.served_bytes();
    a.release();
    let served = a.quiet().await;
    assert!(served - before <= IN_FLIGHT_LEAVES * LEAF);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.served_bytes(), served, "nothing moves while paused");
    // The pause is durable: it survives a restart of the receiver.
    b.kill().await;
    restart(&mut b, &a).await;
    b.until_state(id, TransferState::Paused(PauseReason::User))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.served_bytes(), served, "still paused after the restart");
    assert!(matches!(
        b.engine().pause(TransferId([9; 16])),
        Err(EngineError::UnknownTransfer)
    ));
    b.engine().resume(id).expect("resume");
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_delivered(&a, &b, &f, 2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_pause_and_resume() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f) = held_send(&mut a, &mut b, &src, 64, 24).await;
    a.engine().pause_all();
    a.until_state(id, TransferState::Paused(PauseReason::User))
        .await;
    a.release();
    b.until_state(
        id,
        TransferState::Paused(PauseReason::Error(ErrorCode::Paused)),
    )
    .await;
    let served = a.quiet().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.served_bytes(), served, "nothing is served while paused");
    // Durable on the sender too.
    a.kill().await;
    restart(&mut a, &b).await;
    a.until_state(id, TransferState::Paused(PauseReason::User))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.served_bytes(), served, "still paused after the restart");
    a.engine().resume_all();
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_delivered(&a, &b, &f, 2).await;
}

#[derive(Debug)]
struct DeferAll;

impl AcceptPolicy for DeferAll {
    fn decide(&self, _: &DeviceKey, _: &synk_proto::peer::Offer) -> AcceptDecision {
        AcceptDecision::Defer(DeferReason::WaitingForWifi)
    }
}

/// A deferred offer survives restarts of both sides and starts when accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deferred_offer_survives_restarts() {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    b.policy = Some(Arc::new(DeferAll));
    a.start().await;
    b.start().await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    let (id, f) = start_send(&a, &b, &src, 8).await;
    let deferred = TransferState::Paused(PauseReason::Deferred(DeferReason::WaitingForWifi));
    a.until_state(id, deferred).await;
    b.until_state(id, deferred).await;
    assert!(
        b.saved_names().is_empty(),
        "nothing is created before accepting"
    );
    b.kill().await;
    a.kill().await;
    b.start().await;
    b.until_state(id, deferred).await;
    restart(&mut a, &b).await;
    // The sender offers again; the receiver answers `Defer` again.
    a.until_state(id, deferred).await;
    b.engine().accept(id).expect("accept");
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_delivered(&a, &b, &f, 0).await;
}

/// Many files in one send, the receiver killed part-way: saved files stay saved, the
/// rest continue, no file is delivered twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_file_send_resumes_after_a_kill() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let mut files: Vec<PathBuf> = (0..40u64)
        .map(|i| {
            write_file(
                src.path(),
                &format!("small-{i:02}.bin"),
                (i * 7919) % 50_000,
                &format!("small{i}"),
            )
        })
        .collect();
    files.push(write_file(src.path(), "large.bin", 40 * LEAF + 99, "large"));
    files.push(write_file(src.path(), "tail.bin", 3 * LEAF, "tail"));
    a.hold_after(50);
    let id = a
        .engine()
        .send(b.device, files.clone(), None)
        .await
        .expect("send");
    a.until_served(50).await;
    b.until(id, |ev| matches!(ev, TransferEvent::FileDone { .. }))
        .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    b.kill().await;
    a.release();
    restart(&mut b, &a).await;
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "{events:#?}");
    let (sent, events) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Delivered);
    let delivered = events
        .iter()
        .filter(|e| matches!(e, TransferEvent::FileDone { .. }))
        .count();
    assert!(delivered <= files.len(), "no file is reported twice");
    let mut expected: Vec<String> = files
        .iter()
        .map(|f| f.file_name().expect("name").to_string_lossy().into_owned())
        .collect();
    expected.sort();
    assert_eq!(b.saved_names(), expected, "each file exactly once");
    for f in &files {
        let saved = b.save.path().join(f.file_name().expect("name"));
        assert_eq!(file_hash(f), file_hash(&saved), "{}", f.display());
    }
    a.store_drains().await;
    b.store_drains().await;
    let size: u64 = files
        .iter()
        .map(|f| f.metadata().expect("meta").len())
        .sum();
    assert!(a.served_bytes() <= size + IN_FLIGHT_LEAVES * LEAF);
}

/// The highest certificate generation seen is in the store: after a restart an older
/// certificate of the same device is still refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn certificate_rollback_is_refused_after_a_restart() {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    a.generation = 2;
    a.start().await;
    b.start().await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    let (id, f) = start_send(&a, &b, &src, 2).await;
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_delivered(&a, &b, &f, 0).await;
    assert_eq!(b.store().peer_generation(&a.device).expect("read"), Some(2));
    // Both restart; the sender now presents an older certificate.
    a.kill().await;
    b.kill().await;
    a.generation = 1;
    b.start().await;
    restart(&mut a, &b).await;
    let again = write_file(src.path(), "again.bin", 10, "again");
    let id = a
        .engine()
        .send(b.device, vec![again], None)
        .await
        .expect("send");
    let (sent, _) = a.until_terminal(id).await;
    assert_eq!(sent, TransferState::Failed(ErrorCode::BadCertificate));
    assert_eq!(b.saved_names(), vec!["data.bin".to_string()]);
}

/// Sizes at every boundary, and a random sequence of interruptions and restarts in
/// between: the result is always the one byte-identical file.
#[derive(Debug, Clone, Copy)]
enum Interruption {
    DropConnection,
    KillSender,
    KillReceiver,
    KillBothReceiverFirst,
    KillBothSenderFirst,
    ShutdownReceiver,
}

async fn random_interruptions(seed: u64) {
    let mut rng = Rng::new(seed);
    let sizes = [
        0,
        1,
        LEAF - 1,
        LEAF,
        LEAF + 1,
        2 * LEAF,
        5 * LEAF + 17,
        33 * LEAF - 1,
        70 * LEAF + 4096,
    ];
    let size = sizes[rng.below(sizes.len() as u64) as usize];
    let steps = rng.below(5);
    let plan: Vec<(Interruption, u64)> = (0..steps)
        .map(|_| {
            let what = match rng.below(6) {
                0 => Interruption::DropConnection,
                1 => Interruption::KillSender,
                2 => Interruption::KillReceiver,
                3 => Interruption::KillBothReceiverFirst,
                4 => Interruption::KillBothSenderFirst,
                _ => Interruption::ShutdownReceiver,
            };
            (what, rng.below(60))
        })
        .collect();
    let context = format!("seed {seed}: size {size}, plan {plan:?}");
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let f = write_file(src.path(), "prop.bin", size, &format!("prop{seed}"));
    let id = a
        .engine()
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send");
    // A send exists once its record is written (hashing comes first); the plan starts
    // from there.
    let record = a.store().transfer_dir(id).join("offer.cbor");
    while !record.exists() && !b.saved_names().contains(&"prop.bin".to_string()) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    for (what, wait_ms) in &plan {
        tokio::time::sleep(Duration::from_millis(*wait_ms)).await;
        match what {
            Interruption::DropConnection => a.engine().drop_connections(),
            Interruption::KillSender => {
                a.kill().await;
                restart(&mut a, &b).await;
            }
            Interruption::KillReceiver => {
                b.kill().await;
                restart(&mut b, &a).await;
            }
            Interruption::KillBothReceiverFirst => {
                a.kill().await;
                b.kill().await;
                b.start().await;
                restart(&mut a, &b).await;
            }
            Interruption::KillBothSenderFirst => {
                b.kill().await;
                a.kill().await;
                a.start().await;
                restart(&mut b, &a).await;
            }
            Interruption::ShutdownReceiver => {
                b.shutdown().await;
                restart(&mut b, &a).await;
            }
        }
    }
    // However it went, the file arrives, once, and both sides forget the transfer. (A
    // side restarted after the end has nothing to announce, so the proof is on disk.)
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let done = b.saved_names() == vec!["prop.bin".to_string()]
            && a.stored_ids().is_empty()
            && b.stored_ids().is_empty();
        if done {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{context}: not finished; saved {:?}, sender state {:?}, receiver state {:?}, \
             sender events {:#?}, receiver events {:#?}",
            b.saved_names(),
            a.stored_ids(),
            b.stored_ids(),
            a.drain(),
            b.drain()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        file_hash(&f),
        file_hash(&b.save.path().join("prop.bin")),
        "{context}"
    );
    for (who, events) in [("sender", a.drain()), ("receiver", b.drain())] {
        for ev in events.iter().filter(|ev| ev.id() == id) {
            assert!(
                !matches!(
                    ev,
                    TransferEvent::State {
                        state: TransferState::Failed(_) | TransferState::Cancelled { .. },
                        ..
                    }
                ),
                "{context}: the {who} reported {ev:?}; its events: {events:#?}"
            );
        }
    }
    let allowed = size + plan.len() as u64 * 2 * IN_FLIGHT_LEAVES * LEAF;
    assert!(
        a.served_bytes() <= allowed,
        "{context}: served {} of at most {allowed}",
        a.served_bytes()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn random_sizes_and_interruptions_always_deliver_identical_bytes() {
    // Fixed seeds keep every size and every kind of interruption covered on each run;
    // the random ones explore. `SYNK_PROP_SEED` replays one case, `SYNK_PROP_CASES`
    // sets how many random cases run.
    if let Some(seed) = std::env::var("SYNK_PROP_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        return random_interruptions(seed).await;
    }
    let random: u64 = std::env::var("SYNK_PROP_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(6);
    let mut seeds: Vec<u64> = (1..=18).collect();
    for _ in 0..random {
        seeds.push(u64::from_be_bytes(random_bytes().expect("rng")));
    }
    for seed in seeds {
        random_interruptions(seed).await;
    }
}

/// A receiver killed at arbitrary moments never showed more progress than the next
/// process finds verified.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn progress_never_exceeds_what_recovery_finds() {
    let (a, mut b) = pair().await;
    let src = TempDir::new("src");
    let (id, f) = start_send(&a, &b, &src, 200).await;
    b.until_progress(id, LEAF).await;
    let mut rng = Rng::new(u64::from_be_bytes(random_bytes().expect("rng")));
    let mut kills = 0;
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(10 + rng.below(60))).await;
        if b.saved_names() == vec!["data.bin".to_string()] {
            break;
        }
        let reported = last_progress(&b.drain());
        b.kill().await;
        kills += 1;
        let Some(durable) = stored_verified_bytes(&b) else {
            // Finished and acknowledged just before the kill.
            restart(&mut b, &a).await;
            break;
        };
        assert!(
            reported <= durable,
            "reported {reported} bytes, the state on disk claims {durable}"
        );
        restart(&mut b, &a).await;
        let first = b
            .until(id, |ev| matches!(ev, TransferEvent::Progress { .. }))
            .await;
        let recovered = last_progress(&first);
        assert!(
            reported <= recovered,
            "reported {reported} bytes before the kill, recovery found {recovered}"
        );
    }
    let deadline = tokio::time::Instant::now() + WAIT;
    while !(a.stored_ids().is_empty() && b.stored_ids().is_empty()) {
        assert!(tokio::time::Instant::now() < deadline, "not finished");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_delivered(&a, &b, &f, kills).await;
}

/// Multi-GB sparse file with a kill of each side (`just test-large`, release mode).
/// Size in GiB from `SYNK_LARGE_TEST_GIB` (default 1); the receiver needs that much
/// free disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow, needs GiBs of free disk; run with `just test-large`"]
async fn large_sparse_file_resumes_after_each_side_is_killed() {
    let gib: u64 = std::env::var("SYNK_LARGE_TEST_GIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let size = gib << 30;
    let (mut a, mut b) = pair().await;
    // Hashing the source and the whole-file check at the end report nothing for as
    // long as they take, which is minutes for GiBs in an unoptimised build.
    a.patience = Duration::from_secs(900);
    b.patience = Duration::from_secs(900);
    let src = TempDir::new("src");
    let f = src.path().join("sparse.img");
    {
        let mut file = std::fs::File::create(&f).expect("create");
        file.set_len(size).expect("set_len");
        for (i, offset) in [0u64, size / 3, size / 2, size - 7].into_iter().enumerate() {
            file.seek(SeekFrom::Start(offset)).expect("seek");
            file.write_all(format!("mark{i}").as_bytes()).expect("mark");
        }
    }
    let id = a
        .engine()
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send");
    b.until_progress(id, size / 4).await;
    b.kill().await;
    restart(&mut b, &a).await;
    b.until_progress(id, size / 2).await;
    a.kill().await;
    restart(&mut a, &b).await;
    assert_eq!(b.until_terminal(id).await.0, TransferState::Saved);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert_eq!(b.saved_names(), vec!["sparse.img".to_string()]);
    assert_eq!(file_hash(&f), file_hash(&b.save.path().join("sparse.img")));
    a.store_drains().await;
    b.store_drains().await;
    let allowed = size + 2 * IN_FLIGHT_LEAVES * LEAF;
    assert!(
        a.served_bytes() <= allowed,
        "served {} of at most {allowed}",
        a.served_bytes()
    );
}

// ---- Compression and adaptive lanes with interruptions (task 5) ----

/// Log-like text that compresses a few times over; every leaf differs.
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
            "2026-11-13T20:{:02}:{:02}Z WARN synk::net path={:08x} rtt_ms={} retrying\n",
            (x >> 8) % 60,
            (x >> 16) % 60,
            x >> 32,
            x % 900
        );
        let take = (size - written).min(line.len() as u64) as usize;
        out.write_all(&line.as_bytes()[..take]).expect("write");
        written += take as u64;
    }
    out.flush().expect("flush");
    path
}

fn wire_served(peer: &Peer) -> (u64, u64) {
    (
        peer.hooks.served_wire_bytes.load(Ordering::SeqCst),
        peer.hooks.served_zstd.load(Ordering::SeqCst),
    )
}

/// Ten connection cuts in what the receiver reads, with every leaf compressed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compressed_transfer_survives_connection_drops() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let size = 64 * LEAF + 777;
    let f = write_log(src.path(), "app.log", size, 21);
    // The receiver reads compressed bytes: cut early and often.
    let cuts: Vec<u64> = (1..=10).map(|i| i * 150_000).collect();
    b.faults.cut_at(cuts.clone());
    let id = a
        .engine()
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send");
    let (received, receiver_events) = b.until_terminal(id).await;
    let (sent, sender_events) = a.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved, "cuts at {cuts:?}");
    assert_eq!(sent, TransferState::Delivered);
    assert_eq!(b.faults.cuts_done(), 10);
    assert_never_failed(&receiver_events);
    assert_never_failed(&sender_events);
    let (wire, zstd) = wire_served(&a);
    assert!(zstd > 0 && wire < a.served_bytes() / 2, "{wire} {zstd}");
    assert_delivered(&a, &b, &f, 10).await;
}

/// Kills of each side mid-transfer with compression on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compressed_transfer_resumes_after_kills() {
    let (mut a, mut b) = pair().await;
    let src = TempDir::new("src");
    let size = 48 * LEAF + 5;
    let f = write_log(src.path(), "app.log", size, 33);
    a.hold_after(12);
    let id = a
        .engine()
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send");
    a.until_served(12).await;
    b.until_progress(id, LEAF).await;
    b.kill().await;
    a.release_and_settle().await;
    a.hold_after(30);
    restart(&mut b, &a).await;
    a.until_served(30).await;
    a.kill().await;
    a.release();
    restart(&mut a, &b).await;
    let (received, _) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    assert!(wire_served(&a).1 > 0, "compressed");
    assert_delivered(&a, &b, &f, 2).await;
}

/// The policy changes the plan while a pull runs: it climbs on loopback, steps down
/// when the sender becomes a slow link (one leaf per 500 ms), climbs again when it
/// recovers; one connection drop on the way. The file arrives byte-identical within
/// the re-sent bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tuning_follows_a_degraded_path_mid_pull() {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    let tuning = Tuning {
        adapt_interval: Duration::from_millis(100),
        ..Tuning::default()
    };
    b.tuning = Some(tuning);
    a.start().await;
    b.start().await;
    a.knows(&b);
    b.knows(&a);
    let src = TempDir::new("src");
    let leaves = 400;
    let f = write_file(src.path(), "data.bin", leaves * LEAF + 99, "adapt");
    let id = a
        .engine()
        .send(b.device, vec![f.clone()], None)
        .await
        .expect("send");
    let plans = |b: &Peer| lock(&b.hooks.plans).clone();
    // Fast first: the plan climbs above the start plan.
    let high = |p: &policy::Plan| p.in_flight() >= 16;
    let low = |p: &policy::Plan| p.leaves_per_request == 1 && p.in_flight() <= 4;
    let deadline = tokio::time::Instant::now() + WAIT;
    while !plans(&b).iter().any(high) {
        assert!(tokio::time::Instant::now() < deadline, "{:?}", plans(&b));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The path degrades.
    *lock(&a.hooks.serve_delay) = Some(Duration::from_millis(500));
    let mark = plans(&b).len();
    let deadline = tokio::time::Instant::now() + WAIT;
    while !plans(&b)[mark..].iter().any(low) {
        assert!(tokio::time::Instant::now() < deadline, "{:?}", plans(&b));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // A drop while degraded, then the path recovers.
    a.engine().drop_connections();
    tokio::time::sleep(Duration::from_millis(300)).await;
    *lock(&a.hooks.serve_delay) = None;
    let (received, events) = b.until_terminal(id).await;
    assert_eq!(received, TransferState::Saved);
    assert_never_failed(&events);
    assert_eq!(a.until_terminal(id).await.0, TransferState::Delivered);
    // Start plan, up, down, and up again.
    let all = plans(&b);
    let up = all.iter().position(high).expect("climbed");
    let down = up + all[up..].iter().position(low).expect("lowered");
    assert!(all[down..].iter().any(high), "climbed again: {all:?}");
    assert!(
        all.iter().all(|p| p.in_flight() <= IN_FLIGHT_LEAVES),
        "{all:?}"
    );
    assert_delivered(&a, &b, &f, 1).await;
}
