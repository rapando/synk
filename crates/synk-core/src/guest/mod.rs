//! Guest receive (`docs/PROTOCOL.md` §13, SPEC §4 "Guest receive"): a sender without
//! Synk opens a link in a browser on the same local network and sends files to this
//! device. The server is not involved.
//!
//! - [`GuestReceiver::start`] binds the local listener ([`crate::net::guest_http`]) and
//!   makes the link ([`GuestReceiver::link`]).
//! - A batch the guest offers waits for [`GuestReceiver::allow`] or
//!   [`GuestReceiver::decline`]; the owner's UI learns of it from [`GuestNotice`]s.
//!   Nothing is written before Allow.
//! - Allowed batches are reported on the engine's event stream as an incoming transfer
//!   from [`GUEST_PEER`] with route Direct and the normal states (SPEC §7).
//!
//! Invariants 1, 4, 5 and 6 of the transfer-engine skill hold in the adapted form of
//! SPEC §4: every chunk is authenticated by its cipher tag, the whole file is checked
//! against the BLAKE3 hash the page computed before the partial file is renamed, partial
//! files never carry a finished name, memory is bounded by one chunk per request and one
//! hashing buffer, and a cancel or an expiry removes partial data. Invariants 2 and 3
//! (durable resume state) do not apply: resume works only while the page stays open, and
//! no resume record is written (§13.7).
//!
//! Neither the link token nor the key is ever logged.

mod files;
pub mod seal;
mod service;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ring::rand::{SecureRandom, SystemRandom};
use synk_proto::Hash;
use synk_proto::guest::{
    GuestBatchId, GuestBatchState, GuestFileState, GuestKey, GuestLimits, GuestToken,
};
use synk_proto::identity::DeviceKey;
use synk_proto::ids::TransferId;
use synk_proto::peer::ErrorCode;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::events::{FileSummary, TransferEvent, TransferState};
use crate::net::guest_http::GuestListener;

pub use files::remove_leftovers;

/// The `peer` of a guest transfer's `Added` event: all zeros. A guest has no device key
/// (SPEC §4: "Guest · Not verified", never matched to a contact). The UI shows
/// `is_guest_peer` transfers with that label.
pub const GUEST_PEER: DeviceKey = DeviceKey([0u8; DeviceKey::LEN]);

/// Whether `peer` is [`GUEST_PEER`].
pub fn is_guest_peer(peer: &DeviceKey) -> bool {
    *peer == GUEST_PEER
}

/// Most batches waiting for Allow at once.
pub const MAX_WAITING: usize = 3;
/// Most batch ids one link accepts (each is accepted once, §13.4).
const MAX_BATCHES_PER_LINK: usize = 256;
/// Bad tags on one file before it fails (§13.6).
const MAX_BAD_TAGS: u8 = 3;
/// Failures from one source that lock it out, and for how long, and the span counted.
const LOCKOUT_FAILURES: usize = 10;
const LOCKOUT_SPAN: Duration = Duration::from_secs(60);

/// Time limits of a link. The defaults are the protocol's; tests shorten them.
#[derive(Debug, Clone, Copy)]
pub struct GuestTiming {
    /// How long after the link is shown a new batch may start (15 min).
    pub window: Duration,
    /// How long a batch may wait for Allow (5 min).
    pub waiting_timeout: Duration,
    /// No chunk for this long expires an allowed batch (30 min).
    pub expiry: Duration,
    /// No request from the page for this long reports the batch Paused.
    pub pause_after: Duration,
    /// After the window is over and nothing is active, the listener closes once the last
    /// batch has been quiet this long (so the page can read its final status).
    pub close_grace: Duration,
    /// How often timeouts are checked.
    pub sweep: Duration,
}

impl Default for GuestTiming {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(15 * 60),
            waiting_timeout: Duration::from_secs(5 * 60),
            expiry: Duration::from_secs(30 * 60),
            pause_after: Duration::from_secs(10),
            close_grace: Duration::from_secs(15),
            sweep: Duration::from_secs(1),
        }
    }
}

/// The interface a link is made on: one private IPv4 address and its prefix length.
/// Choosing it (the interface must be Wi-Fi or Ethernet, never VPN, tunnel, bridge,
/// virtual, sharing or peer-to-peer wireless) is the platform layer's job; this type
/// refuses addresses that are not private LAN ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuestInterface {
    /// The address to bind.
    pub addr: Ipv4Addr,
    /// Length of the subnet mask.
    pub prefix_len: u8,
}

impl GuestInterface {
    /// `10/8`, `172.16/12`, `192.168/16` only. Carrier-grade (`100.64/10`), link-local,
    /// loopback and public addresses are refused (loopback is allowed only in test builds
    /// and with the `guest-test-loopback` feature).
    pub fn new(addr: Ipv4Addr, prefix_len: u8) -> Result<Self, GuestError> {
        let loopback_ok = cfg!(any(test, feature = "guest-test-loopback")) && addr.is_loopback();
        if !(addr.is_private() || loopback_ok) || !(1..=32).contains(&prefix_len) {
            return Err(GuestError::NotPrivate);
        }
        Ok(Self { addr, prefix_len })
    }

    /// Whether `ip` is inside this interface's subnet.
    pub fn contains(&self, ip: IpAddr) -> bool {
        let IpAddr::V4(ip) = ip else { return false };
        let mask = u32::MAX
            .checked_shl(32 - u32::from(self.prefix_len))
            .unwrap_or(0);
        u32::from(ip) & mask == u32::from(self.addr) & mask
    }
}

/// Configuration of one link.
#[derive(Debug, Clone)]
pub struct GuestConfig {
    /// The owner's username, shown on the page.
    pub owner: String,
    /// Where the link is made.
    pub interface: GuestInterface,
    /// The Synk folder files are saved into.
    pub dir: PathBuf,
    /// Size limits.
    pub limits: GuestLimits,
    /// Time limits.
    pub timing: GuestTiming,
    /// Chunk size exponent offered to the page in `info`; must be within
    /// `GUEST_CHUNK_LOG2_MIN..=GUEST_CHUNK_LOG2_MAX` (out-of-range values are clamped when
    /// the link starts). Default 22 (4 MiB).
    pub chunk_log2: u8,
    /// Set `com.apple.quarantine` on saved files (macOS; on by default there).
    pub quarantine: bool,
    /// Free bytes in a directory. Replaceable for tests.
    pub free_space: fn(&std::path::Path) -> io::Result<u64>,
}

impl GuestConfig {
    /// Defaults for `owner` saving into `dir`.
    pub fn new(owner: impl Into<String>, interface: GuestInterface, dir: PathBuf) -> Self {
        Self {
            owner: owner.into(),
            interface,
            dir,
            limits: GuestLimits::default(),
            timing: GuestTiming::default(),
            chunk_log2: synk_proto::guest::GUEST_CHUNK_LOG2,
            quarantine: cfg!(target_os = "macos"),
            free_space: crate::files::available_space,
        }
    }
}

/// Why a link could not start or an answer could not be given.
#[derive(Debug, thiserror::Error)]
pub enum GuestError {
    /// The interface address is not a private local-network address.
    #[error("the interface address is not a private local-network address")]
    NotPrivate,
    /// The listener could not bind.
    #[error("cannot listen: {0}")]
    Bind(#[from] io::Error),
    /// No such batch.
    #[error("no such batch")]
    UnknownBatch,
    /// The batch is not waiting for an answer.
    #[error("the batch is not waiting")]
    NotWaiting,
    /// Not enough free space for the batch.
    #[error("not enough free space")]
    StorageFull,
    /// The link has ended.
    #[error("the link has ended")]
    Ended,
}

/// What the owner is asked to allow (all text is cleaned for display: no control or
/// bidirectional characters).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestOffer {
    /// To pass to [`GuestReceiver::allow`] or [`GuestReceiver::decline`].
    pub batch: GuestBatchId,
    /// The guest's own claim of its device, shown as such.
    pub device: String,
    /// The sender's network address.
    pub from: IpAddr,
    /// Cleaned file names with sizes, in order.
    pub files: Vec<FileSummary>,
    /// Total bytes.
    pub total: u64,
}

/// Why a waiting batch is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestEnd {
    /// Nobody answered in time.
    TimedOut,
    /// The guest cancelled it.
    Cancelled,
    /// The link was stopped.
    Stopped,
}

/// What the UI hears about waiting batches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestNotice {
    /// A batch waits for Allow or Decline.
    Waiting(GuestOffer),
    /// A waiting batch is gone without an answer.
    Gone {
        /// The batch.
        batch: GuestBatchId,
        /// Why.
        why: GuestEnd,
    },
}

// ---- shared state ------------------------------------------------------------------

/// One file of an allowed batch.
#[derive(Debug)]
pub(crate) struct FileSlot {
    pub state: GuestFileState,
    /// Chunks accepted: the next expected index.
    pub acked: u64,
    /// Plaintext bytes accepted (counted against the link quota).
    pub received: u64,
    pub total_chunks: u64,
    pub file: Option<tokio::fs::File>,
    pub temp: Option<PathBuf>,
    pub bad_tags: u8,
    pub root: Option<Hash>,
    pub error: Option<ErrorCode>,
}

#[derive(Debug)]
pub(crate) struct BatchInner {
    pub state: GuestBatchState,
    pub last_counter: Option<u64>,
    pub created: Instant,
    pub last_chunk: Instant,
    pub last_seen: Instant,
    pub finished_at: Option<Instant>,
    pub paused: bool,
    /// `Added` was sent: the batch was allowed.
    pub announced: bool,
    /// Every file is saved or failed.
    pub complete: bool,
    pub files: Vec<FileSlot>,
    pub last_progress: Option<Instant>,
    pub taken: HashSet<String>,
}

#[derive(Debug)]
pub(crate) struct Batch {
    pub id: GuestBatchId,
    pub tid: TransferId,
    pub device: String,
    pub peer: IpAddr,
    /// Cleaned names (`names::sanitize`) and declared sizes.
    pub names: Vec<String>,
    pub sizes: Vec<u64>,
    pub total: u64,
    pub inner: AsyncMutex<BatchInner>,
}

#[derive(Debug, Default)]
pub(crate) struct LinkState {
    pub batches: HashMap<GuestBatchId, Arc<Batch>>,
    /// Every batch id accepted on this link, kept for the life of the link (§13.4).
    pub used: HashSet<GuestBatchId>,
    /// Batches reserved or waiting for Allow (at most [`MAX_WAITING`]).
    pub waiting: usize,
}

#[derive(Debug, Default)]
pub(crate) struct Lockout {
    pub fails: Vec<Instant>,
    pub until: Option<Instant>,
}

pub(crate) struct Shared {
    pub cfg: GuestConfig,
    pub token: GuestToken,
    pub key: GuestKey,
    pub started: Instant,
    pub stopped: AtomicBool,
    pub closed: watch::Sender<bool>,
    pub listener: OnceLock<GuestListener>,
    pub link: Mutex<LinkState>,
    pub lockout: Mutex<HashMap<IpAddr, Lockout>>,
    /// Bytes received over the life of the link, less what failed batches gave back.
    pub received: AtomicU64,
    /// Serialises choosing a final name and renaming to it.
    pub rename: AsyncMutex<()>,
    pub events: mpsc::UnboundedSender<TransferEvent>,
    pub notices: mpsc::UnboundedSender<GuestNotice>,
    /// Test hook: the address the access checks see instead of the real peer.
    #[cfg(test)]
    pub pretend_peer: Mutex<Option<IpAddr>>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shared(<redacted>)")
    }
}

impl Shared {
    pub(crate) fn emit(&self, event: TransferEvent) {
        let _ = self.events.send(event);
    }

    pub(crate) fn is_over(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(crate) fn window_left(&self) -> Duration {
        self.cfg
            .timing
            .window
            .saturating_sub(self.started.elapsed())
    }

    fn batches(&self) -> Vec<Arc<Batch>> {
        let link = self.link.lock().unwrap_or_else(|e| e.into_inner());
        link.batches.values().cloned().collect()
    }

    /// Ends the link: nothing is accepted any more, every unfinished batch is ended and
    /// its partial data removed, the listener closes.
    pub(crate) async fn shut_down(&self, why: GuestEnd) {
        self.stopped.store(true, Ordering::Release);
        for batch in self.batches() {
            let mut inner = batch.inner.lock().await;
            self.end_batch(&batch, &mut inner, why).await;
        }
        if let Some(l) = self.listener.get() {
            l.close();
        }
        self.closed.send_replace(true);
    }

    /// Removes the unfinished files of a batch and gives their bytes back to the link
    /// quota; reports the transfer cancelled if it was announced.
    pub(crate) async fn end_batch(&self, batch: &Batch, inner: &mut BatchInner, why: GuestEnd) {
        if matches!(
            inner.state,
            GuestBatchState::Ended | GuestBatchState::Declined
        ) {
            return;
        }
        let was_waiting = inner.state == GuestBatchState::Waiting;
        inner.state = GuestBatchState::Ended;
        for slot in inner.files.iter_mut() {
            if slot.state == GuestFileState::Saved {
                continue;
            }
            self.discard(slot).await;
            if !matches!(slot.state, GuestFileState::Failed) {
                slot.state = GuestFileState::Failed;
            }
        }
        if inner.announced && !inner.complete {
            inner.complete = true;
            let cancelled = TransferState::Cancelled { by_peer: false };
            let state = match why {
                GuestEnd::TimedOut if !was_waiting => TransferState::Expired,
                GuestEnd::Cancelled => TransferState::Cancelled { by_peer: true },
                _ => cancelled,
            };
            self.emit(TransferEvent::State {
                id: batch.tid,
                state,
            });
        }
        if was_waiting {
            self.leave_waiting();
            let _ = self.notices.send(GuestNotice::Gone {
                batch: batch.id,
                why,
            });
        }
    }

    /// Drops a file's partial data and gives its received bytes back.
    pub(crate) async fn discard(&self, slot: &mut FileSlot) {
        slot.file = None;
        if let Some(path) = slot.temp.take() {
            let _ = tokio::fs::remove_file(path).await;
        }
        self.refund(slot.received);
        slot.received = 0;
    }

    pub(crate) fn refund(&self, bytes: u64) {
        let _ = self
            .received
            .try_update(Ordering::AcqRel, Ordering::Acquire, |v| {
                Some(v.saturating_sub(bytes))
            });
    }

    /// Periodic work: timeouts, the paused report, and closing the listener once the
    /// window is over and nothing is active.
    async fn sweep(&self) {
        let timing = self.cfg.timing;
        let mut active = false;
        let mut quiet_since: Option<Instant> = None;
        for batch in self.batches() {
            let mut inner = batch.inner.lock().await;
            let now = Instant::now();
            match inner.state {
                GuestBatchState::Waiting => {
                    if now.duration_since(inner.created) >= timing.waiting_timeout {
                        self.end_batch(&batch, &mut inner, GuestEnd::TimedOut).await;
                    } else {
                        active = true;
                    }
                }
                GuestBatchState::Allowed if !inner.complete => {
                    if now.duration_since(inner.last_chunk) >= timing.expiry {
                        self.end_batch(&batch, &mut inner, GuestEnd::TimedOut).await;
                    } else {
                        active = true;
                        if !inner.paused
                            && now.duration_since(inner.last_seen) >= timing.pause_after
                        {
                            inner.paused = true;
                            self.emit(TransferEvent::State {
                                id: batch.tid,
                                state: TransferState::Paused(crate::events::PauseReason::Offline),
                            });
                        }
                    }
                }
                _ => {
                    let at = inner
                        .finished_at
                        .unwrap_or(inner.last_seen)
                        .max(inner.last_seen);
                    quiet_since = Some(quiet_since.map_or(at, |q| q.max(at)));
                }
            }
        }
        if self.window_left().is_zero()
            && !active
            && quiet_since.is_none_or(|q| q.elapsed() >= timing.close_grace)
        {
            // The window is over and nothing is in flight: the listener goes away.
            self.stopped.store(true, Ordering::Release);
            if let Some(l) = self.listener.get() {
                l.close();
            }
            self.closed.send_replace(true);
        }
    }
}

/// A running guest-receive link. Dropping it stops the link.
#[derive(Debug)]
pub struct GuestReceiver {
    shared: Arc<Shared>,
    addr: SocketAddr,
    closed: watch::Receiver<bool>,
}

impl GuestReceiver {
    /// Binds the listener and makes the link. `events` is the engine's event stream
    /// ([`crate::Engine::event_sender`]); the returned receiver carries the Allow
    /// prompts. Guest partial files left by a previous run are deleted first.
    pub async fn start(
        mut cfg: GuestConfig,
        events: mpsc::UnboundedSender<TransferEvent>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<GuestNotice>), GuestError> {
        cfg.chunk_log2 = cfg.chunk_log2.clamp(
            synk_proto::guest::GUEST_CHUNK_LOG2_MIN,
            synk_proto::guest::GUEST_CHUNK_LOG2_MAX,
        );
        GuestInterface::new(cfg.interface.addr, cfg.interface.prefix_len)?;
        let dir = cfg.dir.clone();
        let _ = tokio::task::spawn_blocking(move || files::remove_leftovers(&dir)).await;
        let rng = SystemRandom::new();
        let mut token = [0u8; GuestToken::LEN];
        let mut key = [0u8; GuestKey::LEN];
        rng.fill(&mut token)
            .and_then(|()| rng.fill(&mut key))
            .map_err(|_| io::Error::other("no randomness"))?;
        let (notices, notice_rx) = mpsc::unbounded_channel();
        let (closed_tx, closed) = watch::channel(false);
        let iface = cfg.interface.addr;
        let sweep = cfg.timing.sweep;
        let shared = Arc::new(Shared {
            cfg,
            token: GuestToken(token),
            key: GuestKey(key),
            started: Instant::now(),
            stopped: AtomicBool::new(false),
            closed: closed_tx,
            listener: OnceLock::new(),
            link: Mutex::new(LinkState::default()),
            lockout: Mutex::new(HashMap::new()),
            received: AtomicU64::new(0),
            rename: AsyncMutex::new(()),
            events,
            notices,
            #[cfg(test)]
            pretend_peer: Mutex::new(None),
        });
        let listener = GuestListener::bind(iface, Arc::new(shared.clone())).await?;
        let addr = listener.local_addr();
        let _ = shared.listener.set(listener);
        let weak = Arc::downgrade(&shared);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(sweep);
            loop {
                tick.tick().await;
                let Some(shared) = weak.upgrade() else { return };
                if shared.is_over() {
                    return;
                }
                shared.sweep().await;
            }
        });
        Ok((
            Self {
                shared,
                addr,
                closed,
            },
            notice_rx,
        ))
    }

    /// `http://<address>:<port>/g/<token>#k=<key>` (§13.2). A secret: show it to the
    /// owner, never log it.
    pub fn link(&self) -> String {
        format!(
            "http://{}/g/{}#k={}",
            self.addr,
            self.shared.token.to_base64(),
            self.shared.key.to_base64()
        )
    }

    /// The address and port the listener is bound to.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Time left in which new batches may start.
    pub fn window_left(&self) -> Duration {
        self.shared.window_left()
    }

    /// Whether the link has ended (stopped, or window over with nothing active).
    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Resolves when the link has ended.
    pub async fn closed(&self) {
        let mut rx = self.closed.clone();
        let _ = rx.wait_for(|c| *c).await;
    }

    /// Batches waiting for an answer.
    pub async fn waiting(&self) -> Vec<GuestOffer> {
        let mut out = Vec::new();
        for batch in self.shared.batches() {
            let inner = batch.inner.lock().await;
            if inner.state == GuestBatchState::Waiting {
                out.push(batch.offer());
            }
        }
        out
    }

    /// Allows a waiting batch: the guest's page may now send. Checks free space again.
    pub async fn allow(&self, batch: GuestBatchId) -> Result<(), GuestError> {
        if self.shared.is_over() {
            return Err(GuestError::Ended);
        }
        let batch = self.find(&batch)?;
        let mut inner = batch.inner.lock().await;
        if inner.state != GuestBatchState::Waiting {
            return Err(GuestError::NotWaiting);
        }
        if !self.shared.has_space(batch.total) {
            return Err(GuestError::StorageFull);
        }
        self.shared.allow_batch(&batch, &mut inner);
        Ok(())
    }

    /// Declines a waiting batch. The guest's page shows Declined; nothing was written.
    pub async fn decline(&self, batch: GuestBatchId) -> Result<(), GuestError> {
        let batch = self.find(&batch)?;
        let mut inner = batch.inner.lock().await;
        if inner.state != GuestBatchState::Waiting {
            return Err(GuestError::NotWaiting);
        }
        inner.state = GuestBatchState::Declined;
        self.shared.leave_waiting();
        Ok(())
    }

    /// Ends the link at once: batches in flight are cancelled, partial data removed.
    pub async fn stop(&self) {
        self.shared.shut_down(GuestEnd::Stopped).await;
    }

    fn find(&self, id: &GuestBatchId) -> Result<Arc<Batch>, GuestError> {
        let link = self.shared.link.lock().unwrap_or_else(|e| e.into_inner());
        link.batches
            .get(id)
            .cloned()
            .ok_or(GuestError::UnknownBatch)
    }
}

impl Drop for GuestReceiver {
    fn drop(&mut self) {
        // Quitting the app ends the link. Partial data is removed by the task when a
        // runtime is still there, and by `remove_leftovers` at the next start otherwise.
        let shared = self.shared.clone();
        shared.stopped.store(true, Ordering::Release);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move { shared.shut_down(GuestEnd::Stopped).await });
        } else if let Some(l) = shared.listener.get() {
            l.close();
        }
    }
}

impl Batch {
    pub(crate) fn offer(&self) -> GuestOffer {
        GuestOffer {
            batch: self.id,
            device: self.device.clone(),
            from: self.peer,
            files: self
                .names
                .iter()
                .zip(&self.sizes)
                .map(|(name, size)| FileSummary {
                    name: name.clone(),
                    size: *size,
                })
                .collect(),
            total: self.total,
        }
    }
}

/// A claimed device label, cleaned for display: no control or bidirectional characters,
/// at most 64 characters.
pub(crate) fn clean_label(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{061C}'
                )
        })
        .take(64)
        .collect();
    cleaned.trim().to_owned()
}
