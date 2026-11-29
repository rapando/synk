//! Incoming transfers (`docs/PROTOCOL.md` §4.4, §5, §6 "Receiver").
//!
//! On an `Offer` the receiver validates everything the peer controls (file count, leaf
//! size, sizes, free space), asks the accept policy, reserves sanitised collision-free
//! names by creating `<name>.synkpart` files, and pulls: first each multi-leaf file's
//! manifest (verified against the root, then stored), then leaves over several lanes
//! with pipelined requests. Every leaf is verified on arrival before it is written at
//! its offset; a bad leaf is requested again up to [`MAX_REREQUESTS`] times. A complete
//! file is re-hashed from disk, moved to its final name (never over an existing file),
//! reported, and `Delivered` is sent.
//!
//! Requests are cut from queues of leaf ranges when a lane asks, so the plan of the
//! adaptive policy (lanes, leaves per request, pipeline depth; engine `policy`) applies
//! to the running pull: lanes are added or retire after their last request, and the
//! next request has the new size. Leaves may arrive zstd-compressed (engine `compress`):
//! a frame that is malformed or decodes to anything but the leaf is treated like a
//! leaf that fails verification.
//!
//! What makes this survive a kill at any point (PROTOCOL §6):
//!
//! - **Reservation.** A leaf is requested only after the window containing it was
//!   written to `state.cbor` as `reserved`.
//! - **Checkpoint.** [`persist`] takes a snapshot of the verified sets, `fdatasync`s
//!   every partial file written since the last checkpoint, writes `state.cbor` with the
//!   snapshot, and only then reports progress (event and `Progress` message).
//! - **Recovery.** [`recover_file`] runs when a stored transfer is loaded and again
//!   before every pull: leaves in `reserved \ verified` are read from the partial file
//!   and kept only if they verify; nothing outside `reserved` is ever read; a missing or
//!   truncated partial file, a missing manifest, and a move to the final name that was
//!   interrupted are each put right.
//!
//! One task per transfer ([`run`]) owns the session handshake (`Accept` or `Resume` →
//! `ResumeAck`), the pull, pauses, and retries. A second small task per transfer (the
//! finisher) checks and saves complete files, also while no connection exists.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use synk_proto::Hash;
use synk_proto::chunking::{CV_LEN, IndexSet, LEAF_LOG2_V1, LeafLayout};
use synk_proto::codec::from_cbor;
use synk_proto::identity::DeviceKey;
use synk_proto::ids::{AlbumId, HoldId, TransferId};
use synk_proto::peer::{
    Accept, Cancel, CancelAck, CancelReason, ControlMessage, Decline, Defer, DeferReason,
    Delivered, Disposition, Encoding, ErrorCode, FileProgress, FrameHeader, FrameKind, LaneRequest,
    LeafRange, LeafRequest, MAX_CVS_PER_MANIFEST_REQUEST, MAX_FILES_PER_OFFER,
    MAX_ITEMS_PER_LEAF_REQUEST, MAX_LEAVES_PER_LEAF_REQUEST, ManifestRequest, Offer, PeerError,
    Progress, Resume, ResumeAck,
};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinSet;

use super::compress::{LeafDecoder, max_wire_len};
use super::hold::{self, HoldAttach};
use super::hold_recv::{self, Source};
use super::policy::{Plan, Policy, Sample};
use super::send::{unix_now, verified_bytes};
use super::session::{self, Session};
use super::{AcceptDecision, Checkpointing, Inner, TransferError, lock};
use crate::events::{Direction, FileSummary, PauseReason, Route, TransferEvent, TransferState};
use crate::files::{self, WriteQuota};
use crate::names::{sanitize, unique_name};
use crate::net::{Conn, PathSample, RecvHalf};
use crate::store::{
    CancelRecord, IncomingFileState, IncomingRecord, IncomingState, ManifestRead, TransferStore,
};
use crate::tree::verify_manifest;
use crate::wire::{MAX_ERROR_PAYLOAD, read_lane_header, write_frame};

/// A leaf (or manifest) that fails verification is requested again at most this often;
/// then the transfer is cancelled with `verification_failed` (PROTOCOL §4.5).
pub(crate) const MAX_REREQUESTS: u32 = 3;

/// `Progress` messages go out at most this often (≤ 2 per second).
const PROGRESS_MESSAGE_GAP: Duration = Duration::from_millis(500);

/// How long the receiver waits for `ResumeAck` before it asks again.
const RESUME_ACK_TIMEOUT: Duration = Duration::from_secs(30);

/// Messages for an incoming transfer's task.
#[derive(Debug)]
pub(crate) enum InMsg {
    UserAccept,
    UserCancel,
    UserPause,
    UserResume,
    PeerCancel(Cancel),
    PeerError(ErrorCode),
    DeliveredAck(Vec<u32>),
    ResumeAck(ResumeAck),
    /// The sender offered this transfer again (new session, or it resumed from a pause).
    Reoffered,
    /// A session with the peer exists (new or replacing an older one).
    SessionUp(Arc<Session>),
    /// This session closed.
    ConnectionLost(Arc<Session>),
    /// A dial attempt failed; another follows.
    Unreachable,
    /// The peer can never be reached as a contact (terminal).
    DialFailed(ErrorCode),
    /// The engine shuts down: checkpoint, then answer.
    Shutdown(oneshot::Sender<()>),
    /// A verified, opened hold of one of this transfer's files is on the server.
    Hold(Box<HoldAttach>),
    /// The server link (re)connected: the hold store can be reached again.
    LinkUp,
    /// The server answered (or refused for good) the confirmation of a saved file's
    /// hold; `None`: it could not be reached.
    HoldConfirmed {
        file: u32,
        hold_id: HoldId,
        accepted: Option<bool>,
    },
    /// The confirmations that were under way are through.
    ConfirmDone,
}

/// Live state of one incoming transfer.
#[derive(Debug)]
pub(crate) struct IncomingTransfer {
    pub id: TransferId,
    pub peer: DeviceKey,
    tx: mpsc::UnboundedSender<InMsg>,
    session: Mutex<Option<Arc<Session>>>,
    /// The task is waiting for a connection to the peer.
    wants: AtomicBool,
}

impl IncomingTransfer {
    pub(crate) fn send(&self, msg: InMsg) {
        let _ = self.tx.send(msg);
    }

    pub(crate) fn is_on(&self, s: &Arc<Session>) -> bool {
        lock(&self.session)
            .as_ref()
            .is_some_and(|x| Arc::ptr_eq(x, s))
    }

    pub(crate) fn wants_session(&self) -> bool {
        self.wants.load(Ordering::SeqCst)
    }
}

/// Checks what the peer controls in an offer; the total size on success.
fn validate(offer: &Offer) -> Result<u64, ErrorCode> {
    if offer.files.is_empty() || offer.files.len() > MAX_FILES_PER_OFFER {
        return Err(ErrorCode::BadMessage);
    }
    let mut total: u64 = 0;
    for f in &offer.files {
        if f.leaf_log2 != LEAF_LOG2_V1 {
            return Err(ErrorCode::Unsupported);
        }
        LeafLayout::new(f.size, f.leaf_log2).map_err(|_| ErrorCode::TooLarge)?;
        total = total.checked_add(f.size).ok_or(ErrorCode::TooLarge)?;
    }
    Ok(total)
}

/// The album tag of an offer from `peer`, or `None` when this device does not honour it
/// (no album layer, or the sender is not a member of an album held here). The tag never
/// changes how the files are received.
fn honoured_tag(inner: &Inner, peer: &DeviceKey, tag: Option<AlbumId>) -> Option<AlbumId> {
    let album = tag?;
    inner
        .cfg
        .albums
        .as_ref()
        .is_some_and(|h| h.accepts_tag(peer, &album))
        .then_some(album)
}

fn added_event(id: TransferId, peer: DeviceKey, offer: &Offer, names: &[String]) -> TransferEvent {
    TransferEvent::Added {
        id,
        direction: Direction::Incoming,
        peer,
        files: offer
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| FileSummary {
                name: names.get(i).cloned().unwrap_or_else(|| sanitize(&f.name)),
                size: f.size,
            })
            .collect(),
        note: offer.note.as_ref().map(|n| n.as_str().to_string()),
        album: offer.album,
    }
}

/// Handles an `Offer` from `s`: a new send, or one this device already knows (offers
/// are repeated after every reconnect and are idempotent).
pub(crate) fn on_offer(inner: &Arc<Inner>, s: &Arc<Session>, mut offer: Offer) {
    let id = offer.transfer_id;
    offer.album = honoured_tag(inner, &s.peer, offer.album);
    let decline = |code| {
        s.send(ControlMessage::Decline(Decline {
            transfer_id: id,
            code,
        }));
    };
    if inner.outgoing(&id).is_some() {
        return decline(ErrorCode::BadMessage);
    }
    if let Some(existing) = inner.incoming(&id) {
        if existing.peer != s.peer {
            decline(ErrorCode::BadMessage);
        } else {
            existing.send(InMsg::Reoffered);
        }
        return;
    }
    if let Some(tomb) = inner.tombstone(&id) {
        // Cancelled here; the sender has not heard yet.
        if tomb.peer == s.peer {
            s.send(Inner::cancel_message(id, &tomb.cancel));
        } else {
            decline(ErrorCode::BadMessage);
        }
        return;
    }
    if inner.hold.as_ref().and_then(|rt| rt.ended(&id)) == Some(true) {
        // Every file of this send was saved here and the hold store took the
        // confirmation in the sender's place (PROTOCOL §4.4 "Held route, receiver"), so
        // this device has forgotten the transfer while the sender may not have heard
        // yet. Nothing is fetched again: the sender is told.
        s.send(ControlMessage::Delivered(Delivered {
            transfer_id: id,
            files: (0..offer.files.len() as u32).collect(),
        }));
        return;
    }
    let total = match validate(&offer) {
        Ok(total) => total,
        Err(code) => return decline(code),
    };
    let mut decision = inner.cfg.accept_policy.decide(&s.peer, &offer);
    if decision == AcceptDecision::Accept {
        let free = files::available_space(&inner.cfg.save_dir).unwrap_or(0);
        if free < total {
            decision = AcceptDecision::Defer(DeferReason::LowStorage);
        }
    }
    if let AcceptDecision::Decline(code) = decision {
        return decline(code);
    }
    let (tx, rx) = mpsc::unbounded_channel();
    let t = Arc::new(IncomingTransfer {
        id,
        peer: s.peer,
        tx,
        session: Mutex::new(None),
        wants: AtomicBool::new(false),
    });
    lock(&inner.incoming).insert(id, t.clone());
    inner.emit(added_event(id, s.peer, &offer, &[]));
    let record = IncomingRecord {
        offer,
        peer: s.peer,
        save_dir: inner.cfg.save_dir.clone(),
        names: Vec::new(),
        deferred: None,
    };
    if let Some(rt) = &inner.hold {
        // Holds of this send that were seen before the send itself was known.
        for attach in rt.take_pending(&id, &s.peer) {
            t.send(InMsg::Hold(Box::new(attach)));
        }
    }
    let mut task = Task::new(inner.clone(), t, rx, record);
    task.bind(s);
    inner.spawn(async move { task.run(Start::Offer(decision)).await });
}

/// A send this device learns of from the hold store alone (the sender is not
/// connected): `offer` was put together from the sealed headers of all its files, each
/// verified against the sender's certificate. It is checked and decided exactly like an
/// offer on a connection; `false` when it is refused. If the sender offered the send on
/// a connection meanwhile, that transfer takes the holds.
pub(crate) fn on_held(
    inner: &Arc<Inner>,
    peer: DeviceKey,
    mut offer: Offer,
    attaches: Vec<HoldAttach>,
) -> bool {
    let id = offer.transfer_id;
    offer.album = honoured_tag(inner, &peer, offer.album);
    if let Some(t) = inner.incoming(&id) {
        if t.peer != peer {
            return false;
        }
        for attach in attaches {
            t.send(InMsg::Hold(Box::new(attach)));
        }
        return true;
    }
    if inner.outgoing(&id).is_some() || inner.tombstone(&id).is_some() {
        return false;
    }
    let Ok(total) = validate(&offer) else {
        return false;
    };
    let mut decision = inner.cfg.accept_policy.decide(&peer, &offer);
    if decision == AcceptDecision::Accept {
        let free = files::available_space(&inner.cfg.save_dir).unwrap_or(0);
        if free < total {
            decision = AcceptDecision::Defer(DeferReason::LowStorage);
        }
    }
    if let AcceptDecision::Decline(_) = decision {
        return false;
    }
    let (tx, rx) = mpsc::unbounded_channel();
    let t = Arc::new(IncomingTransfer {
        id,
        peer,
        tx,
        session: Mutex::new(None),
        wants: AtomicBool::new(false),
    });
    lock(&inner.incoming).insert(id, t.clone());
    inner.emit(added_event(id, peer, &offer, &[]));
    for attach in attaches {
        t.send(InMsg::Hold(Box::new(attach)));
    }
    let record = IncomingRecord {
        offer,
        peer,
        save_dir: inner.cfg.save_dir.clone(),
        names: Vec::new(),
        deferred: None,
    };
    let mut task = Task::new(inner.clone(), t, rx, record);
    inner.spawn(async move { task.run(Start::Held(decision)).await });
    true
}

/// Continues a stored incoming transfer after a restart (PROTOCOL §6 "Recovery").
pub(crate) fn restore(
    inner: &Arc<Inner>,
    id: TransferId,
    record: IncomingRecord,
    state: Option<IncomingState>,
) {
    let n = record.offer.files.len();
    let state = state.filter(|s| s.files.len() == n);
    if let Some(cancel) = state.as_ref().and_then(|s| s.cancel) {
        // Cancelled before the restart; the peer has not confirmed. The partial files
        // may not have been removed yet.
        inner.add_tombstone(id, record.peer, cancel);
        let unsaved: Vec<String> = record
            .names
            .iter()
            .zip(state.iter().flat_map(|s| s.files.iter()))
            .filter(|(_, f)| f.saved.is_none())
            .map(|(name, _)| name.clone())
            .collect();
        let dir = record.save_dir.clone();
        let inner2 = inner.clone();
        inner.spawn(async move {
            let _ = inner2.blocking(move || remove_parts(&dir, &unsaved)).await;
        });
        session::want_session(inner, record.peer);
        return;
    }
    let (tx, rx) = mpsc::unbounded_channel();
    let t = Arc::new(IncomingTransfer {
        id,
        peer: record.peer,
        tx,
        session: Mutex::new(None),
        wants: AtomicBool::new(false),
    });
    lock(&inner.incoming).insert(id, t.clone());
    inner.emit(added_event(id, record.peer, &record.offer, &record.names));
    let mut task = Task::new(inner.clone(), t, rx, record);
    inner.spawn(async move { task.run(Start::Stored(state)).await });
}

/// Removes partial files; missing ones are fine. Best effort.
fn remove_parts(dir: &Path, names: &[String]) {
    for name in names {
        let _ = files::remove_part(dir, name);
    }
    let _ = files::sync_dir(dir);
}

/// How an incoming transfer's task starts.
enum Start {
    /// A new offer and what the policy decided.
    Offer(AcceptDecision),
    /// A send found in the hold store (no connection to its sender) and what the policy
    /// decided.
    Held(AcceptDecision),
    /// A transfer found in the store, with its last state if it has one.
    Stored(Option<IncomingState>),
}

/// How the next bytes can be fetched.
enum Via {
    /// A connection to the sender.
    Session(Arc<Session>),
    /// The hold store.
    Hold,
}

/// How an incoming transfer's task ends.
enum End {
    /// Terminal with partial data removed. With a tombstone, this side cancelled and
    /// the peer must still confirm.
    Stopped {
        state: TransferState,
        tombstone: Option<CancelRecord>,
    },
    /// Every file is saved (or failed) and acknowledged; the final state was emitted.
    Complete,
    /// The offer could not be taken for a reason this side may get over (store or disk
    /// trouble before anything was accepted). Nothing durable exists; the sender was
    /// told with `Error` and offers again. Not an end of the transfer: shown as Paused.
    NotAccepted(TransferState),
    /// The engine is going away; nothing is changed.
    Gone,
}

fn stopped(state: TransferState) -> End {
    End::Stopped {
        state,
        tombstone: None,
    }
}

fn user_cancelled() -> End {
    End::Stopped {
        state: TransferState::Cancelled { by_peer: false },
        tombstone: Some(CancelRecord {
            reason: CancelReason::User,
            code: None,
        }),
    }
}

/// End for an error this side cannot retry: tell the peer if this side found it.
fn failed(e: &TransferError) -> End {
    let code = e.code().unwrap_or(ErrorCode::Internal);
    End::Stopped {
        state: TransferState::Failed(code),
        tombstone: e.is_local().then_some(CancelRecord {
            reason: CancelReason::Failed,
            code: Some(code),
        }),
    }
}

/// What a message means for whatever the task is doing.
enum Flow {
    /// Nothing changed.
    Ignore,
    /// Something the current wait may care about changed (session, pause, an answer).
    Wake,
    /// The transfer ends.
    End(End),
}

/// How a pull ends.
enum PullEnd {
    /// Every file is saved or failed.
    Complete,
    /// Go round the loop again (paused, another session, connection gone).
    Again,
    /// The pull failed; retry or fail according to the error.
    Error(TransferError),
    /// The transfer ends.
    End(End),
}

/// How the resume handshake ends.
enum Handshake {
    /// `ResumeAck` without an error: pull.
    Go,
    /// Go round the loop again (paused, another session, connection gone).
    Again,
    /// The sender cannot continue right now; ask again after a delay.
    Retry,
    /// The transfer ends.
    End(End),
}

/// The task of one incoming transfer.
struct Task {
    inner: Arc<Inner>,
    t: Arc<IncomingTransfer>,
    rx: mpsc::UnboundedReceiver<InMsg>,
    record: IncomingRecord,
    /// The last state emitted.
    shown: Option<TransferState>,
    session: Option<Arc<Session>>,
    /// Paused by the user (durable in the state once the offer is accepted).
    paused: bool,
    /// Set once the offer is accepted.
    sh: Option<Arc<Shared>>,
    /// Files whose `Delivered` the sender acknowledged.
    acked: HashSet<u32>,
    /// The sender's latest answer to `Resume`.
    last_ack: Option<ResumeAck>,
    /// The sender reported a retryable error for this transfer.
    peer_error: Option<ErrorCode>,
    /// Holds this transfer can fetch files from, by file. In memory only: after a
    /// restart the manager finds and opens them again.
    holds: HashMap<u32, Arc<Source>>,
    /// Holds that arrived before the offer was accepted.
    early_holds: Vec<HoldAttach>,
    /// Confirmations of saved files to the hold store are under way.
    confirming: bool,
    /// Ranged downloads at a time from the hold store, kept from one pull to the next
    /// (a pull that failed starts the next one with fewer).
    hold_window: Option<hold::Window>,
}

impl Task {
    fn new(
        inner: Arc<Inner>,
        t: Arc<IncomingTransfer>,
        rx: mpsc::UnboundedReceiver<InMsg>,
        record: IncomingRecord,
    ) -> Self {
        Self {
            inner,
            t,
            rx,
            record,
            shown: None,
            session: None,
            paused: false,
            sh: None,
            acked: HashSet::new(),
            last_ack: None,
            peer_error: None,
            holds: HashMap::new(),
            early_holds: Vec::new(),
            confirming: false,
            hold_window: None,
        }
    }

    fn id(&self) -> TransferId {
        self.t.id
    }

    fn set_state(&mut self, state: TransferState) {
        if self.shown != Some(state) {
            self.shown = Some(state);
            self.inner.emit_state(self.t.id, state);
        }
    }

    /// Binds to `s`; `false` if it closed already.
    fn bind(&mut self, s: &Arc<Session>) -> bool {
        if session::bind(&self.inner, self.t.id, &self.t.session, s) {
            self.session = Some(s.clone());
            true
        } else {
            self.unbind();
            false
        }
    }

    fn unbind(&mut self) {
        self.session = None;
        *lock(&self.t.session) = None;
    }

    fn open_session(&self) -> Option<Arc<Session>> {
        self.session.clone().filter(|s| s.is_open())
    }

    fn is_current(&self, s: &Arc<Session>) -> bool {
        self.session.as_ref().is_some_and(|x| Arc::ptr_eq(x, s)) && s.is_open()
    }

    fn set_wants(&self, wants: bool) {
        self.t.wants.store(wants, Ordering::SeqCst);
    }

    async fn run(&mut self, start: Start) {
        let end = self.drive(start).await;
        self.set_wants(false);
        if matches!(end, End::Gone) {
            return;
        }
        let id = self.t.id;
        // From here on the session answers for this transfer: the tombstone (if this
        // side cancelled) makes it repeat the `Cancel` and refuse a repeated `Offer`,
        // and anything else for the id is acknowledged as "already gone". Both are in
        // place before the transfer leaves the table, so no message falls in between.
        if let End::Stopped {
            tombstone: Some(cancel),
            ..
        } = &end
        {
            self.inner.add_tombstone(id, self.t.peer, *cancel);
        }
        self.inner.remove_incoming(&id);
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                // A session the task never got to use: the cancellation goes out on it.
                InMsg::SessionUp(s) => self.session = Some(s),
                // A `Cancel` that was already queued for this task still gets its answer.
                InMsg::PeerCancel(_) => {
                    if let Some(s) = &self.session {
                        s.send(ControlMessage::CancelAck(CancelAck { transfer_id: id }));
                    }
                }
                _ => {}
            }
        }
        if let Some(sh) = &self.sh {
            // No file may be moved to its final name once the transfer has ended.
            lock(&sh.sched).stopped = true;
            let _ = sh.complete_tx.send(u32::MAX);
            let _batch = sh.finalize_lock.lock().await;
            lock(&sh.handles).clear();
        }
        match end {
            End::Gone => {}
            End::NotAccepted(state) => {
                // Not an end of the transfer (the sender offers it again), so it is
                // not noted as ended; a directory created for the record is garbage.
                self.inner.emit_state(id, state);
                self.inner.forget(id).await;
            }
            End::Complete => {
                let saved = self
                    .sh
                    .as_ref()
                    .is_some_and(|sh| sh.first_failure().is_none());
                hold::note_ended(&self.inner, id, saved).await;
                self.inner.forget(id).await;
            }
            End::Stopped { state, tombstone } => {
                hold::note_ended(&self.inner, id, false).await;
                self.stop(state, tombstone).await;
            }
        }
    }

    /// Ends the transfer without saving more: tombstone (if this side cancelled), then
    /// partial files, then the news (PROTOCOL §4.4 "Cancel").
    async fn stop(&mut self, state: TransferState, tombstone: Option<CancelRecord>) {
        let id = self.t.id;
        let mut kept = false;
        if let Some(cancel) = tombstone {
            let mut st = match &self.sh {
                Some(sh) => lock(&sh.sched).state(),
                None => IncomingState::new(self.record.offer.files.len()),
            };
            st.cancel = Some(cancel);
            // If it cannot be written, the tombstone lives as long as this process and
            // the record is forgotten below, so a restart does not bring the transfer
            // back.
            kept = self
                .inner
                .store_op(move |s| s.save_incoming_state(id, &st))
                .await
                .is_ok();
            let live = self
                .open_session()
                .or_else(|| session::live_session(&self.inner, &self.t.peer));
            match live {
                Some(s) => s.send(Inner::cancel_message(id, &cancel)),
                None => session::want_session(&self.inner, self.t.peer),
            }
        }
        let unsaved = match &self.sh {
            Some(sh) => sh.unsaved_names(),
            None => self.record.names.clone(),
        };
        let dir = self.record.save_dir.clone();
        let _ = self
            .inner
            .blocking(move || remove_parts(&dir, &unsaved))
            .await;
        self.inner.emit_state(id, state);
        if !kept {
            self.inner.forget(id).await;
        }
    }

    async fn drive(&mut self, start: Start) -> End {
        let fresh = match start {
            Start::Offer(decision) | Start::Held(decision) => {
                // A send found in the hold store states what it has when its sender
                // connects (`Resume`); one offered on a connection just accepts.
                let offered = matches!(start, Start::Offer(_));
                if let AcceptDecision::Defer(reason) = decision {
                    self.record.deferred = Some(reason);
                    let (id, record) = (self.id(), self.record.clone());
                    if let Err(e) = self
                        .inner
                        .store_op(move |s| s.save_incoming(id, &record))
                        .await
                    {
                        return self.decline(&TransferError::Store(e));
                    }
                    if let Some(end) = self.wait_deferred(reason).await {
                        return end;
                    }
                }
                if let Some(end) = self.accept().await {
                    return end;
                }
                offered
            }
            Start::Stored(state) => {
                if self.record.accepted() {
                    if let Some(end) = self.reload(state).await {
                        return end;
                    }
                    false
                } else {
                    let reason = self.record.deferred.unwrap_or(DeferReason::Other);
                    if let Some(end) = self.wait_deferred(reason).await {
                        return end;
                    }
                    if let Some(end) = self.accept().await {
                        return end;
                    }
                    true
                }
            }
        };
        self.transfer(fresh).await
    }

    /// Refuses the offer because of a local failure before anything was accepted.
    ///
    /// A failure this side may get over (the store or the disk would not take the record
    /// or the partial files: `internal`, `storage_full`; PROTOCOL §4.5 Pause codes) is
    /// not a refusal. `Decline` would make the sender forget the send for good, so the
    /// sender is told with `Error{transfer_id, code}` instead: it shows Paused and
    /// offers again (after a delay, and on the next session). Nothing is kept here.
    fn decline(&self, e: &TransferError) -> End {
        let code = e.code().unwrap_or(ErrorCode::Internal);
        if code.disposition() == Disposition::Pause {
            if let Some(s) = self.open_session() {
                s.send_error(Some(self.id()), code, "could not accept now");
            }
            return End::NotAccepted(TransferState::Paused(PauseReason::Error(code)));
        }
        if let Some(s) = self.open_session() {
            s.send(ControlMessage::Decline(Decline {
                transfer_id: self.id(),
                code,
            }));
        }
        stopped(TransferState::Failed(code))
    }

    /// Deferred: tell the sender and wait for [`crate::Engine::accept`]. `None` once
    /// the user accepted.
    async fn wait_deferred(&mut self, reason: DeferReason) -> Option<End> {
        let defer = |s: &Arc<Session>, id| {
            s.send(ControlMessage::Defer(Defer {
                transfer_id: id,
                reason,
            }));
        };
        if let Some(s) = self.open_session() {
            defer(&s, self.id());
        }
        self.set_state(TransferState::Paused(PauseReason::Deferred(reason)));
        loop {
            let Some(msg) = self.rx.recv().await else {
                return Some(End::Gone);
            };
            match msg {
                InMsg::UserAccept => return None,
                InMsg::Reoffered | InMsg::SessionUp(_) => {
                    if let Flow::End(end) = self.on_msg(msg).await {
                        return Some(end);
                    }
                    if let Some(s) = self.open_session() {
                        defer(&s, self.id());
                    }
                }
                // Not moving anyway; a pause only matters once accepted.
                InMsg::UserPause => self.paused = true,
                InMsg::UserResume => self.paused = false,
                InMsg::DialFailed(_) => {}
                other => {
                    if let Flow::End(end) = self.on_msg(other).await {
                        return Some(end);
                    }
                }
            }
        }
    }

    /// Accepts the offer: picks names, records them, creates the partial files, writes
    /// the first state. `Accept` is sent by the caller afterwards.
    async fn accept(&mut self) -> Option<End> {
        let inner = self.inner.clone();
        let reserved = {
            let _names = inner.names_lock.lock().await;
            let id = self.id();
            let mut record = self.record.clone();
            record.deferred = None;
            let store = inner.cfg.store.clone();
            inner
                .blocking(move || reserve_names(store.as_ref(), id, &mut record).map(|()| record))
                .await
        };
        match reserved {
            Ok(Ok(record)) => self.record = record,
            Ok(Err(e)) => return Some(self.decline(&e)),
            Err(e) => return Some(self.decline(&TransferError::Io(e))),
        }
        let mut state = IncomingState::new(self.record.offer.files.len());
        state.paused = self.paused;
        match self.share(state) {
            Ok(()) => None,
            Err(e) => Some(self.decline(&e)),
        }
    }

    /// Builds the shared pull state and starts the finisher.
    fn share(&mut self, state: IncomingState) -> Result<(), TransferError> {
        #[cfg(test)]
        let quota = lock(&self.inner.cfg.hooks.disk).clone();
        #[cfg(not(test))]
        let quota = None;
        let (sh, complete_rx) = Shared::new(
            self.id(),
            &self.record,
            state,
            self.inner.cfg.checkpoint,
            quota,
        )?;
        self.inner.spawn(finisher(
            self.inner.clone(),
            self.t.clone(),
            sh.clone(),
            complete_rx,
        ));
        self.sh = Some(sh);
        Ok(())
    }

    /// A stored, accepted transfer: rebuild from the state, verify what the disk holds
    /// (no network), and report it.
    async fn reload(&mut self, state: Option<IncomingState>) -> Option<End> {
        let n = self.record.offer.files.len();
        // No state: accepted, but nothing on disk is trusted.
        let state = state.unwrap_or_else(|| IncomingState::new(n));
        self.paused = state.paused;
        self.set_state(TransferState::Paused(if self.paused {
            PauseReason::User
        } else {
            PauseReason::Offline
        }));
        if let Err(e) = self.share(state) {
            return Some(failed(&e));
        }
        let sh = self.sh.clone()?;
        for (fi, name) in sh.saved_files() {
            self.inner.emit(TransferEvent::FileDone {
                id: self.id(),
                file_index: fi,
                path: Some(sh.dir.join(name)),
            });
        }
        // Failures here are not final: the same steps run again before every pull.
        let recovered = async {
            recover_files(&self.inner, &sh).await?;
            persist(&self.inner, &self.t, &sh, true).await
        };
        if recovered.await.is_ok() {
            sh.queue_complete();
        }
        None
    }

    /// Handles a message the same way wherever the task is waiting.
    async fn on_msg(&mut self, msg: InMsg) -> Flow {
        match msg {
            InMsg::UserCancel => Flow::End(user_cancelled()),
            InMsg::PeerCancel(c) => {
                if let Some(s) = &self.session {
                    s.send(ControlMessage::CancelAck(CancelAck {
                        transfer_id: self.id(),
                    }));
                }
                Flow::End(stopped(match c.reason {
                    CancelReason::User => TransferState::Cancelled { by_peer: true },
                    _ => TransferState::Failed(c.code.unwrap_or(ErrorCode::Cancelled)),
                }))
            }
            InMsg::PeerError(code) => match code.disposition() {
                Disposition::Pause => {
                    self.peer_error = Some(code);
                    Flow::Wake
                }
                Disposition::Fail | Disposition::Block => {
                    Flow::End(stopped(TransferState::Failed(code)))
                }
            },
            InMsg::DeliveredAck(files) => {
                self.acked.extend(files);
                Flow::Wake
            }
            InMsg::ResumeAck(ack) => {
                self.last_ack = Some(ack);
                Flow::Wake
            }
            InMsg::Reoffered => Flow::Wake,
            InMsg::SessionUp(s) => {
                if self.session.as_ref().is_some_and(|x| Arc::ptr_eq(x, &s)) {
                    Flow::Ignore
                } else {
                    self.bind(&s);
                    Flow::Wake
                }
            }
            InMsg::ConnectionLost(s) => {
                if self.session.as_ref().is_some_and(|x| Arc::ptr_eq(x, &s)) {
                    self.unbind();
                    Flow::Wake
                } else {
                    Flow::Ignore
                }
            }
            InMsg::Unreachable => Flow::Ignore,
            InMsg::DialFailed(code) => {
                if self.open_session().is_none() {
                    Flow::End(stopped(TransferState::Failed(code)))
                } else {
                    Flow::Ignore
                }
            }
            InMsg::UserPause => {
                self.set_paused(true).await;
                Flow::Wake
            }
            InMsg::UserResume => {
                self.set_paused(false).await;
                Flow::Wake
            }
            InMsg::UserAccept => Flow::Ignore,
            InMsg::Hold(attach) => {
                self.attach_hold(*attach).await;
                Flow::Wake
            }
            InMsg::LinkUp => Flow::Wake,
            InMsg::HoldConfirmed {
                file,
                hold_id,
                accepted,
            } => {
                self.on_confirmed(file, hold_id, accepted).await;
                Flow::Wake
            }
            InMsg::ConfirmDone => {
                self.confirming = false;
                Flow::Ignore
            }
            InMsg::Shutdown(done) => {
                if let Some(sh) = self.sh.clone() {
                    let _ = persist(&self.inner, &self.t, &sh, true).await;
                }
                let _ = done.send(());
                Flow::Ignore
            }
        }
    }

    /// Records the user's pause or resume durably and tells the sender about a pause.
    async fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        if let Some(sh) = self.sh.clone() {
            {
                let mut s = lock(&sh.sched);
                s.paused = paused;
                s.changed = true;
            }
            // In effect at once; a failed write only means it does not survive a restart.
            let _ = persist(&self.inner, &self.t, &sh, true).await;
        }
        if paused && let Some(s) = self.open_session() {
            s.send_error(Some(self.id()), ErrorCode::Paused, "paused by the receiver");
        }
    }

    /// Paused by the user: nothing moves until `resume`. `None` when resumed.
    async fn wait_paused(&mut self) -> Option<End> {
        self.set_wants(false);
        self.set_state(TransferState::Paused(PauseReason::User));
        while self.paused {
            let msg = self.rx.recv().await;
            let Some(msg) = msg else {
                return Some(End::Gone);
            };
            let asks = matches!(msg, InMsg::Reoffered | InMsg::SessionUp(_));
            if let Flow::End(end) = self.on_msg(msg).await {
                return Some(end);
            }
            if asks && let Some(s) = self.open_session() {
                s.send_error(Some(self.id()), ErrorCode::Paused, "paused by the receiver");
            }
        }
        None
    }

    /// Waits for a way to fetch what is missing: a session with the peer, or a hold of
    /// an unfinished file. A session is preferred; without one the hold store is used
    /// while the peer is still being dialled. `Ok(None)` when every file got saved
    /// while waiting (complete files are saved without a connection) or the user paused.
    async fn wait_route(&mut self, sh: &Arc<Shared>) -> Result<Option<Via>, End> {
        self.set_wants(true);
        if let Some(s) = self.open_session() {
            return Ok(Some(Via::Session(s)));
        }
        if let Some(s) = session::live_session(&self.inner, &self.t.peer)
            && self.bind(&s)
        {
            return Ok(Some(Via::Session(s)));
        }
        session::want_session(&self.inner, self.t.peer);
        if !self.hold_sources(sh).is_empty() {
            return Ok(Some(Via::Hold));
        }
        self.set_state(TransferState::Paused(PauseReason::Offline));
        loop {
            tokio::select! {
                msg = self.rx.recv() => {
                    let Some(msg) = msg else {
                        return Err(End::Gone);
                    };
                    if let Flow::End(end) = self.on_msg(msg).await {
                        return Err(end);
                    }
                    if self.paused {
                        return Ok(None);
                    }
                    if let Some(s) = self.open_session() {
                        return Ok(Some(Via::Session(s)));
                    }
                    if !self.hold_sources(sh).is_empty() {
                        return Ok(Some(Via::Hold));
                    }
                    session::want_session(&self.inner, self.t.peer);
                }
                () = sh.maint.notified() => {
                    if sh.all_done() {
                        return Ok(None);
                    }
                }
            }
        }
    }

    /// The holds unfinished files can be fetched from right now.
    fn hold_sources(&self, sh: &Shared) -> HashMap<u32, Arc<Source>> {
        if self.inner.hold.is_none() || self.holds.is_empty() {
            return HashMap::new();
        }
        let s = lock(&sh.sched);
        self.holds
            .iter()
            .filter(|(fi, _)| {
                let i = **fi as usize;
                s.files
                    .get(i)
                    .is_some_and(|f| !f.settled() && !f.finalizing)
                    && (!sh.files[i].needs_manifest() || sh.files[i].manifest().is_some())
            })
            .map(|(fi, source)| (*fi, source.clone()))
            .collect()
    }

    /// Takes a hold the manager verified and opened for one of this transfer's files:
    /// it must describe exactly the offered file. Its manifest (already checked against
    /// the root) is stored if the file has none yet; the hold is remembered so that its
    /// delivery is confirmed to the server once the file is saved. A hold whose manifest
    /// cannot be stored is no source: the manager offers it again at its next look.
    async fn attach_hold(&mut self, a: HoldAttach) {
        let fi = a.file_index as usize;
        let matches = self.record.offer.files.get(fi).is_some_and(|f| {
            f.root == a.entry.root && f.size == a.entry.size && f.leaf_log2 == a.entry.leaf_log2
        });
        if !matches {
            if let Some(rt) = &self.inner.hold {
                rt.reject(&[a.hold_id]);
            }
            return;
        }
        let Some(sh) = self.sh.clone() else {
            // Not accepted yet (deferred): kept for when it is.
            self.early_holds.push(a);
            return;
        };
        let settled = lock(&sh.sched).files[fi].settled();
        if !settled && sh.files[fi].needs_manifest() && sh.files[fi].manifest().is_none() {
            let (id, index, cvs) = (self.id(), a.file_index, a.manifest);
            let stored = self
                .inner
                .store_op(move |s| {
                    s.save_manifest(id, index, &cvs)?;
                    s.manifest(id, index)
                })
                .await;
            match stored {
                Ok(Some(m)) => *lock(&sh.files[fi].manifest) = Some(m),
                _ => {
                    tracing::warn!("a held file's manifest could not be stored; asking again");
                    self.release_holds(&[a.hold_id]);
                    return;
                }
            }
        }
        {
            let mut s = lock(&sh.sched);
            let f = &mut s.files[fi];
            if f.hold != Some(a.hold_id) {
                f.hold = Some(a.hold_id);
                f.hold_confirmed = false;
                s.changed = true;
            }
        }
        self.holds.insert(
            a.file_index,
            Arc::new(Source {
                hold_id: a.hold_id,
                cipher: a.key.cipher(),
            }),
        );
        #[cfg(test)]
        self.inner
            .cfg
            .hooks
            .holds_attached
            .fetch_add(1, Ordering::SeqCst);
    }

    /// Gives holds this transfer cannot fetch from back to the manager, which offers
    /// them again at its next look at the server's list (each link (re)connect, and
    /// `HeldTuning::resync`), so a ready hold is not lost for this process.
    fn release_holds(&mut self, ids: &[HoldId]) {
        self.holds.retain(|_, h| !ids.contains(&h.hold_id));
        if let Some(rt) = &self.inner.hold {
            rt.offer_again(ids);
        }
    }

    /// The holds of unfinished files that have no manifest to check their leaves
    /// against (recovery dropped a damaged one): released, so their manifests come
    /// again with them.
    fn release_holds_without_manifest(&mut self, sh: &Shared) {
        let ids: Vec<HoldId> = {
            let s = lock(&sh.sched);
            self.holds
                .iter()
                .filter(|(fi, _)| {
                    let i = **fi as usize;
                    s.files
                        .get(i)
                        .is_some_and(|f| !f.settled() && !f.finalizing)
                        && sh.files[i].needs_manifest()
                        && sh.files[i].manifest().is_none()
                })
                .map(|(_, h)| h.hold_id)
                .collect()
        };
        if !ids.is_empty() {
            tracing::warn!(
                count = ids.len(),
                "held files without a manifest; asking again"
            );
            self.release_holds(&ids);
        }
    }

    /// Stops using the hold store for this transfer's unfinished files (what it served
    /// did not verify, or the holds are gone). The transfer waits for its sender.
    fn drop_holds(&mut self, sh: &Shared, distrust: bool) {
        let ids: Vec<HoldId> = self.holds.values().map(|h| h.hold_id).collect();
        self.holds.clear();
        if let Some(rt) = &self.inner.hold {
            rt.reject(&ids);
        }
        let mut s = lock(&sh.sched);
        if distrust {
            // The sender gets a fresh count of attempts per leaf.
            s.attempts.clear();
        }
        for f in s.files.iter_mut() {
            if f.saved.is_none() && f.hold.is_some() {
                f.hold = None;
                f.hold_confirmed = false;
            }
        }
        s.changed = true;
    }

    /// Tells the hold store about saved files it has a copy of (`POST delivered`, which
    /// deletes the copy and tells the sender), in the background; the answers come back
    /// as messages. Repeated until each is answered (PROTOCOL §7.3).
    fn confirm_holds(&mut self, sh: &Shared) {
        let Some(rt) = self.inner.hold.clone() else {
            return;
        };
        if self.confirming {
            return;
        }
        let todo: Vec<(u32, HoldId)> = lock(&sh.sched)
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.saved.is_some() && !f.hold_confirmed)
            .filter_map(|(i, f)| f.hold.map(|h| (i as u32, h)))
            .collect();
        if todo.is_empty() {
            return;
        }
        // Each confirmation carries this device's signed receipt (security review M1):
        // the sender marks the file delivered only on it, never on the server's word.
        let identity = &self.inner.cfg.identity;
        let todo: Vec<(u32, HoldId, Option<synk_proto::ByteBuf>)> = todo
            .into_iter()
            .map(|(file, hold_id)| {
                let receipt = self.record.offer.files.get(file as usize).and_then(|f| {
                    super::hold_crypto::sign_receipt(
                        identity.transport_secret(),
                        identity.cert(),
                        &hold_id,
                        &self.t.id,
                        file,
                        &f.root,
                    )
                    .ok()
                });
                (file, hold_id, receipt)
            })
            .collect();
        self.confirming = true;
        let t = self.t.clone();
        self.inner.spawn(async move {
            for (file, hold_id, receipt) in todo {
                let answer = match receipt {
                    Some(receipt) => rt.service.delivered(hold_id, receipt).await,
                    // Cannot sign: the sender must hear of the delivery directly.
                    None => Err(hold::HoldError::Rejected("no receipt".into())),
                };
                let accepted = match answer {
                    Ok(()) => Some(true),
                    Err(e) if e.is_transient() => None,
                    // Expired, cancelled, or unknown: the server will never take it.
                    Err(_) => Some(false),
                };
                t.send(InMsg::HoldConfirmed {
                    file,
                    hold_id,
                    accepted,
                });
                if accepted.is_none() {
                    break;
                }
            }
            t.send(InMsg::ConfirmDone);
        });
    }

    async fn on_confirmed(&mut self, file: u32, hold_id: HoldId, accepted: Option<bool>) {
        let (Some(sh), Some(accepted)) = (self.sh.clone(), accepted) else {
            return;
        };
        {
            let mut s = lock(&sh.sched);
            let Some(f) = s.files.get_mut(file as usize) else {
                return;
            };
            if f.hold != Some(hold_id) {
                return;
            }
            if accepted {
                f.hold_confirmed = true;
            } else {
                // The sender must hear of the delivery from this device instead.
                f.hold = None;
            }
            s.changed = true;
        }
        if accepted {
            // The server tells the sender (`HoldDelivered`): no `DeliveredAck` needed.
            self.acked.insert(file);
        }
        let _ = persist(&self.inner, &self.t, &sh, false).await;
    }

    /// Waits `delay` before a retry; returns early when something changed that makes
    /// retrying now worthwhile (new session, the sender offered again, pause).
    async fn wait_retry(&mut self, delay: Duration) -> Option<End> {
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = &mut sleep => return None,
                msg = self.rx.recv() => {
                    let Some(msg) = msg else {
                        return Some(End::Gone);
                    };
                    match self.on_msg(msg).await {
                        Flow::End(end) => return Some(end),
                        // An error report from the sender is no reason to hurry;
                        // anything else that changed is.
                        Flow::Wake => match self.peer_error.take() {
                            Some(_) => {}
                            None => return None,
                        },
                        Flow::Ignore => {}
                    }
                }
            }
        }
    }

    /// Paused on a full disk (PROTOCOL §4.5 `storage_full`): nothing is requested
    /// again until the save directory has room for the next reservation window (or for
    /// all that is still missing, if less). A retry into a disk that is still full would
    /// only fetch the requests in flight again and drop them. Free space is checked
    /// after `first`, then with backoff up to `Retry::error_max`, and after anything
    /// that wakes the task; a sender met on a new connection is told again that this
    /// side is paused. `None` when there is room (or the free space cannot be read),
    /// the user paused, or every file got saved meanwhile.
    async fn wait_for_space(&mut self, sh: &Arc<Shared>, first: Duration) -> Option<End> {
        let max = self.inner.cfg.retry.error_max;
        let mut delay = first;
        let mut told = self.open_session();
        loop {
            if let Some(end) = self.wait_retry(delay).await {
                return Some(end);
            }
            if self.paused || sh.all_done() {
                return None;
            }
            let need = sh.space_needed();
            let sh2 = sh.clone();
            let free = self
                .inner
                .blocking(move || sh2.free_space())
                .await
                .ok()
                .and_then(Result::ok);
            if free.is_none_or(|free| free >= need) {
                return None;
            }
            if let Some(s) = self.open_session()
                && !told.as_ref().is_some_and(|t| Arc::ptr_eq(t, &s))
            {
                s.send_error(Some(self.id()), ErrorCode::StorageFull, "receiver paused");
                told = Some(s);
            }
            delay = (delay * 2).min(max);
        }
    }

    /// The accepted transfer: find a route (a connection to the sender, or the hold
    /// store), agree where to continue, pull; repeat after every interruption until
    /// all files are saved.
    async fn transfer(&mut self, mut fresh: bool) -> End {
        let Some(sh) = self.sh.clone() else {
            return stopped(TransferState::Failed(ErrorCode::Internal));
        };
        for attach in std::mem::take(&mut self.early_holds) {
            self.attach_hold(attach).await;
        }
        // After a restart: files confirmed to the hold store need no `DeliveredAck`.
        self.acked.extend(sh.hold_confirmed_files());
        let retry = self.inner.cfg.retry;
        let mut delay = retry.error_min;
        loop {
            if sh.all_done() {
                break;
            }
            if self.paused {
                if let Some(end) = self.wait_paused().await {
                    return end;
                }
                continue;
            }
            self.confirm_holds(&sh);
            let via = match self.wait_route(&sh).await {
                Ok(Some(via)) => via,
                Ok(None) => continue,
                Err(end) => return end,
            };
            let started = Instant::now();
            let from_hold = matches!(via, Via::Hold);
            let pulled = match via {
                Via::Session(s) => {
                    if std::mem::take(&mut fresh) {
                        // The sender has nothing to check yet: no `Resume` round trip.
                        s.send(ControlMessage::Accept(Accept {
                            transfer_id: self.id(),
                        }));
                    } else {
                        match self.resume(&sh, &s).await {
                            Handshake::Go => {}
                            Handshake::Again => continue,
                            Handshake::Retry => {
                                if let Some(end) = self.wait_retry(delay).await {
                                    return end;
                                }
                                delay = (delay * 2).min(retry.error_max);
                                continue;
                            }
                            Handshake::End(end) => return end,
                        }
                    }
                    if sh.all_done() {
                        break;
                    }
                    self.set_state(TransferState::Receiving);
                    // Whatever the sender reported before this handshake is settled by it.
                    self.peer_error = None;
                    self.pull(&sh, &s).await
                }
                Via::Hold => {
                    // A send found in the hold store is known to its sender as offered:
                    // when it connects, this device states what it has.
                    fresh = false;
                    self.inner.emit(TransferEvent::Route {
                        id: self.id(),
                        route: Route::Held,
                    });
                    self.set_state(TransferState::Receiving);
                    self.hold_pull(&sh).await
                }
            };
            match pulled {
                PullEnd::Complete => break,
                PullEnd::Again => {}
                PullEnd::End(end) => return end,
                PullEnd::Error(TransferError::HoldExpired) => {
                    // The server dropped its copy. With the sender connected the rest
                    // comes direct; without it nothing more can come (the sender's side
                    // ends Expired too): a clean stop, partial data removed.
                    if self.open_session().is_none() {
                        return stopped(TransferState::Expired);
                    }
                    self.drop_holds(&sh, false);
                }
                PullEnd::Error(TransferError::HoldGone) => {
                    // Cancelled by the sender (it went direct, or cancelled the send:
                    // then its `Cancel` follows on the next connection).
                    self.drop_holds(&sh, false);
                }
                PullEnd::Error(TransferError::Verification) if from_hold => {
                    // What the server stores does not open or does not match the
                    // signed manifest: it is never written as verified, and the server
                    // is not asked again. The sender still has the file.
                    tracing::warn!("held data failed verification; waiting for the sender");
                    self.drop_holds(&sh, true);
                }
                PullEnd::Error(e) => {
                    let state = e.state();
                    if state.is_terminal() {
                        return failed(&e);
                    }
                    if e.is_local()
                        && let (Some(s), Some(code)) = (self.open_session(), e.code())
                    {
                        // So the sender shows Paused too (PROTOCOL §4.4 "Failures").
                        s.send_error(Some(self.id()), code, "receiver paused");
                    }
                    self.set_state(state);
                    // A pull that ran for a while was not failing straight away.
                    if started.elapsed() > retry.error_max {
                        delay = retry.error_min;
                    }
                    let waited = if e.code() == Some(ErrorCode::StorageFull) {
                        self.wait_for_space(&sh, delay).await
                    } else {
                        self.wait_retry(delay).await
                    };
                    if let Some(end) = waited {
                        return end;
                    }
                    delay = (delay * 2).min(retry.error_max);
                }
            }
        }
        self.saved(&sh).await
    }

    /// One pull from the hold store: recover what the disk holds, then fetch the
    /// missing leaves of every file that has a hold with ranged downloads, open and
    /// verify each leaf, and checkpoint exactly like a pull on a connection (the same
    /// schedule, reservation, and finisher). Ends when those files are saved, when the
    /// sender connects (the rest then comes direct), or when something interrupts.
    async fn hold_pull(&mut self, sh: &Arc<Shared>) -> PullEnd {
        let Some(rt) = self.inner.hold.clone() else {
            return PullEnd::Again;
        };
        let inner = self.inner.clone();
        let t = self.t.clone();
        let setup = async {
            recover_files(&inner, sh).await?;
            persist(&inner, &t, sh, false).await
        };
        let stop =
            |me: &mut Self| (me.paused || me.open_session().is_some()).then_some(PullEnd::Again);
        let ready = match self.set_up(setup, stop).await {
            Ok(r) => r,
            Err(end) => return end,
        };
        if let Err(e) = ready {
            return PullEnd::Error(e);
        }
        self.release_holds_without_manifest(sh);
        let sources = self.hold_sources(sh);
        if sources.is_empty() {
            // Recovery found the files complete, or dropped their manifests (those
            // holds were given back above).
            sh.queue_complete();
            if !sh.busy() && !sh.all_done() {
                // Nothing the hold store can add: wait for the sender.
                self.holds.clear();
            }
            return PullEnd::Again;
        }
        // Lanes adapt to what the downloads achieve (`hold::Window`), between 1 and
        // `max_download_concurrency`; each lane holds one leaf in memory.
        let tuning = rt.tuning;
        let mut window = self.hold_window.take().unwrap_or_else(|| {
            hold::Window::new(
                tuning.download_concurrency,
                1,
                tuning.max_download_concurrency,
            )
        });
        let mut plan = Plan {
            lanes: window.limit(),
            leaves_per_request: tuning.download_leaves.clamp(1, 16) as u64,
            depth: 1,
        };
        let only: HashSet<u32> = sources.keys().copied().collect();
        sh.start_pull(plan, Some(&only));
        let sources = Arc::new(sources);
        let stats = Arc::new(Mutex::new(hold::Sample::default()));
        let mut measured = Instant::now();
        let mut workers = JoinSet::new();
        let mut running: HashSet<usize> = HashSet::new();
        let mut ticker = tokio::time::interval(sh.cfg.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.reset();
        let end = loop {
            for i in 0..sh.lanes_wanted() {
                if running.insert(i) {
                    workers.spawn(hold_recv::worker(
                        inner.clone(),
                        rt.clone(),
                        sh.clone(),
                        sources.clone(),
                        i,
                        stats.clone(),
                    ));
                }
            }
            if sh.all_done() {
                break PullEnd::Complete;
            }
            if let Some(e) = sh.take_error() {
                break PullEnd::Error(e);
            }
            if workers.is_empty() && !sh.busy() {
                // The files with a hold are through; the others need the sender.
                break PullEnd::Again;
            }
            self.confirm_holds(sh);
            tokio::select! {
                Some(joined) = workers.join_next(), if !workers.is_empty() => match joined {
                    Ok(Ok(i)) => {
                        running.remove(&i);
                    }
                    Ok(Err(e)) => break PullEnd::Error(e),
                    Err(e) => break PullEnd::Error(join_error(e)),
                },
                _ = ticker.tick() => {
                    let now = Instant::now();
                    let mut sample = std::mem::take(&mut *lock(&stats));
                    sample.elapsed = now.saturating_duration_since(measured);
                    measured = now;
                    let lanes = window.observe(sample);
                    if lanes != plan.lanes {
                        plan.lanes = lanes;
                        sh.set_plan(plan);
                    }
                    if let Err(e) = persist(&inner, &t, sh, false).await {
                        break PullEnd::Error(e);
                    }
                }
                () = sh.maint.notified() => {
                    if sh.wants_persist()
                        && let Err(e) = persist(&inner, &t, sh, false).await
                    {
                        break PullEnd::Error(e);
                    }
                }
                msg = self.rx.recv() => {
                    let Some(msg) = msg else {
                        break PullEnd::End(End::Gone);
                    };
                    match self.on_msg(msg).await {
                        Flow::End(end) => break PullEnd::End(end),
                        Flow::Wake => {
                            // The sender is here: the rest comes direct.
                            if self.paused || self.open_session().is_some() {
                                break PullEnd::Again;
                            }
                        }
                        Flow::Ignore => {}
                    }
                }
            }
        };
        workers.shutdown().await;
        sh.end_pull();
        if matches!(end, PullEnd::Error(_)) {
            window.observe(hold::Sample {
                errors: 1,
                ..hold::Sample::default()
            });
        }
        self.hold_window = Some(window);
        let last = persist(&inner, &t, sh, true).await;
        match (end, last) {
            (PullEnd::Complete, Err(e)) => PullEnd::Error(e),
            (end, _) => end,
        }
    }

    /// Runs `setup` (what a pull does before its first request) while handling messages;
    /// `Err` when a message stops the pull: one that ends the transfer, or one after
    /// which `stop` says so.
    ///
    /// A message taken from the queue is always handled to the end, and `setup` keeps
    /// running meanwhile (both may wait for the same checkpoint). Before, the setup
    /// finishing first dropped a handler halfway: a hold whose manifest was still being
    /// stored was never attached, and the transfer waited for its sender with the file
    /// on the server.
    async fn set_up<T>(
        &mut self,
        setup: impl Future<Output = T>,
        stop: impl Fn(&mut Self) -> Option<PullEnd>,
    ) -> Result<T, PullEnd> {
        tokio::pin!(setup);
        loop {
            let msg = tokio::select! {
                r = &mut setup => return Ok(r),
                msg = self.rx.recv() => msg,
            };
            let Some(msg) = msg else {
                return Err(PullEnd::End(End::Gone));
            };
            let mut done = None;
            let flow = {
                let handled = self.on_msg(msg);
                tokio::pin!(handled);
                loop {
                    tokio::select! {
                        flow = &mut handled => break flow,
                        r = &mut setup, if done.is_none() => done = Some(r),
                    }
                }
            };
            match flow {
                Flow::End(end) => return Err(PullEnd::End(end)),
                Flow::Wake => {
                    if let Some(end) = stop(self) {
                        return Err(end);
                    }
                }
                Flow::Ignore => {}
            }
            if let Some(r) = done {
                return Ok(r);
            }
        }
    }

    /// The resume handshake: make the verified sets durable, state them, wait for the
    /// sender's answer.
    async fn resume(&mut self, sh: &Arc<Shared>, s: &Arc<Session>) -> Handshake {
        if let Err(e) = persist(&self.inner, &self.t, sh, false).await {
            let state = e.state();
            if state.is_terminal() {
                return Handshake::End(failed(&e));
            }
            self.set_state(state);
            return Handshake::Retry;
        }
        if sh.all_done() {
            return Handshake::Go;
        }
        self.last_ack = None;
        self.peer_error = None;
        let files = sh.resume_files().await;
        s.send(ControlMessage::Resume(Resume {
            transfer_id: self.id(),
            files,
        }));
        let deadline = tokio::time::sleep(RESUME_ACK_TIMEOUT);
        tokio::pin!(deadline);
        let ack = loop {
            tokio::select! {
                () = &mut deadline => return Handshake::Retry,
                msg = self.rx.recv() => {
                    let Some(msg) = msg else {
                        return Handshake::End(End::Gone);
                    };
                    if let Flow::End(end) = self.on_msg(msg).await {
                        return Handshake::End(end);
                    }
                    if self.paused || !self.is_current(s) {
                        return Handshake::Again;
                    }
                    if let Some(ack) = self.last_ack.take() {
                        break ack;
                    }
                }
            }
        };
        if ack.error.is_some() && sh.all_done() {
            // The last file was saved (and `Delivered` sent) while this question was
            // on its way, so the sender may already have forgotten the transfer.
            // Nothing is left to resume; the delivery is confirmed the usual way.
            return Handshake::Go;
        }
        match ack.error {
            None => {
                if !ack.unavailable.is_empty()
                    && let Err(e) = self.fail_files(sh, &ack.unavailable).await
                {
                    self.set_state(e.state());
                    return Handshake::Retry;
                }
                // Files saved while the sender could not hear of it.
                let unacked: Vec<u32> = sh
                    .saved_files()
                    .into_iter()
                    .map(|(fi, _)| fi)
                    .filter(|fi| !self.acked.contains(fi))
                    .collect();
                if !unacked.is_empty() {
                    s.send(ControlMessage::Delivered(Delivered {
                        transfer_id: self.id(),
                        files: unacked,
                    }));
                }
                Handshake::Go
            }
            Some(ErrorCode::Cancelled) => {
                Handshake::End(stopped(TransferState::Cancelled { by_peer: true }))
            }
            Some(code) => match code.disposition() {
                Disposition::Pause => {
                    self.set_state(TransferState::Paused(PauseReason::Error(code)));
                    Handshake::Retry
                }
                Disposition::Fail | Disposition::Block => {
                    Handshake::End(stopped(TransferState::Failed(code)))
                }
            },
        }
    }

    /// The sender can no longer provide these files: drop their partial data, keep the
    /// rest of the transfer going.
    async fn fail_files(&mut self, sh: &Arc<Shared>, indices: &[u32]) -> Result<(), TransferError> {
        let code = ErrorCode::SourceChanged;
        let mut names = Vec::new();
        let mut newly = Vec::new();
        {
            let mut s = lock(&sh.sched);
            for &fi in indices {
                let Some(f) = s.files.get_mut(fi as usize) else {
                    continue;
                };
                if f.saved.is_none() && f.failed.is_none() && !f.finalizing {
                    f.failed = Some(code);
                    newly.push(fi);
                    names.push(sh.files[fi as usize].name.clone());
                }
            }
            if !newly.is_empty() {
                s.changed = true;
            }
        }
        if newly.is_empty() {
            return Ok(());
        }
        for &fi in &newly {
            lock(&sh.handles).remove(&fi);
        }
        persist(&self.inner, &self.t, sh, true).await?;
        let dir = sh.dir.clone();
        let _ = self
            .inner
            .blocking(move || remove_parts(&dir, &names))
            .await;
        for fi in newly {
            self.inner.emit(TransferEvent::FileFailed {
                id: self.id(),
                file_index: fi,
                code,
            });
        }
        Ok(())
    }

    /// After a message during a pull: does the pull have to stop?
    fn interrupted(&mut self, s: &Arc<Session>) -> Option<PullEnd> {
        if self.paused || !self.is_current(s) {
            return Some(PullEnd::Again);
        }
        self.peer_error
            .take()
            .map(|code| PullEnd::Error(TransferError::Peer(code)))
    }

    /// One pull on one session: recover what the disk holds, fetch missing manifests,
    /// then request leaves until every file is saved or something interrupts.
    async fn pull(&mut self, sh: &Arc<Shared>, s: &Arc<Session>) -> PullEnd {
        let inner = self.inner.clone();
        let t = self.t.clone();
        let tuning = inner.cfg.tuning;
        // Every pull (a new connection, maybe another network) starts the policy anew.
        let mut policy = tuning
            .adaptive
            .then(|| Policy::new(tuning.max_in_flight_leaves));
        let plan = match &policy {
            Some(p) => p.plan(),
            None => Plan {
                lanes: tuning.lanes,
                leaves_per_request: tuning.leaves_per_request,
                depth: tuning.pipeline_depth,
            }
            .bounded(tuning.max_in_flight_leaves),
        };
        let setup = async {
            recover_files(&inner, sh).await?;
            fetch_manifests(&inner, sh, s.conn(), plan.depth.max(2)).await?;
            persist(&inner, &t, sh, false).await
        };
        let ready = match self.set_up(setup, |me| me.interrupted(s)).await {
            Ok(r) => r,
            Err(end) => return end,
        };
        if let Err(e) = ready {
            return PullEnd::Error(e);
        }
        sh.start_pull(plan, None);
        #[cfg(test)]
        lock(&inner.cfg.hooks.plans).push(plan);
        // Lanes by index: lane `i` runs while `i` < the plan's lane count.
        let mut lanes = JoinSet::new();
        let mut running: HashSet<usize> = HashSet::new();
        let mut ticker = tokio::time::interval(sh.cfg.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.reset();
        let mut adapt = tokio::time::interval(tuning.adapt_interval);
        adapt.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        adapt.reset();
        let mut meter = Meter::new(sh);
        let end = loop {
            // As many lanes as the plan has and there are leaves to ask for (also for
            // leaves the whole-file check sends back after the lanes ended).
            for i in 0..sh.lanes_wanted() {
                if running.insert(i) {
                    lanes.spawn(lane(inner.clone(), sh.clone(), s.conn().clone(), i));
                }
            }
            if sh.all_done() {
                break PullEnd::Complete;
            }
            if let Some(e) = sh.take_error() {
                break PullEnd::Error(e);
            }
            if lanes.is_empty() && sh.stalled() {
                // Cannot happen while the schedule is consistent; start the pull again
                // rather than wait for ever.
                let stalled = std::io::Error::other("pull ended with leaves missing");
                break PullEnd::Error(TransferError::Io(stalled));
            }
            tokio::select! {
                Some(joined) = lanes.join_next(), if !lanes.is_empty() => match joined {
                    Ok(Ok(i)) => {
                        running.remove(&i);
                    }
                    Ok(Err(e)) => break PullEnd::Error(e),
                    Err(e) => break PullEnd::Error(join_error(e)),
                },
                _ = ticker.tick() => {
                    if let Err(e) = persist(&inner, &t, sh, false).await {
                        break PullEnd::Error(e);
                    }
                }
                _ = adapt.tick(), if policy.is_some() => {
                    let sample = meter.sample(sh, s.conn());
                    if let Some(plan) = policy.as_mut().and_then(|p| p.observe(&sample)) {
                        sh.set_plan(plan);
                        #[cfg(test)]
                        lock(&inner.cfg.hooks.plans).push(plan);
                    }
                }
                () = sh.maint.notified() => {
                    if sh.wants_persist()
                        && let Err(e) = persist(&inner, &t, sh, false).await
                    {
                        break PullEnd::Error(e);
                    }
                }
                msg = self.rx.recv() => {
                    let Some(msg) = msg else {
                        break PullEnd::End(End::Gone);
                    };
                    match self.on_msg(msg).await {
                        Flow::End(end) => break PullEnd::End(end),
                        Flow::Wake => {
                            if let Some(end) = self.interrupted(s) {
                                break end;
                            }
                        }
                        Flow::Ignore => {}
                    }
                }
            }
        };
        // Lanes are gone before anything else looks at the schedule again.
        lanes.shutdown().await;
        sh.end_pull();
        // Checkpoint on every way out, so a reconnect states everything received and
        // a pause or shutdown loses nothing.
        let last = persist(&inner, &t, sh, true).await;
        match (end, last) {
            (PullEnd::Complete, Err(e)) => PullEnd::Error(e),
            (end, _) => end,
        }
    }

    /// Every file is saved or failed: report, then keep telling the sender until it
    /// acknowledges (PROTOCOL §4.4 "Delivery"), for at most
    /// `EngineConfig::delivered_ack_wait` from when the last file settled (PROTOCOL §6
    /// "Receiver"): the files are saved, only the state that waits for the sender is
    /// dropped then.
    async fn saved(&mut self, sh: &Arc<Shared>) -> End {
        let settled_at = {
            let mut s = lock(&sh.sched);
            match s.settled_at {
                Some(at) => at,
                None => {
                    let now = unix_now();
                    s.settled_at = Some(now);
                    s.changed = true;
                    now
                }
            }
        };
        let _ = persist(&self.inner, &self.t, sh, true).await;
        let waited = u64::try_from(unix_now().saturating_sub(settled_at)).unwrap_or(0);
        let deadline = tokio::time::Instant::now()
            + self
                .inner
                .cfg
                .delivered_ack_wait
                .saturating_sub(Duration::from_secs(waited));
        self.set_state(match sh.first_failure() {
            Some(code) => TransferState::Failed(code),
            None => TransferState::Saved,
        });
        let saved: Vec<u32> = sh.saved_files().into_iter().map(|(fi, _)| fi).collect();
        // The session the outstanding files were last announced on.
        let mut told: Option<Arc<Session>> = None;
        loop {
            // Files the hold store has a copy of are confirmed there; its answer stands
            // for the sender's acknowledgement.
            self.confirm_holds(sh);
            let unacked: Vec<u32> = saved
                .iter()
                .copied()
                .filter(|fi| !self.acked.contains(fi))
                .collect();
            if unacked.is_empty() {
                return End::Complete;
            }
            self.set_wants(true);
            match self.open_session() {
                Some(s) => {
                    if !told.as_ref().is_some_and(|x| Arc::ptr_eq(x, &s)) {
                        s.send(ControlMessage::Delivered(Delivered {
                            transfer_id: self.id(),
                            files: unacked,
                        }));
                        told = Some(s);
                    }
                }
                None => match session::live_session(&self.inner, &self.t.peer) {
                    Some(s) => {
                        self.bind(&s);
                        continue;
                    }
                    None => session::want_session(&self.inner, self.t.peer),
                },
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                // The sender never came back for its acknowledgement.
                tracing::info!("no delivery acknowledgement in time; dropping resume state");
                return End::Complete;
            }
            // The control stream is reliable, so an answer is only lost with its
            // connection; asking again now and then covers what that leaves open.
            let again = self.inner.cfg.retry.error_max.min(deadline - now);
            let msg = match tokio::time::timeout(again, self.rx.recv()).await {
                Ok(Some(msg)) => msg,
                Ok(None) => return End::Gone,
                Err(_) => {
                    told = None;
                    continue;
                }
            };
            match msg {
                // Saved files are the user's; there is nothing left to cancel or pause.
                InMsg::UserCancel | InMsg::UserPause | InMsg::UserResume => {}
                InMsg::PeerCancel(_) => {
                    if let Some(s) = &self.session {
                        s.send(ControlMessage::CancelAck(CancelAck {
                            transfer_id: self.id(),
                        }));
                    }
                    return End::Complete;
                }
                // The sender no longer knows the transfer, or can never be reached.
                InMsg::PeerError(code) if code.disposition() != Disposition::Pause => {
                    return End::Complete;
                }
                InMsg::DialFailed(_) => return End::Complete,
                InMsg::Reoffered => told = None,
                other => {
                    let _ = self.on_msg(other).await;
                }
            }
        }
    }
}

/// Picks a free name per file, records the names, and creates the partial files
/// (blocking; the caller holds the engine's names lock).
///
/// The names are written to the record before the files are created, so after a kill
/// in between a partial file under a recorded name is known to be this transfer's.
fn reserve_names(
    store: &dyn TransferStore,
    id: TransferId,
    record: &mut IncomingRecord,
) -> Result<(), TransferError> {
    let dir = record.save_dir.clone();
    // Names another writer took between the look and the creation.
    let mut refused: HashSet<String> = HashSet::new();
    for _ in 0..100 {
        let mut taken = refused.clone();
        let mut names = Vec::with_capacity(record.offer.files.len());
        for f in &record.offer.files {
            let name = unique_name(&dir, &sanitize(&f.name), &taken);
            taken.insert(name.to_lowercase());
            names.push(name);
        }
        record.names = names.clone();
        store.save_incoming(id, record)?;
        let mut created = Vec::new();
        let mut clash = None;
        for (name, f) in names.iter().zip(&record.offer.files) {
            match files::create_part(&dir, name, f.size) {
                Ok(()) => created.push(name.clone()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    clash = Some(name.to_lowercase());
                    break;
                }
                Err(e) => {
                    remove_parts(&dir, &created);
                    return Err(TransferError::Io(e));
                }
            }
        }
        match clash {
            None => {
                let state = IncomingState::new(names.len());
                let recorded = files::sync_dir(&dir)
                    .map_err(TransferError::Io)
                    .and_then(|()| Ok(store.save_incoming_state(id, &state)?));
                if recorded.is_err() {
                    remove_parts(&dir, &created);
                }
                return recorded;
            }
            Some(name) => {
                remove_parts(&dir, &created);
                refused.insert(name);
            }
        }
    }
    Err(TransferError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free file name",
    )))
}

/// Indices in both `a` and `b` (each sorted and disjoint).
fn overlap(a: &[Range<u64>], b: &[Range<u64>]) -> IndexSet {
    let mut out = IndexSet::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let start = a[i].start.max(b[j].start);
        let end = a[i].end.min(b[j].end);
        if start < end {
            out.insert_range(start..end);
        }
        if a[i].end <= b[j].end {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

fn union(a: &IndexSet, b: &IndexSet) -> IndexSet {
    let mut out = a.clone();
    for r in b.ranges() {
        out.insert_range(r.clone());
    }
    out
}

/// One file being pulled.
#[derive(Debug)]
pub(super) struct PullFile {
    name: String,
    pub(super) layout: LeafLayout,
    root: Hash,
    /// Stored manifest, verified against the root (files of at least two leaves).
    manifest: Mutex<Option<Arc<dyn ManifestRead>>>,
}

impl PullFile {
    fn needs_manifest(&self) -> bool {
        self.layout.leaf_count() >= 2
    }

    fn manifest(&self) -> Option<Arc<dyn ManifestRead>> {
        lock(&self.manifest).clone()
    }
}

/// What a lane should do next.
pub(super) enum Next {
    Batch(Vec<LeafRange>),
    Wait,
    Done,
    /// The plan has fewer lanes now: finish what is in flight, then end.
    Retire,
}

/// Leaf ranges waiting to be requested, and how many leaves they hold.
#[derive(Debug, Default)]
struct LeafQueue {
    ranges: VecDeque<LeafRange>,
    leaves: u64,
}

impl LeafQueue {
    fn from_ranges(ranges: impl IntoIterator<Item = (u32, Range<u64>)>) -> Self {
        let mut q = Self::default();
        for (file_index, r) in ranges {
            q.push_back(LeafRange {
                file_index,
                start: r.start,
                end: r.end,
            });
        }
        q
    }

    fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    fn push_back(&mut self, r: LeafRange) {
        if r.start < r.end {
            self.leaves += r.end - r.start;
            self.ranges.push_back(r);
        }
    }

    fn push_front(&mut self, r: LeafRange) {
        if r.start < r.end {
            self.leaves += r.end - r.start;
            self.ranges.push_front(r);
        }
    }

    fn clear(&mut self) {
        self.ranges.clear();
        self.leaves = 0;
    }

    /// Cuts the next request from the front: whole leaves worth at most `budget` bytes
    /// (one leaf at least), at most [`MAX_LEAVES_PER_LEAF_REQUEST`] leaves and
    /// [`MAX_ITEMS_PER_LEAF_REQUEST`] items. Items may span files, so many small files
    /// share one request.
    fn take_batch(&mut self, files: &[PullFile], budget: u64) -> Vec<LeafRange> {
        let mut out: Vec<LeafRange> = Vec::new();
        let (mut leaves, mut bytes) = (0u64, 0u64);
        while leaves < MAX_LEAVES_PER_LEAF_REQUEST {
            let Some(front) = self.ranges.front_mut() else {
                break;
            };
            let layout = &files[front.file_index as usize].layout;
            let len = layout
                .leaf_len(front.start)
                .unwrap_or_else(|| layout.leaf_size());
            if leaves > 0 && bytes + len > budget {
                break;
            }
            let items = out.len();
            match out.last_mut() {
                Some(last) if last.file_index == front.file_index && last.end == front.start => {
                    last.end += 1;
                }
                _ if items == MAX_ITEMS_PER_LEAF_REQUEST => break,
                _ => out.push(LeafRange {
                    file_index: front.file_index,
                    start: front.start,
                    end: front.start + 1,
                }),
            }
            leaves += 1;
            bytes += len;
            self.leaves -= 1;
            front.start += 1;
            if front.start >= front.end {
                self.ranges.pop_front();
            }
        }
        out
    }

    /// Takes ranges from the front until they hold at least `bytes` (the last range is
    /// split there).
    fn take_window(&mut self, files: &[PullFile], bytes: u64) -> Vec<LeafRange> {
        let mut out = Vec::new();
        let mut taken = 0u64;
        while taken < bytes {
            let Some(front) = self.ranges.front_mut() else {
                break;
            };
            let layout = &files[front.file_index as usize].layout;
            let span = |start: u64, end: u64| match (
                layout.leaf_range(start),
                end.checked_sub(1).and_then(|l| layout.leaf_range(l)),
            ) {
                (Some(first), Some(last)) if start < end => last.end - first.start,
                _ => 0,
            };
            let whole = span(front.start, front.end);
            let count = if taken + whole <= bytes {
                front.end - front.start
            } else {
                (bytes - taken)
                    .div_ceil(layout.leaf_size())
                    .clamp(1, front.end - front.start)
            };
            let part = LeafRange {
                file_index: front.file_index,
                start: front.start,
                end: front.start + count,
            };
            taken += span(part.start, part.end);
            self.leaves -= count;
            front.start += count;
            if front.start >= front.end {
                self.ranges.pop_front();
            }
            out.push(part);
        }
        out
    }
}

fn leaves_in(ranges: &[LeafRange]) -> u64 {
    ranges.iter().map(|r| r.end.saturating_sub(r.start)).sum()
}

/// Reserve more when fewer leaves than this are ready: two plans' worth in flight.
fn low_water(plan: Plan) -> u64 {
    (2 * plan.in_flight()).max(4)
}

/// One file's progress.
#[derive(Debug, Default)]
struct FileSched {
    /// Verified and written (in memory; durable once a checkpoint included it).
    verified: IndexSet,
    /// Persisted as "may be requested".
    reserved: IndexSet,
    /// Leaves not verified yet.
    missing: u64,
    saving_as: Option<String>,
    saved: Option<String>,
    failed: Option<ErrorCode>,
    /// Complete and with the finisher (whole-file check and move).
    finalizing: bool,
    /// A hold of this file on the server, and whether its delivery was confirmed there.
    hold: Option<HoldId>,
    hold_confirmed: bool,
}

impl FileSched {
    fn settled(&self) -> bool {
        self.saved.is_some() || self.failed.is_some()
    }
}

/// Leaf scheduling and progress of one transfer, shared by its task, lanes, and
/// finisher.
#[derive(Debug, Default)]
struct Sched {
    /// Reserved leaves: lanes cut their requests from these.
    ready: LeafQueue,
    /// Leaves waiting for their window to be reserved.
    pending: LeafQueue,
    /// Requests sent and not yet fully handled.
    inflight: usize,
    /// Leaves taken out of `pending` by a checkpoint that is still writing their
    /// reservation; they reach `ready` when it is durable.
    staging: u64,
    /// Lanes, request size, and depth of the running pull.
    plan: Plan,
    /// Raw bytes of leaves verified (this process), and their bytes on the wire.
    raw_total: u64,
    wire_total: u64,
    /// Of `raw_total`, what came from the hold store.
    held_total: u64,
    files: Vec<FileSched>,
    /// Partial files written since the last `fdatasync`.
    touched: HashSet<u32>,
    /// Bytes written since the last checkpoint.
    unsynced: u64,
    /// Something to persist changed since the last checkpoint.
    changed: bool,
    /// Files whose progress changed since the last `Progress` message.
    dirty: HashSet<u32>,
    /// Failed verifications per leaf.
    attempts: HashMap<(u32, u64), u32>,
    /// A failure of the finisher, for the task to act on.
    error: Option<TransferError>,
    paused: bool,
    /// A pull is running (the queues are meaningful).
    pulling: bool,
    /// Reserve more when fewer leaves than this are ready.
    low_water: u64,
    /// The transfer ended: the finisher must not save anything more.
    stopped: bool,
    /// When every file was saved or failed (Unix seconds; durable): the wait for the
    /// sender's `DeliveredAck` is counted from here.
    settled_at: Option<i64>,
}

impl Sched {
    /// The durable form of the current state.
    fn state(&self) -> IncomingState {
        IncomingState {
            files: self
                .files
                .iter()
                .map(|f| IncomingFileState {
                    verified: f.verified.clone(),
                    reserved: f.reserved.clone(),
                    saving_as: f.saving_as.clone(),
                    saved: f.saved.clone(),
                    failed: f.failed,
                    hold: f.hold,
                    hold_confirmed: f.hold_confirmed,
                })
                .collect(),
            paused: self.paused,
            cancel: None,
            settled_at: self.settled_at,
        }
    }

    fn needs_reservation(&self) -> bool {
        self.pulling && !self.pending.is_empty() && self.ready.leaves < self.low_water
    }
}

/// What the last checkpoint made durable and what was reported from it.
#[derive(Debug, Default)]
struct Durable {
    /// Verified sets as written to `state.cbor`.
    verified: Vec<IndexSet>,
    saved: Vec<bool>,
    /// Bytes last reported in a progress event.
    reported: Option<u64>,
    /// Files changed since the last `Progress` message.
    unsent: HashSet<u32>,
    last_message: Option<Instant>,
    /// Raw and wire bytes last reported in a `Compression` event.
    wire_reported: (u64, u64),
    /// Bytes last reported in a `HoldProgress` event.
    held_reported: u64,
}

/// State of one accepted transfer, shared by its task, lanes, and finisher.
#[derive(Debug)]
pub(super) struct Shared {
    pub(super) id: TransferId,
    dir: PathBuf,
    pub(super) files: Vec<PullFile>,
    total: u64,
    cfg: Checkpointing,
    sched: Mutex<Sched>,
    /// Wakes lanes: new requests are ready, or nothing is left.
    pub(super) work: Notify,
    /// Wakes the task: reserve, checkpoint, a file was saved, an error.
    maint: Notify,
    /// Open partial files, by file index (closed when the file completes).
    handles: Mutex<HashMap<u32, Arc<File>>>,
    /// Serialises checkpoints; holds what the last one made durable.
    durable: tokio::sync::Mutex<Durable>,
    /// Complete files for the finisher.
    complete_tx: mpsc::UnboundedSender<u32>,
    /// Held by the finisher while it saves a batch.
    finalize_lock: tokio::sync::Mutex<()>,
    /// Test stand-in for a full disk.
    quota: Option<Arc<WriteQuota>>,
}

impl Shared {
    fn new(
        id: TransferId,
        record: &IncomingRecord,
        state: IncomingState,
        cfg: Checkpointing,
        quota: Option<Arc<WriteQuota>>,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<u32>), TransferError> {
        let mut pull_files = Vec::with_capacity(record.names.len());
        let mut scheds = Vec::with_capacity(record.names.len());
        let stored = state
            .files
            .into_iter()
            .map(Some)
            .chain(std::iter::repeat(None));
        for ((f, name), st) in record.offer.files.iter().zip(&record.names).zip(stored) {
            let layout = LeafLayout::new(f.size, f.leaf_log2)
                .map_err(|e| TransferError::Protocol(e.to_string()))?;
            let st = st.unwrap_or_default();
            let n = layout.leaf_count();
            let verified = if st.saved.is_some() {
                IndexSet::full(n)
            } else {
                // Nothing beyond the file is ever claimed.
                overlap(st.verified.ranges(), std::slice::from_ref(&(0..n)))
            };
            scheds.push(FileSched {
                missing: n - verified.count(),
                verified,
                reserved: overlap(st.reserved.ranges(), std::slice::from_ref(&(0..n))),
                saving_as: st.saving_as,
                saved: st.saved,
                failed: st.failed,
                finalizing: false,
                hold: st.hold,
                hold_confirmed: st.hold_confirmed,
            });
            pull_files.push(PullFile {
                name: name.clone(),
                layout,
                root: f.root,
                manifest: Mutex::new(None),
            });
        }
        if pull_files.len() != record.offer.files.len() {
            return Err(TransferError::Protocol(
                "names do not match the offer".into(),
            ));
        }
        let (complete_tx, complete_rx) = mpsc::unbounded_channel();
        let total = pull_files.iter().map(|f| f.layout.size()).sum();
        let durable = Durable {
            verified: scheds.iter().map(|f| f.verified.clone()).collect(),
            saved: scheds.iter().map(|f| f.saved.is_some()).collect(),
            ..Durable::default()
        };
        let shared = Arc::new(Self {
            id,
            dir: record.save_dir.clone(),
            files: pull_files,
            total,
            cfg,
            sched: Mutex::new(Sched {
                files: scheds,
                paused: state.paused,
                settled_at: state.settled_at,
                ..Sched::default()
            }),
            work: Notify::new(),
            maint: Notify::new(),
            handles: Mutex::new(HashMap::new()),
            durable: tokio::sync::Mutex::new(durable),
            complete_tx,
            finalize_lock: tokio::sync::Mutex::new(()),
            quota,
        });
        Ok((shared, complete_rx))
    }

    /// Bytes that can still be written to the save directory (blocking).
    fn free_space(&self) -> std::io::Result<u64> {
        let free = files::available_space(&self.dir)?;
        Ok(match &self.quota {
            Some(q) => free.min(q.remaining()),
            None => free,
        })
    }

    /// Room a pull needs before it starts again after a full disk: the next
    /// reservation window, or all that is still missing if that is less.
    fn space_needed(&self) -> u64 {
        let s = lock(&self.sched);
        let missing: u64 = self
            .files
            .iter()
            .zip(&s.files)
            .filter(|(_, f)| !f.settled())
            .map(|(pf, f)| {
                pf.layout
                    .size()
                    .saturating_sub(verified_bytes(&pf.layout, &f.verified))
            })
            .sum();
        missing.min(self.cfg.reserve_window)
    }

    /// Every file is saved (and announced) or failed.
    fn all_done(&self) -> bool {
        lock(&self.sched)
            .files
            .iter()
            .all(|f| f.settled() && !f.finalizing)
    }

    /// Nothing is moving and nothing will: leaves are missing, no file is with the
    /// finisher, and no request is queued. (Only reachable through a bug or a file
    /// changed behind the engine's back; the pull is then started again.)
    fn stalled(&self) -> bool {
        let s = lock(&self.sched);
        s.error.is_none()
            && s.inflight == 0
            && s.staging == 0
            && s.ready.is_empty()
            && s.pending.is_empty()
            && !s.files.iter().any(|f| f.finalizing)
            && !s.files.iter().all(FileSched::settled)
    }

    /// Something is queued, in flight, or with the finisher.
    fn busy(&self) -> bool {
        let s = lock(&self.sched);
        s.inflight > 0
            || s.staging > 0
            || !s.ready.is_empty()
            || !s.pending.is_empty()
            || s.files.iter().any(|f| f.finalizing)
    }

    /// Saved files whose delivery the hold store confirmed.
    fn hold_confirmed_files(&self) -> Vec<u32> {
        lock(&self.sched)
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.saved.is_some() && f.hold.is_some() && f.hold_confirmed)
            .map(|(i, _)| i as u32)
            .collect()
    }

    fn take_error(&self) -> Option<TransferError> {
        lock(&self.sched).error.take()
    }

    fn wants_persist(&self) -> bool {
        let s = lock(&self.sched);
        s.needs_reservation() || s.unsynced >= self.cfg.bytes
    }

    fn first_failure(&self) -> Option<ErrorCode> {
        lock(&self.sched).files.iter().find_map(|f| f.failed)
    }

    fn saved_files(&self) -> Vec<(u32, String)> {
        lock(&self.sched)
            .files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| f.saved.clone().map(|name| (i as u32, name)))
            .collect()
    }

    /// Names whose partial file may still exist.
    fn unsaved_names(&self) -> Vec<String> {
        let s = lock(&self.sched);
        self.files
            .iter()
            .zip(&s.files)
            .filter(|(_, f)| f.saved.is_none())
            .map(|(file, _)| file.name.clone())
            .collect()
    }

    /// The `Resume` statement: what the last checkpoint made durable.
    async fn resume_files(&self) -> Vec<FileProgress> {
        let durable = self.durable.lock().await;
        self.files
            .iter()
            .enumerate()
            .map(|(i, f)| FileProgress {
                file_index: i as u32,
                root: f.root,
                verified: durable.verified.get(i).cloned().unwrap_or_default(),
                saved: durable.saved.get(i).copied().unwrap_or(false),
            })
            .collect()
    }

    /// Hands complete, unsaved files to the finisher.
    fn queue_complete(&self) {
        let mut s = lock(&self.sched);
        for (i, f) in s.files.iter_mut().enumerate() {
            let has_manifest =
                !self.files[i].needs_manifest() || self.files[i].manifest().is_some();
            if f.missing == 0 && !f.settled() && !f.finalizing && has_manifest {
                f.finalizing = true;
                let _ = self.complete_tx.send(i as u32);
            }
        }
    }

    /// Builds the leaf queues for a new pull from what is still missing: leaves
    /// already reserved can be requested at once, the rest wait for their window.
    /// With `only`, just those files are queued (a pull from the hold store, which has
    /// some of the files). Returns the number of leaves queued.
    fn start_pull(&self, plan: Plan, only: Option<&HashSet<u32>>) -> u64 {
        let mut reserved_items = Vec::new();
        let mut other_items = Vec::new();
        let queued;
        {
            let mut s = lock(&self.sched);
            for (i, f) in s.files.iter_mut().enumerate() {
                if f.settled() || f.finalizing {
                    continue;
                }
                let n = self.files[i].layout.leaf_count();
                let missing = f.verified.missing(n);
                f.missing = missing.iter().map(|r| r.end - r.start).sum();
                if only.is_some_and(|only| !only.contains(&(i as u32))) {
                    continue;
                }
                for r in overlap(&missing, f.reserved.ranges()).ranges() {
                    reserved_items.push((i as u32, r.clone()));
                }
                for r in overlap(&missing, &f.reserved.missing(n)).ranges() {
                    other_items.push((i as u32, r.clone()));
                }
            }
            s.ready = LeafQueue::from_ranges(reserved_items);
            s.pending = LeafQueue::from_ranges(other_items);
            s.inflight = 0;
            s.error = None;
            s.pulling = true;
            s.plan = plan;
            s.low_water = low_water(plan);
            queued = s.ready.leaves + s.pending.leaves;
        }
        self.queue_complete();
        self.maint.notify_one();
        queued
    }

    fn end_pull(&self) {
        let mut s = lock(&self.sched);
        s.pulling = false;
        s.ready.clear();
        s.pending.clear();
        s.inflight = 0;
    }

    /// Applies a new plan to the running pull: the next requests have its size, lanes
    /// beyond its count retire, and the reservation keeps two plans' worth ready.
    fn set_plan(&self, plan: Plan) {
        {
            let mut s = lock(&self.sched);
            s.plan = plan;
            s.low_water = low_water(plan);
        }
        self.work.notify_waiters();
        self.maint.notify_one();
    }

    /// Requests a lane keeps in flight.
    fn depth(&self) -> usize {
        lock(&self.sched).plan.depth.max(1)
    }

    /// Lanes the pull should have now: the plan's count, but no more than leaves left
    /// to request, and none when nothing is left.
    fn lanes_wanted(&self) -> usize {
        let s = lock(&self.sched);
        let queued = s.ready.leaves + s.pending.leaves;
        usize::try_from(queued)
            .unwrap_or(usize::MAX)
            .min(s.plan.lanes.max(1))
    }

    /// Raw leaf bytes verified so far and requests in flight (for the policy).
    fn meter(&self) -> (u64, usize) {
        let s = lock(&self.sched);
        (s.raw_total, s.inflight)
    }

    pub(super) fn next(&self, lane: usize) -> Next {
        let mut s = lock(&self.sched);
        if lane >= s.plan.lanes.max(1) {
            return Next::Retire;
        }
        if !s.ready.is_empty() {
            let budget = s.plan.leaves_per_request.max(1) << LEAF_LOG2_V1;
            let b = s.ready.take_batch(&self.files, budget);
            s.inflight += 1;
            let low = s.needs_reservation();
            drop(s);
            if low {
                self.maint.notify_one();
            }
            Next::Batch(b)
        } else if !s.pending.is_empty() {
            drop(s);
            self.maint.notify_one();
            Next::Wait
        } else if s.inflight == 0 && s.staging == 0 && !s.files.iter().any(|f| f.finalizing) {
            Next::Done
        } else {
            Next::Wait
        }
    }

    pub(super) fn batch_done(&self) {
        {
            let mut s = lock(&self.sched);
            s.inflight = s.inflight.saturating_sub(1);
        }
        self.work.notify_waiters();
        self.maint.notify_one();
    }

    /// Records a verified, written leaf (`wire` bytes on the network); hands its file
    /// to the finisher when it was the last missing leaf.
    pub(super) fn leaf_ok(&self, fi: u32, index: u64, len: u64, wire: u64) {
        let (complete, checkpoint) = {
            let mut s = lock(&self.sched);
            let f = &mut s.files[fi as usize];
            if f.verified.contains(index) {
                return;
            }
            s.raw_total += len;
            s.wire_total += wire;
            let f = &mut s.files[fi as usize];
            f.verified.insert(index);
            f.missing = f.missing.saturating_sub(1);
            let complete = f.missing == 0 && !f.settled() && !f.finalizing;
            if complete {
                f.finalizing = true;
            }
            s.touched.insert(fi);
            s.dirty.insert(fi);
            s.changed = true;
            let before = s.unsynced;
            s.unsynced += len;
            (
                complete,
                before < self.cfg.bytes && s.unsynced >= self.cfg.bytes,
            )
        };
        if complete {
            lock(&self.handles).remove(&fi);
            let _ = self.complete_tx.send(fi);
        }
        if checkpoint {
            self.maint.notify_one();
        }
    }

    /// Counts `len` bytes of a verified leaf as fetched from the hold store.
    pub(super) fn leaf_held(&self, len: u64) {
        lock(&self.sched).held_total += len;
    }

    /// True while leaf `index` of file `fi` is still wanted (not verified meanwhile).
    pub(super) fn wants_leaf(&self, fi: u32, index: u64) -> bool {
        lock(&self.sched)
            .files
            .get(fi as usize)
            .is_some_and(|f| !f.verified.contains(index) && !f.settled())
    }

    /// Counts a failed verification and queues the leaves again, or gives up.
    pub(super) fn requeue(&self, fi: u32, leaves: &[u64]) -> Result<(), TransferError> {
        let mut s = lock(&self.sched);
        for &index in leaves {
            let n = s.attempts.entry((fi, index)).or_insert(0);
            *n += 1;
            if *n > MAX_REREQUESTS {
                return Err(TransferError::Verification);
            }
            let leaf = LeafRange {
                file_index: fi,
                start: index,
                end: index + 1,
            };
            // Requested before, so normally reserved; otherwise it waits for a window.
            if s.files[fi as usize].reserved.contains(index) {
                s.ready.push_back(leaf);
            } else {
                s.pending.push_front(leaf);
            }
        }
        drop(s);
        self.work.notify_waiters();
        self.maint.notify_one();
        Ok(())
    }

    /// Puts back leaves that were requested but will not arrive on their lane (it was
    /// given up), without counting an attempt; they are asked for first.
    pub(super) fn requeue_quiet(&self, ranges: Vec<LeafRange>) {
        {
            let mut s = lock(&self.sched);
            if !s.pulling {
                return;
            }
            for r in ranges.into_iter().rev() {
                let reserved = (r.start..r.end).all(|i| {
                    s.files
                        .get(r.file_index as usize)
                        .is_some_and(|f| f.reserved.contains(i))
                });
                if reserved {
                    s.ready.push_front(r);
                } else {
                    s.pending.push_front(r);
                }
            }
        }
        self.work.notify_waiters();
        self.maint.notify_one();
    }

    /// The whole-file check found bad leaves in a complete file: unverify and re-pull
    /// exactly those (PROTOCOL §5, fault case 5).
    fn reopen(&self, fi: u32, bad: &[u64]) -> Result<(), TransferError> {
        let n = self.files[fi as usize].layout.leaf_count();
        {
            let mut s = lock(&self.sched);
            let f = &mut s.files[fi as usize];
            let mut verified = IndexSet::new();
            let mut next = 0;
            for &b in bad {
                verified.insert_range(next..b);
                next = b + 1;
            }
            verified.insert_range(next..n);
            f.verified = verified;
            f.missing = bad.len() as u64;
            f.finalizing = false;
            s.dirty.insert(fi);
            s.changed = true;
            if !s.pulling {
                // The next pull builds its queues from the verified sets.
                return Ok(());
            }
        }
        self.requeue(fi, bad)
    }

    fn handle(&self, fi: u32) -> std::io::Result<Arc<File>> {
        let mut h = lock(&self.handles);
        if let Some(f) = h.get(&fi) {
            return Ok(f.clone());
        }
        let name = &self.files[fi as usize].name;
        let f = Arc::new(
            std::fs::OpenOptions::new()
                .write(true)
                .open(files::part_path(&self.dir, name))?,
        );
        h.insert(fi, f.clone());
        Ok(f)
    }

    /// Verifies a leaf and, if good, writes it. Blocking.
    pub(super) fn verify_and_write(
        &self,
        fi: u32,
        index: u64,
        data: &[u8],
    ) -> Result<bool, TransferError> {
        let f = &self.files[fi as usize];
        let manifest = f.manifest();
        let ok = files::leaf_matches(&f.layout, index, data, manifest.as_deref(), &f.root)
            .map_err(TransferError::Io)?;
        if ok {
            let file = self.handle(fi).map_err(TransferError::Io)?;
            files::write_at(
                &file,
                index << f.layout.leaf_log2(),
                data,
                self.quota.as_deref(),
            )
            .map_err(TransferError::Io)?;
        }
        Ok(ok)
    }
}

fn join_error(e: tokio::task::JoinError) -> TransferError {
    TransferError::Io(std::io::Error::other(e.to_string()))
}

/// What [`recover_file`] found for one file.
struct Recovered {
    verified: IndexSet,
    reserved: IndexSet,
    /// The file is already under this final name.
    saved: Option<String>,
    manifest: Option<Arc<dyn ManifestRead>>,
    /// The partial file was created, resized, or read back: sync it before the state
    /// claims anything in it.
    touched: bool,
}

/// Brings one unsaved file's partial data and recorded state into agreement
/// (blocking). Nothing is trusted that cannot be verified now:
///
/// - a move to the final name that was interrupted is completed or undone;
/// - a missing partial file is created again and its sets are emptied;
/// - a partial file of the wrong length is resized and everything claimed in it is
///   checked again from disk;
/// - a missing or damaged manifest is dropped (it is fetched again);
/// - leaves in `reserved \ verified` are read and kept if they verify. Leaves outside
///   `reserved` are never read.
#[allow(clippy::too_many_arguments)]
fn recover_file(
    store: &dyn TransferStore,
    id: TransferId,
    fi: u32,
    dir: &Path,
    file: &PullFile,
    mut verified: IndexSet,
    mut reserved: IndexSet,
    saving_as: Option<String>,
) -> std::io::Result<Recovered> {
    let layout = &file.layout;
    let n = layout.leaf_count();
    let part = files::part_path(dir, &file.name);
    if let Some(target) = saving_as {
        let target_path = dir.join(&target);
        let done = if part.exists() {
            // Linked to the final name but not yet unlinked?
            if files::same_file(&part, &target_path) {
                std::fs::remove_file(&part)?;
                true
            } else {
                false
            }
        } else {
            // Moved, unless the file under that name is someone else's.
            target_path.is_file() && files::file_matches(&target_path, layout, &file.root)?
        };
        if done {
            files::sync_dir(dir)?;
            return Ok(Recovered {
                verified: IndexSet::full(n),
                reserved,
                saved: Some(target),
                manifest: None,
                touched: false,
            });
        }
    }
    let mut touched = false;
    let recheck = match std::fs::metadata(&part) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            files::create_part(dir, &file.name, layout.size())?;
            files::sync_dir(dir)?;
            verified = IndexSet::new();
            reserved = IndexSet::new();
            touched = true;
            IndexSet::new()
        }
        Err(e) => return Err(e),
        Ok(meta) if meta.len() != layout.size() => {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&part)?
                .set_len(layout.size())?;
            touched = true;
            let all = union(&reserved, &verified);
            verified = IndexSet::new();
            all
        }
        Ok(_) => overlap(reserved.ranges(), &verified.missing(n)),
    };
    let manifest = if file.needs_manifest() {
        match store.manifest(id, fi) {
            Ok(Some(m)) if files::stored_manifest_ok(layout, m.as_ref(), &file.root) => Some(m),
            Ok(_) => None,
            Err(e) => return Err(std::io::Error::other(e.to_string())),
        }
    } else {
        None
    };
    if !recheck.is_empty() && (manifest.is_some() || !file.needs_manifest()) {
        let good =
            files::verified_on_disk(&part, layout, manifest.as_deref(), &file.root, &recheck)?;
        if !good.is_empty() {
            touched = true;
            verified = union(&verified, &good);
        }
    }
    Ok(Recovered {
        verified,
        reserved,
        saved: None,
        manifest,
        touched,
    })
}

/// Runs [`recover_file`] for every file that is neither saved, failed, nor with the
/// finisher. Called when a stored transfer is loaded and before every pull; no lane is
/// running then.
///
/// A manifest stored while recovery runs is kept: a pull's setup handles messages
/// meanwhile, and a hold attached then stores the manifest it brings. What recovery read
/// from the store before that is older. Before, recovery put back the "no manifest" it
/// had read, so the hold's file was never fetched from the hold store and the transfer
/// waited for its sender (CI run 43709753927, `offline_receiver_fetches_held_files`).
async fn recover_files(inner: &Arc<Inner>, sh: &Arc<Shared>) -> Result<(), TransferError> {
    let work: Vec<(u32, IndexSet, IndexSet, Option<String>)> = lock(&sh.sched)
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.settled() && !f.finalizing)
        .map(|(i, f)| {
            (
                i as u32,
                f.verified.clone(),
                f.reserved.clone(),
                f.saving_as.clone(),
            )
        })
        .collect();
    if work.is_empty() {
        return Ok(());
    }
    lock(&sh.handles).clear();
    // Before the store is read: a manifest that differs at the end was stored meanwhile.
    let known: Vec<Option<Arc<dyn ManifestRead>>> = work
        .iter()
        .map(|(fi, ..)| sh.files[*fi as usize].manifest())
        .collect();
    let store = inner.cfg.store.clone();
    let sh2 = sh.clone();
    #[cfg(test)]
    let hooks = inner.cfg.hooks.clone();
    let results = inner
        .blocking(move || {
            let mut out = Vec::with_capacity(work.len());
            for (fi, verified, reserved, saving_as) in work {
                let file = &sh2.files[fi as usize];
                let r = recover_file(
                    store.as_ref(),
                    sh2.id,
                    fi,
                    &sh2.dir,
                    file,
                    verified,
                    reserved,
                    saving_as,
                )?;
                out.push((fi, r));
            }
            #[cfg(test)]
            hooks.pause_recovery();
            Ok::<_, std::io::Error>(out)
        })
        .await
        .map_err(TransferError::Io)?
        .map_err(TransferError::Io)?;
    let mut s = lock(&sh.sched);
    for ((fi, r), known) in results.into_iter().zip(known) {
        let n = sh.files[fi as usize].layout.leaf_count();
        {
            let mut manifest = lock(&sh.files[fi as usize].manifest);
            if same_manifest(&manifest, &known) {
                *manifest = r.manifest;
            }
        }
        let f = &mut s.files[fi as usize];
        if f.finalizing || f.settled() {
            continue;
        }
        let differs = f.verified != r.verified || f.reserved != r.reserved || r.saved.is_some();
        f.missing = n - r.verified.count();
        f.verified = r.verified;
        f.reserved = r.reserved;
        f.saving_as = None;
        f.saved = r.saved;
        if r.touched {
            s.touched.insert(fi);
        }
        if differs || r.touched {
            s.dirty.insert(fi);
            s.changed = true;
        }
    }
    Ok(())
}

/// Both are no manifest, or the same one.
fn same_manifest(a: &Option<Arc<dyn ManifestRead>>, b: &Option<Arc<dyn ManifestRead>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

/// Checkpoint (PROTOCOL §6), in the order that keeps the state truthful:
///
/// 1. snapshot the verified sets and pick the next window to reserve;
/// 2. `fdatasync` every partial file written since the last checkpoint;
/// 3. write `state.cbor` with the snapshot and the enlarged `reserved` sets;
/// 4. release the reserved requests to the lanes;
/// 5. only now report: the progress event, and the `Progress` message to the sender
///    (at most two per second unless `force_message`).
async fn persist(
    inner: &Arc<Inner>,
    t: &IncomingTransfer,
    sh: &Arc<Shared>,
    force_message: bool,
) -> Result<(), TransferError> {
    let mut durable = sh.durable.lock().await;
    let (state, touched, staged, write) = {
        let mut s = lock(&sh.sched);
        let staged: Vec<LeafRange> = if s.needs_reservation() {
            s.pending.take_window(&sh.files, sh.cfg.reserve_window)
        } else {
            Vec::new()
        };
        s.staging += leaves_in(&staged);
        let mut state = s.state();
        for item in &staged {
            state.files[item.file_index as usize]
                .reserved
                .insert_range(item.start..item.end);
        }
        let touched: Vec<u32> = s.touched.drain().collect();
        let write = std::mem::take(&mut s.changed) || !staged.is_empty() || !touched.is_empty();
        s.unsynced = 0;
        let dirty: Vec<u32> = s.dirty.drain().collect();
        durable.unsent.extend(dirty);
        (state, touched, staged, write)
    };
    if write {
        let (id, dir) = (sh.id, sh.dir.clone());
        let names: Vec<String> = touched
            .iter()
            .map(|fi| sh.files[*fi as usize].name.clone())
            .collect();
        let to_write = state.clone();
        let store = inner.cfg.store.clone();
        let written = inner
            .blocking(move || {
                for name in &names {
                    files::sync_part_if_present(&dir, name).map_err(TransferError::Io)?;
                }
                store
                    .save_incoming_state(id, &to_write)
                    .map_err(TransferError::Store)
            })
            .await
            .map_err(TransferError::Io)
            .and_then(|r| r);
        if let Err(e) = written {
            // Nothing was claimed: everything goes back for the next attempt.
            let mut s = lock(&sh.sched);
            s.touched.extend(touched);
            s.changed = true;
            s.staging = s.staging.saturating_sub(leaves_in(&staged));
            if s.pulling {
                for range in staged.into_iter().rev() {
                    s.pending.push_front(range);
                }
            }
            return Err(e);
        }
        let mut s = lock(&sh.sched);
        for (f, written) in s.files.iter_mut().zip(&state.files) {
            f.reserved = written.reserved.clone();
        }
        s.staging = s.staging.saturating_sub(leaves_in(&staged));
        if s.pulling {
            for range in staged {
                s.ready.push_back(range);
            }
        }
        drop(s);
        sh.work.notify_waiters();
        durable.verified = state.files.iter().map(|f| f.verified.clone()).collect();
        durable.saved = state.files.iter().map(|f| f.saved.is_some()).collect();
    }
    // Reported strictly after it is durable (SPEC invariant 3).
    let done: u64 = sh
        .files
        .iter()
        .zip(&durable.verified)
        .zip(&durable.saved)
        .map(|((f, verified), saved)| {
            if *saved {
                f.layout.size()
            } else {
                verified_bytes(&f.layout, verified)
            }
        })
        .sum();
    if durable.reported != Some(done) {
        durable.reported = Some(done);
        inner.emit(TransferEvent::Progress {
            id: sh.id,
            done,
            total: sh.total,
        });
    }
    let (wire, held) = {
        let s = lock(&sh.sched);
        ((s.raw_total, s.wire_total), s.held_total)
    };
    if wire != durable.wire_reported {
        durable.wire_reported = wire;
        inner.emit(TransferEvent::Compression {
            id: sh.id,
            raw_bytes: wire.0,
            wire_bytes: wire.1,
        });
    }
    if held != durable.held_reported {
        durable.held_reported = held;
        inner.emit(TransferEvent::HoldProgress {
            id: sh.id,
            done: held,
            total: sh.total,
        });
    }
    let due = force_message
        || durable
            .last_message
            .is_none_or(|at| at.elapsed() >= PROGRESS_MESSAGE_GAP);
    if due
        && !durable.unsent.is_empty()
        && let Some(s) = current_session(t).filter(|s| s.is_open())
    {
        let mut indices: Vec<u32> = durable.unsent.drain().collect();
        indices.sort_unstable();
        let files = indices
            .into_iter()
            .map(|fi| FileProgress {
                file_index: fi,
                root: sh.files[fi as usize].root,
                verified: durable.verified[fi as usize].clone(),
                saved: durable.saved[fi as usize],
            })
            .collect();
        s.send(ControlMessage::Progress(Progress {
            transfer_id: sh.id,
            files,
        }));
        durable.last_message = Some(Instant::now());
    }
    Ok(())
}

fn current_session(t: &IncomingTransfer) -> Option<Arc<Session>> {
    lock(&t.session).clone()
}

/// Checks each complete file from disk, saves it under its final name, and reports
/// delivery in batches. Lives as long as the transfer; works without a connection.
async fn finisher(
    inner: Arc<Inner>,
    t: Arc<IncomingTransfer>,
    sh: Arc<Shared>,
    mut complete_rx: mpsc::UnboundedReceiver<u32>,
) {
    while let Some(first) = complete_rx.recv().await {
        let mut batch = vec![first];
        while let Ok(fi) = complete_rx.try_recv() {
            batch.push(fi);
        }
        batch.retain(|fi| (*fi as usize) < sh.files.len());
        batch.sort_unstable();
        batch.dedup();
        let _saving = sh.finalize_lock.lock().await;
        if lock(&sh.sched).stopped {
            return;
        }
        if let Err(e) = finalize(&inner, &t, &sh, &batch).await {
            let mut s = lock(&sh.sched);
            for fi in &batch {
                // Offered to the finisher again when the next pull starts.
                s.files[*fi as usize].finalizing = false;
            }
            s.error = Some(e);
        }
        sh.work.notify_waiters();
        sh.maint.notify_one();
    }
}

/// Saves a batch of complete files:
///
/// 1. re-hash each from disk against its root; bad leaves go back to the lanes;
/// 2. sync the data, choose final names, and record them (`saving_as`) durably;
/// 3. move each partial file to its final name, never over an existing file;
/// 4. sync the directory and record `saved` durably;
/// 5. report `FileDone` and send `Delivered`.
async fn finalize(
    inner: &Arc<Inner>,
    t: &IncomingTransfer,
    sh: &Arc<Shared>,
    batch: &[u32],
) -> Result<(), TransferError> {
    let mut good = Vec::new();
    for &fi in batch {
        lock(&sh.handles).remove(&fi);
        // Written since the last checkpoint synced it? (A checkpoint that took the
        // file over finishes, or hands it back, before the one below.)
        let unsynced = lock(&sh.sched).touched.contains(&fi);
        let sh2 = sh.clone();
        let checked = inner
            .blocking(move || {
                let f = &sh2.files[fi as usize];
                let manifest = f.manifest();
                let bad = files::check_part(
                    &files::part_path(&sh2.dir, &f.name),
                    &f.layout,
                    manifest.as_deref(),
                    &f.root,
                )?;
                if bad.is_empty() && unsynced {
                    files::sync_part(&sh2.dir, &f.name)?;
                }
                Ok::<_, std::io::Error>(bad)
            })
            .await
            .map_err(TransferError::Io)?;
        match checked {
            Ok(bad) if bad.is_empty() => {
                // Complete and synced: nothing more is written to it.
                if unsynced {
                    lock(&sh.sched).touched.remove(&fi);
                }
                good.push(fi);
            }
            Ok(bad) => sh.reopen(fi, &bad)?,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                return Err(TransferError::Verification);
            }
            Err(e) => return Err(TransferError::Io(e)),
        }
    }
    if good.is_empty() {
        return Ok(());
    }
    let (sh2, files2) = (sh.clone(), good.clone());
    let candidates: Vec<String> = inner
        .blocking(move || {
            let mut taken = HashSet::new();
            files2
                .iter()
                .map(|fi| {
                    let name = &sh2.files[*fi as usize].name;
                    let candidate = files::final_candidate(&sh2.dir, name, &taken);
                    taken.insert(candidate.to_lowercase());
                    candidate
                })
                .collect()
        })
        .await
        .map_err(TransferError::Io)?;
    {
        let mut s = lock(&sh.sched);
        for (fi, candidate) in good.iter().zip(&candidates) {
            s.files[*fi as usize].saving_as = Some(candidate.clone());
        }
        s.changed = true;
    }
    persist(inner, t, sh, false).await?;
    let (sh2, files2, targets) = (sh.clone(), good.clone(), candidates.clone());
    let moved: Vec<bool> = inner
        .blocking(move || {
            let mut moved = Vec::with_capacity(files2.len());
            for (fi, target) in files2.iter().zip(&targets) {
                let name = &sh2.files[*fi as usize].name;
                moved.push(files::move_part(&sh2.dir, name, target)?);
            }
            files::sync_dir(&sh2.dir)?;
            Ok::<_, std::io::Error>(moved)
        })
        .await
        .map_err(TransferError::Io)?
        .map_err(TransferError::Io)?;
    let mut delivered = Vec::new();
    let mut again = Vec::new();
    {
        let mut s = lock(&sh.sched);
        for ((fi, target), moved) in good.iter().zip(candidates).zip(moved) {
            let f = &mut s.files[*fi as usize];
            f.saving_as = None;
            if moved {
                // Still `finalizing` until it is announced below: the transfer is not
                // done (and reports no final state) before its last `FileDone`.
                f.saved = Some(target.clone());
                delivered.push((*fi, target));
            } else {
                again.push(*fi);
            }
        }
        for (fi, _) in &delivered {
            s.dirty.insert(*fi);
        }
        s.changed = true;
    }
    persist(inner, t, sh, true).await?;
    for (fi, name) in &delivered {
        inner.emit(TransferEvent::FileDone {
            id: sh.id,
            file_index: *fi,
            path: Some(sh.dir.join(name)),
        });
    }
    #[cfg(test)]
    if !delivered.is_empty()
        && inner
            .cfg
            .hooks
            .cut_before_delivered
            .swap(false, Ordering::SeqCst)
        && let Some(s) = current_session(t)
    {
        s.close_normal("fault injection");
    }
    if !delivered.is_empty()
        && let Some(s) = current_session(t).filter(|s| s.is_open())
    {
        s.send(ControlMessage::Delivered(Delivered {
            transfer_id: sh.id,
            files: delivered.iter().map(|(fi, _)| *fi).collect(),
        }));
    }
    {
        let mut s = lock(&sh.sched);
        for (fi, _) in &delivered {
            s.files[*fi as usize].finalizing = false;
        }
    }
    for fi in again {
        // A file appeared under the chosen name meanwhile: the next batch picks another.
        let _ = sh.complete_tx.send(fi);
    }
    Ok(())
}

/// Reads a lane `Error` frame's payload as the peer's error.
async fn peer_error(recv: &mut RecvHalf, h: &FrameHeader) -> TransferError {
    if h.wire_len > MAX_ERROR_PAYLOAD {
        return TransferError::Protocol("oversized error frame".into());
    }
    let mut body = vec![0u8; h.wire_len as usize];
    if let Err(e) = recv.read_exact(&mut body).await {
        return TransferError::Net(e);
    }
    match from_cbor::<PeerError>(&body) {
        Ok(e) => TransferError::Peer(e.code),
        Err(e) => TransferError::Protocol(e.to_string()),
    }
}

/// Fetches, verifies, and stores the manifest of every multi-leaf file that has none,
/// on one lane, pipelined. A manifest that does not match its root is fetched again, at
/// most [`MAX_REREQUESTS`] times. A manifest is stored before any leaf of its file is
/// reserved or requested.
async fn fetch_manifests(
    inner: &Arc<Inner>,
    sh: &Arc<Shared>,
    conn: &Conn,
    depth: usize,
) -> Result<(), TransferError> {
    let mut need: Vec<usize> = {
        let s = lock(&sh.sched);
        (0..sh.files.len())
            .filter(|&i| {
                sh.files[i].needs_manifest()
                    && sh.files[i].manifest().is_none()
                    && !s.files[i].settled()
            })
            .collect()
    };
    if need.is_empty() {
        return Ok(());
    }
    let id = sh.id;
    let (mut send, mut recv) = conn.open().await.map_err(TransferError::Net)?;
    for _attempt in 0..=MAX_REREQUESTS {
        let mut jobs: VecDeque<(usize, u64, u64)> = VecDeque::new();
        for &i in &need {
            let count = sh.files[i].layout.leaf_count();
            let mut start = 0;
            while start < count {
                let end = (start + MAX_CVS_PER_MANIFEST_REQUEST).min(count);
                jobs.push_back((i, start, end));
                start = end;
            }
        }
        // One manifest in memory at a time: it is verified, stored, and dropped when
        // its last part arrived (requests are in file order).
        let mut current: Option<(usize, Vec<u8>)> = None;
        let mut bad = Vec::new();
        let mut inflight = VecDeque::new();
        loop {
            while inflight.len() < depth.max(1) {
                let Some((i, start, end)) = jobs.pop_front() else {
                    break;
                };
                let req = LaneRequest::Manifest(ManifestRequest {
                    transfer_id: id,
                    file_index: i as u32,
                    start,
                    end,
                });
                write_frame(&mut send, &req).await?;
                inflight.push_back((i, start, end));
            }
            let Some((i, start, end)) = inflight.pop_front() else {
                break;
            };
            let h = read_lane_header(&mut recv).await?;
            if h.kind == FrameKind::Error {
                return Err(peer_error(&mut recv, &h).await);
            }
            let len = (end - start) * CV_LEN;
            if h.kind != FrameKind::Manifest
                || h.encoding != Encoding::Raw
                || h.file_index as usize != i
                || h.index != start
                || u64::from(h.raw_len) != len
                || h.wire_len != h.raw_len
            {
                return Err(TransferError::Protocol(format!(
                    "unexpected manifest frame {h:?}"
                )));
            }
            let layout = sh.files[i].layout;
            if current.as_ref().is_none_or(|(file, _)| *file != i) {
                current = Some((i, vec![0u8; (layout.leaf_count() * CV_LEN) as usize]));
            }
            let Some((_, cvs)) = current.as_mut() else {
                continue;
            };
            let range = (start * CV_LEN) as usize..(end * CV_LEN) as usize;
            recv.read_exact(&mut cvs[range])
                .await
                .map_err(TransferError::Net)?;
            if end < layout.leaf_count() {
                continue;
            }
            let Some((_, cvs)) = current.take() else {
                continue;
            };
            if verify_manifest(&layout, &cvs, &sh.files[i].root).is_err() {
                bad.push(i);
                continue;
            }
            let index = i as u32;
            let stored = inner
                .store_op(move |s| {
                    s.save_manifest(id, index, &cvs)?;
                    s.manifest(id, index)
                })
                .await?;
            *lock(&sh.files[i].manifest) = stored;
        }
        need = bad;
        if need.is_empty() {
            send.finish();
            return Ok(());
        }
    }
    Err(TransferError::Verification)
}

/// One lane, number `index` of the pull: requests batches (up to the plan's depth in
/// flight), verifies and writes each leaf. Ends when nothing is left to request or the
/// plan has fewer lanes; returns its index.
///
/// A frame whose payload cannot be skipped safely (`wire_len` beyond any leaf's bound)
/// costs the stream: its leaf counts as a failed attempt, everything else requested on
/// it is put back, and the lane continues on a new stream.
async fn lane(
    inner: Arc<Inner>,
    sh: Arc<Shared>,
    conn: Conn,
    index: usize,
) -> Result<usize, TransferError> {
    // Counted as active until the lane is gone, so shutdown waits for its last write.
    let _active = inner.active.enter();
    let zstd = inner.cfg.tuning.compression;
    let mut bufs = LaneBuffers::default();
    loop {
        let (mut send, mut recv) = conn.open().await.map_err(TransferError::Net)?;
        let mut inflight: VecDeque<Vec<LeafRange>> = VecDeque::new();
        loop {
            // Registered before looking at the schedule, so no wake-up is missed.
            let notified = sh.work.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let mut done = false;
            while inflight.len() < sh.depth() {
                match sh.next(index) {
                    Next::Batch(items) => {
                        let req = LaneRequest::Leaves(LeafRequest {
                            transfer_id: sh.id,
                            items: items.clone(),
                            zstd,
                        });
                        write_frame(&mut send, &req).await?;
                        inflight.push_back(items);
                    }
                    Next::Wait => break,
                    Next::Done | Next::Retire => {
                        done = true;
                        break;
                    }
                }
            }
            let Some(items) = inflight.pop_front() else {
                if done {
                    send.finish();
                    return Ok(index);
                }
                notified.await;
                continue;
            };
            let mut lost = None;
            'items: for (n, item) in items.iter().enumerate() {
                for leaf in item.start..item.end {
                    let got = receive_leaf(
                        &inner,
                        &sh,
                        &mut recv,
                        item.file_index,
                        leaf,
                        zstd,
                        &mut bufs,
                    )
                    .await?;
                    if got == Received::Desync {
                        // What this request still owed: the rest of this item and the
                        // items after it.
                        let mut rest = vec![LeafRange {
                            file_index: item.file_index,
                            start: leaf + 1,
                            end: item.end,
                        }];
                        rest.extend(items[n + 1..].iter().cloned());
                        lost = Some(rest);
                        break 'items;
                    }
                }
            }
            let Some(mut rest) = lost else {
                sh.batch_done();
                continue;
            };
            // Back in the queue before the requests count as done, so no lane takes
            // the schedule for finished in between.
            let abandoned = 1 + inflight.len();
            rest.extend(inflight.drain(..).flatten());
            rest.retain(|r| r.start < r.end);
            sh.requeue_quiet(rest);
            for _ in 0..abandoned {
                sh.batch_done();
            }
            break;
        }
        // Dropping the halves stops the stream; the sender's lane ends with it.
        drop(send);
        drop(recv);
    }
}

/// Buffers a lane reuses from leaf to leaf (one leaf each; created when first needed).
#[derive(Debug, Default)]
struct LaneBuffers {
    /// Raw leaf.
    raw: Vec<u8>,
    /// Compressed payload.
    wire: Vec<u8>,
    decoder: Option<LeafDecoder>,
}

/// How one expected leaf frame went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Received {
    /// Verified and written.
    Ok,
    /// Refused (bad encoding, does not decode, fails verification) and queued again;
    /// the stream is still in step.
    Rejected,
    /// Refused without reading its payload: the stream cannot be used any more.
    Desync,
}

/// Reads one leaf frame, decodes and verifies it, and writes it (or queues it again,
/// counting an attempt). Only the frame's position (file and leaf) must be right for
/// the stream to make sense; anything wrong with its lengths or payload is a bad leaf.
async fn receive_leaf(
    inner: &Arc<Inner>,
    sh: &Arc<Shared>,
    recv: &mut RecvHalf,
    fi: u32,
    index: u64,
    zstd: bool,
    bufs: &mut LaneBuffers,
) -> Result<Received, TransferError> {
    let h = read_lane_header(recv).await?;
    match h.kind {
        FrameKind::Leaf => {}
        FrameKind::Error => return Err(peer_error(recv, &h).await),
        FrameKind::Manifest => {
            return Err(TransferError::Protocol("unexpected manifest frame".into()));
        }
    }
    let layout = sh.files[fi as usize].layout;
    let len = layout
        .leaf_len(index)
        .ok_or_else(|| TransferError::Protocol("leaf out of range".into()))?;
    if h.file_index != fi || h.index != index {
        return Err(TransferError::Protocol(format!(
            "unexpected leaf frame {h:?}"
        )));
    }
    // Never read more than the largest payload any leaf of this file may have.
    if h.wire_len as usize > max_wire_len(layout.leaf_size() as usize) {
        sh.requeue(fi, &[index])?;
        return Ok(Received::Desync);
    }
    let wire_len = u64::from(h.wire_len);
    let encoding_ok = match h.encoding {
        Encoding::Raw => h.wire_len == h.raw_len,
        Encoding::Zstd => zstd && h.wire_len as usize <= max_wire_len(len as usize),
    };
    if u64::from(h.raw_len) != len || !encoding_ok {
        // Read past it (bounded above) and ask again.
        bufs.wire.resize(h.wire_len as usize, 0);
        recv.read_exact(&mut bufs.wire)
            .await
            .map_err(TransferError::Net)?;
        sh.requeue(fi, &[index])?;
        return Ok(Received::Rejected);
    }
    let compressed = h.encoding == Encoding::Zstd;
    if compressed {
        bufs.wire.resize(h.wire_len as usize, 0);
        recv.read_exact(&mut bufs.wire)
            .await
            .map_err(TransferError::Net)?;
    } else {
        bufs.raw.resize(len as usize, 0);
        recv.read_exact(&mut bufs.raw)
            .await
            .map_err(TransferError::Net)?;
    }
    let mut taken = std::mem::take(bufs);
    let sh2 = sh.clone();
    let (back, ok) = inner
        .blocking(move || {
            let ok = decode_and_write(&sh2, fi, index, len, compressed, &mut taken);
            (taken, ok)
        })
        .await
        .map_err(TransferError::Io)?;
    *bufs = back;
    if ok? {
        sh.leaf_ok(fi, index, len, wire_len);
        Ok(Received::Ok)
    } else {
        sh.requeue(fi, &[index])?;
        Ok(Received::Rejected)
    }
}

/// Decodes a compressed leaf into `bufs.raw` (exactly `len` bytes), verifies it, and
/// writes it (blocking). `Ok(false)`: it does not decode or does not verify.
fn decode_and_write(
    sh: &Shared,
    fi: u32,
    index: u64,
    len: u64,
    compressed: bool,
    bufs: &mut LaneBuffers,
) -> Result<bool, TransferError> {
    if compressed {
        let decoder = match bufs.decoder.as_mut() {
            Some(d) => d,
            None => bufs
                .decoder
                .insert(LeafDecoder::new().map_err(TransferError::Io)?),
        };
        if decoder
            .decode(&bufs.wire, len as usize, &mut bufs.raw)
            .is_err()
        {
            return Ok(false);
        }
    }
    sh.verify_and_write(fi, index, &bufs.raw)
}

/// Turns what the connection and the schedule report into policy samples.
#[derive(Debug)]
struct Meter {
    at: Instant,
    raw: u64,
    path: Option<PathSample>,
    busy: bool,
    last_progress: Instant,
}

impl Meter {
    fn new(sh: &Shared) -> Self {
        let now = Instant::now();
        Self {
            at: now,
            raw: sh.meter().0,
            path: None,
            busy: false,
            last_progress: now,
        }
    }

    fn sample(&mut self, sh: &Shared, conn: &Conn) -> Sample {
        let now = Instant::now();
        let (raw, inflight) = sh.meter();
        let path = conn.path_sample();
        let (path_bytes, sent, lost, changed) = match (self.path, path) {
            (Some(old), Some(new)) if old.path == new.path => (
                Some(new.received_bytes.saturating_sub(old.received_bytes)),
                new.sent_packets.saturating_sub(old.sent_packets),
                new.lost_packets.saturating_sub(old.lost_packets),
                false,
            ),
            // The first sample of the pull, or another path was selected.
            _ => (None, 0, 0, true),
        };
        let raw_bytes = raw.saturating_sub(self.raw);
        let busy_now = inflight > 0;
        // Keep-alives alone (a few bytes) are not progress.
        if raw_bytes > 0 || path_bytes.is_some_and(|b| b >= 4096) || !busy_now {
            self.last_progress = now;
        }
        let busy = busy_now && self.busy;
        let sample = Sample {
            elapsed: now.saturating_duration_since(self.at),
            raw_bytes,
            path_bytes,
            rtt: path.map(|p| p.rtt),
            sent_packets: sent,
            lost_packets: lost,
            busy,
            quiet: if busy {
                now.saturating_duration_since(self.last_progress)
            } else {
                Duration::ZERO
            },
            path_changed: changed,
        };
        self.at = now;
        self.raw = raw;
        self.path = path;
        self.busy = busy_now;
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(size: u64) -> LeafLayout {
        LeafLayout::new(size, LEAF_LOG2_V1).expect("layout")
    }

    fn pull_files(layouts: &[LeafLayout]) -> Vec<PullFile> {
        layouts
            .iter()
            .map(|l| PullFile {
                name: "f".into(),
                layout: *l,
                root: Hash([0; 32]),
                manifest: Mutex::new(None),
            })
            .collect()
    }

    fn all(files: &[LeafLayout]) -> Vec<(u32, Range<u64>)> {
        files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.leaf_count() > 0)
            .map(|(fi, f)| (fi as u32, 0..f.leaf_count()))
            .collect()
    }

    fn drain(q: &mut LeafQueue, files: &[PullFile], budget: u64) -> Vec<Vec<LeafRange>> {
        let mut out = Vec::new();
        while !q.is_empty() {
            out.push(q.take_batch(files, budget));
        }
        assert_eq!(q.leaves, 0);
        out
    }

    #[test]
    fn requests_cover_every_leaf_once_and_share_small_files() {
        let leaf = 1u64 << LEAF_LOG2_V1;
        let layouts = [
            layout(0),
            layout(1),
            layout(10 * leaf + 1),
            layout(5),
            layout(leaf),
        ];
        let files = pull_files(&layouts);
        let mut q = LeafQueue::from_ranges(all(&layouts));
        assert_eq!(q.leaves, 1 + 11 + 1 + 1);
        let b = drain(&mut q, &files, 4 * leaf);
        let mut seen: Vec<(u32, u64)> = Vec::new();
        for batch in &b {
            let leaves: u64 = batch.iter().map(|r| r.end - r.start).sum();
            let bytes: u64 = batch
                .iter()
                .flat_map(|r| (r.start..r.end).map(move |i| (r.file_index, i)))
                .map(|(fi, i)| layouts[fi as usize].leaf_len(i).expect("leaf"))
                .sum();
            assert!(leaves > 0 && bytes <= 4 * leaf, "{batch:?}");
            for r in batch {
                seen.extend((r.start..r.end).map(|i| (r.file_index, i)));
            }
        }
        let expected: Vec<(u32, u64)> = layouts
            .iter()
            .enumerate()
            .flat_map(|(fi, f)| (0..f.leaf_count()).map(move |i| (fi as u32, i)))
            .collect();
        assert_eq!(seen, expected);
        // File 1 (one byte) and the first three leaves of file 2 share a request.
        assert_eq!(b[0].len(), 2);
        // Small files share requests by bytes: 300 files of 10 bytes need 5 requests of
        // at most 64 leaves, not 75 of 4.
        let tiny: Vec<LeafLayout> = (0..300).map(|_| layout(10)).collect();
        let tiny_files = pull_files(&tiny);
        let mut q = LeafQueue::from_ranges(all(&tiny));
        let b = drain(&mut q, &tiny_files, 4 * leaf);
        assert_eq!(b.len(), 5);
        assert!(b.iter().all(|batch| batch.len() <= 64));
        // One leaf per request: still one full leaf at most, never zero.
        let mut q = LeafQueue::from_ranges(all(&layouts));
        let b = drain(&mut q, &files, leaf);
        assert!(b.iter().all(|batch| !batch.is_empty()));
        assert_eq!(b.len(), 11 + 1 + 1, "{b:?}");
    }

    #[test]
    fn reservation_windows_split_ranges() {
        let leaf = 1u64 << LEAF_LOG2_V1;
        let layouts = [layout(20 * leaf), layout(3), layout(5 * leaf + 7)];
        let files = pull_files(&layouts);
        let mut q = LeafQueue::from_ranges(all(&layouts));
        let w = q.take_window(&files, 8 * leaf);
        assert_eq!(leaves_in(&w), 8);
        assert_eq!(q.leaves, 12 + 1 + 6);
        let w = q.take_window(&files, 13 * leaf);
        // The rest of file 0, file 1, and enough of file 2.
        assert_eq!(w.len(), 3, "{w:?}");
        assert_eq!(leaves_in(&w), 12 + 1 + 1);
        let w = q.take_window(&files, u64::MAX);
        assert_eq!(leaves_in(&w), 5);
        assert!(q.is_empty() && q.leaves == 0);
        assert!(q.take_window(&files, leaf).is_empty());
    }

    #[test]
    fn index_set_helpers() {
        let a = IndexSet::from_ranges(vec![0..4, 6..10]).expect("a");
        let b = IndexSet::from_ranges(vec![2..7, 9..20]).expect("b");
        assert_eq!(
            overlap(a.ranges(), b.ranges()).ranges(),
            &[2..4, 6..7, 9..10]
        );
        // a \ b
        assert_eq!(overlap(a.ranges(), &b.missing(20)).ranges(), &[0..2, 7..9]);
        assert_eq!(union(&a, &b), IndexSet::full(20));
        assert!(overlap(a.ranges(), &[]).is_empty());
    }

    #[test]
    fn offers_are_validated() {
        let entry = |size, leaf_log2| synk_proto::peer::FileEntry {
            name: "a".into(),
            size,
            root: Hash([0; 32]),
            leaf_log2,
            modified_at: None,
        };
        let offer = |files| Offer {
            transfer_id: TransferId([1; 16]),
            sent_at: 0,
            files,
            note: None,
            album: None,
        };
        assert_eq!(validate(&offer(vec![entry(5, 18)])), Ok(5));
        assert_eq!(validate(&offer(vec![])), Err(ErrorCode::BadMessage));
        assert_eq!(
            validate(&offer(vec![entry(5, 12)])),
            Err(ErrorCode::Unsupported)
        );
        assert_eq!(
            validate(&offer(vec![entry(u64::MAX, 18)])),
            Err(ErrorCode::TooLarge)
        );
        let many = (0..=MAX_FILES_PER_OFFER).map(|_| entry(1, 18)).collect();
        assert_eq!(validate(&offer(many)), Err(ErrorCode::BadMessage));
    }
}
