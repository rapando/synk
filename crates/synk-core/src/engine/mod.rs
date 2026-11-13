//! The transfer engine: the public [`Engine`] handle and the state shared by its tasks.
//!
//! Layout:
//!
//! - this file: configuration, the handle (start, send, accept, cancel, shutdown), shared
//!   state, event emission;
//! - [`session`]: one authenticated connection per contact (`Hello`, control stream,
//!   lane acceptor, route);
//! - [`send`]: outgoing transfers (hash, offer, serve lanes, delivery);
//! - [`receive`]: incoming transfers (validate, accept, pull over lanes, verify, save).
//!
//! Every task is spawned through [`Inner::spawn`], which ends it at shutdown.

pub mod error;
mod receive;
mod send;
mod session;

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use synk_proto::identity::DeviceKey;
use synk_proto::ids::TransferId;
use synk_proto::peer::{
    Cancel, CancelReason, ControlMessage, DeferReason, ErrorCode, MAX_FILES_PER_OFFER, Note, Offer,
};
use tokio::sync::{mpsc, watch};

use crate::contacts::{AddressBook, ContactPolicy};
use crate::events::{Direction, FileSummary, TransferEvent, TransferState};
use crate::identity::{LocalIdentity, random_bytes};
use crate::net::{NetConfig, Node};
use crate::store::{MemoryStore, TransferStore};

pub use error::{EngineError, TransferError};

use receive::{InMsg, IncomingTransfer};
use send::{OutMsg, OutgoingTransfer};
use session::Session;

/// Receiver of engine events. One ordered stream for all transfers.
pub type EventReceiver = mpsc::UnboundedReceiver<TransferEvent>;

/// Request sizing on the receiver.
///
/// Fixed defaults in task 3. Extension point: the adaptive policy (task 5) chooses these
/// per transfer from measured RTT, loss, and goodput (PROTOCOL §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tuning {
    /// Parallel lanes per transfer.
    pub lanes: usize,
    /// Leaves per `LeafRequest`.
    pub leaves_per_request: u64,
    /// Requests in flight per lane.
    pub pipeline_depth: usize,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            lanes: 4,
            leaves_per_request: 4,
            pipeline_depth: 2,
        }
    }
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
    /// Transfer state storage.
    pub store: Arc<dyn TransferStore>,
    /// Incoming-offer decisions.
    pub accept_policy: Arc<dyn AcceptPolicy>,
    /// Where received files are saved.
    pub save_dir: PathBuf,
    /// Synk relay URL; `None` = direct paths only.
    pub relay_url: Option<String>,
    /// Lane and request sizing.
    pub tuning: Tuning,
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
            tuning: Tuning::default(),
            #[cfg(test)]
            hooks: Arc::new(TestHooks::default()),
            #[cfg(test)]
            net_test: crate::net::NetTestOptions::default(),
        }
    }
}

/// Fault injection for tests (sender side).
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
    /// Released by `add_permits`.
    pub gate: tokio::sync::Semaphore,
}

#[cfg(test)]
impl Default for TestHooks {
    fn default() -> Self {
        Self {
            corrupt: Mutex::new(HashMap::new()),
            hold_after: Mutex::new(None),
            served: std::sync::atomic::AtomicU64::new(0),
            gate: tokio::sync::Semaphore::new(0),
        }
    }
}

/// Locks a std mutex, ignoring poisoning (state stays usable after a panicked task).
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// State shared by all engine tasks.
#[derive(Debug)]
pub(crate) struct Inner {
    cfg: EngineConfig,
    node: Node,
    events: mpsc::UnboundedSender<TransferEvent>,
    stop: watch::Sender<bool>,
    sessions: Mutex<HashMap<DeviceKey, Arc<Session>>>,
    dial_locks: Mutex<HashMap<DeviceKey, Arc<tokio::sync::Mutex<()>>>>,
    outgoing: Mutex<HashMap<TransferId, Arc<OutgoingTransfer>>>,
    incoming: Mutex<HashMap<TransferId, Arc<IncomingTransfer>>>,
    /// Cancelled transfers waiting for `CancelAck` from this peer (PROTOCOL §4.4).
    tombstones: Mutex<HashMap<TransferId, DeviceKey>>,
    /// Highest certificate generation seen per device key (rollback check). In memory
    /// until the contact store (task 7) keeps it.
    generations: Mutex<HashMap<DeviceKey, u32>>,
}

impl Inner {
    /// Spawns a task that ends at shutdown.
    pub(crate) fn spawn<F>(self: &Arc<Self>, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut stop = self.stop.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                _ = stop.wait_for(|s| *s) => {}
                () = fut => {}
            }
        });
    }

    pub(crate) fn emit(&self, event: TransferEvent) {
        // A dropped receiver only means nobody listens any more.
        let _ = self.events.send(event);
    }

    pub(crate) fn emit_state(&self, id: TransferId, state: TransferState) {
        self.emit(TransferEvent::State { id, state });
    }

    pub(crate) fn store(&self) -> &dyn TransferStore {
        self.cfg.store.as_ref()
    }

    /// Sends `Cancel` on `s`, recording a tombstone first so the peer's `CancelAck`
    /// always finds it.
    pub(crate) fn send_cancel(
        &self,
        s: &Session,
        id: TransferId,
        reason: CancelReason,
        code: Option<ErrorCode>,
    ) {
        lock(&self.tombstones).insert(id, s.peer);
        s.send(ControlMessage::Cancel(Cancel {
            transfer_id: id,
            reason,
            code,
        }));
    }

    /// `CancelAck` from `peer`: drop the tombstone and the stored state.
    pub(crate) fn on_cancel_ack(&self, id: TransferId, peer: &DeviceKey) {
        let mut t = lock(&self.tombstones);
        if t.get(&id) == Some(peer) {
            t.remove(&id);
            drop(t);
            // Best effort: a failed removal leaves a tombstone that task 4 retries.
            let _ = self.store().remove(id);
        }
    }

    fn outgoing(&self, id: &TransferId) -> Option<Arc<OutgoingTransfer>> {
        lock(&self.outgoing).get(id).cloned()
    }

    fn incoming(&self, id: &TransferId) -> Option<Arc<IncomingTransfer>> {
        lock(&self.incoming).get(id).cloned()
    }

    pub(crate) fn remove_outgoing(&self, id: &TransferId) {
        lock(&self.outgoing).remove(id);
    }

    pub(crate) fn remove_incoming(&self, id: &TransferId) {
        lock(&self.incoming).remove(id);
    }
}

/// Handle to a running engine. Dropping it stops the engine's tasks; call
/// [`Engine::shutdown`] to also close connections gracefully.
#[derive(Debug)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    /// Binds the network endpoint and starts accepting connections from contacts.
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
            contacts: cfg.contacts.clone(),
            #[cfg(test)]
            test: cfg.net_test,
        })
        .await?;
        // `LocalIdentity` guarantees the certificate is for this transport key.
        let (events, rx) = mpsc::unbounded_channel();
        let (stop, _) = watch::channel(false);
        let inner = Arc::new(Inner {
            cfg,
            node,
            events,
            stop,
            sessions: Mutex::new(HashMap::new()),
            dial_locks: Mutex::new(HashMap::new()),
            outgoing: Mutex::new(HashMap::new()),
            incoming: Mutex::new(HashMap::new()),
            tombstones: Mutex::new(HashMap::new()),
            generations: Mutex::new(HashMap::new()),
        });
        let accept = inner.clone();
        inner.spawn(async move { session::accept_loop(accept).await });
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
        if *self.inner.stop.borrow() {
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
        for path in &files {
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
                name: send::offered_name(path),
                size: meta.len(),
            });
        }
        let id = TransferId(random_bytes()?);
        let (tx, rx) = mpsc::unbounded_channel();
        let transfer = Arc::new(OutgoingTransfer::new(id, peer, tx));
        lock(&self.inner.outgoing).insert(id, transfer.clone());
        self.inner.emit(TransferEvent::Added {
            id,
            direction: Direction::Outgoing,
            peer,
            files: summaries.clone(),
            note: note.as_ref().map(|n| n.as_str().to_string()),
        });
        self.inner.emit_state(id, TransferState::Sending);
        let inner = self.inner.clone();
        self.inner
            .spawn(send::run(inner, transfer, rx, files, summaries, note));
        Ok(id)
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

    /// Cancels a transfer in either direction. Both sides delete partial data.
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

    /// Stops all tasks and closes connections and the endpoint. Unfinished transfers
    /// stay as they are (resume after restart arrives with task 4).
    pub async fn shutdown(self) {
        let _ = self.inner.stop.send(true);
        let sessions: Vec<Arc<Session>> = lock(&self.inner.sessions).values().cloned().collect();
        for s in sessions {
            s.close_normal("shutdown");
        }
        self.inner.node.close().await;
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.inner.stop.send(true);
    }
}

#[cfg(test)]
mod tests;
