//! The transfer engine: the public [`Engine`] handle and the state shared by its tasks.
//!
//! Layout:
//!
//! - this file: configuration, the handle (start with recovery, send, accept, pause,
//!   resume, cancel, shutdown), shared state, event emission, cancel tombstones;
//! - [`session`]: one authenticated connection per contact (`Hello`, control stream,
//!   lane acceptor, route) and the reconnect loop;
//! - [`send`]: outgoing transfers (hash, offer, answer `Resume`, serve lanes, delivery);
//! - [`receive`]: incoming transfers (validate, accept, recover, pull over lanes,
//!   checkpoint, verify, save);
//! - [`hold`]: the held route for an offline receiver (what the engine needs from the
//!   server, the manager for server events, deleting holds); `hold_send` uploads,
//!   `hold_recv` downloads, `hold_crypto` encrypts (PROTOCOL §7).
//!
//! Durability (`docs/PROTOCOL.md` §6): every transfer has a record in the
//! [`TransferStore`]. [`Engine::start`] loads them all and continues each one; a lost
//! connection only pauses a transfer, and both sides reconnect with backoff.
//!
//! Every task is spawned through [`Inner::spawn`], which ends it at shutdown, and every
//! blocking file operation goes through [`Inner::blocking`], so shutdown can wait until
//! nothing touches the disk any more.

mod compress;
mod control;
pub mod error;
pub mod hold;
mod hold_crypto;
mod hold_recv;
mod hold_send;
mod policy;
mod receive;
mod send;
mod session;
mod tuning;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use synk_proto::identity::DeviceKey;
use synk_proto::ids::{AlbumId, TransferId};
use synk_proto::peer::{
    Cancel, ControlMessage, DeferReason, ErrorCode, MAX_FILES_PER_OFFER, Note, Offer,
};
use tokio::sync::{Notify, mpsc, oneshot, watch};

use crate::contacts::{AddressBook, ContactPolicy};
use crate::events::{Direction, FileSummary, TransferEvent, TransferState};
use crate::identity::{LocalIdentity, random_bytes};
use crate::net::{NetConfig, Node};
use crate::store::{
    CancelRecord, MemoryStore, SendIntent, SourceRef, StoreError, StoredTransfer, TransferStore,
};

pub use control::EngineControl;
pub use error::{EngineError, FileNameError, TransferError};
pub use hold::{HeldTuning, HoldBody, HoldError, HoldFuture, HoldService, HoldSide, PeerPresence};
pub use send::checked_offered_name;
pub use tuning::{Tuning, TuningError};

use receive::{InMsg, IncomingTransfer};
use send::{OutMsg, OutgoingTransfer};
use session::Session;

/// Receiver of engine events. One ordered stream for all transfers.
pub type EventReceiver = mpsc::UnboundedReceiver<TransferEvent>;

/// How long [`Engine::shutdown`] waits for transfers to write a last checkpoint.
const SHUTDOWN_CHECKPOINT_WAIT: Duration = Duration::from_secs(10);

/// When the receiver makes progress durable (PROTOCOL §6). The defaults are the
/// protocol's; tests shorten them to interleave more checkpoints with small files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checkpointing {
    /// Longest time between checkpoints while data arrives.
    pub interval: Duration,
    /// Checkpoint early once this many bytes were written since the last one.
    pub bytes: u64,
    /// Leaves are reserved (persisted as "may be requested") in windows of at least
    /// this many bytes.
    pub reserve_window: u64,
}

impl Default for Checkpointing {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(1),
            bytes: 32 << 20,
            reserve_window: 32 << 20,
        }
    }
}

/// Retry timing. Delays double from the minimum to the maximum, with jitter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    /// First delay before dialling a lost peer again.
    pub reconnect_min: Duration,
    /// Longest delay between dial attempts.
    pub reconnect_max: Duration,
    /// First delay before retrying after a retryable error (for example a full disk).
    pub error_min: Duration,
    /// Longest delay between such retries.
    pub error_max: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            reconnect_min: Duration::from_millis(250),
            reconnect_max: Duration::from_secs(30),
            error_min: Duration::from_secs(1),
            error_max: Duration::from_secs(30),
        }
    }
}

/// Measurements for tests and benchmarks (network-testing skill: "bytes re-sent after
/// each interruption"). Called on the engine's tasks; implementations must be quick.
pub trait TransferObserver: Send + Sync + fmt::Debug {
    /// The sender is about to put `bytes` of leaf `leaf` of file `file_index` on a lane.
    fn leaf_served(&self, id: TransferId, file_index: u32, leaf: u64, bytes: u64);

    /// The server stored hold segment `segment` (`bytes` of ciphertext) of file
    /// `file_index` (sender).
    fn hold_segment_uploaded(&self, _id: TransferId, _file_index: u32, _segment: u64, _bytes: u64) {
    }

    /// Leaf `leaf` of file `file_index` was downloaded from the hold store, opened,
    /// and verified (receiver).
    fn hold_leaf_downloaded(&self, _id: TransferId, _file_index: u32, _leaf: u64, _bytes: u64) {}
}

/// What to do with an incoming offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptDecision {
    /// Start pulling now.
    Accept,
    /// Accept but start later ([`Engine::accept`]).
    Defer(DeferReason),
    /// Refuse.
    Decline(ErrorCode),
}

/// Decides on incoming offers from contacts. The app's policy (saved devices, the
/// mobile-data rule, SPEC §5) implements this; the engine still checks names, sizes,
/// leaf size, and free space itself.
pub trait AcceptPolicy: Send + Sync + fmt::Debug {
    /// Decision for `offer` from `peer`.
    fn decide(&self, peer: &DeviceKey, offer: &Offer) -> AcceptDecision;
}

/// Accepts every offer (contacts are trusted by the mutual-add rule, SPEC §5).
#[derive(Debug, Clone, Copy, Default)]
pub struct AcceptAll;

impl AcceptPolicy for AcceptAll {
    fn decide(&self, _peer: &DeviceKey, _offer: &Offer) -> AcceptDecision {
        AcceptDecision::Accept
    }
}

/// Engine configuration.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// This device's transport key and certificate.
    pub identity: LocalIdentity,
    /// Who may connect.
    pub contacts: Arc<dyn ContactPolicy>,
    /// Where contacts are.
    pub addresses: Arc<dyn AddressBook>,
    /// Transfer state storage. Use a [`crate::FileStore`] for transfers that survive a
    /// restart.
    pub store: Arc<dyn TransferStore>,
    /// Incoming-offer decisions.
    pub accept_policy: Arc<dyn AcceptPolicy>,
    /// Where received files are saved.
    pub save_dir: PathBuf,
    /// Synk relay URL; `None` = direct paths only.
    pub relay_url: Option<String>,
    /// No direct paths: every connection goes through the relay (networks that block
    /// direct UDP; relayed-route tests). Needs `relay_url`.
    pub relay_only: bool,
    /// Lane and request sizing.
    pub tuning: Tuning,
    /// Checkpoint and reservation sizing.
    pub checkpoint: Checkpointing,
    /// Reconnect and retry timing.
    pub retry: Retry,
    /// Optional measurements.
    pub observer: Option<Arc<dyn TransferObserver>>,
    /// The hold store and contact certificates for the held route (PROTOCOL §7).
    /// `None`: no held route (sends to an offline receiver wait for it).
    /// [`crate::ServerLink::engine_config`] sets it.
    pub hold: Option<Arc<dyn HoldService>>,
    /// The album layer (shared albums, [`crate::albums`]). `None`: no `albums` feature in
    /// `Hello`, album tags on offers are dropped, album messages are ignored.
    pub albums: Option<Arc<dyn crate::albums::AlbumHooks>>,
    /// Timing and parallelism of the held route.
    pub held: HeldTuning,
    /// How long [`Engine::start`] waits for the relay to accept this device. 0 (the
    /// default): not at all. Dials use direct addresses at once anyway, the address the
    /// engine reports names the configured relay from the start, and the server link
    /// publishes presence when the relay connects; waiting would only delay a send
    /// started right after start-up (by iroh's first net report, about 3 s without
    /// QUIC address discovery). Starting never fails for the relay: unreachable or
    /// refusing the device, the engine runs without it, keeps trying, and reports
    /// [`crate::RelayState`].
    pub relay_wait: Duration,
    /// How long a receiver whose files are all saved keeps the transfer's state while
    /// it waits for the sender's `DeliveredAck` (and keeps dialling the sender for it).
    /// Counted from when the last file was saved, across restarts; then the state is
    /// dropped (PROTOCOL §6 "Receiver"); the files stay saved. 30 days: far beyond any
    /// outage worth waiting out (a held copy lives 24 h); a sender that comes back later
    /// gets `Delivered` for its re-offer from a receiver with a hold service (the ended
    /// list), or offers the files again.
    pub delivered_ack_wait: Duration,
    /// Test-only fault injection.
    #[cfg(test)]
    pub(crate) hooks: Arc<TestHooks>,
    /// Test-only network switches.
    #[cfg(test)]
    pub(crate) net_test: crate::net::NetTestOptions,
}

impl EngineConfig {
    /// Defaults: in-memory store, accept everything, no relay, default tuning. The
    /// directory is used both as the contact policy and the address book.
    pub fn new<D>(identity: LocalIdentity, directory: Arc<D>, save_dir: PathBuf) -> Self
    where
        D: ContactPolicy + AddressBook + 'static,
    {
        Self {
            identity,
            contacts: directory.clone(),
            addresses: directory,
            store: Arc::new(MemoryStore::new()),
            accept_policy: Arc::new(AcceptAll),
            save_dir,
            relay_url: None,
            relay_only: false,
            tuning: Tuning::default(),
            checkpoint: Checkpointing::default(),
            retry: Retry::default(),
            observer: None,
            hold: None,
            albums: None,
            held: HeldTuning::default(),
            relay_wait: Duration::ZERO,
            delivered_ack_wait: Duration::from_secs(30 * 24 * 3600),
            #[cfg(test)]
            hooks: Arc::new(TestHooks::default()),
            #[cfg(test)]
            net_test: crate::net::NetTestOptions::default(),
        }
    }
}

/// Fault injection for tests.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct TestHooks {
    /// `(file, leaf)` → how many more times to corrupt that leaf on the lane, after the
    /// sender's own check.
    pub corrupt: Mutex<HashMap<(u32, u64), u32>>,
    /// Stop serving leaves once this many were served, until `gate` gets permits.
    pub hold_after: Mutex<Option<u64>>,
    /// Leaves served so far.
    pub served: std::sync::atomic::AtomicU64,
    /// Leaf bytes served so far.
    pub served_bytes: std::sync::atomic::AtomicU64,
    /// Every leaf served, in order: `(file, leaf)`.
    pub served_log: Mutex<Vec<(u32, u64)>>,
    /// Released by `add_permits`.
    pub gate: tokio::sync::Semaphore,
    /// Receiver: byte budget for partial-file writes (a full disk when used up).
    pub disk: Mutex<Option<Arc<crate::files::WriteQuota>>>,
    /// Receiver: close the connection once, right after a file was saved and before
    /// `Delivered` is sent.
    pub cut_before_delivered: std::sync::atomic::AtomicBool,
    /// Sender: `(file, leaf)` → a malformed frame to send for that leaf, and how many
    /// more times.
    pub wire_faults: Mutex<HashMap<(u32, u64), (send::WireFault, u32)>>,
    /// Sender: leaves served compressed and their wire bytes.
    pub served_zstd: std::sync::atomic::AtomicU64,
    pub served_wire_bytes: std::sync::atomic::AtomicU64,
    /// Sender: serve at most one leaf per this long, across all lanes (a slow path).
    pub serve_delay: Mutex<Option<Duration>>,
    pub slow_link: tokio::sync::Mutex<()>,
    /// Receiver: every plan the adaptive policy applied during a pull, in order.
    pub plans: Mutex<Vec<policy::Plan>>,
    /// `Hello` timeout other than the default (`session::HELLO_TIMEOUT`).
    pub hello_timeout: Mutex<Option<Duration>>,
    /// Once: the accepting side waits this long before it answers a `Hello` (a stalled
    /// process).
    pub hello_stall: Mutex<Option<Duration>>,
    /// Dials started (each address a dial tries counts once).
    pub dials: std::sync::atomic::AtomicU64,
    /// Receiver: holds taken by incoming transfers as a source so far.
    pub holds_attached: std::sync::atomic::AtomicU64,
    /// Receiver, once: a recovery that has read the store waits until this many holds
    /// were attached before it uses what it read (a slow recovery that a hold overtakes).
    pub recovery_waits_for: Mutex<Option<u64>>,
    /// Set when that recovery has read the store and waits.
    pub recovery_read: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl TestHooks {
    /// See `recovery_waits_for` (blocking; at most 10 s).
    pub(crate) fn pause_recovery(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        let Some(holds) = lock(&self.recovery_waits_for).take() else {
            return;
        };
        self.recovery_read.store(true, SeqCst);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while self.holds_attached.load(SeqCst) < holds && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[cfg(test)]
impl Default for TestHooks {
    fn default() -> Self {
        Self {
            corrupt: Mutex::new(HashMap::new()),
            hold_after: Mutex::new(None),
            served: std::sync::atomic::AtomicU64::new(0),
            served_bytes: std::sync::atomic::AtomicU64::new(0),
            served_log: Mutex::new(Vec::new()),
            gate: tokio::sync::Semaphore::new(0),
            disk: Mutex::new(None),
            cut_before_delivered: std::sync::atomic::AtomicBool::new(false),
            wire_faults: Mutex::new(HashMap::new()),
            served_zstd: std::sync::atomic::AtomicU64::new(0),
            served_wire_bytes: std::sync::atomic::AtomicU64::new(0),
            serve_delay: Mutex::new(None),
            slow_link: tokio::sync::Mutex::new(()),
            plans: Mutex::new(Vec::new()),
            hello_timeout: Mutex::new(None),
            hello_stall: Mutex::new(None),
            dials: std::sync::atomic::AtomicU64::new(0),
            holds_attached: std::sync::atomic::AtomicU64::new(0),
            recovery_waits_for: Mutex::new(None),
            recovery_read: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

/// Locks a std mutex, ignoring poisoning (state stays usable after a panicked task).
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Counts tasks and blocking operations in flight, so shutdown can wait for the last
/// of them (a blocking file operation outlives the task that started it).
#[derive(Debug, Default)]
struct Active {
    count: AtomicUsize,
    idle: Notify,
}

#[derive(Debug)]
struct ActiveGuard(Arc<Active>);

impl Active {
    fn enter(self: &Arc<Self>) -> ActiveGuard {
        self.count.fetch_add(1, Ordering::SeqCst);
        ActiveGuard(self.clone())
    }

    async fn wait_idle(&self) {
        loop {
            let idle = self.idle.notified();
            tokio::pin!(idle);
            idle.as_mut().enable();
            if self.count.load(Ordering::SeqCst) == 0 {
                return;
            }
            idle.await;
        }
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if self.0.count.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

/// A cancellation waiting for the peer's `CancelAck` (PROTOCOL §4.4).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tombstone {
    pub peer: DeviceKey,
    pub cancel: CancelRecord,
}

/// State shared by all engine tasks.
#[derive(Debug)]
pub(crate) struct Inner {
    cfg: EngineConfig,
    node: Node,
    events: mpsc::UnboundedSender<TransferEvent>,
    stop: watch::Sender<bool>,
    /// Random per start; tells a peer that this process is a new one (`Hello`).
    instance: u64,
    sessions: Mutex<HashMap<DeviceKey, Arc<Session>>>,
    dial_locks: Mutex<HashMap<DeviceKey, Arc<tokio::sync::Mutex<()>>>>,
    outgoing: Mutex<HashMap<TransferId, Arc<OutgoingTransfer>>>,
    incoming: Mutex<HashMap<TransferId, Arc<IncomingTransfer>>>,
    /// Cancelled transfers waiting for `CancelAck`; each is also in the store.
    tombstones: Mutex<HashMap<TransferId, Tombstone>>,
    /// Contacts owed album messages that could not go out because no session was up;
    /// the session that comes up carries the album state ([`crate::albums`]).
    album_owed: Mutex<HashSet<DeviceKey>>,
    /// Highest certificate generation seen per device key (cache of the store).
    generations: Mutex<HashMap<DeviceKey, u32>>,
    /// The id of the last session registered with each peer (`Hello.session`): named
    /// as given up in the next dial to that peer (`Hello.replaces`, PROTOCOL §4.1).
    last_sessions: Mutex<HashMap<DeviceKey, u64>>,
    /// Per peer, an address that refused a dial without proving to be that peer
    /// (security review F-1): not dialled again until the address book reports another.
    distrusted: Mutex<HashMap<DeviceKey, synk_proto::api::PeerAddr>>,
    /// Peers with a running reconnect loop.
    reconnecting: Mutex<HashSet<DeviceKey>>,
    /// Wakes reconnect loops early ([`Engine::retry_now`]).
    nudge: Notify,
    /// Wakes one peer's reconnect loop early ([`EngineControl::retry_peer`]); a wake-up
    /// while the loop is dialling is kept for its next wait.
    peer_nudges: Mutex<HashMap<DeviceKey, Arc<Notify>>>,
    /// Serialises "pick free names, record them, create the partial files".
    names_lock: tokio::sync::Mutex<()>,
    active: Arc<Active>,
    /// The held route, when a hold service is configured.
    hold: Option<Arc<hold::Runtime>>,
}

impl Inner {
    /// Spawns a task that ends at shutdown.
    pub(crate) fn spawn<F>(self: &Arc<Self>, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut stop = self.stop.subscribe();
        let guard = self.active.enter();
        tokio::spawn(async move {
            let _guard = guard;
            // Biased: once the engine stops, the task is never polled again, whatever
            // it was waiting for.
            tokio::select! {
                biased;
                _ = stop.wait_for(|s| *s) => {}
                () = fut => {}
            }
        });
    }

    /// Like [`Inner::spawn`], for a task its owner may stop early.
    pub(crate) fn spawn_abortable<F>(self: &Arc<Self>, fut: F) -> tokio::task::AbortHandle
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut stop = self.stop.subscribe();
        let guard = self.active.enter();
        tokio::spawn(async move {
            let _guard = guard;
            tokio::select! {
                biased;
                _ = stop.wait_for(|s| *s) => {}
                () = fut => {}
            }
        })
        .abort_handle()
    }

    /// Runs a blocking file operation on the blocking pool.
    pub(crate) async fn blocking<T, F>(&self, f: F) -> std::io::Result<T>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let guard = self.active.enter();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            f()
        })
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))
    }

    /// Runs a store operation on the blocking pool.
    pub(crate) async fn store_op<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&dyn TransferStore) -> Result<T, StoreError> + Send + 'static,
    {
        let store = self.cfg.store.clone();
        self.blocking(move || f(store.as_ref()))
            .await
            .map_err(|e| StoreError::new(e.to_string()))?
    }

    /// Removes a finished transfer's stored state. Best effort: what a failed removal
    /// leaves behind is loaded (and finished again) at the next start.
    pub(crate) async fn forget(&self, id: TransferId) {
        let _ = self.store_op(move |s| s.remove(id)).await;
    }

    pub(crate) fn stopping(&self) -> bool {
        *self.stop.borrow()
    }

    pub(crate) fn emit(&self, event: TransferEvent) {
        // A dropped receiver only means nobody listens any more.
        let _ = self.events.send(event);
    }

    pub(crate) fn emit_state(&self, id: TransferId, state: TransferState) {
        self.emit(TransferEvent::State { id, state });
    }

    /// Records that `id` was cancelled here and `peer` must still be told. The caller
    /// has already written the tombstone to the store.
    pub(crate) fn add_tombstone(&self, id: TransferId, peer: DeviceKey, cancel: CancelRecord) {
        lock(&self.tombstones).insert(id, Tombstone { peer, cancel });
    }

    pub(crate) fn tombstone(&self, id: &TransferId) -> Option<Tombstone> {
        lock(&self.tombstones).get(id).copied()
    }

    /// The `Cancel` message of a tombstone.
    pub(crate) fn cancel_message(id: TransferId, cancel: &CancelRecord) -> ControlMessage {
        ControlMessage::Cancel(Cancel {
            transfer_id: id,
            reason: cancel.reason,
            code: cancel.code,
        })
    }

    /// `CancelAck` from `peer`: drop the tombstone and the stored state.
    pub(crate) fn on_cancel_ack(self: &Arc<Self>, id: TransferId, peer: &DeviceKey) {
        let mut t = lock(&self.tombstones);
        if t.get(&id).is_some_and(|tomb| tomb.peer == *peer) {
            t.remove(&id);
            drop(t);
            let inner = self.clone();
            self.spawn(async move { inner.forget(id).await });
        }
    }

    /// Tombstones that can never be acknowledged (the peer is no longer a contact).
    pub(crate) fn drop_tombstones_for(self: &Arc<Self>, peer: &DeviceKey) {
        let ids: Vec<TransferId> = {
            let mut t = lock(&self.tombstones);
            let ids: Vec<TransferId> = t
                .iter()
                .filter(|(_, tomb)| tomb.peer == *peer)
                .map(|(id, _)| *id)
                .collect();
            for id in &ids {
                t.remove(id);
            }
            ids
        };
        for id in ids {
            let inner = self.clone();
            self.spawn(async move { inner.forget(id).await });
        }
    }

    fn outgoing(&self, id: &TransferId) -> Option<Arc<OutgoingTransfer>> {
        lock(&self.outgoing).get(id).cloned()
    }

    fn incoming(&self, id: &TransferId) -> Option<Arc<IncomingTransfer>> {
        lock(&self.incoming).get(id).cloned()
    }

    pub(crate) fn outgoing_with(&self, peer: &DeviceKey) -> Vec<Arc<OutgoingTransfer>> {
        lock(&self.outgoing)
            .values()
            .filter(|t| t.peer == *peer)
            .cloned()
            .collect()
    }

    pub(crate) fn incoming_with(&self, peer: &DeviceKey) -> Vec<Arc<IncomingTransfer>> {
        lock(&self.incoming)
            .values()
            .filter(|t| t.peer == *peer)
            .cloned()
            .collect()
    }

    pub(crate) fn remove_outgoing(&self, id: &TransferId) {
        lock(&self.outgoing).remove(id);
    }

    pub(crate) fn remove_incoming(&self, id: &TransferId) {
        lock(&self.incoming).remove(id);
    }
}

/// Handle to a running engine. Dropping it stops the engine's tasks; call
/// [`Engine::shutdown`] to also checkpoint and close connections gracefully.
#[derive(Debug)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    /// A sender into this engine's event stream, for guest receive
    /// ([`crate::guest::GuestReceiver::start`]): guest transfers are reported on the same
    /// ordered stream as every other transfer.
    pub fn event_sender(&self) -> mpsc::UnboundedSender<TransferEvent> {
        self.inner.events.clone()
    }

    /// Binds the network endpoint, loads every transfer from the store and continues
    /// it (PROTOCOL §6 "Recovery"), then starts accepting connections from contacts.
    ///
    /// Each stored transfer is announced on the event stream with `Added`, its state
    /// (`Paused(Offline)` until its peer is connected again), and its durable progress.
    pub async fn start(cfg: EngineConfig) -> Result<(Engine, EventReceiver), EngineError> {
        tokio::fs::create_dir_all(&cfg.save_dir)
            .await
            .map_err(|source| EngineError::SaveDir {
                path: cfg.save_dir.clone(),
                source,
            })?;
        let node = Node::bind(NetConfig {
            secret: cfg.identity.transport_secret().clone(),
            relay_url: cfg.relay_url.clone(),
            relay_only: cfg.relay_only,
            contacts: cfg.contacts.clone(),
            transport: cfg.tuning.transport,
            relay_wait: cfg.relay_wait,
            #[cfg(test)]
            test: cfg.net_test.clone(),
        })
        .await?;
        let (hold, hold_inbox) = match cfg.hold.clone() {
            Some(service) => {
                let (rt, inbox) = hold::Runtime::new(service, cfg.held);
                (Some(rt), Some(inbox))
            }
            None => (None, None),
        };
        // `LocalIdentity` guarantees the certificate is for this transport key.
        let (events, rx) = mpsc::unbounded_channel();
        let (stop, _) = watch::channel(false);
        let instance = u64::from_be_bytes(random_bytes()?).max(1);
        let inner = Arc::new(Inner {
            cfg,
            node,
            events,
            stop,
            instance,
            sessions: Mutex::new(HashMap::new()),
            dial_locks: Mutex::new(HashMap::new()),
            outgoing: Mutex::new(HashMap::new()),
            incoming: Mutex::new(HashMap::new()),
            tombstones: Mutex::new(HashMap::new()),
            album_owed: Mutex::new(HashSet::new()),
            generations: Mutex::new(HashMap::new()),
            last_sessions: Mutex::new(HashMap::new()),
            distrusted: Mutex::new(HashMap::new()),
            reconnecting: Mutex::new(HashSet::new()),
            nudge: Notify::new(),
            peer_nudges: Mutex::new(HashMap::new()),
            names_lock: tokio::sync::Mutex::new(()),
            active: Arc::new(Active::default()),
            hold,
        });
        // Recovery comes before the first connection is accepted, so a peer's `Resume`
        // or re-sent `Offer` always finds the transfer it is about.
        let stored = match inner.store_op(|s| s.load()).await {
            Ok(stored) => stored,
            Err(e) => {
                inner.node.close().await;
                return Err(EngineError::Store(e));
            }
        };
        for transfer in stored {
            match transfer {
                StoredTransfer::Outgoing { id, record, state } => {
                    send::restore(&inner, id, record, state);
                }
                StoredTransfer::Incoming { id, record, state } => {
                    receive::restore(&inner, id, record, state);
                }
                StoredTransfer::Preparing { id, intent } => {
                    send::restore_intent(&inner, id, intent);
                }
            }
        }
        if let Some(inbox) = hold_inbox {
            // After the stored transfers exist, so a hold found on the server meets
            // the transfer it belongs to.
            hold::start(&inner, inbox).await;
        }
        let accept = inner.clone();
        inner.spawn(async move { session::accept_loop(accept).await });
        inner.spawn(session::address_watch(inner.clone()));
        Ok((Engine { inner }, rx))
    }

    /// This device's address, for the address book of its contacts (presence, task 8).
    pub fn addr(&self) -> synk_proto::api::PeerAddr {
        self.inner.node.addr()
    }

    /// This device's key.
    pub fn device_key(&self) -> DeviceKey {
        self.inner.cfg.identity.device_key()
    }

    /// Sends `files` (and an optional note of at most 500 characters) to the contact
    /// `peer`. Returns as soon as the request is valid; hashing, connecting, and the
    /// transfer itself are reported as events.
    pub async fn send(
        &self,
        peer: DeviceKey,
        files: Vec<PathBuf>,
        note: Option<String>,
    ) -> Result<TransferId, EngineError> {
        let files = files.into_iter().map(|p| (p, None)).collect();
        self.send_named(peer, files, note).await
    }

    /// Like [`Engine::send`], with an optional name per file: the name the receiver
    /// sees. A name must pass [`checked_offered_name`] (same extension as the file,
    /// no separators or control characters, at most 255 bytes) or the whole send is
    /// refused with [`EngineError::FileName`]. The file on disk is never renamed. The
    /// name is recorded with the send's intent, so a restart while hashing keeps it,
    /// and with the offer, so resume does.
    pub async fn send_named(
        &self,
        peer: DeviceKey,
        files: Vec<(PathBuf, Option<String>)>,
        note: Option<String>,
    ) -> Result<TransferId, EngineError> {
        self.send_album(peer, files, note, None).await
    }

    /// Like [`Engine::send_named`], filing the send in `album`: the tag travels in the
    /// offer (and in each held file's sealed header) and is recorded with the send, so a
    /// restart or a reconnect repeats it. It does not change how the files move. Whether
    /// the sender may use the album is the caller's check ([`crate::albums`]); the
    /// receiver honours the tag only for an album it holds with the sender in it.
    pub async fn send_album(
        &self,
        peer: DeviceKey,
        files: Vec<(PathBuf, Option<String>)>,
        note: Option<String>,
        album: Option<AlbumId>,
    ) -> Result<TransferId, EngineError> {
        let (files, names): (Vec<PathBuf>, Vec<Option<String>>) = files.into_iter().unzip();
        if self.inner.stopping() {
            return Err(EngineError::ShutDown);
        }
        if files.is_empty() {
            return Err(EngineError::NoFiles);
        }
        if files.len() > MAX_FILES_PER_OFFER {
            return Err(EngineError::TooManyFiles {
                max: MAX_FILES_PER_OFFER,
            });
        }
        let note = note.map(Note::new).transpose()?;
        let mut summaries = Vec::with_capacity(files.len());
        for (path, custom) in files.iter().zip(&names) {
            let name = send::offered_name_for(path, custom.as_deref())?;
            let meta = tokio::fs::metadata(path)
                .await
                .map_err(|source| EngineError::Source {
                    path: path.clone(),
                    source,
                })?;
            if !meta.is_file() {
                return Err(EngineError::Source {
                    path: path.clone(),
                    source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a file"),
                });
            }
            summaries.push(FileSummary {
                name,
                size: meta.len(),
            });
        }
        let id = TransferId(random_bytes()?);
        // Recorded absolute, so a restart from another working directory finds them.
        let files: Vec<PathBuf> = files
            .into_iter()
            .map(|p| std::path::absolute(&p).unwrap_or(p))
            .collect();
        // Durable before the send is reported, so a kill while the files are hashed does
        // not lose it: the next start hashes them again and offers (PROTOCOL §6
        // "Sender"). A store that cannot write it still lets the send run; it is then
        // not continued after a kill before its offer exists.
        let intent = SendIntent {
            peer,
            sources: files
                .iter()
                .zip(&summaries)
                .map(|(p, summary)| SourceRef {
                    path: Some(p.clone()),
                    name: (summary.name != send::offered_name(p)).then(|| summary.name.clone()),
                    ..SourceRef::default()
                })
                .collect(),
            note: note.clone(),
            album,
        };
        if let Err(e) = self
            .inner
            .store_op(move |s| s.save_send_intent(id, &intent))
            .await
        {
            tracing::warn!("send intent not recorded: {e}");
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let transfer = Arc::new(OutgoingTransfer::new(id, peer, tx));
        lock(&self.inner.outgoing).insert(id, transfer.clone());
        self.inner.emit(TransferEvent::Added {
            id,
            direction: Direction::Outgoing,
            peer,
            files: summaries.clone(),
            note: note.as_ref().map(|n| n.as_str().to_string()),
            album,
        });
        self.inner.emit_state(id, TransferState::Sending);
        let inner = self.inner.clone();
        let start = send::Start::New {
            paths: files,
            summaries,
            note,
            album,
        };
        self.inner.spawn(send::run(inner, transfer, rx, start));
        Ok(id)
    }

    /// Sends album messages (from [`crate::albums::AlbumService`]) to their devices: at
    /// once on a live session, otherwise the device is dialled and its session carries
    /// the album state when it comes up.
    pub fn send_album_messages(&self, out: Vec<(DeviceKey, crate::albums::AlbumMessage)>) {
        session::deliver_album(&self.inner, out);
    }

    /// Starts a deferred incoming transfer.
    pub fn accept(&self, id: TransferId) -> Result<(), EngineError> {
        let t = self
            .inner
            .incoming(&id)
            .ok_or(EngineError::UnknownTransfer)?;
        t.send(InMsg::UserAccept);
        Ok(())
    }

    /// Cancels a transfer in either direction. Both sides delete partial data; if the
    /// peer is not connected it learns of the cancellation at the next reconnect.
    pub fn cancel(&self, id: TransferId) -> Result<(), EngineError> {
        if let Some(t) = self.inner.outgoing(&id) {
            t.send(OutMsg::UserCancel);
            return Ok(());
        }
        if let Some(t) = self.inner.incoming(&id) {
            t.send(InMsg::UserCancel);
            return Ok(());
        }
        Err(EngineError::UnknownTransfer)
    }

    /// Pauses a transfer in either direction. The pause is durable: the transfer stays
    /// `Paused(User)` across restarts until [`Engine::resume`]. Verified data is kept.
    pub fn pause(&self, id: TransferId) -> Result<(), EngineError> {
        if let Some(t) = self.inner.outgoing(&id) {
            t.send(OutMsg::UserPause);
            return Ok(());
        }
        if let Some(t) = self.inner.incoming(&id) {
            t.send(InMsg::UserPause);
            return Ok(());
        }
        Err(EngineError::UnknownTransfer)
    }

    /// Resumes a transfer paused with [`Engine::pause`], from the last verified leaf.
    pub fn resume(&self, id: TransferId) -> Result<(), EngineError> {
        if let Some(t) = self.inner.outgoing(&id) {
            t.send(OutMsg::UserResume);
            return Ok(());
        }
        if let Some(t) = self.inner.incoming(&id) {
            t.send(InMsg::UserResume);
            return Ok(());
        }
        Err(EngineError::UnknownTransfer)
    }

    /// Pauses every unfinished transfer.
    pub fn pause_all(&self) {
        for t in lock(&self.inner.outgoing).values() {
            t.send(OutMsg::UserPause);
        }
        for t in lock(&self.inner.incoming).values() {
            t.send(InMsg::UserPause);
        }
    }

    /// Resumes every transfer paused with [`Engine::pause`] or [`Engine::pause_all`].
    pub fn resume_all(&self) {
        for t in lock(&self.inner.outgoing).values() {
            t.send(OutMsg::UserResume);
        }
        for t in lock(&self.inner.incoming).values() {
            t.send(InMsg::UserResume);
        }
    }

    /// Dials disconnected peers now instead of waiting out the reconnect backoff. Call
    /// when the platform reports that the network is back or a contact came online.
    pub fn retry_now(&self) {
        self.inner.nudge.notify_waiters();
    }

    /// Checkpoints every incoming transfer, stops all tasks, closes connections and the
    /// endpoint, and waits until no file operation is in flight. Unfinished transfers
    /// stay in the store and continue at the next [`Engine::start`].
    pub async fn shutdown(self) {
        let incoming: Vec<Arc<IncomingTransfer>> =
            lock(&self.inner.incoming).values().cloned().collect();
        let mut acks = Vec::new();
        for t in incoming {
            let (tx, rx) = oneshot::channel();
            t.send(InMsg::Shutdown(tx));
            acks.push(rx);
        }
        let checkpoints = async {
            for ack in acks {
                // A transfer that ended meanwhile drops its sender.
                let _ = ack.await;
            }
        };
        let _ = tokio::time::timeout(SHUTDOWN_CHECKPOINT_WAIT, checkpoints).await;
        self.stop_tasks("shutdown", || {});
        // Bounded by the transport: a peer that does not answer the close is given up
        // on after a few seconds.
        self.inner.node.close().await;
        self.wait_idle().await;
    }

    /// Stops every task, runs `stopped`, and closes the sessions.
    fn stop_tasks(&self, reason: &str, stopped: impl FnOnce()) {
        let _ = self.inner.stop.send(true);
        stopped();
        let sessions: Vec<Arc<Session>> = lock(&self.inner.sessions).values().cloned().collect();
        for s in sessions {
            s.close_normal(reason);
        }
    }

    /// Waits until no task and no file operation of this engine is left.
    async fn wait_idle(&self) {
        let _ = tokio::time::timeout(SHUTDOWN_CHECKPOINT_WAIT, self.inner.active.wait_idle()).await;
    }

    /// Test stand-in for a process kill: no checkpoint, tasks stop where they are.
    /// `stopped` runs once no task can make progress any more (tests release a store
    /// write they froze, whose result then reaches nobody).
    ///
    /// The endpoint is closed in the background: a killed process does not wait for its
    /// peers either, and the next engine binds a new endpoint anyway.
    #[cfg(test)]
    pub(crate) async fn kill(self, stopped: impl FnOnce()) {
        self.stop_tasks("killed", stopped);
        let node = self.inner.node.clone();
        tokio::spawn(async move { node.close().await });
        self.wait_idle().await;
    }

    /// Test fault: this side's half of every connection times out while the peer's
    /// stays up (see `session::lose_sessions_one_way`).
    #[cfg(test)]
    pub(crate) fn lose_connections_one_way(&self) {
        session::lose_sessions_one_way(&self.inner);
    }

    /// Test stand-in for the endpoint losing a local address.
    #[cfg(test)]
    pub(crate) fn address_lost(&self) {
        session::on_address_lost(&self.inner);
    }

    /// True when this side dialled its live session with `peer`.
    #[cfg(test)]
    pub(crate) fn dialled_session_with(&self, peer: &DeviceKey) -> Option<bool> {
        session::dialled_session_with(&self.inner, peer)
    }

    /// Test fault: closes every connection (both sides see a lost connection).
    #[cfg(test)]
    pub(crate) fn drop_connections(&self) {
        let sessions: Vec<Arc<Session>> = lock(&self.inner.sessions).values().cloned().collect();
        for s in sessions {
            s.close_normal("fault injection");
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.inner.stop.send(true);
    }
}

#[cfg(test)]
mod hold_tests;
#[cfg(test)]
mod resume_tests;
#[cfg(test)]
mod tests;
