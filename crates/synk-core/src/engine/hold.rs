//! The held route (`docs/PROTOCOL.md` §4.4 "Route changes", §7): what the engine needs
//! from the Synk server, and the engine-wide bookkeeping around it.
//!
//! - [`HoldService`]: the hold-store calls, contact certificates, presence, and this
//!   device's hold secret. The server link implements it
//!   (`crate::link::ServerLink::engine_config` sets it); tests use an in-memory one.
//!   Without a service the engine has no held route and behaves as before.
//! - The **manager** task: reacts to server events and link (re)connects. As receiver it
//!   lists ready holds, fetches each header, checks the sender's signature against the
//!   certificate under the pinned device key, opens it with the hold secret, validates
//!   it, and hands the hold to the incoming transfer it belongs to — or builds the
//!   transfer from the headers when the send is not known yet. As sender it passes on
//!   delivery and expiry and removes holds nothing refers to.
//! - The **janitor**: holds this device must delete on the server (cancelled sends,
//!   files that went direct after all) are recorded durably first and deleted as soon
//!   as the server can be reached, also after a restart.
//!
//! The upload is in [`super::hold_send`], the download in [`super::hold_recv`], the
//! encryption in [`super::hold_crypto`].

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::ops::Range;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use synk_proto::ByteBuf;
use synk_proto::api::{CreateHoldRequest, HoldState, HoldStatus, ServerEvent};
use synk_proto::chunking::{LEAF_LOG2_V1, LeafLayout};
use synk_proto::hold::HeldHeader;
use synk_proto::identity::{DeviceCert, DeviceKey};
use synk_proto::ids::{AlbumId, HoldId, TransferId};
use synk_proto::peer::{FileEntry, MAX_FILES_PER_OFFER, Note, Offer};
use tokio::sync::{Notify, mpsc};

use super::hold_crypto::{self, ContentKey};
use super::receive::{self, InMsg};
use super::send::OutMsg;
use super::{Inner, lock};
use crate::identity::HoldSecret;
use crate::tree::verify_manifest;

/// A boxed future of a hold-store call.
pub type HoldFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, HoldError>> + Send + 'a>>;

/// Why a hold-store call failed. Never carries keys, tokens, or content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HoldError {
    /// The server cannot be reached or cannot answer right now (network, 5xx, rate
    /// limit, no session). Retry later; transfers show Paused.
    #[error("the hold store is unreachable: {0}")]
    Unavailable(String),
    /// The server refuses the file: over the limit per file or per sender.
    #[error("hold quota exceeded")]
    QuotaExceeded,
    /// The hold expired (24 h after its upload completed, or an upload idle for 24 h).
    #[error("the hold expired")]
    Expired,
    /// The hold does not exist (any more), or was delivered or cancelled.
    #[error("the hold is gone")]
    Gone,
    /// The other device is not a connected contact.
    #[error("not a connected contact")]
    Forbidden,
    /// The hold is in another state than the call needs (for example, parts are
    /// missing at completion). Ask for its status.
    #[error("hold state conflict: {0}")]
    Conflict(String),
    /// The server refused the request as invalid, or answered something unusable.
    #[error("hold request refused: {0}")]
    Rejected(String),
}

impl HoldError {
    /// Trying again later may succeed.
    pub fn is_transient(&self) -> bool {
        matches!(self, HoldError::Unavailable(_))
    }
}

/// Which holds to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldSide {
    /// Holds this device sent (every state, newest first).
    Sender,
    /// Ready, unexpired holds for this device.
    Receiver,
}

/// Whether a contact is reachable, as far as the server link knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerPresence {
    /// Connected to the relay.
    Online,
    /// Not connected (the event stream is live, so this is current).
    Offline,
    /// Not known right now (no event stream).
    Unknown,
}

/// The body of a held object, read piece by piece.
pub trait HoldBody: Send {
    /// The next piece; `None` at the end of the body. A stalled or broken download is
    /// [`HoldError::Unavailable`].
    fn chunk(&mut self) -> HoldFuture<'_, Option<Bytes>>;
}

/// What the held route needs from the Synk server and the contact list.
///
/// Calls are made on the engine's tasks; each maps to one request of PROTOCOL §7.3
/// (with the link's session handling and retries). Objects are opaque ciphertext.
pub trait HoldService: Send + Sync + fmt::Debug {
    /// Whether `peer` is online.
    fn peer_presence(&self, peer: &DeviceKey) -> PeerPresence;
    /// The newest certificate accepted under the pinned device key of the connected,
    /// unblocked contact `peer`; `None` for anyone else.
    fn peer_cert(&self, peer: &DeviceKey) -> Option<DeviceCert>;
    /// This device's current hold secret.
    fn hold_secret(&self) -> Option<HoldSecret>;
    /// `POST /v1/holds`. Not repeated blindly: a lost answer may leave a hold nothing
    /// refers to, which the manager removes.
    fn create(&self, req: CreateHoldRequest) -> HoldFuture<'_, HoldStatus>;
    /// `GET /v1/holds/{id}`.
    fn status(&self, id: HoldId) -> HoldFuture<'_, HoldStatus>;
    /// `PUT /v1/holds/{id}/header`.
    fn put_header(&self, id: HoldId, body: Bytes) -> HoldFuture<'_, ()>;
    /// `PUT /v1/holds/{id}/chunks/{segment}`.
    fn put_segment(&self, id: HoldId, segment: u64, body: Bytes) -> HoldFuture<'_, ()>;
    /// `POST /v1/holds/{id}/complete`.
    fn complete(&self, id: HoldId) -> HoldFuture<'_, HoldStatus>;
    /// `DELETE /v1/holds/{id}`.
    fn cancel(&self, id: HoldId) -> HoldFuture<'_, ()>;
    /// `GET /v1/holds?role=…`.
    fn list(&self, side: HoldSide) -> HoldFuture<'_, Vec<HoldStatus>>;
    /// `GET /v1/holds/{id}/header`, refusing a body of more than `max` bytes.
    fn get_header(&self, id: HoldId, max: usize) -> HoldFuture<'_, Vec<u8>>;
    /// `GET /v1/holds/{id}/chunks/{segment}` with `Range: bytes=start-(end - 1)` (whole
    /// sealed leaves). The body must be exactly that range.
    fn get_segment(
        &self,
        id: HoldId,
        segment: u64,
        range: Range<u64>,
    ) -> HoldFuture<'_, Box<dyn HoldBody>>;
    /// `POST /v1/holds/{id}/delivered` with this device's signed receipt (CBOR
    /// `HoldReceipt`, [`super::hold_crypto::sign_receipt`]).
    fn delivered(&self, id: HoldId, receipt: ByteBuf) -> HoldFuture<'_, ()>;
}

/// Timing and parallelism of the held route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldTuning {
    /// A send without a connection to its receiver for this long is uploaded to the
    /// hold store even when the receiver is not known to be offline (PROTOCOL §4.4:
    /// "no reconnect within 30 s"). A receiver known to be offline is uploaded to at
    /// once.
    pub offline_grace: Duration,
    /// Segments (4 MiB each) uploaded at the same time when an upload starts; then
    /// adapted by the engine's window (`hold::Window`) between 1 and
    /// `max_upload_concurrency`.
    pub upload_concurrency: usize,
    /// Most segments uploaded at the same time (at most 16).
    pub max_upload_concurrency: usize,
    /// Segments read, checked, and sealed ahead of the uploads, so the next one is
    /// ready when a request ends. Segments in memory (uploading, built, being built)
    /// never exceed 16 (64 MiB of bodies), whatever the window.
    pub upload_prefetch: usize,
    /// Ranged downloads at the same time when a pull from the hold store starts; then
    /// adapted by the engine's window (`hold::Window`) between 1 and
    /// `max_download_concurrency`.
    pub download_concurrency: usize,
    /// Most ranged downloads at the same time (at most 16; each holds one leaf).
    pub max_download_concurrency: usize,
    /// Leaves asked for per ranged download (at most one segment, 16).
    pub download_leaves: usize,
    /// How often holds are re-read from the server while the link stays up (events
    /// carry every change; this only covers a missed one).
    pub resync: Duration,
}

impl Default for HeldTuning {
    fn default() -> Self {
        Self {
            offline_grace: Duration::from_secs(30),
            upload_concurrency: 3,
            max_upload_concurrency: MAX_WINDOW,
            upload_prefetch: 2,
            download_concurrency: 4,
            max_download_concurrency: MAX_WINDOW,
            download_leaves: 16,
            resync: Duration::from_secs(300),
        }
    }
}

/// Upper bound of every [`Window`]: 16 requests (16 × 4 MiB segment bodies on upload).
pub(crate) const MAX_WINDOW: usize = 16;

/// Share of the proportional gain a step up must bring to be kept: going from `n` to
/// `n + 1` requests can at best add `1 / n` to the rate; at least half of that is
/// required (a window of 3 → 4 needs +17 %, 15 → 16 needs +3.3 %).
const WINDOW_GAIN_SHARE: f64 = 0.5;

/// Rounds without a step up after a step down.
const WINDOW_HOLD_ROUNDS: u32 = 2;

/// What happened to the requests of a [`Window`] since the last observation.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Sample {
    /// Requests that succeeded.
    pub completed: usize,
    /// Bytes they moved.
    pub bytes: u64,
    /// Time the observation covers.
    pub elapsed: Duration,
    /// Requests that failed.
    pub errors: usize,
    /// Requests that succeeded but took longer than [`is_slow`] allows.
    pub slow: usize,
}

impl Sample {
    /// Adds another observation to this one.
    pub(crate) fn add(&mut self, other: Sample) {
        self.completed += other.completed;
        self.bytes += other.bytes;
        self.elapsed += other.elapsed;
        self.errors += other.errors;
        self.slow += other.slow;
    }
}

/// True when one request of `bytes` that took `took` is too slow to add more beside
/// it: longer than 5 s plus 1 s per 64 KiB (a 4 MiB segment after 69 s, under about
/// 60 KiB/s for that request).
pub(crate) fn is_slow(bytes: u64, took: Duration) -> bool {
    took > Duration::from_secs(5) + Duration::from_secs(bytes >> 16)
}

/// The number of hold-store requests (segment uploads or ranged downloads) run at the
/// same time, adapted to what the link achieves. A pure state machine: no I/O, no
/// clock; the caller reports [`Sample`]s.
///
/// - A **round** ends once as many requests completed as the window allows.
/// - **Grow:** after a clean round the window grows by one, and keeps growing while
///   each step pays: the round after it is faster than the one before it by at least
///   half of what one more request could add ([`WINDOW_GAIN_SHARE`]).
/// - **Shrink:** a step that did not pay is taken back; a round with a slow
///   request ([`is_slow`]) steps down by one; a failed request halves the window at
///   once. After a step down the window holds for two rounds before it probes again.
/// - Always between `min` and `max` (at most [`MAX_WINDOW`], at least 1).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Window {
    min: usize,
    max: usize,
    limit: usize,
    round: Sample,
    /// Rate (bytes/s) of the round before the latest step up.
    before_step: Option<f64>,
    hold: u32,
}

impl Window {
    /// A window starting at `start`, kept within `min..=max`.
    pub(crate) fn new(start: usize, min: usize, max: usize) -> Self {
        let max = max.clamp(1, MAX_WINDOW);
        let min = min.clamp(1, max);
        Self {
            min,
            max,
            limit: start.clamp(min, max),
            round: Sample::default(),
            before_step: None,
            hold: 0,
        }
    }

    /// Requests allowed at the same time now.
    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    /// Takes in what happened since the last call; returns the new limit.
    pub(crate) fn observe(&mut self, sample: Sample) -> usize {
        if sample.errors > 0 {
            self.limit = (self.limit / 2).max(self.min);
            self.step_down();
            return self.limit;
        }
        self.round.add(sample);
        if self.round.completed < self.limit {
            return self.limit;
        }
        let secs = self.round.elapsed.as_secs_f64().max(0.001);
        let rate = self.round.bytes as f64 / secs;
        if self.round.slow > 0 {
            self.limit = (self.limit - 1).max(self.min);
            self.step_down();
        } else if self.before_step.is_some_and(|before| {
            // The step was from `limit - 1` (any other change clears `before_step`).
            let from = self.limit.saturating_sub(1).max(1) as f64;
            rate < before * (1.0 + WINDOW_GAIN_SHARE / from)
        }) {
            // The last step bought (almost) nothing: the link, not the window, limits.
            self.limit = (self.limit - 1).max(self.min);
            self.step_down();
        } else if self.hold > 0 {
            self.hold -= 1;
            self.before_step = None;
            self.round = Sample::default();
        } else if self.limit < self.max {
            self.limit += 1;
            self.before_step = Some(rate);
            self.round = Sample::default();
        } else {
            self.before_step = None;
            self.round = Sample::default();
        }
        self.limit
    }

    fn step_down(&mut self) {
        self.before_step = None;
        self.hold = WINDOW_HOLD_ROUNDS;
        self.round = Sample::default();
    }
}

/// How a hold of one of this device's sends ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HoldOutcome {
    /// The server reports the file delivered, with the receipt it relays (if any). The
    /// send counts it as delivered only if the receipt verifies as the receiver's
    /// (security review M1).
    Delivered(Option<ByteBuf>),
    /// Unclaimed for 24 h (or the upload was idle that long).
    Expired,
    /// Cancelled, or unknown to the server.
    Gone,
}

/// A verified, opened hold of one file, for the incoming transfer it belongs to.
pub(crate) struct HoldAttach {
    pub file_index: u32,
    pub hold_id: HoldId,
    pub key: ContentKey,
    /// The file as the sealed header states it.
    pub entry: FileEntry,
    /// The file's manifest from the header, already verified against `entry.root`.
    pub manifest: Vec<u8>,
}

impl fmt::Debug for HoldAttach {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HoldAttach(file {})", self.file_index)
    }
}

/// What became of a ready hold this process looked at (receiver).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// Being fetched and checked.
    Busy,
    /// Waiting for the other files of its send.
    Pending,
    /// Given to its transfer.
    Attached,
    /// Not acceptable (signature, sender, content) or not wanted; never looked at again.
    Rejected,
}

/// Headers of a send this device does not know yet, until all its files are there (or
/// the sender offers it on a connection).
struct PendingSend {
    peer: DeviceKey,
    file_count: u32,
    sent_at: i64,
    note: Option<Note>,
    album: Option<AlbumId>,
    files: HashMap<u32, HoldAttach>,
    bytes: usize,
}

/// Manifest bytes kept for sends that are not complete yet; beyond it new headers wait
/// for the next look.
const PENDING_CAP: usize = 32 << 20;

enum Msg {
    Event(Box<ServerEvent>),
    LinkUp,
    Presence(DeviceKey, bool),
}

/// Engine-wide state of the held route.
pub(crate) struct Runtime {
    pub service: Arc<dyn HoldService>,
    pub tuning: HeldTuning,
    tx: mpsc::UnboundedSender<Msg>,
    /// Held from before a hold is created until its id is recorded, and while the
    /// manager looks for holds nothing refers to.
    pub create_lock: tokio::sync::Mutex<()>,
    /// Holds of this device's unfinished sends.
    owned: Mutex<HashSet<HoldId>>,
    seen: Mutex<HashMap<HoldId, Seen>>,
    pending: Mutex<HashMap<TransferId, PendingSend>>,
    /// Incoming transfers that ended (`true`: saved).
    ended: Mutex<HashMap<TransferId, bool>>,
    /// Holds still to delete on the server; the store has the same list.
    deletes: tokio::sync::Mutex<Vec<HoldId>>,
    janitor: Notify,
    syncing: AtomicBool,
    /// One inspection at a time: a hold that arrives as an event and in a list is
    /// looked at once.
    inspect_lock: tokio::sync::Mutex<()>,
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("held route")
    }
}

/// The receiving end of the manager's queue, until [`start`] takes it.
pub(crate) struct Inbox(mpsc::UnboundedReceiver<Msg>);

impl fmt::Debug for Inbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Inbox")
    }
}

impl Runtime {
    pub(crate) fn new(service: Arc<dyn HoldService>, tuning: HeldTuning) -> (Arc<Self>, Inbox) {
        let (tx, rx) = mpsc::unbounded_channel();
        let rt = Arc::new(Self {
            service,
            tuning,
            tx,
            create_lock: tokio::sync::Mutex::new(()),
            owned: Mutex::new(HashSet::new()),
            seen: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            ended: Mutex::new(HashMap::new()),
            deletes: tokio::sync::Mutex::new(Vec::new()),
            janitor: Notify::new(),
            syncing: AtomicBool::new(false),
            inspect_lock: tokio::sync::Mutex::new(()),
        });
        (rt, Inbox(rx))
    }

    pub(crate) fn server_event(&self, event: ServerEvent) {
        let _ = self.tx.send(Msg::Event(Box::new(event)));
    }

    pub(crate) fn link_up(&self) {
        let _ = self.tx.send(Msg::LinkUp);
    }

    pub(crate) fn presence(&self, peer: DeviceKey, online: bool) {
        let _ = self.tx.send(Msg::Presence(peer, online));
    }

    /// A send of this device refers to `id` from now on.
    pub(crate) fn own(&self, id: HoldId) {
        lock(&self.owned).insert(id);
    }

    fn disown(&self, ids: &[HoldId]) {
        let mut owned = lock(&self.owned);
        for id in ids {
            owned.remove(id);
        }
    }

    /// The pending headers of `transfer` from `peer`, for a transfer that now exists.
    pub(crate) fn take_pending(&self, transfer: &TransferId, peer: &DeviceKey) -> Vec<HoldAttach> {
        let mut pending = lock(&self.pending);
        if pending.get(transfer).is_none_or(|p| p.peer != *peer) {
            return Vec::new();
        }
        let files = pending
            .remove(transfer)
            .map(|p| p.files.into_values().collect::<Vec<_>>())
            .unwrap_or_default();
        drop(pending);
        let mut seen = lock(&self.seen);
        for f in &files {
            seen.insert(f.hold_id, Seen::Attached);
        }
        files
    }

    /// The transfer could not take these holds as a source after all (their manifest
    /// could not be stored or was lost): looked at again, and offered to it again, at
    /// the next look at the server's list.
    pub(crate) fn offer_again(&self, ids: &[HoldId]) {
        let mut seen = lock(&self.seen);
        for id in ids {
            if seen.get(id) == Some(&Seen::Attached) {
                seen.remove(id);
            }
        }
    }

    /// The transfer no longer wants these holds as a source (they failed verification
    /// or are gone): never offered to it again by this process.
    pub(crate) fn reject(&self, ids: &[HoldId]) {
        let mut seen = lock(&self.seen);
        for id in ids {
            seen.insert(*id, Seen::Rejected);
        }
    }

    /// How an incoming transfer with this id ended, if it did.
    pub(crate) fn ended(&self, id: &TransferId) -> Option<bool> {
        lock(&self.ended).get(id).copied()
    }
}

/// Loads the durable lists and starts the manager and the janitor.
pub(crate) async fn start(inner: &Arc<Inner>, inbox: Inbox) {
    let Some(rt) = inner.hold.clone() else {
        return;
    };
    // A list that cannot be read is treated as empty; what it held is found again
    // (holds nothing refers to are removed, ended transfers only matter for replays).
    let deletes = inner
        .store_op(|s| s.hold_deletes())
        .await
        .unwrap_or_default();
    *rt.deletes.lock().await = deletes;
    let ended = inner.store_op(|s| s.ended()).await.unwrap_or_default();
    lock(&rt.ended).extend(ended);
    inner.spawn(manager(inner.clone(), rt.clone(), inbox.0));
    inner.spawn(janitor(inner.clone(), rt.clone()));
    rt.janitor.notify_one();
}

/// Records durably that these holds must be deleted on the server, then deletes them
/// as soon as it can be reached. Returns once the list is on disk (best effort: a
/// failed write keeps the list in memory for this process).
pub(crate) async fn queue_deletes(inner: &Inner, ids: Vec<HoldId>) {
    let Some(rt) = inner.hold.as_ref() else {
        return;
    };
    if ids.is_empty() {
        return;
    }
    let mut deletes = rt.deletes.lock().await;
    for id in &ids {
        if !deletes.contains(id) {
            deletes.push(*id);
        }
    }
    let list = deletes.clone();
    let _ = inner.store_op(move |s| s.save_hold_deletes(&list)).await;
    drop(deletes);
    rt.disown(&ids);
    rt.janitor.notify_one();
}

/// Records that an incoming transfer ended, for the replay check.
pub(crate) async fn note_ended(inner: &Inner, id: TransferId, saved: bool) {
    let Some(rt) = inner.hold.as_ref() else {
        return;
    };
    lock(&rt.ended).insert(id, saved);
    lock(&rt.pending).remove(&id);
    let _ = inner.store_op(move |s| s.note_ended(id, saved)).await;
}

/// Deletes queued holds; a hold the server no longer has counts as deleted.
async fn janitor(inner: Arc<Inner>, rt: Arc<Runtime>) {
    let retry = inner.cfg.retry;
    let mut delay = retry.error_min;
    loop {
        rt.janitor.notified().await;
        loop {
            let ids = rt.deletes.lock().await.clone();
            if ids.is_empty() {
                break;
            }
            let mut done = Vec::new();
            let mut unreachable = false;
            for id in ids {
                match rt.service.cancel(id).await {
                    Ok(()) => done.push(id),
                    Err(e) if e.is_transient() => {
                        unreachable = true;
                        break;
                    }
                    // Unknown to the server, not ours, or already ended.
                    Err(_) => done.push(id),
                }
            }
            if !done.is_empty() {
                let mut deletes = rt.deletes.lock().await;
                deletes.retain(|id| !done.contains(id));
                let list = deletes.clone();
                let _ = inner.store_op(move |s| s.save_hold_deletes(&list)).await;
            }
            if !unreachable {
                delay = retry.error_min;
                continue;
            }
            // The server is away: try again after a while or when the link is back.
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = rt.janitor.notified() => {}
            }
            delay = (delay * 2).min(retry.error_max);
        }
    }
}

async fn manager(inner: Arc<Inner>, rt: Arc<Runtime>, mut rx: mpsc::UnboundedReceiver<Msg>) {
    let mut tick = tokio::time::interval(rt.tuning.resync.max(Duration::from_secs(1)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.reset();
    loop {
        tokio::select! {
            msg = rx.recv() => {
                let Some(msg) = msg else { break };
                match msg {
                    Msg::LinkUp => {
                        for t in lock(&inner.outgoing).values() {
                            t.send(OutMsg::LinkUp);
                        }
                        for t in lock(&inner.incoming).values() {
                            t.send(InMsg::LinkUp);
                        }
                        rt.janitor.notify_one();
                        spawn_sync(&inner, &rt);
                    }
                    Msg::Event(event) => match *event {
                        ServerEvent::HoldReady { hold } => {
                            let (inner2, rt2) = (inner.clone(), rt.clone());
                            inner.spawn(async move { inspect(&inner2, &rt2, hold).await });
                        }
                        ServerEvent::HoldDelivered { hold_id, receipt } => {
                            broadcast(&inner, hold_id, HoldOutcome::Delivered(receipt));
                        }
                        ServerEvent::HoldExpired { hold_id } => {
                            broadcast(&inner, hold_id, HoldOutcome::Expired);
                        }
                        _ => {}
                    },
                    Msg::Presence(peer, online) => {
                        for t in inner.outgoing_with(&peer) {
                            t.send(OutMsg::Presence(online));
                        }
                    }
                }
            }
            _ = tick.tick() => spawn_sync(&inner, &rt),
        }
    }
}

/// Tells every send about the end of a hold; the one that owns it acts.
fn broadcast(inner: &Inner, hold_id: HoldId, outcome: HoldOutcome) {
    for t in lock(&inner.outgoing).values() {
        t.send(OutMsg::HoldEnded(hold_id, outcome.clone()));
    }
}

fn spawn_sync(inner: &Arc<Inner>, rt: &Arc<Runtime>) {
    if rt.syncing.swap(true, Ordering::SeqCst) {
        return;
    }
    let (inner2, rt2) = (inner.clone(), rt.clone());
    inner.spawn(async move {
        sync(&inner2, &rt2).await;
        rt2.syncing.store(false, Ordering::SeqCst);
    });
}

/// Re-reads this device's holds (events are not replayed after a reconnect).
async fn sync(inner: &Arc<Inner>, rt: &Arc<Runtime>) {
    if let Ok(holds) = rt.service.list(HoldSide::Receiver).await {
        for hold in holds {
            inspect(inner, rt, hold).await;
        }
    }
    // Sender: outcomes missed while away, and uploads nothing refers to (a hold created
    // just before a kill, whose id was never recorded).
    let _creating = rt.create_lock.lock().await;
    let Ok(holds) = rt.service.list(HoldSide::Sender).await else {
        return;
    };
    let mut orphans = Vec::new();
    for hold in holds {
        match hold.state {
            HoldState::Delivered => broadcast(
                inner,
                hold.hold_id,
                HoldOutcome::Delivered(hold.receipt.clone()),
            ),
            HoldState::Expired => broadcast(inner, hold.hold_id, HoldOutcome::Expired),
            HoldState::Cancelled => broadcast(inner, hold.hold_id, HoldOutcome::Gone),
            HoldState::Uploading => {
                if !lock(&rt.owned).contains(&hold.hold_id) {
                    orphans.push(hold.hold_id);
                }
            }
            HoldState::Ready | HoldState::Unknown => {}
        }
    }
    drop(_creating);
    if !orphans.is_empty() {
        tracing::debug!(count = orphans.len(), "removing holds nothing refers to");
        queue_deletes(inner, orphans).await;
    }
}

/// Checks what a sealed header claims before anything is built on it.
fn validate_header(header: &HeldHeader) -> Option<LeafLayout> {
    if header.file_count == 0
        || header.file_count as usize > MAX_FILES_PER_OFFER
        || header.file_index >= header.file_count
        || header.file.leaf_log2 != LEAF_LOG2_V1
    {
        return None;
    }
    let layout = LeafLayout::new(header.file.size, header.file.leaf_log2).ok()?;
    if header.manifest.len() as u64 != layout.manifest_len() {
        return None;
    }
    if layout.leaf_count() >= 2
        && verify_manifest(&layout, &header.manifest.0, &header.file.root).is_err()
    {
        return None;
    }
    Some(layout)
}

/// Looks at one ready hold for this device (PROTOCOL §7.3 "Header"): fetch, verify the
/// sender, open, validate, and route it to its transfer. Anything that does not check
/// out is dropped silently: a hold is not a transfer until its header is accepted.
async fn inspect(inner: &Arc<Inner>, rt: &Arc<Runtime>, hold: HoldStatus) {
    let me = inner.cfg.identity.device_key();
    if hold.state != HoldState::Ready || hold.receiver_device_key != me {
        return;
    }
    let id = hold.hold_id;
    let _one = rt.inspect_lock.lock().await;
    if lock(&rt.seen).contains_key(&id) {
        return;
    }
    lock(&rt.seen).insert(id, Seen::Busy);
    let verdict = examine(inner, rt, &hold).await;
    let mut seen = lock(&rt.seen);
    // A hold given to a transfer is marked before it is sent, and the transfer may have
    // given it back already (`Runtime::offer_again`): that is not overwritten.
    if seen.get(&id) != Some(&Seen::Busy) {
        return;
    }
    match verdict {
        Some(v) => {
            seen.insert(id, v);
        }
        // Could not be decided now (server away, no hold secret): look again later.
        None => {
            seen.remove(&id);
        }
    }
}

async fn examine(inner: &Arc<Inner>, rt: &Arc<Runtime>, hold: &HoldStatus) -> Option<Seen> {
    let me = inner.cfg.identity.device_key();
    let id = hold.hold_id;
    let sender = hold.sender_device_key;
    let reject = |why: &str| {
        tracing::warn!(reason = why, "held file refused");
        Some(Seen::Rejected)
    };
    // Only connected contacts send; their certificate is the one accepted under the
    // pinned device key.
    let Some(cert) = rt.service.peer_cert(&sender) else {
        return reject("the sender is not a connected contact");
    };
    if cert.device_key != sender || cert.verify_self_signature().is_err() {
        return reject("the sender's certificate does not verify");
    }
    let bytes = match rt
        .service
        .get_header(id, synk_proto::hold::MAX_HEADER_LEN)
        .await
    {
        Ok(b) => b,
        Err(e) if e.is_transient() => return None,
        Err(HoldError::Rejected(_)) => return reject("the header object is unusable"),
        // Expired, delivered, or cancelled meanwhile.
        Err(_) => return Some(Seen::Rejected),
    };
    let secret = rt.service.hold_secret()?;
    let opened = inner
        .blocking(move || {
            let env = hold_crypto::verify_envelope(&bytes, &id, &me, &cert)?;
            let (header, key) = hold_crypto::open_header(&env, &secret, &id, &sender, &me)?;
            Ok::<_, hold_crypto::HoldCryptoError>((validate_header(&header).map(|_| header), key))
        })
        .await;
    let (header, key) = match opened {
        Ok(Ok((Some(header), key))) => (header, key),
        Ok(Ok((None, _))) => return reject("the header's contents are invalid"),
        Ok(Err(e)) => return reject(&e.to_string()),
        Err(_) => return None,
    };
    let transfer = header.transfer_id;
    let attach = HoldAttach {
        file_index: header.file_index,
        hold_id: id,
        key,
        entry: header.file,
        manifest: header.manifest.0,
    };
    // Cancelled here, or one of this device's own sends.
    if inner.tombstone(&transfer).is_some() || inner.outgoing(&transfer).is_some() {
        return Some(Seen::Rejected);
    }
    if let Some(saved) = rt.ended(&transfer) {
        // A send that already ended here (delivered direct, cancelled, failed) or a
        // held copy presented again: nothing is downloaded. If the files were saved,
        // say so, so the server drops its copy and the sender learns of the delivery.
        if saved {
            let identity = &inner.cfg.identity;
            if let Ok(receipt) = hold_crypto::sign_receipt(
                identity.transport_secret(),
                identity.cert(),
                &id,
                &transfer,
                attach.file_index,
                &attach.entry.root,
            ) {
                let service = rt.service.clone();
                inner.spawn(async move {
                    let _ = service.delivered(id, receipt).await;
                });
            }
        }
        return Some(Seen::Rejected);
    }
    // A send this device does not know: it starts once every file's header is here.
    let ready = {
        let mut pending = lock(&rt.pending);
        // Looked up under the lock of the pending headers: a send offered on a
        // connection takes them (`Runtime::take_pending`) after it is registered, so a
        // header is never left waiting for a send that already runs.
        if let Some(t) = inner.incoming(&transfer) {
            drop(pending);
            if t.peer != sender {
                return reject("the send belongs to another contact");
            }
            lock(&rt.seen).insert(id, Seen::Attached);
            t.send(InMsg::Hold(Box::new(attach)));
            return Some(Seen::Attached);
        }
        let total: usize = pending.values().map(|p| p.bytes).sum();
        if total + attach.manifest.len() > PENDING_CAP {
            return None;
        }
        let p = pending.entry(transfer).or_insert_with(|| PendingSend {
            peer: sender,
            file_count: header.file_count,
            sent_at: header.sent_at,
            note: header.note.clone(),
            album: header.album,
            files: HashMap::new(),
            bytes: 0,
        });
        if p.peer != sender
            || p.file_count != header.file_count
            || p.sent_at != header.sent_at
            || p.note != header.note
            || p.album != header.album
        {
            return reject("headers of one send disagree");
        }
        p.bytes += attach.manifest.len();
        p.files.insert(attach.file_index, attach);
        if p.files.len() as u32 == p.file_count {
            pending.remove(&transfer)
        } else {
            None
        }
    };
    let Some(p) = ready else {
        return Some(Seen::Pending);
    };
    let mut attaches: Vec<HoldAttach> = p.files.into_values().collect();
    attaches.sort_by_key(|a| a.file_index);
    let offer = Offer {
        transfer_id: transfer,
        sent_at: p.sent_at,
        files: attaches.iter().map(|a| a.entry.clone()).collect(),
        note: p.note,
        album: p.album,
    };
    let ids: Vec<HoldId> = attaches.iter().map(|a| a.hold_id).collect();
    // Marked before the transfer gets them (it may give one back at once).
    {
        let mut seen = lock(&rt.seen);
        for other in &ids {
            seen.insert(*other, Seen::Attached);
        }
    }
    if receive::on_held(inner, sender, offer, attaches) {
        return Some(Seen::Attached);
    }
    let mut seen = lock(&rt.seen);
    for other in ids {
        seen.insert(other, Seen::Rejected);
    }
    Some(Seen::Rejected)
}

#[cfg(test)]
mod tests {
    use synk_proto::Hash;

    use super::*;

    #[test]
    fn headers_are_validated_before_use() {
        let leaf = 1u64 << LEAF_LOG2_V1;
        let header =
            |size: u64, manifest: Vec<u8>, index: u32, count: u32, leaf_log2: u8| HeldHeader {
                version: 1,
                transfer_id: TransferId([1; 16]),
                file_index: index,
                file_count: count,
                file: FileEntry {
                    name: "a".into(),
                    size,
                    root: Hash([0; 32]),
                    leaf_log2,
                    modified_at: None,
                },
                note: None,
                album: None,
                sent_at: 0,
                manifest: synk_proto::ByteBuf(manifest),
            };
        assert!(validate_header(&header(10, vec![], 0, 1, 18)).is_some());
        assert!(validate_header(&header(0, vec![], 2, 3, 18)).is_some());
        // File position outside the send, no files, too many files.
        assert!(validate_header(&header(10, vec![], 1, 1, 18)).is_none());
        assert!(validate_header(&header(10, vec![], 0, 0, 18)).is_none());
        assert!(validate_header(&header(10, vec![], 0, 10_001, 18)).is_none());
        // Another leaf size, a size beyond the protocol, a manifest of the wrong length,
        // and one that does not hash to the root.
        assert!(validate_header(&header(10, vec![], 0, 1, 12)).is_none());
        assert!(validate_header(&header(u64::MAX, vec![], 0, 1, 18)).is_none());
        assert!(validate_header(&header(10, vec![0; 32], 0, 1, 18)).is_none());
        assert!(validate_header(&header(2 * leaf, vec![0; 32], 0, 1, 18)).is_none());
        assert!(validate_header(&header(2 * leaf, vec![0; 64], 0, 1, 18)).is_none());
    }

    const SEGMENT: u64 = 4 << 20;

    /// One full round of `w` on a link where each request moves a segment and the
    /// whole window together achieves `rate` bytes/s.
    fn round(w: &mut Window, rate: impl Fn(usize) -> u64) -> usize {
        let n = w.limit();
        let bytes = n as u64 * SEGMENT;
        let secs = bytes as f64 / rate(n) as f64;
        w.observe(Sample {
            completed: n,
            bytes,
            elapsed: Duration::from_secs_f64(secs),
            ..Sample::default()
        })
    }

    #[test]
    fn window_starts_where_told_within_its_bounds() {
        assert_eq!(Window::new(3, 1, 16).limit(), 3);
        assert_eq!(Window::new(0, 1, 16).limit(), 1);
        assert_eq!(Window::new(40, 1, 40).limit(), MAX_WINDOW);
        assert_eq!(Window::new(5, 8, 4).limit(), 4);
        // Today's fixed values are the defaults' starting points.
        let t = HeldTuning::default();
        assert_eq!((t.upload_concurrency, t.download_concurrency), (3, 4));
        assert_eq!(
            (t.max_upload_concurrency, t.max_download_concurrency),
            (16, 16)
        );
    }

    #[test]
    fn window_grows_while_the_rate_grows_and_stops_at_max() {
        // Bound by the time per request, not the link: each request 1 MiB/s.
        let mut w = Window::new(3, 1, 16);
        let mut seen = Vec::new();
        for _ in 0..40 {
            seen.push(round(&mut w, |n| n as u64 * (1 << 20)));
        }
        assert_eq!(w.limit(), 16, "{seen:?}");
        assert!(seen.iter().all(|&n| (3..=16).contains(&n)), "{seen:?}");
        // Grew one step at a time.
        assert!(seen.windows(2).all(|p| p[1] <= p[0] + 1), "{seen:?}");
    }

    #[test]
    fn window_settles_where_more_requests_buy_nothing() {
        // The link carries 8 MiB/s whatever the window.
        let mut w = Window::new(3, 1, 16);
        for _ in 0..50 {
            let n = round(&mut w, |_| 8 << 20);
            assert!((3..=4).contains(&n), "{n}");
        }
        // The link gets faster: the window follows.
        for _ in 0..50 {
            round(&mut w, |n| (n as u64 * (2 << 20)).min(24 << 20));
        }
        assert!((12..=13).contains(&w.limit()), "{}", w.limit());
    }

    #[test]
    fn window_halves_on_errors_down_to_min() {
        let mut w = Window::new(12, 1, 16);
        let err = Sample {
            errors: 1,
            ..Sample::default()
        };
        assert_eq!(w.observe(err), 6);
        assert_eq!(w.observe(err), 3);
        assert_eq!(w.observe(err), 1);
        assert_eq!(w.observe(err), 1);
        let mut w = Window::new(8, 2, 16);
        for _ in 0..5 {
            w.observe(err);
        }
        assert_eq!(w.limit(), 2);
    }

    #[test]
    fn window_steps_down_on_slow_requests_and_holds_after() {
        let mut w = Window::new(3, 1, 16);
        // A partial round decides nothing.
        let one = Sample {
            completed: 1,
            bytes: SEGMENT,
            elapsed: Duration::from_secs(1),
            ..Sample::default()
        };
        assert_eq!(w.observe(one), 3);
        assert_eq!(w.observe(one), 3);
        // The round ends with a slow request: one step down.
        assert_eq!(w.observe(Sample { slow: 1, ..one }), 2);
        // Held for two clean rounds, then probing up again.
        let fast = |n: usize| n as u64 * (4 << 20);
        assert_eq!(round(&mut w, fast), 2);
        assert_eq!(round(&mut w, fast), 2);
        assert_eq!(round(&mut w, fast), 3);
        // An error at any point of a round acts at once.
        assert_eq!(w.observe(one), 3);
        assert_eq!(
            w.observe(Sample {
                errors: 1,
                ..Sample::default()
            }),
            1
        );
    }

    #[test]
    fn slow_request_threshold() {
        assert!(!is_slow(SEGMENT, Duration::from_secs(60)));
        assert!(is_slow(SEGMENT, Duration::from_secs(70)));
        assert!(!is_slow(1000, Duration::from_secs(5)));
        assert!(is_slow(1000, Duration::from_secs(6)));
    }

    #[test]
    fn errors_classify() {
        assert!(HoldError::Unavailable("x".into()).is_transient());
        for e in [
            HoldError::QuotaExceeded,
            HoldError::Expired,
            HoldError::Gone,
            HoldError::Forbidden,
            HoldError::Conflict("x".into()),
            HoldError::Rejected("x".into()),
        ] {
            assert!(!e.is_transient(), "{e}");
        }
    }
}
