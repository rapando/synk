//! Incoming transfers (`docs/PROTOCOL.md` §4.4 "Send, both online", §5).
//!
//! On an `Offer` the receiver validates everything the peer controls (file count, leaf
//! size, sizes, free space), asks the accept policy, reserves sanitised collision-free
//! names by creating `<name>.synkpart` files, and pulls: first each multi-leaf file's
//! manifest (verified against the root), then leaves over several lanes with pipelined
//! requests. Every leaf is verified on arrival before it is written at its offset; a bad
//! leaf is requested again up to [`MAX_REREQUESTS`] times. A complete file is re-hashed
//! from disk, renamed (never over an existing file), reported, and `Delivered` is sent.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use synk_proto::Hash;
use synk_proto::chunking::{CV_LEN, IndexSet, LEAF_LOG2_V1, LeafLayout};
use synk_proto::codec::from_cbor;
use synk_proto::identity::DeviceKey;
use synk_proto::ids::TransferId;
use synk_proto::peer::{
    Accept, Cancel, CancelAck, CancelReason, ControlMessage, Decline, Defer, Delivered,
    Disposition, Encoding, ErrorCode, FileProgress, FrameHeader, FrameKind, LaneRequest, LeafRange,
    LeafRequest, MAX_CVS_PER_MANIFEST_REQUEST, MAX_FILES_PER_OFFER, MAX_ITEMS_PER_LEAF_REQUEST,
    MAX_LEAVES_PER_LEAF_REQUEST, ManifestRequest, Offer, PeerError,
};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinSet;

use super::session::{self, Session};
use super::{AcceptDecision, Inner, TransferError, Tuning, lock};
use crate::events::{
    Direction, FileSummary, PROGRESS_INTERVAL, PauseReason, TransferEvent, TransferState,
};
use crate::files;
use crate::names::{sanitize, unique_name};
use crate::net::{Conn, RecvHalf};
use crate::store::{IncomingRecord, IncomingStatus};
use crate::tree::{verify_leaf, verify_manifest};
use crate::wire::{MAX_ERROR_PAYLOAD, read_lane_header, write_frame};

/// A leaf (or manifest) that fails verification is requested again at most this often;
/// then the transfer is cancelled with `verification_failed` (PROTOCOL §4.5).
pub(crate) const MAX_REREQUESTS: u32 = 3;

/// `Progress` messages go out every this many progress ticks (≤ 2 per second).
const PROGRESS_MESSAGE_TICKS: u32 = 5;

/// Messages for an incoming transfer's task.
#[derive(Debug)]
pub(crate) enum InMsg {
    UserAccept,
    UserCancel,
    PeerCancel(Cancel),
    PeerError(ErrorCode),
    DeliveredAck(Vec<u32>),
    ConnectionLost,
}

/// Live state of one incoming transfer.
#[derive(Debug)]
pub(crate) struct IncomingTransfer {
    pub id: TransferId,
    pub peer: DeviceKey,
    tx: mpsc::UnboundedSender<InMsg>,
    session: Mutex<Option<Arc<Session>>>,
    /// Reserved names (each has a `.synkpart` until saved or removed).
    names: Mutex<Vec<String>>,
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

/// Handles an `Offer` from `s`.
pub(crate) fn on_offer(inner: &Arc<Inner>, s: &Arc<Session>, offer: Offer) {
    let id = offer.transfer_id;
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
        }
        // A repeated offer of a known transfer: task 4 answers with `Resume`.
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
            decision = AcceptDecision::Defer(synk_proto::peer::DeferReason::LowStorage);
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
        names: Mutex::new(Vec::new()),
    });
    lock(&inner.incoming).insert(id, t.clone());
    inner.emit(TransferEvent::Added {
        id,
        direction: Direction::Incoming,
        peer: s.peer,
        files: offer
            .files
            .iter()
            .map(|f| FileSummary {
                name: sanitize(&f.name),
                size: f.size,
            })
            .collect(),
        note: offer.note.as_ref().map(|n| n.as_str().to_string()),
    });
    let open = session::bind(inner, id, &t.session, s);
    let inner2 = inner.clone();
    inner.spawn(run(inner2, t, rx, offer, decision, open));
}

/// How an incoming transfer's task ends (or pauses).
enum End {
    /// Every file saved; waiting for `DeliveredAck` of the files not in the set.
    Saved(HashSet<u32>),
    /// Terminal with partial data removed; `tombstone` if this side sent `Cancel`.
    Stopped {
        state: TransferState,
        tombstone: bool,
    },
    /// Not terminal (partials kept for task 4); only a cancel can follow in task 3.
    Paused(TransferState),
}

fn current_session(t: &IncomingTransfer) -> Option<Arc<Session>> {
    lock(&t.session).clone()
}

/// Runs one incoming transfer to its end.
async fn run(
    inner: Arc<Inner>,
    t: Arc<IncomingTransfer>,
    mut rx: mpsc::UnboundedReceiver<InMsg>,
    offer: Offer,
    decision: AcceptDecision,
    open: bool,
) {
    let mut end = if open {
        drive(&inner, &t, &mut rx, &offer, decision).await
    } else {
        End::Paused(TransferState::Paused(PauseReason::Offline))
    };
    loop {
        match end {
            End::Saved(mut acked) => {
                inner.emit_state(t.id, TransferState::Saved);
                // Wait for the sender to record delivery, then forget everything.
                while acked.len() < offer.files.len() {
                    match rx.recv().await {
                        Some(InMsg::DeliveredAck(files)) => acked.extend(files),
                        Some(InMsg::ConnectionLost) | None => break,
                        Some(_) => {}
                    }
                }
                let _ = inner.store().remove(t.id);
                inner.remove_incoming(&t.id);
                return;
            }
            End::Stopped { state, tombstone } => {
                remove_partials(&inner, &t).await;
                inner.emit_state(t.id, state);
                // With a tombstone, the stored state goes when `CancelAck` arrives.
                if !tombstone {
                    let _ = inner.store().remove(t.id);
                }
                inner.remove_incoming(&t.id);
                return;
            }
            End::Paused(state) => {
                inner.emit_state(t.id, state);
                // Extension point for task 4: resume after reconnecting.
                end = wait_while_paused(&inner, &t, &mut rx).await;
            }
        }
    }
}

async fn remove_partials(inner: &Inner, t: &IncomingTransfer) {
    let names = lock(&t.names).clone();
    let dir = inner.cfg.save_dir.clone();
    let _ = tokio::task::spawn_blocking(move || {
        for name in names {
            // Best effort: a partial that cannot be removed now is retried by task 4's
            // recovery from the stored state.
            let _ = files::remove_part(&dir, &name);
        }
    })
    .await;
}

async fn wait_while_paused(
    inner: &Inner,
    t: &IncomingTransfer,
    rx: &mut mpsc::UnboundedReceiver<InMsg>,
) -> End {
    while let Some(msg) = rx.recv().await {
        match msg {
            InMsg::UserCancel => return user_cancel(inner, t),
            InMsg::PeerCancel(c) => return peer_cancel(t, c),
            _ => {}
        }
    }
    End::Stopped {
        state: TransferState::Cancelled { by_peer: false },
        tombstone: false,
    }
}

fn user_cancel(inner: &Inner, t: &IncomingTransfer) -> End {
    let tombstone = match current_session(t) {
        Some(s) if s.is_open() => {
            inner.send_cancel(&s, t.id, CancelReason::User, None);
            true
        }
        _ => false,
    };
    End::Stopped {
        state: TransferState::Cancelled { by_peer: false },
        tombstone,
    }
}

fn peer_cancel(t: &IncomingTransfer, c: Cancel) -> End {
    if let Some(s) = current_session(t) {
        s.send(ControlMessage::CancelAck(CancelAck { transfer_id: t.id }));
    }
    End::Stopped {
        state: match c.reason {
            CancelReason::User => TransferState::Cancelled { by_peer: true },
            _ => TransferState::Failed(c.code.unwrap_or(ErrorCode::Cancelled)),
        },
        tombstone: false,
    }
}

/// Maps a stopping message during the pull to an end. `None` = keep going.
fn on_message(inner: &Inner, t: &IncomingTransfer, msg: InMsg) -> Option<End> {
    match msg {
        InMsg::UserCancel => Some(user_cancel(inner, t)),
        InMsg::PeerCancel(c) => Some(peer_cancel(t, c)),
        InMsg::PeerError(code) => Some(match code.disposition() {
            Disposition::Pause => End::Paused(TransferState::Paused(PauseReason::Error(code))),
            Disposition::Fail | Disposition::Block => End::Stopped {
                state: TransferState::Failed(code),
                tombstone: false,
            },
        }),
        InMsg::ConnectionLost => Some(End::Paused(TransferState::Paused(PauseReason::Offline))),
        InMsg::UserAccept | InMsg::DeliveredAck(_) => None,
    }
}

/// End for a failed pull: errors this side detected are reported to the peer.
fn end_for(inner: &Inner, t: &IncomingTransfer, e: &TransferError) -> End {
    let state = e.state();
    let local = !matches!(e, TransferError::Peer(_) | TransferError::Net(_));
    let s = current_session(t).filter(|s| s.is_open());
    match (state, e.code()) {
        (TransferState::Failed(code), _) => {
            let tombstone = match (&s, local) {
                (Some(s), true) => {
                    inner.send_cancel(s, t.id, CancelReason::Failed, Some(code));
                    true
                }
                _ => false,
            };
            End::Stopped { state, tombstone }
        }
        (_, Some(code)) => {
            if let (Some(s), true) = (&s, local) {
                s.send_error(Some(t.id), code, "receiver paused");
            }
            End::Paused(state)
        }
        (_, None) => End::Paused(state),
    }
}

async fn drive(
    inner: &Arc<Inner>,
    t: &Arc<IncomingTransfer>,
    rx: &mut mpsc::UnboundedReceiver<InMsg>,
    offer: &Offer,
    decision: AcceptDecision,
) -> End {
    let Some(s) = current_session(t) else {
        return End::Paused(TransferState::Paused(PauseReason::Offline));
    };
    let base = IncomingRecord {
        offer: offer.clone(),
        peer: t.peer,
        save_dir: inner.cfg.save_dir.clone(),
        names: Vec::new(),
        status: IncomingStatus::Deferred,
    };
    if let AcceptDecision::Defer(reason) = decision {
        if let Err(e) = inner.store().save_incoming(t.id, &base) {
            return end_for(inner, t, &TransferError::Store(e));
        }
        s.send(ControlMessage::Defer(Defer {
            transfer_id: t.id,
            reason,
        }));
        inner.emit_state(t.id, TransferState::Paused(PauseReason::Deferred(reason)));
        loop {
            match rx.recv().await {
                Some(InMsg::UserAccept) => break,
                Some(msg) => {
                    if let Some(end) = on_message(inner, t, msg) {
                        return end;
                    }
                }
                None => return End::Paused(TransferState::Paused(PauseReason::Offline)),
            }
        }
    }

    // Reserve names: sanitised, unique on disk and within the send, `.synkpart` created.
    let dir = inner.cfg.save_dir.clone();
    let entries: Vec<(String, u64)> = offer
        .files
        .iter()
        .map(|f| (f.name.clone(), f.size))
        .collect();
    let reserved = tokio::task::spawn_blocking(move || reserve_names(&dir, &entries)).await;
    let names = match reserved {
        Ok(Ok(names)) => names,
        Ok(Err((created, e))) => {
            *lock(&t.names) = created;
            let e = TransferError::Io(e);
            s.send(ControlMessage::Decline(Decline {
                transfer_id: t.id,
                code: e.code().unwrap_or(ErrorCode::Internal),
            }));
            return End::Stopped {
                state: e.state(),
                tombstone: false,
            };
        }
        Err(e) => {
            return end_for(
                inner,
                t,
                &TransferError::Io(std::io::Error::other(e.to_string())),
            );
        }
    };
    *lock(&t.names) = names.clone();
    let record = IncomingRecord {
        names: names.clone(),
        status: IncomingStatus::Accepted,
        ..base
    };
    if let Err(e) = inner.store().save_incoming(t.id, &record) {
        return end_for(inner, t, &TransferError::Store(e));
    }
    s.send(ControlMessage::Accept(Accept { transfer_id: t.id }));
    inner.emit_state(t.id, TransferState::Receiving);

    let pulling = pull(inner, t, &s, offer, names);
    tokio::pin!(pulling);
    // Acknowledgements of files saved while the pull still runs.
    let mut acked = HashSet::new();
    let result = loop {
        tokio::select! {
            r = &mut pulling => break r,
            msg = rx.recv() => match msg {
                Some(InMsg::DeliveredAck(files)) => acked.extend(files),
                Some(msg) => {
                    if let Some(end) = on_message(inner, t, msg) {
                        return end;
                    }
                }
                None => return End::Paused(TransferState::Paused(PauseReason::Offline)),
            },
        }
    };
    match result {
        Ok(()) => {
            let saved = IncomingRecord {
                status: IncomingStatus::Saved,
                ..record
            };
            let _ = inner.store().save_incoming(t.id, &saved);
            End::Saved(acked)
        }
        Err(e) => end_for(inner, t, &e),
    }
}

/// Picks a name per file and creates its partial file. On error returns the names
/// already created (for removal) and the error.
fn reserve_names(
    dir: &std::path::Path,
    entries: &[(String, u64)],
) -> Result<Vec<String>, (Vec<String>, std::io::Error)> {
    let mut taken = HashSet::new();
    let mut names: Vec<String> = Vec::with_capacity(entries.len());
    for (offered, size) in entries {
        let clean = sanitize(offered);
        let mut attempts = 0;
        let name = loop {
            let candidate = unique_name(dir, &clean, &taken);
            match files::create_part(dir, &candidate, *size) {
                Ok(()) => break candidate,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 100 => {
                    // Raced with another writer; try the next free name.
                    taken.insert(candidate.to_lowercase());
                    attempts += 1;
                }
                Err(e) => {
                    for n in &names {
                        let _ = files::remove_part(dir, n);
                    }
                    return Err((names, e));
                }
            }
        };
        taken.insert(name.to_lowercase());
        names.push(name);
    }
    Ok(names)
}

/// One file being pulled.
#[derive(Debug)]
struct PullFile {
    name: String,
    layout: LeafLayout,
    root: Hash,
    /// Verified leaf CVs (empty for files of at most one leaf).
    manifest: Vec<u8>,
}

/// What a lane should do next.
enum Next {
    Batch(Vec<LeafRange>),
    Wait,
    Done,
}

/// Leaf scheduling shared by the lanes and the finisher.
#[derive(Debug, Default)]
struct Sched {
    queue: VecDeque<Vec<LeafRange>>,
    /// Batches requested and not yet fully handled.
    inflight: usize,
    /// Files complete and waiting for the whole-file check.
    pending_final: usize,
    /// Unverified leaves per file.
    missing: Vec<u64>,
    verified: Vec<IndexSet>,
    saved: Vec<bool>,
    /// Files whose verified set changed since the last `Progress` message.
    dirty: Vec<bool>,
    /// Failed verifications per leaf.
    attempts: HashMap<(u32, u64), u32>,
}

/// State of one pull, shared by its lanes, finisher, and progress reporting.
#[derive(Debug)]
struct Pull {
    id: TransferId,
    dir: PathBuf,
    files: Vec<PullFile>,
    sched: Mutex<Sched>,
    notify: Notify,
    /// Open partial files, by file index (closed when the file completes).
    handles: Mutex<HashMap<u32, Arc<File>>>,
    done_bytes: AtomicU64,
    complete_tx: mpsc::UnboundedSender<u32>,
}

impl Pull {
    fn next(&self) -> Next {
        let mut s = lock(&self.sched);
        if let Some(b) = s.queue.pop_front() {
            s.inflight += 1;
            Next::Batch(b)
        } else if s.inflight == 0 && s.pending_final == 0 {
            Next::Done
        } else {
            Next::Wait
        }
    }

    fn batch_done(&self) {
        lock(&self.sched).inflight -= 1;
        self.notify.notify_waiters();
    }

    /// Records a verified, written leaf; queues its file for the final check when it was
    /// the last missing leaf.
    fn leaf_ok(&self, fi: u32, index: u64, len: u64) {
        let complete = {
            let mut s = lock(&self.sched);
            let i = fi as usize;
            if s.verified[i].contains(index) {
                return;
            }
            s.verified[i].insert(index);
            s.missing[i] -= 1;
            s.dirty[i] = true;
            let complete = s.missing[i] == 0;
            if complete {
                s.pending_final += 1;
            }
            complete
        };
        self.done_bytes.fetch_add(len, Ordering::Relaxed);
        if complete {
            let _ = self.complete_tx.send(fi);
        }
    }

    /// Counts a failed verification and queues the leaves again, or gives up.
    fn requeue(&self, fi: u32, leaves: &[u64]) -> Result<(), TransferError> {
        let mut s = lock(&self.sched);
        for &index in leaves {
            let n = s.attempts.entry((fi, index)).or_insert(0);
            *n += 1;
            if *n > MAX_REREQUESTS {
                return Err(TransferError::Verification);
            }
            s.queue.push_back(vec![LeafRange {
                file_index: fi,
                start: index,
                end: index + 1,
            }]);
        }
        drop(s);
        self.notify.notify_waiters();
        Ok(())
    }

    /// The whole-file check found bad leaves in a complete file: unverify and re-pull.
    fn reopen(&self, fi: u32, bad: &[u64]) -> Result<(), TransferError> {
        let layout = self.files[fi as usize].layout;
        {
            let mut s = lock(&self.sched);
            let i = fi as usize;
            let mut verified = IndexSet::new();
            let mut next = 0;
            for &b in bad {
                verified.insert_range(next..b);
                next = b + 1;
            }
            verified.insert_range(next..layout.leaf_count());
            s.verified[i] = verified;
            s.missing[i] = bad.len() as u64;
            s.dirty[i] = true;
            s.pending_final -= 1;
        }
        let lost: u64 = bad.iter().filter_map(|&b| layout.leaf_len(b)).sum();
        self.done_bytes.fetch_sub(lost, Ordering::Relaxed);
        self.requeue(fi, bad)
    }

    fn file_saved(&self, fi: u32) {
        {
            let mut s = lock(&self.sched);
            s.pending_final -= 1;
            s.saved[fi as usize] = true;
            s.dirty[fi as usize] = true;
        }
        self.notify.notify_waiters();
    }

    /// `Progress` entries for files changed since the last call.
    fn take_progress(&self) -> Vec<FileProgress> {
        let mut s = lock(&self.sched);
        let mut out = Vec::new();
        for (i, f) in self.files.iter().enumerate() {
            if std::mem::take(&mut s.dirty[i]) {
                out.push(FileProgress {
                    file_index: i as u32,
                    root: f.root,
                    verified: s.verified[i].clone(),
                    saved: s.saved[i],
                });
            }
        }
        out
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
    fn verify_and_write(&self, fi: u32, index: u64, data: &[u8]) -> Result<bool, TransferError> {
        let f = &self.files[fi as usize];
        let ok = verify_leaf(&f.layout, index, data, &f.manifest, &f.root)
            .map_err(|e| TransferError::Protocol(e.to_string()))?;
        if ok {
            let file = self.handle(fi).map_err(TransferError::Io)?;
            files::write_at(&file, index << f.layout.leaf_log2(), data)
                .map_err(TransferError::Io)?;
        }
        Ok(ok)
    }
}

/// Groups all leaves into requests of up to `per_request` leaves; small files share
/// requests (items may span files).
fn batches(files: &[PullFile], per_request: u64) -> VecDeque<Vec<LeafRange>> {
    let per_request = per_request.clamp(1, MAX_LEAVES_PER_LEAF_REQUEST);
    let mut out = VecDeque::new();
    let mut current: Vec<LeafRange> = Vec::new();
    let mut in_current = 0;
    for (fi, f) in files.iter().enumerate() {
        let count = f.layout.leaf_count();
        let mut start = 0;
        while start < count {
            let take = (per_request - in_current).min(count - start);
            current.push(LeafRange {
                file_index: fi as u32,
                start,
                end: start + take,
            });
            in_current += take;
            start += take;
            if in_current == per_request || current.len() == MAX_ITEMS_PER_LEAF_REQUEST {
                out.push_back(std::mem::take(&mut current));
                in_current = 0;
            }
        }
    }
    if !current.is_empty() {
        out.push_back(current);
    }
    out
}

fn join_error(e: tokio::task::JoinError) -> TransferError {
    TransferError::Io(std::io::Error::other(e.to_string()))
}

/// Pulls every file of an accepted offer; returns when all are saved.
async fn pull(
    inner: &Arc<Inner>,
    t: &Arc<IncomingTransfer>,
    s: &Arc<Session>,
    offer: &Offer,
    names: Vec<String>,
) -> Result<(), TransferError> {
    let tuning = inner.cfg.tuning;
    let mut pull_files = Vec::with_capacity(names.len());
    for (f, name) in offer.files.iter().zip(names) {
        let layout = LeafLayout::new(f.size, f.leaf_log2)
            .map_err(|e| TransferError::Protocol(e.to_string()))?;
        pull_files.push(PullFile {
            name,
            layout,
            root: f.root,
            manifest: Vec::new(),
        });
    }
    fetch_manifests(s.conn(), t.id, &mut pull_files, tuning).await?;
    for (i, f) in pull_files.iter().enumerate() {
        if !f.manifest.is_empty() {
            inner.store().save_manifest(t.id, i as u32, &f.manifest)?;
        }
    }

    let n = pull_files.len();
    let queue = batches(&pull_files, tuning.leaves_per_request);
    let (complete_tx, complete_rx) = mpsc::unbounded_channel();
    let mut sched = Sched {
        missing: pull_files.iter().map(|f| f.layout.leaf_count()).collect(),
        verified: vec![IndexSet::new(); n],
        saved: vec![false; n],
        dirty: vec![false; n],
        ..Sched::default()
    };
    // Empty files have no leaves: they go straight to the final check.
    for (i, f) in pull_files.iter().enumerate() {
        if f.layout.leaf_count() == 0 {
            sched.pending_final += 1;
            let _ = complete_tx.send(i as u32);
        }
    }
    let lane_count = tuning.lanes.max(1).min(queue.len());
    sched.queue = queue;
    let total: u64 = pull_files.iter().map(|f| f.layout.size()).sum();
    let p = Arc::new(Pull {
        id: t.id,
        dir: inner.cfg.save_dir.clone(),
        files: pull_files,
        sched: Mutex::new(sched),
        notify: Notify::new(),
        handles: Mutex::new(HashMap::new()),
        done_bytes: AtomicU64::new(0),
        complete_tx,
    });

    let mut lanes = JoinSet::new();
    for _ in 0..lane_count {
        lanes.spawn(lane(
            p.clone(),
            s.conn().clone(),
            tuning.pipeline_depth.max(1),
        ));
    }
    let finishing = finisher(inner, p.clone(), complete_rx, s);
    tokio::pin!(finishing);
    let mut finished = false;
    let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
    let mut ticks: u32 = 0;
    let mut reported = u64::MAX;
    loop {
        if finished && lanes.is_empty() {
            break;
        }
        tokio::select! {
            Some(r) = lanes.join_next(), if !lanes.is_empty() => r.map_err(join_error)??,
            r = &mut finishing, if !finished => {
                r?;
                finished = true;
            }
            _ = ticker.tick() => {
                ticks = ticks.wrapping_add(1);
                report(inner, &p, s, total, &mut reported, ticks.is_multiple_of(PROGRESS_MESSAGE_TICKS));
            }
        }
    }
    report(inner, &p, s, total, &mut reported, true);
    Ok(())
}

/// Emits a progress event if bytes changed; with `message`, also tells the sender.
///
/// Extension point for task 4: both move behind the durable checkpoint (PROTOCOL §6),
/// so nothing is reported before it is on disk.
fn report(inner: &Inner, p: &Pull, s: &Session, total: u64, reported: &mut u64, message: bool) {
    let done = p.done_bytes.load(Ordering::Relaxed);
    if done != *reported {
        *reported = done;
        inner.emit(TransferEvent::Progress {
            id: p.id,
            done,
            total,
        });
    }
    if message {
        let files = p.take_progress();
        if !files.is_empty() {
            s.send(ControlMessage::Progress(synk_proto::peer::Progress {
                transfer_id: p.id,
                files,
            }));
        }
    }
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

/// Fetches and verifies every multi-leaf file's manifest on one lane, pipelined. A
/// manifest that does not match its root is fetched again, at most [`MAX_REREQUESTS`]
/// times.
async fn fetch_manifests(
    conn: &Conn,
    id: TransferId,
    files: &mut [PullFile],
    tuning: Tuning,
) -> Result<(), TransferError> {
    let mut need: Vec<usize> = (0..files.len())
        .filter(|&i| files[i].layout.leaf_count() >= 2)
        .collect();
    if need.is_empty() {
        return Ok(());
    }
    let (mut send, mut recv) = conn.open().await.map_err(TransferError::Net)?;
    for _attempt in 0..=MAX_REREQUESTS {
        let mut jobs: VecDeque<(usize, u64, u64)> = VecDeque::new();
        for &i in &need {
            let count = files[i].layout.leaf_count();
            files[i].manifest = vec![0u8; (count * CV_LEN) as usize];
            let mut start = 0;
            while start < count {
                let end = (start + MAX_CVS_PER_MANIFEST_REQUEST).min(count);
                jobs.push_back((i, start, end));
                start = end;
            }
        }
        let mut inflight = VecDeque::new();
        loop {
            while inflight.len() < tuning.pipeline_depth.max(1) {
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
            let range = (start * CV_LEN) as usize..(end * CV_LEN) as usize;
            recv.read_exact(&mut files[i].manifest[range])
                .await
                .map_err(TransferError::Net)?;
        }
        need.retain(|&i| {
            verify_manifest(&files[i].layout, &files[i].manifest, &files[i].root).is_err()
        });
        if need.is_empty() {
            send.finish();
            return Ok(());
        }
    }
    Err(TransferError::Verification)
}

/// One lane: request batches (up to `depth` in flight), verify and write each leaf.
async fn lane(p: Arc<Pull>, conn: Conn, depth: usize) -> Result<(), TransferError> {
    let (mut send, mut recv) = conn.open().await.map_err(TransferError::Net)?;
    let mut inflight: VecDeque<Vec<LeafRange>> = VecDeque::new();
    let mut buf = Vec::new();
    loop {
        // Registered before looking at the schedule, so no wake-up is missed.
        let notified = p.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let mut done = false;
        while inflight.len() < depth {
            match p.next() {
                Next::Batch(items) => {
                    let req = LaneRequest::Leaves(LeafRequest {
                        transfer_id: p.id,
                        items: items.clone(),
                        // Compression arrives with task 5; leaves are sent raw.
                        zstd: false,
                    });
                    write_frame(&mut send, &req).await?;
                    inflight.push_back(items);
                }
                Next::Wait => break,
                Next::Done => {
                    done = true;
                    break;
                }
            }
        }
        let Some(items) = inflight.pop_front() else {
            if done {
                break;
            }
            notified.await;
            continue;
        };
        for item in &items {
            for index in item.start..item.end {
                buf = receive_leaf(&p, &mut recv, item.file_index, index, buf).await?;
            }
        }
        p.batch_done();
    }
    send.finish();
    Ok(())
}

/// Reads one leaf frame, verifies it, and writes it (or queues it again).
async fn receive_leaf(
    p: &Arc<Pull>,
    recv: &mut RecvHalf,
    fi: u32,
    index: u64,
    mut buf: Vec<u8>,
) -> Result<Vec<u8>, TransferError> {
    let h = read_lane_header(recv).await?;
    match h.kind {
        FrameKind::Leaf => {}
        FrameKind::Error => return Err(peer_error(recv, &h).await),
        FrameKind::Manifest => {
            return Err(TransferError::Protocol("unexpected manifest frame".into()));
        }
    }
    let layout = p.files[fi as usize].layout;
    let len = layout
        .leaf_len(index)
        .ok_or_else(|| TransferError::Protocol("leaf out of range".into()))?;
    if h.encoding != Encoding::Raw
        || h.file_index != fi
        || h.index != index
        || u64::from(h.raw_len) != len
        || h.wire_len != h.raw_len
    {
        return Err(TransferError::Protocol(format!(
            "unexpected leaf frame {h:?}"
        )));
    }
    buf.resize(len as usize, 0);
    recv.read_exact(&mut buf)
        .await
        .map_err(TransferError::Net)?;
    let p2 = p.clone();
    let (buf, ok) = tokio::task::spawn_blocking(move || {
        let ok = p2.verify_and_write(fi, index, &buf);
        (buf, ok)
    })
    .await
    .map_err(join_error)?;
    if ok? {
        p.leaf_ok(fi, index, len);
    } else {
        p.requeue(fi, &[index])?;
    }
    Ok(buf)
}

/// Checks each complete file from disk, saves it under its final name, and reports
/// delivery in batches. Returns when every file is saved.
async fn finisher(
    inner: &Inner,
    p: Arc<Pull>,
    mut complete_rx: mpsc::UnboundedReceiver<u32>,
    s: &Session,
) -> Result<(), TransferError> {
    let mut saved = 0;
    while saved < p.files.len() {
        let Some(first) = complete_rx.recv().await else {
            return Err(TransferError::Io(std::io::Error::other("pull ended early")));
        };
        let mut ready = vec![first];
        while let Ok(fi) = complete_rx.try_recv() {
            ready.push(fi);
        }
        let mut delivered = Vec::new();
        for fi in ready {
            lock(&p.handles).remove(&fi);
            let p2 = p.clone();
            let checked = tokio::task::spawn_blocking(move || {
                let f = &p2.files[fi as usize];
                let bad = files::check_part(
                    &files::part_path(&p2.dir, &f.name),
                    &f.layout,
                    &f.manifest,
                    &f.root,
                )?;
                if bad.is_empty() {
                    files::finalize(&p2.dir, &f.name).map(|path| (Vec::new(), Some(path)))
                } else {
                    Ok((bad, None))
                }
            })
            .await
            .map_err(join_error)?;
            match checked {
                Ok((_, Some(path))) => {
                    p.file_saved(fi);
                    saved += 1;
                    delivered.push(fi);
                    inner.emit(TransferEvent::FileDone {
                        id: p.id,
                        file_index: fi,
                        path: Some(path),
                    });
                }
                Ok((bad, None)) => p.reopen(fi, &bad)?,
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                    return Err(TransferError::Verification);
                }
                Err(e) => return Err(TransferError::Io(e)),
            }
        }
        if !delivered.is_empty() {
            s.send(ControlMessage::Delivered(Delivered {
                transfer_id: p.id,
                files: delivered,
            }));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(size: u64) -> PullFile {
        PullFile {
            name: String::new(),
            layout: LeafLayout::new(size, LEAF_LOG2_V1).expect("layout"),
            root: Hash([0; 32]),
            manifest: Vec::new(),
        }
    }

    #[test]
    fn batches_cover_every_leaf_once_and_share_small_files() {
        let leaf = 1u64 << LEAF_LOG2_V1;
        let files = vec![file(0), file(1), file(10 * leaf + 1), file(5), file(leaf)];
        let b = batches(&files, 4);
        let mut seen: Vec<(u32, u64)> = Vec::new();
        for batch in &b {
            let n: u64 = batch.iter().map(|r| r.end - r.start).sum();
            assert!(n <= 4 && n > 0);
            for r in batch {
                seen.extend((r.start..r.end).map(|i| (r.file_index, i)));
            }
        }
        let expected: Vec<(u32, u64)> = files
            .iter()
            .enumerate()
            .flat_map(|(fi, f)| (0..f.layout.leaf_count()).map(move |i| (fi as u32, i)))
            .collect();
        assert_eq!(seen, expected);
        // File 1 (one leaf) and the first three leaves of file 2 share a request.
        assert_eq!(b[0].len(), 2);
        let many: Vec<PullFile> = (0..300).map(|_| file(10)).collect();
        assert_eq!(batches(&many, 4).len(), 75);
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
