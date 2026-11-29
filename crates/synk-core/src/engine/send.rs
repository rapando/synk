//! Outgoing transfers (`docs/PROTOCOL.md` §4.4, §6 "Sender").
//!
//! The sender hashes each file once (root + manifest), writes the manifests, the offer
//! with its sources, and its state to the store, and only then offers. From there the
//! transfer's task reacts to the receiver and to its own connection:
//!
//! - every new session with the peer: send the `Offer` again (it is idempotent; the
//!   receiver answers with what it already has: `Accept`, `Defer`, or `Resume`);
//! - `Resume`: check that the sources are still the offered files, answer `ResumeAck`
//!   (continue, or which files are gone);
//! - `Progress` / `Delivered`: record durably, then report;
//! - connection lost: `Paused(Offline)` and ask for a new session.
//!
//! After a restart [`restore`] rebuilds the same task from the store; sources whose
//! size or modification time changed are re-hashed and compared with the offered root.
//!
//! The receiver pulls: every lane request is served by [`serve_lane`], which re-reads
//! each leaf from disk and checks it against the sender's own manifest before sending
//! it, so a file changed after the offer is reported as `SourceChanged` instead of being
//! sent. When the request allows zstd, the leaf is compressed on the blocking pool if
//! its file compresses (decided per file from the first leaves, engine `compress`) and
//! the frame is smaller than the leaf.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use synk_proto::ByteBuf;
use synk_proto::Hash;
use synk_proto::chunking::{IndexSet, LEAF_LOG2_V1, LeafLayout};
use synk_proto::codec::to_cbor;
use synk_proto::identity::DeviceKey;
use synk_proto::ids::{AlbumId, HoldId, TransferId};
use synk_proto::peer::{
    Cancel, CancelAck, CancelReason, ControlMessage, DeferReason, DeliveredAck, Disposition,
    Encoding, ErrorCode, FILE_NAME_MAX_BYTES, FileEntry, FileProgress, FrameHeader, FrameKind,
    LaneRequest, MAX_CVS_PER_MANIFEST_REQUEST, MAX_ITEMS_PER_LEAF_REQUEST,
    MAX_LEAVES_PER_LEAF_REQUEST, Note, Offer, PeerError, ResumeAck,
};
use tokio::sync::mpsc;

use super::compress::{FileCodec, LeafEncoder};
use super::hold::{self, HoldOutcome, PeerPresence};
use super::hold_send::{self, UploadJob, UploadMsg, UploadPlan, segment_bytes};
use super::session::{self, Session};
use super::{FileNameError, Inner, TransferError, lock};
use crate::events::{Direction, FileSummary, PauseReason, Route, TransferEvent, TransferState};
use crate::files::{self, Mtime};
use crate::net::{RecvHalf, SendHalf};
use crate::store::{
    CancelRecord, HoldUpload, ManifestRead, OutgoingRecord, OutgoingState, OutgoingStatus,
    SendIntent, SourceFile, SourceRef, StoreError, TransferStore,
};
use crate::wire::{read_lane_request, write_lane_frame};

/// Messages for an outgoing transfer's task.
#[derive(Debug)]
pub(crate) enum OutMsg {
    Accept,
    Defer(DeferReason),
    Decline(ErrorCode),
    /// The receiver's statement of what it holds, after a reconnect or a pause.
    Resume(Vec<FileProgress>),
    Progress(Vec<FileProgress>),
    Delivered(Vec<u32>),
    PeerCancel(Cancel),
    PeerError(ErrorCode),
    /// A lane could not serve a leaf (source changed or unreadable).
    LaneFailed(ErrorCode),
    UserCancel,
    UserPause,
    UserResume,
    /// A session with the peer exists (new or replacing an older one).
    SessionUp(Arc<Session>),
    /// This session closed.
    ConnectionLost(Arc<Session>),
    /// A dial attempt failed; another follows.
    Unreachable,
    /// The peer can never be reached as a contact (terminal).
    DialFailed(ErrorCode),
    /// The server link (re)connected: presence is current, the hold store reachable.
    LinkUp,
    /// The receiver came online (`true`) or went offline.
    Presence(bool),
    /// A hold ended on the server (sent to every send; the owner acts).
    HoldEnded(HoldId, HoldOutcome),
    /// A report of this send's upload worker (which worker, and what).
    Upload(u64, UploadMsg),
}

/// A hashed file being offered.
#[derive(Debug)]
pub(crate) struct OutFile {
    /// Where it is read from; `None` if this version cannot resolve the source.
    path: Option<PathBuf>,
    layout: LeafLayout,
    root: Hash,
    /// Stored manifest (files of at least two leaves). Replaced when a source that was
    /// unreadable at start-up is checked again.
    manifest: Mutex<Option<Arc<dyn ManifestRead>>>,
    /// The source changed or is gone: never served again.
    failed: AtomicBool,
    /// Whether its leaves are worth compressing.
    codec: FileCodec,
}

/// Live state of one outgoing transfer.
#[derive(Debug)]
pub(crate) struct OutgoingTransfer {
    pub id: TransferId,
    pub peer: DeviceKey,
    tx: mpsc::UnboundedSender<OutMsg>,
    /// Set once hashing (or recovery) finished, before the offer is sent.
    files: OnceLock<Vec<OutFile>>,
    session: Mutex<Option<Arc<Session>>>,
    cancelled: AtomicBool,
    paused: AtomicBool,
    /// The task is waiting for a connection to the peer.
    wants: AtomicBool,
    /// Leaf bytes put on lanes, raw and as sent (this process).
    raw_served: AtomicU64,
    wire_served: AtomicU64,
}

impl OutgoingTransfer {
    pub(crate) fn new(id: TransferId, peer: DeviceKey, tx: mpsc::UnboundedSender<OutMsg>) -> Self {
        Self {
            id,
            peer,
            tx,
            files: OnceLock::new(),
            session: Mutex::new(None),
            cancelled: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            wants: AtomicBool::new(false),
            raw_served: AtomicU64::new(0),
            wire_served: AtomicU64::new(0),
        }
    }

    pub(crate) fn send(&self, msg: OutMsg) {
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

    /// The send ended or was cancelled.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Files, if this transfer may be served to `peer` now; otherwise the error to
    /// answer the lane with.
    fn servable(&self, peer: &DeviceKey) -> Result<&[OutFile], ErrorCode> {
        if self.peer != *peer || self.cancelled.load(Ordering::SeqCst) {
            return Err(ErrorCode::UnknownTransfer);
        }
        if self.paused.load(Ordering::SeqCst) {
            return Err(ErrorCode::Paused);
        }
        // Not hashed or checked yet: ask again in a moment.
        self.files.get().map(Vec::as_slice).ok_or(ErrorCode::Busy)
    }
}

/// The name offered for `path`: its file name (lossy UTF-8), at most 255 bytes.
pub(crate) fn offered_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    if name.len() <= FILE_NAME_MAX_BYTES {
        return name;
    }
    let mut end = FILE_NAME_MAX_BYTES;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].to_string()
}

/// The part of `name` after its last dot, if it has a dot.
fn extension_of(name: &str) -> Option<&str> {
    name.rsplit_once('.').map(|(_, e)| e)
}

/// The name offered for `path` when the sender chose `custom` (PROTOCOL §6 "Sender"):
/// the trimmed name, which must be non-empty, free of `/`, `\\` and control
/// characters, not `.` or `..`, at most 255 bytes (refused, never truncated), and carry
/// the same extension as the file's own name (case-sensitive; no extension stays no
/// extension).
pub fn checked_offered_name(path: &Path, custom: &str) -> Result<String, FileNameError> {
    let name = custom.trim();
    if name.is_empty() {
        return Err(FileNameError::Empty);
    }
    if name.contains(['/', '\\']) {
        return Err(FileNameError::Separator);
    }
    if name.chars().any(char::is_control) {
        return Err(FileNameError::Control);
    }
    if name == "." || name == ".." {
        return Err(FileNameError::Dots);
    }
    if name.len() > FILE_NAME_MAX_BYTES {
        return Err(FileNameError::TooLong {
            max: FILE_NAME_MAX_BYTES,
        });
    }
    let original = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if extension_of(name) != extension_of(&original) {
        return Err(FileNameError::Extension);
    }
    Ok(name.to_string())
}

/// The name offered for a source: the sender's choice when there is one (checked), else
/// the file's own name.
pub(crate) fn offered_name_for(path: &Path, custom: Option<&str>) -> Result<String, FileNameError> {
    match custom {
        Some(c) => checked_offered_name(path, c),
        None => Ok(offered_name(path)),
    }
}

/// Bytes covered by `verified` leaves of `layout`.
pub(crate) fn verified_bytes(layout: &LeafLayout, verified: &IndexSet) -> u64 {
    let n = layout.leaf_count();
    verified
        .ranges()
        .iter()
        .map(|r| {
            let (start, end) = (r.start.min(n), r.end.min(n));
            match (
                layout.leaf_range(start),
                end.checked_sub(1).and_then(|l| layout.leaf_range(l)),
            ) {
                (Some(first), Some(last)) if start < end => last.end - first.start,
                _ => 0,
            }
        })
        .sum()
}

/// Bytes of a file that are on the server in `hold`.
fn held_bytes(layout: &LeafLayout, hold: Option<&HoldUpload>) -> u64 {
    match hold {
        Some(h) if h.ready() => layout.size(),
        Some(h) => segment_bytes(layout, &h.uploaded),
        None => 0,
    }
}

fn source_error(e: std::io::Error) -> TransferError {
    match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::UnexpectedEof => {
            TransferError::SourceChanged
        }
        _ => TransferError::SourceUnavailable(e),
    }
}

pub(super) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// How an outgoing transfer's task ends.
enum End {
    /// Terminal: emit the state, forget the transfer and its stored state.
    Done(TransferState),
    /// Terminal after this side cancelled: the stored tombstone stays until the peer's
    /// `CancelAck`.
    Tombstone(TransferState),
}

/// How an outgoing transfer's task starts.
pub(crate) enum Start {
    /// A new send: hash, record, offer.
    New {
        paths: Vec<PathBuf>,
        summaries: Vec<FileSummary>,
        note: Option<Note>,
        album: Option<AlbumId>,
    },
    /// A send found in the store at start-up.
    Stored {
        record: OutgoingRecord,
        state: OutgoingState,
    },
}

/// Continues a stored send after a restart (PROTOCOL §6 "Recovery").
pub(crate) fn restore(
    inner: &Arc<Inner>,
    id: TransferId,
    record: OutgoingRecord,
    state: Option<OutgoingState>,
) {
    let n = record.offer.files.len();
    // No (or unusable) state: offered, nothing known to be delivered. The receiver's
    // `Resume` brings the rest back.
    let state = state
        .filter(|s| s.files.len() == n)
        .unwrap_or_else(|| OutgoingState::new(n));
    let holds: Vec<HoldId> = state
        .files
        .iter()
        .filter_map(|f| f.hold.as_ref().map(|h| h.hold_id))
        .collect();
    if let Some(cancel) = state.cancel {
        // Cancelled before the restart; the peer has not confirmed.
        inner.add_tombstone(id, record.peer, cancel);
        session::want_session(inner, record.peer);
        if !holds.is_empty() {
            // Stopped between the tombstone and the request to delete its holds.
            let inner2 = inner.clone();
            inner.spawn(async move { hold::queue_deletes(&inner2, holds).await });
        }
        return;
    }
    if let Some(rt) = &inner.hold {
        for h in holds {
            rt.own(h);
        }
    }
    let (tx, rx) = mpsc::unbounded_channel();
    let t = Arc::new(OutgoingTransfer::new(id, record.peer, tx));
    lock(&inner.outgoing).insert(id, t.clone());
    inner.emit(TransferEvent::Added {
        id,
        direction: Direction::Outgoing,
        peer: record.peer,
        files: record
            .offer
            .files
            .iter()
            .map(|f| FileSummary {
                name: f.name.clone(),
                size: f.size,
            })
            .collect(),
        note: record.offer.note.as_ref().map(|n| n.as_str().to_string()),
        album: record.offer.album,
    });
    inner.spawn(run(inner.clone(), t, rx, Start::Stored { record, state }));
}

/// Continues a send that was stopped while its files were being hashed (only its
/// intent was stored): the files are hashed again and offered (PROTOCOL §6 "Sender").
/// A file that is gone by now fails the send as during the first attempt.
pub(crate) fn restore_intent(inner: &Arc<Inner>, id: TransferId, intent: SendIntent) {
    let (tx, rx) = mpsc::unbounded_channel();
    let t = Arc::new(OutgoingTransfer::new(id, intent.peer, tx));
    lock(&inner.outgoing).insert(id, t.clone());
    let inner2 = inner.clone();
    inner.spawn(async move {
        // A source this version cannot resolve is an empty path: hashing it fails.
        let paths: Vec<PathBuf> = intent
            .sources
            .iter()
            .map(|s| s.path.clone().unwrap_or_default())
            .collect();
        // The name chosen at send time; a stored name that no longer checks (cannot
        // happen for one this version wrote) falls back to the file's own.
        let names: Vec<String> = intent
            .sources
            .iter()
            .zip(&paths)
            .map(|(s, p)| {
                offered_name_for(p, s.name.as_deref()).unwrap_or_else(|_| offered_name(p))
            })
            .collect();
        let mut summaries = Vec::with_capacity(paths.len());
        for (path, name) in paths.iter().zip(names) {
            let size = tokio::fs::metadata(path)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            summaries.push(FileSummary { name, size });
        }
        inner2.emit(TransferEvent::Added {
            id,
            direction: Direction::Outgoing,
            peer: intent.peer,
            files: summaries.clone(),
            note: intent.note.as_ref().map(|n| n.as_str().to_string()),
            album: intent.album,
        });
        inner2.emit_state(id, TransferState::Sending);
        let start = Start::New {
            paths,
            summaries,
            note: intent.note,
            album: intent.album,
        };
        run(inner2.clone(), t, rx, start).await;
    });
}

/// Runs one outgoing transfer to its end.
pub(crate) async fn run(
    inner: Arc<Inner>,
    t: Arc<OutgoingTransfer>,
    mut rx: mpsc::UnboundedReceiver<OutMsg>,
    start: Start,
) {
    let end = drive(&inner, &t, &mut rx, start).await;
    t.wants.store(false, Ordering::SeqCst);
    t.cancelled.store(true, Ordering::SeqCst);
    // Out of the table first: from here on the session answers for this transfer (a
    // repeated `Delivered` or a `Cancel` is acknowledged there). What was already
    // queued for the task is answered below.
    inner.remove_outgoing(&t.id);
    let (state, keep) = match end {
        End::Done(state) => (state, false),
        End::Tombstone(state) => (state, true),
    };
    inner.emit_state(t.id, state);
    // Messages that were queued for the task when it ended get the answer the session
    // gives for a transfer that is gone.
    let tombstone = inner.tombstone(&t.id).filter(|_| keep);
    let mut session = lock(&t.session).clone();
    while let Ok(msg) = rx.try_recv() {
        if let OutMsg::SessionUp(s) = msg {
            // A session the task never got to use: the cancellation goes out on it.
            if let Some(tomb) = &tombstone {
                s.send(Inner::cancel_message(t.id, &tomb.cancel));
            }
            session = Some(s);
            continue;
        }
        let Some(s) = &session else {
            continue;
        };
        match msg {
            OutMsg::PeerCancel(_) => {
                s.send(ControlMessage::CancelAck(CancelAck { transfer_id: t.id }));
            }
            OutMsg::Delivered(files) => {
                s.send(ControlMessage::DeliveredAck(DeliveredAck {
                    transfer_id: t.id,
                    files,
                }));
            }
            OutMsg::Resume(_) => {
                let error = if tombstone.is_some() {
                    ErrorCode::Cancelled
                } else {
                    ErrorCode::UnknownTransfer
                };
                s.send(ControlMessage::ResumeAck(ResumeAck {
                    transfer_id: t.id,
                    error: Some(error),
                    unavailable: Vec::new(),
                }));
            }
            _ => {}
        }
    }
    if !keep {
        inner.forget(t.id).await;
    }
}

async fn drive(
    inner: &Arc<Inner>,
    t: &Arc<OutgoingTransfer>,
    rx: &mut mpsc::UnboundedReceiver<OutMsg>,
    start: Start,
) -> End {
    let (record, st, shown, stored) = match start {
        Start::New {
            paths,
            summaries,
            note,
            album,
        } => {
            let prepared = tokio::select! {
                r = prepare(inner, t, paths, summaries, note, album) => r,
                // Only a cancel matters before the offer exists; a pause is remembered.
                end = until_cancel(t, rx) => return end,
            };
            match prepared {
                Ok((record, st)) => (record, st, TransferState::Sending, false),
                // Nothing durable exists yet, so there is nothing to retry from: the
                // send fails and can be sent again.
                Err(e) => {
                    let code = e.code().unwrap_or(ErrorCode::Internal);
                    return End::Done(TransferState::Failed(code));
                }
            }
        }
        Start::Stored { record, state } => {
            t.paused.store(state.paused, Ordering::SeqCst);
            let shown = if state.paused {
                TransferState::Paused(PauseReason::User)
            } else {
                TransferState::Paused(PauseReason::Offline)
            };
            inner.emit_state(t.id, shown);
            (record, state, shown, true)
        }
    };
    let layouts: Vec<LeafLayout> = record
        .offer
        .files
        .iter()
        .filter_map(|f| LeafLayout::new(f.size, f.leaf_log2).ok())
        .collect();
    if layouts.len() != record.offer.files.len() {
        return End::Done(TransferState::Failed(ErrorCode::Internal));
    }
    let total = layouts.iter().map(LeafLayout::size).sum();
    let mut task = Task {
        inner,
        t,
        record,
        st,
        layouts,
        total,
        session: None,
        shown,
        wire_reported: (0, 0),
        upload: None,
        upload_waiting: false,
        alone_since: None,
        hold_reported: None,
        expiry_check: None,
        upload_generation: 0,
        reoffer_at: None,
        reoffer_delay: inner.cfg.retry.error_min,
    };
    if stored {
        if let Some(end) = task.recover().await {
            task.release_holds().await;
            return end;
        }
        task.report_progress();
    }
    let end = task.run(rx).await;
    task.stop_upload();
    task.release_holds().await;
    end
}

/// Before the offer exists: remember a pause, end on a cancel.
async fn until_cancel(t: &OutgoingTransfer, rx: &mut mpsc::UnboundedReceiver<OutMsg>) -> End {
    while let Some(msg) = rx.recv().await {
        match msg {
            OutMsg::UserCancel => break,
            OutMsg::UserPause => t.paused.store(true, Ordering::SeqCst),
            OutMsg::UserResume => t.paused.store(false, Ordering::SeqCst),
            _ => {}
        }
    }
    End::Done(TransferState::Cancelled { by_peer: false })
}

fn join_error(e: std::io::Error) -> TransferError {
    TransferError::Io(e)
}

/// Hashes every file (streaming, one leaf in memory) and writes manifests, record, and
/// state to the store, in that order: the record is the commit point.
async fn prepare(
    inner: &Arc<Inner>,
    t: &Arc<OutgoingTransfer>,
    paths: Vec<PathBuf>,
    summaries: Vec<FileSummary>,
    note: Option<Note>,
    album: Option<AlbumId>,
) -> Result<(OutgoingRecord, OutgoingState), TransferError> {
    let id = t.id;
    let mut out_files = Vec::with_capacity(paths.len());
    let mut entries = Vec::with_capacity(paths.len());
    let mut sources = Vec::with_capacity(paths.len());
    for (i, (path, summary)) in paths.into_iter().zip(&summaries).enumerate() {
        // Recorded absolute, so a restart from another working directory finds it.
        let path = std::path::absolute(&path).unwrap_or(path);
        let p = path.clone();
        let h = inner
            .blocking(move || files::hash_file(&p, LEAF_LOG2_V1))
            .await
            .map_err(join_error)?
            .map_err(source_error)?;
        let index = i as u32;
        let manifest = if h.manifest.is_empty() {
            None
        } else {
            let cvs = h.manifest;
            inner
                .store_op(move |s| {
                    s.save_manifest(id, index, &cvs)?;
                    s.manifest(id, index)
                })
                .await?
        };
        entries.push(FileEntry {
            name: summary.name.clone(),
            size: h.layout.size(),
            root: h.root,
            leaf_log2: h.layout.leaf_log2(),
            modified_at: h.modified_at,
        });
        sources.push(SourceFile {
            reference: SourceRef {
                path: Some(path.clone()),
                // The chosen name is kept beside the path, so "Send again" and a
                // reader of `source.cbor` see it; the offer's `FileEntry.name` is
                // what resumes.
                name: (summary.name != offered_name(&path)).then(|| summary.name.clone()),
                ..SourceRef::default()
            },
            size: h.layout.size(),
            mtime: h.mtime,
        });
        out_files.push(OutFile {
            path: Some(path),
            layout: h.layout,
            root: h.root,
            manifest: Mutex::new(manifest),
            failed: AtomicBool::new(false),
            codec: FileCodec::new(&summary.name, h.layout.size()),
        });
    }
    let record = OutgoingRecord {
        offer: Offer {
            transfer_id: id,
            sent_at: unix_now(),
            files: entries,
            note,
            album,
        },
        peer: t.peer,
        sources,
    };
    let mut st = OutgoingState::new(record.offer.files.len());
    st.paused = t.paused.load(Ordering::SeqCst);
    let (r, s) = (record.clone(), st.clone());
    inner
        .store_op(move |store| {
            store.save_outgoing(id, &r)?;
            store.save_outgoing_state(id, &s)
        })
        .await?;
    // Set exactly once, here or in `Task::recover`.
    let _ = t.files.set(out_files);
    Ok((record, st))
}

/// Result of checking one source file after a restart or before resuming.
enum Checked {
    /// Still the offered file. `mtime` is set when it had to be re-hashed to know.
    Same {
        manifest: Option<Arc<dyn ManifestRead>>,
        mtime: Option<Option<Mtime>>,
    },
    /// Different content, another size, or gone.
    Changed,
    /// Cannot be read right now.
    Unavailable,
}

/// Checks that `source` is still the file offered as `entry` (blocking). Size and
/// modification time decide quickly; when the time differs or the stored manifest is
/// unusable the file is hashed again and its root compared, so a mere `touch` does not
/// fail a transfer and a real change always does.
fn check_source(
    store: &dyn TransferStore,
    id: TransferId,
    index: u32,
    entry: &FileEntry,
    layout: &LeafLayout,
    source: Option<&SourceFile>,
) -> Checked {
    let Some(source) = source else {
        return Checked::Changed;
    };
    let Some(path) = source.reference.path.as_ref() else {
        return Checked::Unavailable;
    };
    let (size, mtime) = match files::source_meta(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Checked::Changed,
        Err(_) => return Checked::Unavailable,
    };
    if size != entry.size {
        return Checked::Changed;
    }
    let stored = if layout.leaf_count() >= 2 {
        match store.manifest(id, index) {
            Ok(Some(m)) if files::stored_manifest_ok(layout, m.as_ref(), &entry.root) => Some(m),
            Ok(_) => None,
            Err(_) => return Checked::Unavailable,
        }
    } else {
        None
    };
    let manifest_usable = layout.leaf_count() < 2 || stored.is_some();
    if manifest_usable && mtime == source.mtime {
        return Checked::Same {
            manifest: stored,
            mtime: None,
        };
    }
    let hashed = match files::hash_file(path, entry.leaf_log2) {
        Ok(h) => h,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::UnexpectedEof
            ) =>
        {
            return Checked::Changed;
        }
        Err(_) => return Checked::Unavailable,
    };
    if hashed.root != entry.root || hashed.layout.size() != entry.size {
        return Checked::Changed;
    }
    let manifest = if hashed.manifest.is_empty() {
        None
    } else {
        let saved = store
            .save_manifest(id, index, &hashed.manifest)
            .and_then(|()| store.manifest(id, index));
        match saved {
            Ok(m) => m,
            Err(_) => return Checked::Unavailable,
        }
    };
    Checked::Same {
        manifest,
        mtime: Some(hashed.mtime),
    }
}

/// The task state of one outgoing transfer once its record exists.
struct Task<'a> {
    inner: &'a Arc<Inner>,
    t: &'a Arc<OutgoingTransfer>,
    record: OutgoingRecord,
    st: OutgoingState,
    layouts: Vec<LeafLayout>,
    total: u64,
    session: Option<Arc<Session>>,
    /// The last state emitted.
    shown: TransferState,
    /// Raw and wire bytes last reported in a `Compression` event.
    wire_reported: (u64, u64),
    /// The running upload to the hold store.
    upload: Option<tokio::task::AbortHandle>,
    /// The upload waits for the server.
    upload_waiting: bool,
    /// Since when the send has had no connection to the receiver.
    alone_since: Option<tokio::time::Instant>,
    /// Bytes last reported in a `HoldProgress` event.
    hold_reported: Option<(u64, u64)>,
    /// When to ask the server about holds whose time has passed.
    expiry_check: Option<tokio::time::Instant>,
    /// Counts upload workers, so a stopped worker's last words are told apart.
    upload_generation: u64,
    /// When to offer again, after the receiver could not take the offer for a reason it
    /// may get over (`Error` with a Pause code before `Accept`), and the delay after
    /// that (`Retry::error_min` doubling to `error_max`; back to the minimum on a new
    /// session).
    reoffer_at: Option<tokio::time::Instant>,
    reoffer_delay: std::time::Duration,
}

/// How often the server is asked about a hold whose expiry time has passed without
/// news of it (the event stream normally brings `HoldExpired` or `HoldDelivered`).
const EXPIRY_POLL: std::time::Duration = std::time::Duration::from_secs(60);

impl Task<'_> {
    fn set_state(&mut self, state: TransferState) {
        if self.shown != state {
            self.shown = state;
            self.inner.emit_state(self.t.id, state);
        }
    }

    async fn save(&self) -> Result<(), StoreError> {
        let (id, st) = (self.t.id, self.st.clone());
        self.inner
            .store_op(move |s| s.save_outgoing_state(id, &st))
            .await
    }

    /// Saves the state; a failure is shown as a retryable pause and returned.
    async fn save_or_pause(&mut self) -> bool {
        match self.save().await {
            Ok(()) => true,
            Err(e) => {
                let state = TransferError::Store(e).state();
                self.set_state(state);
                false
            }
        }
    }

    fn open_session(&self) -> Option<&Arc<Session>> {
        self.session.as_ref().filter(|s| s.is_open())
    }

    fn done_bytes(&self) -> u64 {
        self.st
            .files
            .iter()
            .zip(&self.layouts)
            .map(|(f, layout)| {
                if f.delivered {
                    layout.size()
                } else {
                    // What the receiver confirmed, or what is on the server for it.
                    verified_bytes(layout, &f.verified).max(held_bytes(layout, f.hold.as_ref()))
                }
            })
            .sum()
    }

    /// Bytes on the server and bytes of the files that have a hold.
    fn hold_bytes(&self) -> Option<(u64, u64)> {
        let mut any = false;
        let (mut done, mut total) = (0, 0);
        for (f, layout) in self.st.files.iter().zip(&self.layouts) {
            if let Some(h) = &f.hold {
                any = true;
                done += held_bytes(layout, Some(h));
                total += layout.size();
            }
        }
        any.then_some((done, total))
    }

    fn report_progress(&mut self) {
        self.inner.emit(TransferEvent::Progress {
            id: self.t.id,
            done: self.done_bytes(),
            total: self.total,
        });
        let wire = (
            self.t.raw_served.load(Ordering::SeqCst),
            self.t.wire_served.load(Ordering::SeqCst),
        );
        if wire != self.wire_reported {
            self.wire_reported = wire;
            self.inner.emit(TransferEvent::Compression {
                id: self.t.id,
                raw_bytes: wire.0,
                wire_bytes: wire.1,
            });
        }
        let held = self.hold_bytes();
        if let Some((done, total)) = held
            && self.hold_reported != held
        {
            self.inner.emit(TransferEvent::HoldProgress {
                id: self.t.id,
                done,
                total,
            });
        }
        self.hold_reported = held;
    }

    /// Every file is delivered or can no longer be sent.
    fn finished(&self) -> bool {
        self.st
            .files
            .iter()
            .all(|f| f.delivered || f.failed.is_some())
    }

    fn first_failure(&self) -> Option<ErrorCode> {
        self.st.files.iter().find_map(|f| f.failed)
    }

    fn final_state(&self) -> TransferState {
        match self.first_failure() {
            Some(code) => TransferState::Failed(code),
            None => TransferState::Delivered,
        }
    }

    /// Marks `index` as no longer sendable (in memory; the caller saves).
    fn fail_file(&mut self, index: usize, code: ErrorCode) {
        if self.st.files[index].failed.is_none() && !self.st.files[index].delivered {
            self.st.files[index].failed = Some(code);
            if let Some(f) = self.t.files.get().and_then(|f| f.get(index)) {
                f.failed.store(true, Ordering::SeqCst);
            }
            self.inner.emit(TransferEvent::FileFailed {
                id: self.t.id,
                file_index: index as u32,
                code,
            });
        }
    }

    /// Checks the sources of every file still to be delivered. Returns the files found
    /// changed (now marked failed) and whether any is unreadable for the moment.
    async fn check_sources(&mut self) -> (Vec<u32>, bool, Vec<Option<Arc<dyn ManifestRead>>>) {
        let mut changed = Vec::new();
        let mut unavailable = false;
        let mut manifests = vec![None; self.layouts.len()];
        let mut sources_changed = false;
        for (i, slot) in manifests.iter_mut().enumerate() {
            if self.st.files[i].delivered || self.st.files[i].failed.is_some() {
                continue;
            }
            let (id, index) = (self.t.id, i as u32);
            let entry = self.record.offer.files[i].clone();
            let layout = self.layouts[i];
            let source = self.record.sources.get(i).cloned();
            let store = self.inner.cfg.store.clone();
            let checked = self
                .inner
                .blocking(move || {
                    check_source(store.as_ref(), id, index, &entry, &layout, source.as_ref())
                })
                .await
                .unwrap_or(Checked::Unavailable);
            match checked {
                Checked::Same { manifest, mtime } => {
                    *slot = manifest;
                    if let (Some(mtime), Some(source)) = (mtime, self.record.sources.get_mut(i)) {
                        source.mtime = mtime;
                        sources_changed = true;
                    }
                }
                Checked::Changed => {
                    self.fail_file(i, ErrorCode::SourceChanged);
                    changed.push(index);
                }
                Checked::Unavailable => unavailable = true,
            }
        }
        if sources_changed {
            // Remember the new modification time, so the next check is quick again.
            let (id, record) = (self.t.id, self.record.clone());
            let _ = self
                .inner
                .store_op(move |s| s.save_outgoing(id, &record))
                .await;
        }
        (changed, unavailable, manifests)
    }

    /// After a restart: check the sources, rebuild what the lanes serve from. Returns
    /// the end if nothing is left to send.
    async fn recover(&mut self) -> Option<End> {
        if self.st.status == OutgoingStatus::Delivered || self.finished() {
            // Stopped between recording the last delivery and removing the record.
            return Some(End::Done(self.final_state()));
        }
        let (changed, _unavailable, manifests) = self.check_sources().await;
        let out_files: Vec<OutFile> = self
            .layouts
            .iter()
            .zip(&self.record.offer.files)
            .zip(manifests)
            .enumerate()
            .map(|(i, ((layout, entry), manifest))| OutFile {
                path: self
                    .record
                    .sources
                    .get(i)
                    .and_then(|s| s.reference.path.clone()),
                layout: *layout,
                root: entry.root,
                manifest: Mutex::new(manifest),
                failed: AtomicBool::new(self.st.files[i].failed.is_some()),
                codec: FileCodec::new(&entry.name, entry.size),
            })
            .collect();
        let _ = self.t.files.set(out_files);
        if !changed.is_empty() {
            self.save_or_pause().await;
        }
        self.end_if_nothing_left().await
    }

    /// When every remaining file failed, the transfer fails as a whole and the receiver
    /// is told with `Cancel` (kept as a tombstone until it confirms).
    async fn end_if_nothing_left(&mut self) -> Option<End> {
        if !self.finished() {
            return None;
        }
        match self.first_failure() {
            Some(code) => Some(self.cancel(CancelReason::Failed, Some(code)).await),
            None => Some(End::Done(TransferState::Delivered)),
        }
    }

    /// Cancels from this side: tombstone first, then tell the peer (now, or after the
    /// next reconnect).
    async fn cancel(&mut self, reason: CancelReason, code: Option<ErrorCode>) -> End {
        self.t.cancelled.store(true, Ordering::SeqCst);
        let record = CancelRecord { reason, code };
        self.st.cancel = Some(record);
        let state = match reason {
            CancelReason::User => TransferState::Cancelled { by_peer: false },
            _ => TransferState::Failed(code.unwrap_or(ErrorCode::Cancelled)),
        };
        let message = Inner::cancel_message(self.t.id, &record);
        if self.save().await.is_err() {
            // No tombstone can be kept: tell the peer if it is there, and forget.
            if let Some(s) = self.open_session() {
                s.send(message);
            }
            return End::Done(state);
        }
        self.inner.add_tombstone(self.t.id, self.t.peer, record);
        // The task may not have been told yet of a session that already exists.
        let live = self
            .open_session()
            .cloned()
            .or_else(|| session::live_session(self.inner, &self.t.peer));
        match live {
            Some(s) => s.send(message),
            None => session::want_session(self.inner, self.t.peer),
        }
        End::Tombstone(state)
    }

    fn peer_cancel(&self, c: &Cancel) -> End {
        if let Some(s) = &self.session {
            s.send(ControlMessage::CancelAck(CancelAck {
                transfer_id: self.t.id,
            }));
        }
        End::Done(match c.reason {
            CancelReason::User => TransferState::Cancelled { by_peer: true },
            _ => TransferState::Failed(c.code.unwrap_or(ErrorCode::Cancelled)),
        })
    }

    /// Asks for a connection unless the transfer is paused by the user.
    fn seek_session(&mut self) {
        let wants = !self.st.paused;
        self.t.wants.store(wants, Ordering::SeqCst);
        if wants {
            session::want_session(self.inner, self.t.peer);
        }
    }

    /// A session with the peer exists: offer (again). The receiver answers with what
    /// it has: `Accept`, `Defer`, `Resume`, or `Cancel`.
    fn on_session(&mut self, s: Arc<Session>) {
        if self.session.as_ref().is_some_and(|x| Arc::ptr_eq(x, &s)) {
            return;
        }
        if !session::bind(self.inner, self.t.id, &self.t.session, &s) {
            // Closed already; its `ConnectionLost` may have been sent before this task
            // was bound to it, so ask again here.
            *lock(&self.t.session) = None;
            self.session = None;
            self.seek_session();
            return;
        }
        self.session = Some(s.clone());
        // The receiver is here: whatever is left goes direct (PROTOCOL §4.4 "Held →
        // Direct"). What is already on the server stays until the files are delivered.
        self.stop_upload();
        self.alone_since = None;
        self.reoffer_at = None;
        self.reoffer_delay = self.inner.cfg.retry.error_min;
        if self.st.paused {
            s.send_error(Some(self.t.id), ErrorCode::Paused, "paused by the sender");
        } else {
            s.send(ControlMessage::Offer(self.record.offer.clone()));
        }
    }

    async fn run(&mut self, rx: &mut mpsc::UnboundedReceiver<OutMsg>) -> End {
        match session::live_session(self.inner, &self.t.peer) {
            Some(s) => self.on_session(s),
            None => self.seek_session(),
        }
        self.schedule_expiry_check();
        self.steer();
        loop {
            let msg = match self.next_deadline() {
                Some(at) => tokio::select! {
                    msg = rx.recv() => msg,
                    () = tokio::time::sleep_until(at) => {
                        self.on_timer();
                        self.steer();
                        continue;
                    }
                },
                None => rx.recv().await,
            };
            let Some(msg) = msg else { break };
            if let Some(end) = self.handle(msg).await {
                return end;
            }
            self.steer();
        }
        End::Done(TransferState::Cancelled { by_peer: false })
    }

    /// Every file still to deliver waits on the server: the earliest expiry.
    fn held_until(&self) -> Option<i64> {
        let mut earliest: Option<i64> = None;
        for f in &self.st.files {
            if f.delivered || f.failed.is_some() {
                continue;
            }
            let expires = f.hold.as_ref().and_then(|h| h.expires_at)?;
            earliest = Some(earliest.map_or(expires, |e| e.min(expires)));
        }
        earliest
    }

    fn stop_upload(&mut self) {
        if let Some(worker) = self.upload.take() {
            worker.abort();
        }
        self.upload_waiting = false;
    }

    /// Shows what the send is doing while it has no connection to the receiver.
    fn show_alone(&mut self) {
        if self.st.paused {
            return;
        }
        if let Some(expires_at) = self.held_until() {
            self.set_state(TransferState::Held { expires_at });
        } else if self.upload.is_some() && !self.upload_waiting {
            self.set_state(TransferState::Sending);
        } else {
            self.set_state(TransferState::Paused(PauseReason::Offline));
        }
    }

    /// Starts or stops the upload to the hold store as the situation asks (PROTOCOL
    /// §4.4 "Route changes"): with a connection the receiver pulls direct; without one
    /// the send is uploaded at once when the receiver is known to be offline, and after
    /// the grace time otherwise.
    fn steer(&mut self) {
        let Some(rt) = self.inner.hold.clone() else {
            return;
        };
        if self.open_session().is_some() {
            self.alone_since = None;
            self.stop_upload();
            return;
        }
        let since = *self
            .alone_since
            .get_or_insert_with(tokio::time::Instant::now);
        if self.st.paused || self.t.files.get().is_none() || self.finished() {
            self.stop_upload();
            return;
        }
        if self.held_until().is_some() {
            self.stop_upload();
            self.show_alone();
            return;
        }
        if self.upload.is_some() {
            return;
        }
        let offline = rt.service.peer_presence(&self.t.peer) == PeerPresence::Offline;
        if offline || since.elapsed() >= rt.tuning.offline_grace {
            self.start_upload();
        }
    }

    fn start_upload(&mut self) {
        let files: Vec<UploadJob> = self
            .st
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                !f.delivered
                    && f.failed.is_none()
                    && !f.unconfirmed
                    && !f.hold.as_ref().is_some_and(HoldUpload::ready)
            })
            .map(|(i, f)| UploadJob {
                index: i as u32,
                entry: self.record.offer.files[i].clone(),
                layout: self.layouts[i],
                hold: f.hold.clone(),
            })
            .collect();
        if files.is_empty() {
            return;
        }
        let plan = UploadPlan {
            sent_at: self.record.offer.sent_at,
            note: self.record.offer.note.clone(),
            album: self.record.offer.album,
            file_count: self.record.offer.files.len() as u32,
            files,
        };
        self.upload_generation += 1;
        let worker = hold_send::run(
            self.inner.clone(),
            self.t.clone(),
            plan,
            self.upload_generation,
        );
        self.upload = Some(self.inner.spawn_abortable(worker));
        self.upload_waiting = false;
        self.inner.emit(TransferEvent::Route {
            id: self.t.id,
            route: Route::Held,
        });
        self.set_state(TransferState::Sending);
    }

    /// When the task must wake without a message: the end of the grace time, and the
    /// next look at holds whose time has passed.
    fn next_deadline(&self) -> Option<tokio::time::Instant> {
        let mut next = self.expiry_check;
        if let Some(at) = self.reoffer_at {
            next = Some(next.map_or(at, |n| n.min(at)));
        }
        if let (Some(rt), Some(since)) = (&self.inner.hold, self.alone_since)
            && self.upload.is_none()
            && self.session.is_none()
            && !self.st.paused
            && self.held_until().is_none()
            && since.elapsed() < rt.tuning.offline_grace
        {
            let at = since + rt.tuning.offline_grace;
            next = Some(next.map_or(at, |n| n.min(at)));
        }
        next
    }

    /// Plans the first look at the server for the time the earliest ready hold expires.
    fn schedule_expiry_check(&mut self) {
        let earliest = self
            .st
            .files
            .iter()
            .filter_map(|f| f.hold.as_ref().and_then(|h| h.expires_at))
            .min();
        self.expiry_check = earliest.map(|at| {
            let left = u64::try_from(at.saturating_sub(unix_now())).unwrap_or(0);
            tokio::time::Instant::now() + std::time::Duration::from_secs(left.saturating_add(5))
        });
    }

    fn on_timer(&mut self) {
        let now = tokio::time::Instant::now();
        if self.expiry_check.is_some_and(|at| at <= now) {
            self.expiry_check = Some(now + EXPIRY_POLL);
            self.check_holds();
        }
        if self.reoffer_at.is_some_and(|at| at <= now) {
            self.reoffer_at = None;
            if self.st.status == OutgoingStatus::Offered
                && !self.st.paused
                && let Some(s) = self.open_session()
            {
                s.send(ControlMessage::Offer(self.record.offer.clone()));
            }
        }
    }

    /// The receiver could not take the offer for a reason it may get over (its store or
    /// disk refused the record; PROTOCOL §4.5 Pause codes, sent as `Error` before any
    /// `Accept`). The send is kept and offered again after a delay; a `Decline` with
    /// such a code (an older receiver) means the same.
    fn receiver_cannot_accept(&mut self, code: ErrorCode) {
        if !self.st.paused {
            self.set_state(TransferState::Paused(PauseReason::Error(code)));
        }
        let max = self.inner.cfg.retry.error_max;
        self.reoffer_at = Some(tokio::time::Instant::now() + self.reoffer_delay.min(max));
        self.reoffer_delay = (self.reoffer_delay * 2).min(max);
    }

    /// Asks the server about every complete hold of this send; what ended comes back
    /// as `HoldEnded`.
    fn check_holds(&self) {
        let Some(rt) = self.inner.hold.clone() else {
            return;
        };
        let ids: Vec<HoldId> = self
            .st
            .files
            .iter()
            .filter_map(|f| f.hold.as_ref().filter(|h| h.ready()).map(|h| h.hold_id))
            .collect();
        let t = self.t.clone();
        self.inner.spawn(async move {
            for id in ids {
                let outcome = match rt.service.status(id).await {
                    Ok(st) => match st.state {
                        synk_proto::api::HoldState::Delivered => {
                            Some(HoldOutcome::Delivered(st.receipt))
                        }
                        synk_proto::api::HoldState::Expired => Some(HoldOutcome::Expired),
                        synk_proto::api::HoldState::Cancelled => Some(HoldOutcome::Gone),
                        _ => None,
                    },
                    // Unknown to the server after its time: its record is gone too.
                    Err(hold::HoldError::Expired | hold::HoldError::Gone) => {
                        Some(HoldOutcome::Expired)
                    }
                    Err(_) => None,
                };
                if let Some(outcome) = outcome {
                    t.send(OutMsg::HoldEnded(id, outcome));
                }
            }
        });
    }

    /// Hands every hold this send still has to the janitor (the send ended, or its
    /// files went direct). Durable before the send's record is removed.
    async fn release_holds(&mut self) {
        let ids: Vec<HoldId> = self
            .st
            .files
            .iter_mut()
            .filter_map(|f| f.hold.take())
            .map(|h| h.hold_id)
            .collect();
        hold::queue_deletes(self.inner, ids).await;
    }

    fn hold_of(&mut self, file: u32, hold_id: HoldId) -> Option<&mut HoldUpload> {
        self.st
            .files
            .get_mut(file as usize)
            .and_then(|f| f.hold.as_mut())
            .filter(|h| h.hold_id == hold_id)
    }

    /// Whether `receipt` is the receiver's signed confirmation of file `i` from hold
    /// `hold_id`: under the pinned device key of the receiver, with a certificate at
    /// least as new as the newest known, for exactly this transfer, file, and root.
    fn receipt_verifies(&self, i: usize, hold_id: &HoldId, receipt: Option<&ByteBuf>) -> bool {
        let Some(entry) = self.record.offer.files.get(i) else {
            return false;
        };
        let min_generation = self
            .inner
            .hold
            .as_ref()
            .and_then(|rt| rt.service.peer_cert(&self.t.peer))
            .map_or(0, |c| c.generation);
        let floor = lock(&self.inner.generations)
            .get(&self.t.peer)
            .copied()
            .unwrap_or(0);
        synk_proto::verify::verify_hold_receipt(
            receipt.map(|r| r.0.as_slice()),
            &self.t.peer,
            min_generation.max(floor),
            hold_id,
            &self.t.id,
            i as u32,
            &entry.root,
        )
        .is_ok()
    }

    /// A hold of this send ended on the server.
    async fn on_hold_ended(&mut self, hold_id: HoldId, outcome: HoldOutcome) -> Option<End> {
        let i = self
            .st
            .files
            .iter()
            .position(|f| f.hold.as_ref().is_some_and(|h| h.hold_id == hold_id))?;
        match outcome {
            HoldOutcome::Delivered(receipt) => {
                // The server's copy is gone either way.
                self.st.files[i].hold = None;
                if self.receipt_verifies(i, &hold_id, receipt.as_ref()) {
                    // The receiver says it verified and saved the file.
                    return self.on_delivered(vec![i as u32], false).await;
                }
                // The server's word alone (security review M1): not delivered. The file
                // is not uploaded again (a lying server could make that loop); it waits
                // for the receiver's own `Delivered` on a connection, which also brings
                // the file over direct if the receiver never got it.
                tracing::warn!("held file reported delivered without a valid receipt");
                self.st.files[i].unconfirmed = true;
                let _ = self.save().await;
                if self.open_session().is_none() {
                    self.show_alone();
                }
                None
            }
            HoldOutcome::Expired => {
                self.st.files[i].hold = None;
                if self.open_session().is_some() {
                    // The receiver is pulling direct; only the server's copy is gone.
                    let _ = self.save().await;
                    return None;
                }
                Some(End::Done(TransferState::Expired))
            }
            HoldOutcome::Gone => {
                self.st.files[i].hold = None;
                let _ = self.save().await;
                // A running upload works on what it believes exists: start it afresh.
                self.stop_upload();
                None
            }
        }
    }

    /// Applies a report of the upload worker (`generation`: which worker).
    async fn on_upload(&mut self, generation: u64, msg: UploadMsg) -> Option<End> {
        let current = self.upload.is_some() && generation == self.upload_generation;
        match msg {
            UploadMsg::Created { file, hold, ack } => {
                let hold_id = hold.hold_id;
                let free = self
                    .st
                    .files
                    .get(file as usize)
                    .is_some_and(|f| f.hold.is_none() && !f.delivered && f.failed.is_none());
                let mut recorded = false;
                if free {
                    self.st.files[file as usize].hold = Some(hold);
                    recorded = self.save().await.is_ok();
                    if !recorded {
                        self.st.files[file as usize].hold = None;
                    }
                }
                if !recorded {
                    hold::queue_deletes(self.inner, vec![hold_id]).await;
                }
                let _ = ack.send(recorded);
            }
            UploadMsg::Sealed {
                file,
                hold_id,
                enc,
                wrapped_key,
                sealed_digest,
                hold_key,
                ack,
            } => {
                let mut recorded = false;
                if let Some(h) = self.hold_of(file, hold_id)
                    && h.wrapped_key.is_empty()
                    && !h.ready()
                {
                    h.enc = ByteBuf(enc.to_vec());
                    h.wrapped_key = ByteBuf(wrapped_key);
                    h.sealed_digest = Some(sealed_digest);
                    h.hold_key = Some(hold_key);
                    recorded = self.save().await.is_ok();
                    if !recorded && let Some(h) = self.hold_of(file, hold_id) {
                        h.enc = ByteBuf::default();
                        h.wrapped_key = ByteBuf::default();
                        h.sealed_digest = None;
                        h.hold_key = None;
                    }
                }
                let _ = ack.send(recorded);
            }
            UploadMsg::Synced {
                file,
                hold_id,
                header_uploaded,
                uploaded,
            } => {
                if let Some(h) = self.hold_of(file, hold_id) {
                    h.header_uploaded = header_uploaded;
                    h.uploaded = uploaded;
                    if self.save_or_pause().await {
                        self.report_progress();
                    }
                }
            }
            UploadMsg::Header { file, hold_id } => {
                if let Some(h) = self.hold_of(file, hold_id) {
                    h.header_uploaded = true;
                    let _ = self.save().await;
                }
            }
            UploadMsg::Segment {
                file,
                hold_id,
                segment,
            } => {
                if let Some(h) = self.hold_of(file, hold_id) {
                    h.uploaded.insert(segment);
                    // Recorded before it is reported, like every progress.
                    if self.save_or_pause().await {
                        self.report_progress();
                        if current && self.open_session().is_none() && !self.st.paused {
                            self.set_state(TransferState::Sending);
                        }
                    }
                }
            }
            UploadMsg::Ready {
                file,
                hold_id,
                expires_at,
                ack,
            } => {
                let segments = self
                    .layouts
                    .get(file as usize)
                    .map(LeafLayout::segment_count)
                    .unwrap_or(0);
                let mut recorded = false;
                if let Some(h) = self.hold_of(file, hold_id) {
                    let before = h.clone();
                    h.expires_at = Some(expires_at);
                    h.header_uploaded = true;
                    h.uploaded = IndexSet::full(segments);
                    // Nothing is sealed for this hold any more: the key goes.
                    h.wrapped_key = ByteBuf::default();
                    recorded = self.save().await.is_ok();
                    if !recorded && let Some(h) = self.hold_of(file, hold_id) {
                        *h = before;
                    }
                }
                let _ = ack.send(recorded);
                if recorded {
                    self.report_progress();
                    self.schedule_expiry_check();
                }
            }
            UploadMsg::Abandon { file, hold_id, ack } => {
                hold::queue_deletes(self.inner, vec![hold_id]).await;
                if self.hold_of(file, hold_id).is_some() {
                    self.st.files[file as usize].hold = None;
                    let _ = self.save().await;
                }
                let _ = ack.send(true);
            }
            UploadMsg::Ended { hold_id, outcome } => {
                return self.on_hold_ended(hold_id, outcome).await;
            }
            UploadMsg::Waiting if current => {
                self.upload_waiting = true;
                if self.open_session().is_none() {
                    self.show_alone();
                }
            }
            UploadMsg::Moving if current => {
                self.upload_waiting = false;
                if self.open_session().is_none() {
                    self.show_alone();
                }
            }
            UploadMsg::Failed {
                file: Some(file),
                code,
            } => {
                if (file as usize) < self.st.files.len() {
                    self.fail_file(file as usize, code);
                    self.save_or_pause().await;
                    return self.end_if_nothing_left().await;
                }
            }
            UploadMsg::Failed { file: None, code } if current => {
                // The hold store will not take the send (quota), or the receiver is no
                // contact any more: the send fails and the receiver is told when it
                // can be.
                return Some(self.cancel(CancelReason::Failed, Some(code)).await);
            }
            UploadMsg::Done if current => {
                self.upload = None;
                self.upload_waiting = false;
            }
            UploadMsg::Waiting
            | UploadMsg::Moving
            | UploadMsg::Done
            | UploadMsg::Failed { file: None, .. } => {}
        }
        None
    }

    async fn handle(&mut self, msg: OutMsg) -> Option<End> {
        match msg {
            OutMsg::SessionUp(s) => self.on_session(s),
            OutMsg::ConnectionLost(s) => {
                if self.session.as_ref().is_some_and(|x| Arc::ptr_eq(x, &s)) {
                    self.session = None;
                    *lock(&self.t.session) = None;
                    // The next session starts with an `Offer` anyway.
                    self.reoffer_at = None;
                    self.show_alone();
                    self.seek_session();
                }
            }
            OutMsg::Unreachable => {
                if self.open_session().is_none() {
                    self.show_alone();
                }
            }
            OutMsg::LinkUp => {
                // The server is back: an upload that was waiting for it goes on now
                // (`steer` starts a new worker, which asks what the server has).
                if self.upload_waiting {
                    self.stop_upload();
                }
            }
            OutMsg::Presence(online) => {
                if online && self.open_session().is_none() {
                    self.seek_session();
                }
            }
            OutMsg::HoldEnded(hold_id, outcome) => {
                return self.on_hold_ended(hold_id, outcome).await;
            }
            OutMsg::Upload(generation, msg) => return self.on_upload(generation, msg).await,
            OutMsg::DialFailed(code) => {
                if self.open_session().is_none() {
                    return Some(End::Done(TransferState::Failed(code)));
                }
            }
            OutMsg::Accept => {
                self.reoffer_at = None;
                self.st.status = OutgoingStatus::Accepted;
                self.st.deferred = None;
                if self.save_or_pause().await && !self.st.paused {
                    self.set_state(TransferState::Sending);
                }
            }
            OutMsg::Defer(reason) => {
                self.reoffer_at = None;
                self.st.status = OutgoingStatus::Deferred;
                self.st.deferred = Some(reason);
                if self.save_or_pause().await && !self.st.paused {
                    self.set_state(TransferState::Paused(PauseReason::Deferred(reason)));
                }
            }
            OutMsg::Decline(code) => {
                if code.disposition() == Disposition::Pause {
                    self.receiver_cannot_accept(code);
                } else {
                    return Some(End::Done(TransferState::Failed(code)));
                }
            }
            OutMsg::Resume(files) => {
                self.reoffer_at = None;
                return self.on_resume(files).await;
            }
            OutMsg::Progress(files) => {
                self.note_progress(&files);
                // Durable before it is reported (SPEC invariant 3).
                if self.save_or_pause().await {
                    self.report_progress();
                    if !self.st.paused {
                        self.set_state(TransferState::Sending);
                    }
                }
            }
            OutMsg::Delivered(indices) => return self.on_delivered(indices, true).await,
            OutMsg::PeerCancel(c) => return Some(self.peer_cancel(&c)),
            OutMsg::PeerError(code) => match code.disposition() {
                Disposition::Pause => {
                    if self.st.status == OutgoingStatus::Offered {
                        // Before `Accept` the receiver may hold no record to retry from.
                        self.receiver_cannot_accept(code);
                    } else if !self.st.paused {
                        self.set_state(TransferState::Paused(PauseReason::Error(code)));
                    }
                }
                Disposition::Fail | Disposition::Block => {
                    return Some(End::Done(TransferState::Failed(code)));
                }
            },
            OutMsg::LaneFailed(code) => {
                if code.disposition() == Disposition::Pause {
                    if !self.st.paused {
                        self.set_state(TransferState::Paused(PauseReason::Error(code)));
                    }
                } else {
                    return Some(self.cancel(CancelReason::Failed, Some(code)).await);
                }
            }
            OutMsg::UserCancel => return Some(self.cancel(CancelReason::User, None).await),
            OutMsg::UserPause => {
                if !self.st.paused {
                    self.st.paused = true;
                    self.t.paused.store(true, Ordering::SeqCst);
                    self.t.wants.store(false, Ordering::SeqCst);
                    // In effect at once; a failed write only means it does not survive
                    // a restart.
                    let _ = self.save().await;
                    self.set_state(TransferState::Paused(PauseReason::User));
                    if let Some(s) = self.open_session() {
                        s.send_error(Some(self.t.id), ErrorCode::Paused, "paused by the sender");
                    }
                }
            }
            OutMsg::UserResume => {
                if self.st.paused {
                    self.st.paused = false;
                    self.t.paused.store(false, Ordering::SeqCst);
                    let _ = self.save().await;
                    match self.open_session().cloned() {
                        Some(s) => {
                            // The receiver answers the offer with `Resume` and pulls on.
                            self.set_state(TransferState::Sending);
                            s.send(ControlMessage::Offer(self.record.offer.clone()));
                        }
                        None => {
                            self.show_alone();
                            self.seek_session();
                        }
                    }
                }
            }
        }
        None
    }

    /// Takes over the verified sets the receiver reports (for files whose root matches).
    fn note_progress(&mut self, files: &[FileProgress]) {
        for fp in files {
            let i = fp.file_index as usize;
            if let (Some(entry), Some(f)) =
                (self.record.offer.files.get(i), self.st.files.get_mut(i))
                && entry.root == fp.root
            {
                f.verified = fp.verified.clone();
            }
        }
    }

    async fn on_resume(&mut self, files: Vec<FileProgress>) -> Option<End> {
        let id = self.t.id;
        let s = self.open_session().cloned()?;
        let ack = |error: Option<ErrorCode>, unavailable: Vec<u32>| {
            ControlMessage::ResumeAck(ResumeAck {
                transfer_id: id,
                error,
                unavailable,
            })
        };
        // A statement about other files than the offered ones is another transfer.
        let matches = files.iter().all(|fp| {
            self.record
                .offer
                .files
                .get(fp.file_index as usize)
                .is_some_and(|f| f.root == fp.root)
        });
        if !matches {
            s.send(ack(Some(ErrorCode::UnknownTransfer), Vec::new()));
            return None;
        }
        if self.st.paused {
            s.send(ack(Some(ErrorCode::Paused), Vec::new()));
            return None;
        }
        let (_, unavailable_now, manifests) = self.check_sources().await;
        if let Some(out_files) = self.t.files.get() {
            for (f, manifest) in out_files.iter().zip(manifests) {
                if manifest.is_some() {
                    *lock(&f.manifest) = manifest;
                }
            }
        }
        self.note_progress(&files);
        self.st.status = OutgoingStatus::Accepted;
        self.st.deferred = None;
        if !self.save_or_pause().await {
            s.send(ack(Some(ErrorCode::Internal), Vec::new()));
            return None;
        }
        if let Some(end) = self.end_if_nothing_left().await {
            return Some(end);
        }
        if unavailable_now {
            // Unreadable for the moment (not changed): the receiver asks again later.
            s.send(ack(Some(ErrorCode::SourceUnavailable), Vec::new()));
            self.set_state(TransferState::Paused(PauseReason::Error(
                ErrorCode::SourceUnavailable,
            )));
            return None;
        }
        let failed: Vec<u32> = self
            .st
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.failed.is_some())
            .map(|(i, _)| i as u32)
            .collect();
        s.send(ack(None, failed));
        self.report_progress();
        self.set_state(TransferState::Sending);
        None
    }

    /// Files the receiver saved: reported by it on the connection (`ack`: answer with
    /// `DeliveredAck`), or confirmed to the server for a held file.
    async fn on_delivered(&mut self, indices: Vec<u32>, ack: bool) -> Option<End> {
        let mut acked = Vec::new();
        let mut new = Vec::new();
        let mut holds = Vec::new();
        for i in indices {
            let Some(f) = self.st.files.get_mut(i as usize) else {
                continue;
            };
            acked.push(i);
            if !f.delivered {
                f.delivered = true;
                f.failed = None;
                f.verified = IndexSet::full(self.layouts[i as usize].leaf_count());
                new.push(i);
            }
            // Delivered direct: the server's copy (or the unfinished upload) goes.
            if let Some(h) = f.hold.take() {
                holds.push(h.hold_id);
            }
        }
        hold::queue_deletes(self.inner, holds).await;
        if self.finished() {
            self.st.status = OutgoingStatus::Delivered;
        }
        // Recorded before it is acknowledged: the receiver drops its state on the ack.
        if !new.is_empty() && !self.save_or_pause().await {
            for i in new {
                self.st.files[i as usize].delivered = false;
            }
            return None;
        }
        for i in new {
            self.inner.emit(TransferEvent::FileDone {
                id: self.t.id,
                file_index: i,
                path: None,
            });
        }
        if ack && let Some(s) = &self.session {
            s.send(ControlMessage::DeliveredAck(DeliveredAck {
                transfer_id: self.t.id,
                files: acked,
            }));
        }
        self.report_progress();
        if self.finished() {
            return Some(End::Done(self.final_state()));
        }
        if self.open_session().is_none() {
            self.show_alone();
        } else if !self.st.paused {
            self.set_state(TransferState::Sending);
        }
        None
    }
}

/// Serves one lane opened by the receiver of our transfers.
pub(crate) async fn serve_lane(
    inner: Arc<Inner>,
    s: Arc<Session>,
    mut send: SendHalf,
    mut recv: RecvHalf,
) {
    // Any error ends only this lane; the receiver sees the stream end or reset.
    let _ = serve(&inner, &s, &mut send, &mut recv).await;
    send.finish();
}

async fn error_frame(
    send: &mut SendHalf,
    id: TransferId,
    code: ErrorCode,
    detail: &str,
) -> Result<(), TransferError> {
    let body = to_cbor(&PeerError {
        transfer_id: Some(id),
        code,
        detail: detail.to_string(),
    })
    .map_err(|e| TransferError::Protocol(e.to_string()))?;
    let len = u32::try_from(body.len()).map_err(|e| TransferError::Protocol(e.to_string()))?;
    let header = FrameHeader {
        kind: FrameKind::Error,
        encoding: Encoding::Raw,
        file_index: 0,
        index: 0,
        raw_len: len,
        wire_len: len,
    };
    write_lane_frame(send, &header, &body).await?;
    Ok(())
}

/// The whole manifest of file `fi` (empty for a file of at most one leaf). Blocking.
pub(super) fn manifest_bytes(t: &OutgoingTransfer, fi: usize) -> std::io::Result<Vec<u8>> {
    let f = t
        .files
        .get()
        .and_then(|files| files.get(fi))
        .ok_or_else(|| std::io::Error::other("file index"))?;
    let mut cvs = Vec::new();
    if f.layout.leaf_count() >= 2 {
        let manifest = lock(&f.manifest)
            .clone()
            .ok_or_else(|| std::io::Error::other("no manifest"))?;
        manifest.read(0, f.layout.leaf_count(), &mut cvs)?;
    }
    Ok(cvs)
}

/// Leaf `index` of file `fi`, read from disk and checked against our manifest.
type LeafRead = Result<(Arc<File>, Vec<u8>), TransferError>;

pub(super) fn read_checked(
    t: &OutgoingTransfer,
    fi: usize,
    index: u64,
    file: Option<Arc<File>>,
    mut buf: Vec<u8>,
) -> LeafRead {
    let f = t
        .files
        .get()
        .and_then(|files| files.get(fi))
        .ok_or_else(|| TransferError::Protocol("file index".into()))?;
    if f.failed.load(Ordering::SeqCst) {
        return Err(TransferError::SourceChanged);
    }
    let file = match file {
        Some(file) => file,
        None => {
            let path = f.path.as_ref().ok_or_else(|| {
                TransferError::SourceUnavailable(std::io::Error::other("no readable source"))
            })?;
            Arc::new(File::open(path).map_err(source_error)?)
        }
    };
    files::read_leaf(&file, &f.layout, index, &mut buf).map_err(source_error)?;
    let manifest = lock(&f.manifest).clone();
    let ok = files::leaf_matches(&f.layout, index, &buf, manifest.as_deref(), &f.root)
        .map_err(TransferError::SourceUnavailable)?;
    if !ok {
        return Err(TransferError::SourceChanged);
    }
    Ok((file, buf))
}

/// One leaf ready for the lane, produced on the blocking pool.
struct Prepared {
    file: Arc<File>,
    /// The raw leaf.
    buf: Vec<u8>,
    /// The lane's compression context, handed back.
    encoder: Option<LeafEncoder>,
    /// Length of the zstd frame in `encoder` when the leaf goes compressed.
    zstd: Option<usize>,
    /// Test fault: a malformed frame to send instead.
    #[cfg(test)]
    fault: Option<(FrameHeader, Vec<u8>)>,
}

/// Reads and checks leaf `index` of file `fi` and compresses it when `zstd` allows and
/// its file compresses (blocking).
#[allow(clippy::too_many_arguments)]
fn prepare_leaf(
    inner: &Inner,
    t: &OutgoingTransfer,
    fi: u32,
    index: u64,
    cached: Option<Arc<File>>,
    buf: Vec<u8>,
    mut encoder: Option<LeafEncoder>,
    zstd: bool,
) -> Result<Prepared, TransferError> {
    #[cfg_attr(not(test), allow(unused_mut))]
    let (file, mut buf) = read_checked(t, fi as usize, index, cached, buf)?;
    #[cfg(test)]
    corrupt_hook(inner, fi, index, &mut buf);
    let mut frame = None;
    let codec = t
        .files
        .get()
        .and_then(|f| f.get(fi as usize))
        .map(|f| &f.codec);
    if zstd
        && inner.cfg.tuning.compression
        && let Some(codec) = codec
        && codec.wants(index, &buf)
    {
        if encoder.is_none() {
            // Without a context the leaf simply goes raw.
            encoder = LeafEncoder::new(inner.cfg.tuning.zstd_level).ok();
        }
        if let Some(enc) = encoder.as_mut() {
            frame = enc.encode(&buf);
            codec.record(buf.len() as u64, frame.unwrap_or(buf.len()) as u64);
        }
    }
    Ok(Prepared {
        #[cfg(test)]
        fault: wire_fault(inner, fi, index, &buf),
        file,
        buf,
        encoder,
        zstd: frame,
    })
}

async fn serve(
    inner: &Arc<Inner>,
    s: &Arc<Session>,
    send: &mut SendHalf,
    recv: &mut RecvHalf,
) -> Result<(), TransferError> {
    // The open source file of the last leaf served on this lane.
    let mut cache: Option<(TransferId, u32, Arc<File>)> = None;
    let mut buf = Vec::new();
    // This lane's compression context, created with its first compressed leaf.
    let mut encoder: Option<LeafEncoder> = None;
    while let Some(req) = read_lane_request(recv).await? {
        let id = match &req {
            LaneRequest::Manifest(m) => m.transfer_id,
            LaneRequest::Leaves(l) => l.transfer_id,
        };
        let Some(t) = inner.outgoing(&id) else {
            return error_frame(send, id, ErrorCode::UnknownTransfer, "unknown transfer").await;
        };
        let out_files = match t.servable(&s.peer) {
            Ok(files) => files,
            Err(ErrorCode::Paused) => {
                return error_frame(send, id, ErrorCode::Paused, "paused by the sender").await;
            }
            Err(code) => return error_frame(send, id, code, "not served").await,
        };
        match req {
            LaneRequest::Manifest(m) => {
                let valid = out_files.get(m.file_index as usize).filter(|f| {
                    f.layout.leaf_count() >= 2
                        && m.start < m.end
                        && m.end <= f.layout.leaf_count()
                        && m.end - m.start <= MAX_CVS_PER_MANIFEST_REQUEST
                });
                let Some(f) = valid else {
                    return error_frame(send, id, ErrorCode::BadMessage, "bad manifest range")
                        .await;
                };
                let Some(manifest) = lock(&f.manifest).clone() else {
                    let code = ErrorCode::SourceUnavailable;
                    return error_frame(send, id, code, "manifest unavailable").await;
                };
                let (start, end) = (m.start, m.end);
                let read = inner
                    .blocking(move || {
                        let mut cvs = Vec::new();
                        manifest.read(start, end, &mut cvs).map(|()| cvs)
                    })
                    .await
                    .map_err(join_error)?;
                let Ok(cvs) = read else {
                    let code = ErrorCode::SourceUnavailable;
                    return error_frame(send, id, code, "manifest unavailable").await;
                };
                let len =
                    u32::try_from(cvs.len()).map_err(|e| TransferError::Protocol(e.to_string()))?;
                let header = FrameHeader {
                    kind: FrameKind::Manifest,
                    encoding: Encoding::Raw,
                    file_index: m.file_index,
                    index: m.start,
                    raw_len: len,
                    wire_len: len,
                };
                write_lane_frame(send, &header, &cvs).await?;
            }
            LaneRequest::Leaves(req) => {
                let count: u64 = req
                    .items
                    .iter()
                    .map(|i| i.end.saturating_sub(i.start))
                    .sum();
                let items_ok = req.items.len() <= MAX_ITEMS_PER_LEAF_REQUEST
                    && count <= MAX_LEAVES_PER_LEAF_REQUEST
                    && req.items.iter().all(|i| {
                        out_files
                            .get(i.file_index as usize)
                            .is_some_and(|f| i.start < i.end && i.end <= f.layout.leaf_count())
                    });
                if !items_ok {
                    return error_frame(send, id, ErrorCode::BadMessage, "bad leaf request").await;
                }
                for item in &req.items {
                    for index in item.start..item.end {
                        #[cfg(test)]
                        hold_gate(inner).await;
                        // Paused or cancelled while this request was being served.
                        if let Err(code) = t.servable(&s.peer) {
                            return error_frame(send, id, code, "not served now").await;
                        }
                        let fi = item.file_index;
                        let cached = match &cache {
                            Some((cid, cfi, file)) if *cid == id && *cfi == fi => {
                                Some(file.clone())
                            }
                            _ => None,
                        };
                        let (inner2, t2) = (inner.clone(), t.clone());
                        let (taken, enc) = (std::mem::take(&mut buf), encoder.take());
                        let zstd = req.zstd;
                        let read = inner
                            .blocking(move || {
                                prepare_leaf(&inner2, &t2, fi, index, cached, taken, enc, zstd)
                            })
                            .await
                            .map_err(join_error)?;
                        let leaf = match read {
                            Ok(r) => r,
                            Err(e) => {
                                let code = e.code().unwrap_or(ErrorCode::Internal);
                                t.send(OutMsg::LaneFailed(code));
                                return error_frame(send, id, code, "cannot serve leaf").await;
                            }
                        };
                        cache = Some((id, fi, leaf.file));
                        buf = leaf.buf;
                        encoder = leaf.encoder;
                        let payload: &[u8] = match (leaf.zstd, &encoder) {
                            (Some(_), Some(enc)) => enc.frame(),
                            _ => &buf,
                        };
                        let raw_len = u32::try_from(buf.len())
                            .map_err(|e| TransferError::Protocol(e.to_string()))?;
                        let wire_len = u32::try_from(payload.len())
                            .map_err(|e| TransferError::Protocol(e.to_string()))?;
                        let header = FrameHeader {
                            kind: FrameKind::Leaf,
                            encoding: if leaf.zstd.is_some() {
                                Encoding::Zstd
                            } else {
                                Encoding::Raw
                            },
                            file_index: fi,
                            index,
                            raw_len,
                            wire_len,
                        };
                        // Counted when the leaf is handed to the network, whether or
                        // not it arrives: an upper bound of what was sent (raw bytes).
                        if let Some(observer) = &inner.cfg.observer {
                            observer.leaf_served(id, fi, index, u64::from(raw_len));
                        }
                        t.raw_served
                            .fetch_add(u64::from(raw_len), Ordering::Relaxed);
                        t.wire_served
                            .fetch_add(u64::from(wire_len), Ordering::Relaxed);
                        #[cfg(test)]
                        {
                            let hooks = &inner.cfg.hooks;
                            hooks
                                .served_bytes
                                .fetch_add(u64::from(raw_len), Ordering::SeqCst);
                            hooks
                                .served_wire_bytes
                                .fetch_add(u64::from(wire_len), Ordering::SeqCst);
                            if leaf.zstd.is_some() {
                                hooks.served_zstd.fetch_add(1, Ordering::SeqCst);
                            }
                            lock(&hooks.served_log).push((fi, index));
                            if let Some((header, payload)) = &leaf.fault {
                                write_lane_frame(send, header, payload).await?;
                                continue;
                            }
                        }
                        write_lane_frame(send, &header, payload).await?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Test hook: hold serving once `hold_after` leaves were served, until released; and
/// serve at most one leaf per `serve_delay`.
#[cfg(test)]
async fn hold_gate(inner: &Inner) {
    let hooks = &inner.cfg.hooks;
    let delay = *lock(&hooks.serve_delay);
    if let Some(delay) = delay {
        // One leaf at a time across all lanes: a slow link, not slow lanes.
        let _link = hooks.slow_link.lock().await;
        tokio::time::sleep(delay).await;
    }
    let hold = *lock(&hooks.hold_after);
    if hold.is_some_and(|n| hooks.served.load(Ordering::SeqCst) >= n)
        && let Ok(permit) = hooks.gate.acquire().await
    {
        drop(permit);
    }
    hooks.served.fetch_add(1, Ordering::SeqCst);
}

/// A malformed leaf frame a test makes the sender produce.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireFault {
    /// Raw payload with `raw_len` one byte longer than the leaf.
    RawLenTooLarge,
    /// A zstd frame of the leaf followed by 4 KiB more (decodes past `raw_len`).
    Inflates,
    /// A zstd frame of 16 MiB of zeros that does not state its size.
    Bomb,
    /// `wire_len` one above the zstd bound for the leaf (the payload is not sent).
    WireLenOverBound,
    /// The first half of a zstd frame of the leaf.
    Truncated,
    /// The raw leaf labelled zstd.
    RawLabelledZstd,
    /// A zstd frame of the leaf labelled raw.
    ZstdLabelledRaw,
}

/// Test hook: the malformed frame to send for this leaf instead of the real one.
#[cfg(test)]
fn wire_fault(inner: &Inner, fi: u32, index: u64, raw: &[u8]) -> Option<(FrameHeader, Vec<u8>)> {
    use std::io::Write;
    let fault = {
        let mut faults = lock(&inner.cfg.hooks.wire_faults);
        let (fault, left) = faults.get_mut(&(fi, index))?;
        if *left == 0 {
            return None;
        }
        *left -= 1;
        *fault
    };
    let frame = |data: &[u8]| zstd::bulk::compress(data, 1).unwrap_or_default();
    let header = |encoding, raw_len: usize, wire_len: usize| FrameHeader {
        kind: FrameKind::Leaf,
        encoding,
        file_index: fi,
        index,
        raw_len: u32::try_from(raw_len).unwrap_or(u32::MAX),
        wire_len: u32::try_from(wire_len).unwrap_or(u32::MAX),
    };
    let n = raw.len();
    Some(match fault {
        WireFault::RawLenTooLarge => (header(Encoding::Raw, n + 1, n), raw.to_vec()),
        WireFault::Inflates => {
            let mut more = raw.to_vec();
            more.extend(std::iter::repeat_n(b'x', 4096));
            let p = frame(&more);
            (header(Encoding::Zstd, n, p.len()), p)
        }
        WireFault::Bomb => {
            let mut p = Vec::new();
            if let Ok(mut w) = zstd::stream::Encoder::new(&mut p, 1) {
                let zeros = vec![0u8; 1 << 20];
                for _ in 0..16 {
                    let _ = w.write_all(&zeros);
                }
                let _ = w.finish();
            }
            (header(Encoding::Zstd, n, p.len()), p)
        }
        WireFault::WireLenOverBound => {
            let over = super::compress::max_wire_len(n) + 1;
            (header(Encoding::Zstd, n, over), Vec::new())
        }
        WireFault::Truncated => {
            let p = frame(raw);
            let half = p[..p.len() / 2].to_vec();
            (header(Encoding::Zstd, n, half.len()), half)
        }
        WireFault::RawLabelledZstd => (header(Encoding::Zstd, n, n), raw.to_vec()),
        WireFault::ZstdLabelledRaw => {
            let p = frame(raw);
            (header(Encoding::Raw, n, p.len()), p)
        }
    })
}

/// Test hook: corrupt a leaf on the wire after the sender's own check.
#[cfg(test)]
fn corrupt_hook(inner: &Inner, fi: u32, index: u64, buf: &mut [u8]) {
    let mut corrupt = lock(&inner.cfg.hooks.corrupt);
    if let Some(n) = corrupt.get_mut(&(fi, index))
        && *n > 0
    {
        *n -= 1;
        if let Some(b) = buf.first_mut() {
            *b ^= 0xff;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_bytes_counts_the_short_last_leaf() {
        let layout = LeafLayout::new(3 * 1024 + 10, 10).expect("layout");
        let all = IndexSet::full(4);
        assert_eq!(verified_bytes(&layout, &all), 3 * 1024 + 10);
        let mut some = IndexSet::new();
        some.insert(1);
        some.insert(3);
        assert_eq!(verified_bytes(&layout, &some), 1024 + 10);
        let mut beyond = IndexSet::new();
        beyond.insert_range(2..100);
        assert_eq!(verified_bytes(&layout, &beyond), 1024 + 10);
    }

    #[test]
    fn chosen_names_are_checked() {
        use FileNameError as E;
        let jpg = Path::new("/a/IMG_1.jpg");
        assert_eq!(
            checked_offered_name(jpg, "  Holiday.jpg "),
            Ok("Holiday.jpg".into())
        );
        assert_eq!(checked_offered_name(jpg, "a.b.jpg"), Ok("a.b.jpg".into()));
        assert_eq!(checked_offered_name(jpg, "   "), Err(E::Empty));
        assert_eq!(checked_offered_name(jpg, ""), Err(E::Empty));
        assert_eq!(checked_offered_name(jpg, "a/b.jpg"), Err(E::Separator));
        assert_eq!(checked_offered_name(jpg, "a\\b.jpg"), Err(E::Separator));
        assert_eq!(checked_offered_name(jpg, "a\nb.jpg"), Err(E::Control));
        assert_eq!(checked_offered_name(jpg, "a\0.jpg"), Err(E::Control));
        assert_eq!(checked_offered_name(jpg, "Holiday.JPG"), Err(E::Extension));
        assert_eq!(checked_offered_name(jpg, "Holiday.png"), Err(E::Extension));
        assert_eq!(checked_offered_name(jpg, "Holiday"), Err(E::Extension));
        assert_eq!(checked_offered_name(jpg, ".."), Err(E::Dots));
        assert_eq!(checked_offered_name(jpg, "."), Err(E::Dots));
        let long = format!("{}.jpg", "a".repeat(FILE_NAME_MAX_BYTES));
        assert_eq!(
            checked_offered_name(jpg, &long),
            Err(E::TooLong {
                max: FILE_NAME_MAX_BYTES
            })
        );
        let edge = format!("{}.jpg", "a".repeat(FILE_NAME_MAX_BYTES - 4));
        assert_eq!(checked_offered_name(jpg, &edge), Ok(edge.clone()));
        // No extension stays none.
        let bare = Path::new("/a/Makefile");
        assert_eq!(checked_offered_name(bare, "Notes"), Ok("Notes".into()));
        assert_eq!(checked_offered_name(bare, "Notes.txt"), Err(E::Extension));
        // Case-sensitive, last dot only.
        let tar = Path::new("/a/x.tar.gz");
        assert_eq!(checked_offered_name(tar, "y.tar.gz"), Ok("y.tar.gz".into()));
        assert_eq!(checked_offered_name(tar, "y.gz"), Ok("y.gz".into()));
        assert_eq!(checked_offered_name(tar, "y.tar"), Err(E::Extension));
    }

    #[test]
    fn offered_names_are_bounded() {
        let long = PathBuf::from(format!("/tmp/{}", "é".repeat(200)));
        let n = offered_name(&long);
        assert!(n.len() <= FILE_NAME_MAX_BYTES);
        assert!(n.chars().all(|c| c == 'é'));
        assert_eq!(offered_name(Path::new("/a/b/c.txt")), "c.txt");
    }
}
