//! Outgoing transfers (`docs/PROTOCOL.md` §4.4 "Send, both online", §6 "Sender").
//!
//! The sender hashes each file once (root + manifest), records the offer, connects, and
//! sends `Offer`. The receiver pulls: every lane request is served by [`serve_lane`],
//! which re-reads each leaf from disk and checks it against the sender's own manifest
//! before sending it, so a file changed after the offer is reported as `SourceChanged`
//! instead of being sent.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use synk_proto::Hash;
use synk_proto::chunking::{CV_LEN, IndexSet, LEAF_LOG2_V1, LeafLayout};
use synk_proto::codec::to_cbor;
use synk_proto::identity::DeviceKey;
use synk_proto::ids::TransferId;
use synk_proto::peer::{
    Cancel, CancelAck, CancelReason, ControlMessage, DeferReason, DeliveredAck, Disposition,
    Encoding, ErrorCode, FILE_NAME_MAX_BYTES, FileEntry, FileProgress, FrameHeader, FrameKind,
    LaneRequest, MAX_CVS_PER_MANIFEST_REQUEST, MAX_ITEMS_PER_LEAF_REQUEST,
    MAX_LEAVES_PER_LEAF_REQUEST, Note, Offer, PeerError,
};
use tokio::sync::mpsc;

use super::session::{self, Session};
use super::{Inner, TransferError, lock};
use crate::events::{FileSummary, PauseReason, TransferEvent, TransferState};
use crate::files;
use crate::net::{RecvHalf, SendHalf};
use crate::store::{OutgoingRecord, OutgoingStatus};
use crate::tree::verify_leaf;
use crate::wire::{read_lane_request, write_lane_frame};

/// Messages for an outgoing transfer's task.
#[derive(Debug)]
pub(crate) enum OutMsg {
    Accept,
    Defer(DeferReason),
    Decline(ErrorCode),
    Progress(Vec<FileProgress>),
    Delivered(Vec<u32>),
    PeerCancel(Cancel),
    PeerError(ErrorCode),
    /// A lane could not serve a leaf (source changed or unreadable).
    LaneFailed(ErrorCode),
    UserCancel,
    ConnectionLost,
}

/// A hashed file being offered.
#[derive(Debug)]
pub(crate) struct OutFile {
    path: PathBuf,
    layout: LeafLayout,
    root: Hash,
    manifest: Vec<u8>,
    modified_at: Option<i64>,
}

/// Live state of one outgoing transfer.
#[derive(Debug)]
pub(crate) struct OutgoingTransfer {
    pub id: TransferId,
    pub peer: DeviceKey,
    tx: mpsc::UnboundedSender<OutMsg>,
    /// Set once hashing finished, before the offer is sent.
    files: OnceLock<Vec<OutFile>>,
    session: Mutex<Option<Arc<Session>>>,
    cancelled: AtomicBool,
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

    /// Files, if this transfer may be served to `peer` (offered to it, not cancelled).
    fn servable(&self, peer: &DeviceKey) -> Option<&[OutFile]> {
        if self.peer != *peer || self.cancelled.load(Ordering::SeqCst) {
            return None;
        }
        self.files.get().map(Vec::as_slice)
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

/// Bytes covered by `verified` leaves of `layout`.
fn verified_bytes(layout: &LeafLayout, verified: &IndexSet) -> u64 {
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

fn source_error(e: std::io::Error) -> TransferError {
    match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::UnexpectedEof => {
            TransferError::SourceChanged
        }
        _ => TransferError::SourceUnavailable(e),
    }
}

fn unix_now() -> i64 {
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
    /// Terminal after this side sent `Cancel`: the stored state stays (tombstone)
    /// until `CancelAck`.
    Cancelled(TransferState),
    /// Not terminal: report the state and wait (only a cancel can follow in task 3).
    Paused(TransferState),
}

/// Runs one outgoing transfer to its end.
pub(crate) async fn run(
    inner: Arc<Inner>,
    t: Arc<OutgoingTransfer>,
    mut rx: mpsc::UnboundedReceiver<OutMsg>,
    paths: Vec<PathBuf>,
    summaries: Vec<FileSummary>,
    note: Option<Note>,
) {
    let mut end = drive(&inner, &t, &mut rx, paths, summaries, note).await;
    loop {
        match end {
            End::Done(state) => {
                inner.emit_state(t.id, state);
                let _ = inner.store().remove(t.id);
                inner.remove_outgoing(&t.id);
                return;
            }
            End::Cancelled(state) => {
                t.cancelled.store(true, Ordering::SeqCst);
                inner.emit_state(t.id, state);
                inner.remove_outgoing(&t.id);
                return;
            }
            End::Paused(state) => {
                inner.emit_state(t.id, state);
                // Extension point for task 4: reconnect and re-offer here.
                end = wait_while_paused(&inner, &t, &mut rx).await;
            }
        }
    }
}

/// While paused, only cancellation can change anything in task 3.
async fn wait_while_paused(
    inner: &Inner,
    t: &Arc<OutgoingTransfer>,
    rx: &mut mpsc::UnboundedReceiver<OutMsg>,
) -> End {
    while let Some(msg) = rx.recv().await {
        match msg {
            OutMsg::UserCancel => return user_cancel(inner, t),
            OutMsg::PeerCancel(c) => return peer_cancel(t, c),
            _ => {}
        }
    }
    End::Done(TransferState::Cancelled { by_peer: false })
}

fn current_session(t: &OutgoingTransfer) -> Option<Arc<Session>> {
    lock(&t.session).clone()
}

fn user_cancel(inner: &Inner, t: &OutgoingTransfer) -> End {
    t.cancelled.store(true, Ordering::SeqCst);
    match current_session(t) {
        Some(s) if s.is_open() => {
            inner.send_cancel(&s, t.id, CancelReason::User, None);
            End::Cancelled(TransferState::Cancelled { by_peer: false })
        }
        // Not offered yet, or no connection: nothing to tell the peer now (task 4
        // re-sends unacknowledged cancels after reconnecting).
        _ => End::Done(TransferState::Cancelled { by_peer: false }),
    }
}

fn peer_cancel(t: &OutgoingTransfer, c: Cancel) -> End {
    t.cancelled.store(true, Ordering::SeqCst);
    if let Some(s) = current_session(t) {
        s.send(ControlMessage::CancelAck(CancelAck { transfer_id: t.id }));
    }
    End::Done(match c.reason {
        CancelReason::User => TransferState::Cancelled { by_peer: true },
        _ => TransferState::Failed(c.code.unwrap_or(ErrorCode::Cancelled)),
    })
}

/// Hashing, offering, and the exchange with the receiver.
async fn drive(
    inner: &Arc<Inner>,
    t: &Arc<OutgoingTransfer>,
    rx: &mut mpsc::UnboundedReceiver<OutMsg>,
    paths: Vec<PathBuf>,
    summaries: Vec<FileSummary>,
    note: Option<Note>,
) -> End {
    // 1. Hash every file (streaming, one leaf in memory), cancellable.
    let hashing = async {
        let mut out = Vec::with_capacity(paths.len());
        for path in paths {
            let p = path.clone();
            let h = tokio::task::spawn_blocking(move || files::hash_file(&p, LEAF_LOG2_V1))
                .await
                .map_err(|e| TransferError::Io(std::io::Error::other(e.to_string())))?
                .map_err(source_error)?;
            out.push(OutFile {
                path,
                layout: h.layout,
                root: h.root,
                manifest: h.manifest,
                modified_at: h.modified_at,
            });
        }
        Ok::<_, TransferError>(out)
    };
    let hashed = tokio::select! {
        r = hashing => r,
        stop = until_cancel(rx) => return stop.unwrap_or(End::Done(TransferState::Cancelled { by_peer: false })),
    };
    let out_files = match hashed {
        Ok(f) => f,
        Err(e) => return end_for(&e),
    };
    let offer = Offer {
        transfer_id: t.id,
        sent_at: unix_now(),
        files: out_files
            .iter()
            .zip(&summaries)
            .map(|(f, s)| FileEntry {
                name: s.name.clone(),
                size: f.layout.size(),
                root: f.root,
                leaf_log2: f.layout.leaf_log2(),
                modified_at: f.modified_at,
            })
            .collect(),
        note,
    };
    let record = OutgoingRecord {
        offer: offer.clone(),
        peer: t.peer,
        sources: out_files.iter().map(|f| f.path.clone()).collect(),
        status: OutgoingStatus::Offered,
    };
    if let Err(e) = inner.store().save_outgoing(t.id, &record) {
        return end_for(&TransferError::Store(e));
    }
    let layouts: Vec<LeafLayout> = out_files.iter().map(|f| f.layout).collect();
    let total: u64 = layouts.iter().map(LeafLayout::size).sum();
    // Set exactly once, here.
    let _ = t.files.set(out_files);

    // 2. Connect and offer.
    let session = tokio::select! {
        r = session::session_for(inner, t.peer) => r,
        stop = until_cancel(rx) => return stop.unwrap_or(End::Done(TransferState::Cancelled { by_peer: false })),
    };
    let session = match session {
        Ok(s) => s,
        Err(e) => return end_for(&e),
    };
    if !session::bind(inner, t.id, &t.session, &session) {
        return End::Paused(TransferState::Paused(PauseReason::Offline));
    }
    session.send(ControlMessage::Offer(offer));

    // 3. Answer the receiver until delivery or an end.
    let save = |status| {
        let r = OutgoingRecord {
            status,
            ..record.clone()
        };
        inner.store().save_outgoing(t.id, &r)
    };
    let mut delivered = vec![false; layouts.len()];
    let mut verified = vec![0u64; layouts.len()];
    let mut paused = false;
    while let Some(msg) = rx.recv().await {
        match msg {
            OutMsg::Accept => {
                if let Err(e) = save(OutgoingStatus::Accepted) {
                    return end_for(&TransferError::Store(e));
                }
                if paused {
                    paused = false;
                    inner.emit_state(t.id, TransferState::Sending);
                }
            }
            OutMsg::Defer(reason) => {
                if let Err(e) = save(OutgoingStatus::Deferred) {
                    return end_for(&TransferError::Store(e));
                }
                paused = true;
                inner.emit_state(t.id, TransferState::Paused(PauseReason::Deferred(reason)));
            }
            OutMsg::Decline(code) => return End::Done(TransferState::Failed(code)),
            OutMsg::Progress(files) => {
                for fp in files {
                    let i = fp.file_index as usize;
                    if let (Some(layout), Some(f)) =
                        (layouts.get(i), t.files.get().and_then(|f| f.get(i)))
                        && f.root == fp.root
                    {
                        verified[i] = verified_bytes(layout, &fp.verified);
                    }
                }
                if paused {
                    paused = false;
                    inner.emit_state(t.id, TransferState::Sending);
                }
                inner.emit(TransferEvent::Progress {
                    id: t.id,
                    done: verified.iter().sum(),
                    total,
                });
            }
            OutMsg::Delivered(indices) => {
                let mut acked = Vec::new();
                for i in indices {
                    let Some(slot) = delivered.get_mut(i as usize) else {
                        continue;
                    };
                    acked.push(i);
                    if !*slot {
                        *slot = true;
                        verified[i as usize] = layouts[i as usize].size();
                        inner.emit(TransferEvent::FileDone {
                            id: t.id,
                            file_index: i,
                            path: None,
                        });
                    }
                }
                session.send(ControlMessage::DeliveredAck(DeliveredAck {
                    transfer_id: t.id,
                    files: acked,
                }));
                if delivered.iter().all(|d| *d) {
                    inner.emit(TransferEvent::Progress {
                        id: t.id,
                        done: total,
                        total,
                    });
                    let _ = save(OutgoingStatus::Delivered);
                    return End::Done(TransferState::Delivered);
                }
            }
            OutMsg::PeerCancel(c) => return peer_cancel(t, c),
            OutMsg::PeerError(code) => match code.disposition() {
                Disposition::Pause => {
                    paused = true;
                    inner.emit_state(t.id, TransferState::Paused(PauseReason::Error(code)));
                }
                Disposition::Fail | Disposition::Block => {
                    return End::Done(TransferState::Failed(code));
                }
            },
            OutMsg::LaneFailed(code) => {
                if code.disposition() == Disposition::Pause {
                    paused = true;
                    inner.emit_state(t.id, TransferState::Paused(PauseReason::Error(code)));
                } else {
                    t.cancelled.store(true, Ordering::SeqCst);
                    inner.send_cancel(&session, t.id, CancelReason::Failed, Some(code));
                    return End::Cancelled(TransferState::Failed(code));
                }
            }
            OutMsg::UserCancel => return user_cancel(inner, t),
            OutMsg::ConnectionLost => {
                return End::Paused(TransferState::Paused(PauseReason::Offline));
            }
        }
    }
    End::Done(TransferState::Cancelled { by_peer: false })
}

/// Waits for a message that ends the transfer before the offer went out (only a user
/// cancel can arrive then). `None` if the channel closed.
async fn until_cancel(rx: &mut mpsc::UnboundedReceiver<OutMsg>) -> Option<End> {
    while let Some(msg) = rx.recv().await {
        if let OutMsg::UserCancel = msg {
            return Some(End::Done(TransferState::Cancelled { by_peer: false }));
        }
    }
    None
}

fn end_for(e: &TransferError) -> End {
    let state = e.state();
    if state.is_terminal() {
        End::Done(state)
    } else {
        End::Paused(state)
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

/// Leaf `index` of file `fi`, read from disk and checked against our manifest.
type LeafRead = Result<(Arc<File>, Vec<u8>), TransferError>;

fn read_checked(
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
    let file = match file {
        Some(file) => file,
        None => Arc::new(File::open(&f.path).map_err(source_error)?),
    };
    files::read_leaf(&file, &f.layout, index, &mut buf).map_err(source_error)?;
    let ok = verify_leaf(&f.layout, index, &buf, &f.manifest, &f.root)
        .map_err(|e| TransferError::Protocol(e.to_string()))?;
    if !ok {
        return Err(TransferError::SourceChanged);
    }
    Ok((file, buf))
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
    while let Some(req) = read_lane_request(recv).await? {
        let id = match &req {
            LaneRequest::Manifest(m) => m.transfer_id,
            LaneRequest::Leaves(l) => l.transfer_id,
        };
        let Some(t) = inner
            .outgoing(&id)
            .filter(|t| t.servable(&s.peer).is_some())
        else {
            return error_frame(send, id, ErrorCode::UnknownTransfer, "unknown transfer").await;
        };
        let Some(out_files) = t.servable(&s.peer) else {
            return Ok(());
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
                let cvs = &f.manifest[(m.start * CV_LEN) as usize..(m.end * CV_LEN) as usize];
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
                write_lane_frame(send, &header, cvs).await?;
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
                        let fi = item.file_index;
                        let cached = match &cache {
                            Some((cid, cfi, file)) if *cid == id && *cfi == fi => {
                                Some(file.clone())
                            }
                            _ => None,
                        };
                        let t2 = t.clone();
                        let taken = std::mem::take(&mut buf);
                        let read = tokio::task::spawn_blocking(move || {
                            read_checked(&t2, fi as usize, index, cached, taken)
                        })
                        .await
                        .map_err(|e| TransferError::Io(std::io::Error::other(e.to_string())))?;
                        let (file, data) = match read {
                            Ok(r) => r,
                            Err(e) => {
                                let code = e.code().unwrap_or(ErrorCode::Internal);
                                t.send(OutMsg::LaneFailed(code));
                                return error_frame(send, id, code, "cannot serve leaf").await;
                            }
                        };
                        cache = Some((id, fi, file));
                        buf = data;
                        #[cfg(test)]
                        corrupt_hook(inner, fi, index, &mut buf);
                        let len = u32::try_from(buf.len())
                            .map_err(|e| TransferError::Protocol(e.to_string()))?;
                        let header = FrameHeader {
                            kind: FrameKind::Leaf,
                            encoding: Encoding::Raw,
                            file_index: fi,
                            index,
                            raw_len: len,
                            wire_len: len,
                        };
                        write_lane_frame(send, &header, &buf).await?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Test hook: hold serving once `hold_after` leaves were served, until released.
#[cfg(test)]
async fn hold_gate(inner: &Inner) {
    let hooks = &inner.cfg.hooks;
    let hold = *lock(&hooks.hold_after);
    if hold.is_some_and(|n| hooks.served.load(Ordering::SeqCst) >= n)
        && let Ok(permit) = hooks.gate.acquire().await
    {
        drop(permit);
    }
    hooks.served.fetch_add(1, Ordering::SeqCst);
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
    fn offered_names_are_bounded() {
        let long = PathBuf::from(format!("/tmp/{}", "é".repeat(200)));
        let n = offered_name(&long);
        assert!(n.len() <= FILE_NAME_MAX_BYTES);
        assert!(n.chars().all(|c| c == 'é'));
        assert_eq!(offered_name(Path::new("/a/b/c.txt")), "c.txt");
    }
}
