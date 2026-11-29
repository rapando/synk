//! What the guest listener does with a request: the access checks of PROTOCOL §13.3 in
//! their exact order, the keyed check of §13.4, and the endpoints of §13.5.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use bytes::Bytes;
use hyper::Method;
use ring::rand::{SecureRandom, SystemRandom};
use synk_proto::Hash;
use synk_proto::bytes::FromBase64;
use synk_proto::guest::{
    GUEST_VERSION, GuestBatchId, GuestBatchRequest, GuestBatchState, GuestBatchStatus, GuestError,
    GuestErrorKind, GuestFileState, GuestFileStatus, GuestInfo, GuestManifest, guest_chunk_size,
    guest_max_chunk_body,
};
use synk_proto::ids::TransferId;
use synk_proto::peer::ErrorCode;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::seal::BatchKeys;
use super::{
    Batch, BatchInner, FileSlot, GUEST_PEER, GuestEnd, GuestNotice, LOCKOUT_FAILURES, LOCKOUT_SPAN,
    MAX_BAD_TAGS, MAX_BATCHES_PER_LINK, MAX_WAITING, Shared, clean_label, files,
};
use crate::events::{Direction, PauseReason, Route, TransferEvent, TransferState};
use crate::names;
use crate::net::guest_http::{GuestService, Reply, RequestHead};

const PAGE_HTML: &str = include_str!("../../guest-page/guest.html");
const PAGE_CSS: &str = include_str!("../../guest-page/guest.css");
const PAGE_JS: &str = include_str!("../../guest-page/guest.js");
const PAGE_TRANSPORT_JS: &str = include_str!("../../guest-page/guest-transport.js");
const PAGE_WORKER_JS: &str = include_str!("../../guest-page/guest-worker.js");
/// Built by `scripts/build-guest-wasm.sh`; its sha256 is in `guest.wasm.sha256`.
pub(super) const PAGE_WASM: &[u8] = include_bytes!("../../guest-page/guest.wasm");

/// The one answer to every access failure (§13.3).
fn ended() -> Reply {
    Reply::json(410, br#"{"error":"ended"}"#.to_vec())
}

/// The answer to a failed keyed check (§13.3): retryable, no state changed.
fn auth_failed() -> Reply {
    Reply::json(403, br#"{"error":"auth"}"#.to_vec())
}

fn json_body<T: serde::Serialize>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

/// An answer with the keyed check of its body (§13.4).
fn signed(keys: &BatchKeys, counter: u64, status: u16, body: Vec<u8>) -> Reply {
    let mac = keys.response_mac(counter, &body);
    let mut reply = Reply::json(status, body);
    reply
        .headers
        .push(("x-synk-mac", data_encoding::BASE64URL_NOPAD.encode(&mac)));
    reply
}

fn signed_error(
    keys: &BatchKeys,
    counter: u64,
    status: u16,
    kind: GuestErrorKind,
    next: Option<u64>,
) -> Reply {
    signed(
        keys,
        counter,
        status,
        json_body(&GuestError { error: kind, next }),
    )
}

fn static_reply(content_type: &'static str, text: &'static str) -> Reply {
    bytes_reply(content_type, text.as_bytes())
}

fn bytes_reply(content_type: &'static str, bytes: &'static [u8]) -> Reply {
    Reply {
        status: 200,
        content_type,
        headers: Vec::new(),
        body: Bytes::from_static(bytes),
    }
}

#[derive(Debug, PartialEq)]
enum Route2 {
    Redirect,
    Page,
    Css,
    Js,
    Transport,
    Worker,
    Wasm,
    Info,
    Batches,
    Batch(GuestBatchId),
    Chunk(GuestBatchId, u32, u64),
    Finish(GuestBatchId, u32),
    Other,
}

/// `/g/<token><rest>` into (token text, rest).
fn split_path(path: &str) -> Option<(&str, &str)> {
    let after = path.strip_prefix("/g/")?;
    Some(match after.find('/') {
        Some(i) => after.split_at(i),
        None => (after, ""),
    })
}

fn route(rest: &str) -> Route2 {
    let parts: Vec<&str> = rest.split('/').collect();
    // rest is "" or starts with '/', so parts[0] is "".
    match parts.as_slice() {
        [""] => Route2::Redirect,
        ["", ""] => Route2::Page,
        ["", "guest.css"] => Route2::Css,
        ["", "guest.js"] => Route2::Js,
        ["", "guest-transport.js"] => Route2::Transport,
        ["", "guest-worker.js"] => Route2::Worker,
        ["", "guest.wasm"] => Route2::Wasm,
        ["", "info"] => Route2::Info,
        ["", "batches"] => Route2::Batches,
        ["", "batches", id] => GuestBatchId::from_base64(id).map_or(Route2::Other, Route2::Batch),
        ["", "batches", id, "files", i, "chunks", n] => {
            match (
                GuestBatchId::from_base64(id),
                i.parse::<u32>(),
                n.parse::<u64>(),
            ) {
                (Ok(id), Ok(i), Ok(n)) => Route2::Chunk(id, i, n),
                _ => Route2::Other,
            }
        }
        ["", "batches", id, "files", i, "finish"] => {
            match (GuestBatchId::from_base64(id), i.parse::<u32>()) {
                (Ok(id), Ok(i)) => Route2::Finish(id, i),
                _ => Route2::Other,
            }
        }
        _ => Route2::Other,
    }
}

/// The `Content-Type` a request must carry, if it has a body (§13.1).
fn wanted_content_type(method: &Method, route: &Route2) -> Option<&'static str> {
    match (method, route) {
        (&Method::POST, Route2::Batches) => Some("application/json"),
        (&Method::PUT, Route2::Chunk(..)) | (&Method::POST, Route2::Finish(..)) => {
            Some("application/octet-stream")
        }
        _ => None,
    }
}

fn parse_auth(header: &str) -> Option<(u64, Vec<u8>)> {
    let (counter, tag) = header.split_once('.')?;
    let counter = counter.parse::<u64>().ok()?;
    let tag = data_encoding::BASE64URL_NOPAD.decode(tag.as_bytes()).ok()?;
    Some((counter, tag))
}

fn is_storage_full(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::StorageFull || e.raw_os_error() == Some(28)
}

impl Shared {
    fn peer_ip(&self, head: &RequestHead) -> IpAddr {
        #[cfg(test)]
        if let Some(ip) = *self.pretend_peer.lock().unwrap_or_else(|e| e.into_inner()) {
            return ip;
        }
        head.peer.ip()
    }

    fn record_failure(&self, ip: IpAddr) {
        let now = Instant::now();
        let mut map = self.lockout.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 1024 {
            map.retain(|_, l| l.until.is_some_and(|u| u > now) || !l.fails.is_empty());
        }
        let entry = map.entry(ip).or_default();
        entry
            .fails
            .retain(|t| now.duration_since(*t) < LOCKOUT_SPAN);
        entry.fails.push(now);
        if entry.fails.len() >= LOCKOUT_FAILURES {
            entry.fails.clear();
            entry.until = Some(now + LOCKOUT_SPAN);
        }
    }

    fn is_locked(&self, ip: IpAddr) -> bool {
        let map = self.lockout.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&ip)
            .and_then(|l| l.until)
            .is_some_and(|u| u > Instant::now())
    }

    pub(super) fn has_space(&self, bytes: u64) -> bool {
        (self.cfg.free_space)(&self.cfg.dir).is_ok_and(|free| free >= bytes)
    }

    /// Moves a waiting batch to allowed and announces the transfer.
    pub(super) fn allow_batch(&self, batch: &Batch, inner: &mut BatchInner) {
        self.leave_waiting();
        tracing::debug!(
            files = batch.names.len(),
            total = batch.total,
            "guest batch allowed"
        );
        let now = Instant::now();
        inner.state = GuestBatchState::Allowed;
        inner.announced = true;
        inner.last_chunk = now;
        inner.last_seen = now;
        let files = batch
            .names
            .iter()
            .zip(&batch.sizes)
            .map(|(name, size)| crate::events::FileSummary {
                name: name.clone(),
                size: *size,
            })
            .collect();
        self.emit(TransferEvent::Added {
            album: None,
            id: batch.tid,
            direction: Direction::Incoming,
            peer: GUEST_PEER,
            files,
            note: None,
        });
        self.emit(TransferEvent::Route {
            id: batch.tid,
            route: Route::Direct,
        });
        self.emit(TransferEvent::State {
            id: batch.tid,
            state: TransferState::Receiving,
        });
    }

    pub(super) fn leave_waiting(&self) {
        let mut link = self.link.lock().unwrap_or_else(|e| e.into_inner());
        link.waiting = link.waiting.saturating_sub(1);
    }

    /// Fails one file: its partial data is removed and its bytes given back.
    async fn fail_file(&self, batch: &Batch, inner: &mut BatchInner, i: usize, code: ErrorCode) {
        tracing::debug!(file = i, ?code, "guest file failed");
        let slot = &mut inner.files[i];
        self.discard(slot).await;
        slot.state = GuestFileState::Failed;
        slot.error = Some(code);
        self.emit(TransferEvent::FileFailed {
            id: batch.tid,
            file_index: u32::try_from(i).unwrap_or(u32::MAX),
            code,
        });
        self.check_done(batch, inner);
    }

    fn check_done(&self, batch: &Batch, inner: &mut BatchInner) {
        if inner.complete || !inner.announced {
            return;
        }
        let all_done = inner
            .files
            .iter()
            .all(|f| matches!(f.state, GuestFileState::Saved | GuestFileState::Failed));
        if !all_done {
            return;
        }
        inner.complete = true;
        inner.finished_at = Some(Instant::now());
        self.progress(batch, inner, true);
        let failed = inner.files.iter().find_map(|f| match f.state {
            GuestFileState::Failed => Some(f.error.unwrap_or(ErrorCode::Internal)),
            _ => None,
        });
        let state = match failed {
            Some(code) => TransferState::Failed(code),
            None => TransferState::Saved,
        };
        self.emit(TransferEvent::State {
            id: batch.tid,
            state,
        });
    }

    fn progress(&self, batch: &Batch, inner: &mut BatchInner, force: bool) {
        let now = Instant::now();
        let due = inner
            .last_progress
            .is_none_or(|t| now.duration_since(t) >= crate::events::PROGRESS_INTERVAL);
        if !(due || force) {
            return;
        }
        inner.last_progress = Some(now);
        let done: u64 = inner.files.iter().map(|f| f.received).sum();
        self.emit(TransferEvent::Progress {
            id: batch.tid,
            done,
            total: batch.total,
        });
    }

    /// The access checks of §13.3 up to and including "link not stopped". `Err(true)`
    /// counts as a failure of the source toward its lockout.
    fn check_access(&self, head: &RequestHead) -> Result<(), bool> {
        let local = head.local.to_string();
        // Host, Origin, Content-Type.
        if head.host.as_deref() != Some(local.as_str()) {
            return Err(true);
        }
        if let Some(origin) = &head.origin
            && *origin != format!("http://{local}")
        {
            return Err(true);
        }
        let parts = split_path(&head.path);
        let route = parts.map_or(Route2::Other, |(_, rest)| route(rest));
        if let Some(want) = wanted_content_type(&head.method, &route) {
            let media = head
                .content_type
                .as_deref()
                .and_then(|c| c.split(';').next())
                .map(str::trim);
            if !media.is_some_and(|m| m.eq_ignore_ascii_case(want)) {
                return Err(true);
            }
        }
        // Same subnet as the link's interface (loopback only exists in test builds).
        let ip = self.peer_ip(head);
        if !self.cfg.interface.contains(ip) {
            return Err(true);
        }
        // Not locked out.
        if self.is_locked(ip) {
            return Err(false);
        }
        // Token, compared in constant time.
        let Some((tok, _)) = parts else {
            return Err(true);
        };
        let given = synk_proto::guest::GuestToken::from_base64(tok);
        // Constant time: `blake3::Hash` equality, over the token padded to 32 bytes.
        let pad = |t: &[u8; 16]| {
            let mut b = [0u8; 32];
            b[..16].copy_from_slice(t);
            blake3::Hash::from_bytes(b)
        };
        let ok = given.is_ok_and(|g| pad(g.as_bytes()) == pad(self.token.as_bytes()));
        if !ok {
            return Err(true);
        }
        // Not stopped.
        if self.is_over() {
            return Err(false);
        }
        Ok(())
    }

    /// The keyed check of §13.4 on a request: its counter when the tag is right.
    fn check_auth(&self, head: &RequestHead, body: &[u8], keys: &BatchKeys) -> Option<u64> {
        let (counter, tag) = parse_auth(head.auth.as_deref()?)?;
        keys.verify_request(head.method.as_str(), &head.path, counter, &tag, body)
            .then_some(counter)
    }

    /// The chunk size in bytes (the receiver's choice, §13.5).
    fn chunk(&self) -> u64 {
        guest_chunk_size(self.cfg.chunk_log2) as u64
    }

    fn info(&self) -> Reply {
        Reply::json(
            200,
            json_body(&GuestInfo {
                version: GUEST_VERSION,
                owner: self.cfg.owner.clone(),
                window_left_s: self.window_left().as_secs(),
                chunk_log2: self.cfg.chunk_log2,
                limits: self.cfg.limits,
            }),
        )
    }

    async fn post_batch(&self, head: &RequestHead, body: &Bytes) -> Reply {
        if self.window_left().is_zero() {
            return ended();
        }
        let Ok(req) = serde_json::from_slice::<GuestBatchRequest>(body) else {
            return auth_failed();
        };
        let id = req.batch_id;
        let keys = BatchKeys::derive(&self.key, &id);
        let Some(counter) = self.check_auth(head, body, &keys) else {
            return auth_failed();
        };
        // The keyed check passed. A batch id is accepted once per link; a slot among the
        // waiting batches is reserved.
        {
            let mut link = self.link.lock().unwrap_or_else(|e| e.into_inner());
            if link.used.contains(&id) {
                return signed_error(&keys, counter, 409, GuestErrorKind::Duplicate, None);
            }
            if link.used.len() >= MAX_BATCHES_PER_LINK || link.waiting >= MAX_WAITING {
                return signed_error(&keys, counter, 429, GuestErrorKind::Busy, None);
            }
            link.used.insert(id);
            link.waiting += 1;
        }
        match self.admit_manifest(head, &keys, &req, counter).await {
            Ok(reply) => reply,
            Err(reply) => {
                self.leave_waiting();
                reply
            }
        }
    }

    async fn admit_manifest(
        &self,
        head: &RequestHead,
        keys: &BatchKeys,
        req: &GuestBatchRequest,
        counter: u64,
    ) -> Result<Reply, Reply> {
        let bad = |status, kind| signed_error(keys, counter, status, kind, None);
        let id = req.batch_id;
        let manifest: GuestManifest = keys
            .open_manifest(&id, req.manifest.as_ref())
            .and_then(|plain| serde_json::from_slice(&plain).ok())
            .ok_or_else(|| bad(400, GuestErrorKind::VerificationFailed))?;
        let limits = self.cfg.limits;
        let count = u32::try_from(manifest.files.len()).unwrap_or(u32::MAX);
        if count == 0 || count > limits.max_files {
            return Err(bad(413, GuestErrorKind::TooLarge));
        }
        let mut total = 0u64;
        for f in &manifest.files {
            if f.size > limits.max_file_bytes {
                return Err(bad(413, GuestErrorKind::TooLarge));
            }
            total = total
                .checked_add(f.size)
                .ok_or_else(|| bad(413, GuestErrorKind::TooLarge))?;
        }
        let used = self.received.load(Ordering::Acquire);
        if total > limits.max_link_bytes || used.saturating_add(total) > limits.max_link_bytes {
            return Err(bad(413, GuestErrorKind::TooLarge));
        }
        if !self.has_space(total) {
            return Err(bad(507, GuestErrorKind::StorageFull));
        }
        let mut tid = [0u8; TransferId::LEN];
        SystemRandom::new()
            .fill(&mut tid)
            .map_err(|_| bad(500, GuestErrorKind::Unknown))?;
        let now = Instant::now();
        let batch = Arc::new(Batch {
            id,
            tid: TransferId(tid),
            device: clean_label(&manifest.device),
            peer: self.peer_ip(head),
            names: manifest
                .files
                .iter()
                .map(|f| names::sanitize(&f.name))
                .collect(),
            sizes: manifest.files.iter().map(|f| f.size).collect(),
            total,
            inner: tokio::sync::Mutex::new(BatchInner {
                state: GuestBatchState::Waiting,
                last_counter: Some(counter),
                created: now,
                last_chunk: now,
                last_seen: now,
                finished_at: None,
                paused: false,
                announced: false,
                complete: false,
                files: manifest
                    .files
                    .iter()
                    .map(|f| FileSlot {
                        state: GuestFileState::Receiving,
                        acked: 0,
                        received: 0,
                        total_chunks: f.size.div_ceil(self.chunk()).max(1),
                        file: None,
                        temp: None,
                        bad_tags: 0,
                        root: None,
                        error: None,
                    })
                    .collect(),
                last_progress: None,
                taken: Default::default(),
            }),
        });
        let offer = batch.offer();
        {
            let mut link = self.link.lock().unwrap_or_else(|e| e.into_inner());
            link.batches.insert(id, batch);
        }
        let _ = self.notices.send(GuestNotice::Waiting(offer));
        let status = GuestBatchStatus {
            state: GuestBatchState::Waiting,
            files: Vec::new(),
        };
        Ok(signed(keys, counter, 201, json_body(&status)))
    }

    fn status(&self, inner: &BatchInner) -> GuestBatchStatus {
        let files = if inner.state == GuestBatchState::Allowed {
            inner
                .files
                .iter()
                .map(|f| GuestFileStatus {
                    acked: f.acked,
                    state: f.state,
                    root: f.root,
                })
                .collect()
        } else {
            Vec::new()
        };
        GuestBatchStatus {
            state: inner.state,
            files,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn put_chunk(
        &self,
        head: &RequestHead,
        body: &Bytes,
        batch: &Batch,
        inner: &mut BatchInner,
        keys: &BatchKeys,
        counter: u64,
        file: u32,
        n: u64,
    ) -> Reply {
        let err = |status, kind, next| signed_error(keys, counter, status, kind, next);
        match inner.state {
            GuestBatchState::Allowed => {}
            GuestBatchState::Waiting => return err(403, GuestErrorKind::Forbidden, None),
            _ => return err(410, GuestErrorKind::Ended, None),
        }
        let Some(i) = usize::try_from(file)
            .ok()
            .filter(|i| *i < inner.files.len())
        else {
            return err(404, GuestErrorKind::NotFound, None);
        };
        match inner.files[i].state {
            GuestFileState::Receiving => {}
            GuestFileState::Failed => return err(400, GuestErrorKind::VerificationFailed, None),
            _ => return err(409, GuestErrorKind::Duplicate, Some(inner.files[i].acked)),
        }
        if n != inner.files[i].acked {
            return err(409, GuestErrorKind::Duplicate, Some(inner.files[i].acked));
        }
        let size = batch.sizes[i];
        let total_chunks = inner.files[i].total_chunks;
        if n >= total_chunks {
            self.fail_file(batch, inner, i, ErrorCode::TooLarge).await;
            return err(413, GuestErrorKind::TooLarge, None);
        }
        let is_last = n + 1 == total_chunks;
        let Some(plain) = keys.open_chunk(&batch.id, file, n, head.last, body) else {
            // A failed tag after a valid keyed check: corrupted or hostile data.
            let slot = &mut inner.files[i];
            slot.bad_tags += 1;
            if slot.bad_tags >= MAX_BAD_TAGS {
                self.fail_file(batch, inner, i, ErrorCode::VerificationFailed)
                    .await;
            }
            return err(400, GuestErrorKind::VerificationFailed, None);
        };
        let chunk = self.chunk();
        let expected = if is_last { size - n * chunk } else { chunk };
        let len = plain.len() as u64;
        if head.last != is_last || len != expected {
            let (code, kind) = if len > expected {
                (ErrorCode::TooLarge, GuestErrorKind::TooLarge)
            } else {
                (
                    ErrorCode::VerificationFailed,
                    GuestErrorKind::VerificationFailed,
                )
            };
            self.fail_file(batch, inner, i, code).await;
            return err(
                if kind == GuestErrorKind::TooLarge {
                    413
                } else {
                    400
                },
                kind,
                None,
            );
        }
        // The link's byte quota counts what was received.
        let max = self.cfg.limits.max_link_bytes;
        let before = self.received.fetch_add(len, Ordering::AcqRel);
        if before.saturating_add(len) > max {
            self.refund(len);
            self.fail_file(batch, inner, i, ErrorCode::TooLarge).await;
            return err(413, GuestErrorKind::TooLarge, None);
        }
        let slot = &mut inner.files[i];
        match self.write_chunk(slot, size, n, &plain).await {
            Ok(()) => {}
            Err(e) => {
                self.refund(len);
                if is_storage_full(&e) {
                    self.emit(TransferEvent::State {
                        id: batch.tid,
                        state: TransferState::Paused(PauseReason::Error(ErrorCode::StorageFull)),
                    });
                    inner.paused = true;
                    return err(507, GuestErrorKind::StorageFull, None);
                }
                self.fail_file(batch, inner, i, ErrorCode::Internal).await;
                return err(500, GuestErrorKind::Unknown, None);
            }
        }
        let slot = &mut inner.files[i];
        slot.acked += 1;
        slot.received += len;
        inner.last_chunk = Instant::now();
        self.progress(batch, inner, false);
        signed(keys, counter, 204, Vec::new())
    }

    /// Writes chunk `n` at its place in the partial file, creating the file on the first
    /// chunk.
    async fn write_chunk(
        &self,
        slot: &mut FileSlot,
        size: u64,
        n: u64,
        plain: &[u8],
    ) -> std::io::Result<()> {
        if slot.file.is_none() {
            if !self.has_space(size) {
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull));
            }
            let dir = self.cfg.dir.clone();
            let (f, path) = tokio::task::spawn_blocking(move || files::create_temp(&dir))
                .await
                .map_err(std::io::Error::other)??;
            slot.temp = Some(path);
            slot.file = Some(tokio::fs::File::from_std(f));
        }
        let Some(file) = slot.file.as_mut() else {
            return Err(std::io::Error::other("no file"));
        };
        file.seek(std::io::SeekFrom::Start(n * self.chunk()))
            .await?;
        file.write_all(plain).await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish_file(
        self: &Arc<Self>,
        body: &Bytes,
        batch: &Arc<Batch>,
        inner: &mut BatchInner,
        keys: &BatchKeys,
        counter: u64,
        file: u32,
    ) -> Reply {
        let err = |status, kind, next| signed_error(keys, counter, status, kind, next);
        match inner.state {
            GuestBatchState::Allowed => {}
            GuestBatchState::Waiting => return err(403, GuestErrorKind::Forbidden, None),
            _ => return err(410, GuestErrorKind::Ended, None),
        }
        let Some(i) = usize::try_from(file)
            .ok()
            .filter(|i| *i < inner.files.len())
        else {
            return err(404, GuestErrorKind::NotFound, None);
        };
        let verifying = || signed(keys, counter, 202, br#"{"state":"verifying"}"#.to_vec());
        match inner.files[i].state {
            GuestFileState::Receiving => {}
            GuestFileState::Verifying | GuestFileState::Saved => return verifying(),
            _ => return err(400, GuestErrorKind::VerificationFailed, None),
        }
        if inner.files[i].acked != inner.files[i].total_chunks {
            return err(409, GuestErrorKind::Duplicate, Some(inner.files[i].acked));
        }
        let Some(root) = keys.open_root(&batch.id, file, body) else {
            let slot = &mut inner.files[i];
            slot.bad_tags += 1;
            if slot.bad_tags >= MAX_BAD_TAGS {
                self.fail_file(batch, inner, i, ErrorCode::VerificationFailed)
                    .await;
            }
            return err(400, GuestErrorKind::VerificationFailed, None);
        };
        let slot = &mut inner.files[i];
        let Some(handle) = slot.file.take() else {
            self.fail_file(batch, inner, i, ErrorCode::Internal).await;
            return err(500, GuestErrorKind::Unknown, None);
        };
        slot.state = GuestFileState::Verifying;
        inner.last_chunk = Instant::now();
        // Hashing, the size check and the rename run off the request path.
        tokio::spawn(self.clone().verify(batch.clone(), i, handle, root));
        verifying()
    }

    /// Hashes the finished partial file from disk, compares size and root, then renames
    /// it to its final name (PROTOCOL §13.7).
    async fn verify(
        self: Arc<Self>,
        batch: Arc<Batch>,
        i: usize,
        handle: tokio::fs::File,
        expected: [u8; 32],
    ) {
        let std_file = handle.into_std().await;
        let hashed = tokio::task::spawn_blocking(move || {
            let mut f = std_file;
            files::sync_and_hash(&mut f)
        })
        .await;
        let mut inner = batch.inner.lock().await;
        if inner.state != GuestBatchState::Allowed
            || inner.files[i].state != GuestFileState::Verifying
        {
            return; // ended meanwhile; its partial data is already removed
        }
        let size = batch.sizes[i];
        let good = matches!(&hashed, Ok(Ok((len, hash))) if *len == size && *hash == expected);
        if !good {
            self.fail_file(&batch, &mut inner, i, ErrorCode::VerificationFailed)
                .await;
            return;
        }
        let Some(temp) = inner.files[i].temp.clone() else {
            self.fail_file(&batch, &mut inner, i, ErrorCode::Internal)
                .await;
            return;
        };
        let renamed = {
            let _guard = self.rename.lock().await;
            let name = names::unique_name(&self.cfg.dir, &batch.names[i], &inner.taken);
            let path = self.cfg.dir.join(&name);
            tokio::fs::rename(&temp, &path).await.map(|()| (name, path))
        };
        let (name, path) = match renamed {
            Ok(x) => x,
            Err(_) => {
                self.fail_file(&batch, &mut inner, i, ErrorCode::Internal)
                    .await;
                return;
            }
        };
        inner.files[i].temp = None;
        if self.cfg.quarantine {
            let p = path.clone();
            let marked = tokio::task::spawn_blocking(move || files::quarantine(&p)).await;
            if !matches!(marked, Ok(Ok(()))) {
                // Fail closed: a file Gatekeeper cannot check is not handed over.
                let _ = tokio::fs::remove_file(&path).await;
                self.fail_file(&batch, &mut inner, i, ErrorCode::Internal)
                    .await;
                return;
            }
        }
        inner.taken.insert(name.to_lowercase());
        let slot = &mut inner.files[i];
        slot.state = GuestFileState::Saved;
        slot.root = Some(Hash(expected));
        self.emit(TransferEvent::FileDone {
            id: batch.tid,
            file_index: u32::try_from(i).unwrap_or(u32::MAX),
            path: Some(path),
        });
        self.check_done(&batch, &mut inner);
    }
}

impl GuestService for Arc<Shared> {
    fn admit(&self, head: &RequestHead) -> Result<(), Reply> {
        match self.check_access(head) {
            Ok(()) => Ok(()),
            Err(count) => {
                tracing::debug!("guest request refused");
                if count {
                    self.record_failure(self.peer_ip(head));
                }
                Err(ended())
            }
        }
    }

    fn max_chunk_body(&self) -> usize {
        guest_max_chunk_body(self.cfg.chunk_log2)
    }

    async fn handle(&self, head: RequestHead, body: Bytes) -> Reply {
        let Some((tok, rest)) = split_path(&head.path) else {
            return ended();
        };
        if head.has_query {
            return ended();
        }
        let get = head.method == Method::GET;
        match route(rest) {
            Route2::Redirect if get => {
                let mut r = Reply::json(308, Vec::new());
                r.headers.push(("location", format!("/g/{tok}/")));
                r
            }
            Route2::Page if get => static_reply("text/html; charset=utf-8", PAGE_HTML),
            Route2::Css if get => static_reply("text/css; charset=utf-8", PAGE_CSS),
            Route2::Js if get => static_reply("text/javascript; charset=utf-8", PAGE_JS),
            Route2::Transport if get => {
                static_reply("text/javascript; charset=utf-8", PAGE_TRANSPORT_JS)
            }
            Route2::Worker if get => static_reply("text/javascript; charset=utf-8", PAGE_WORKER_JS),
            Route2::Wasm if get => bytes_reply("application/wasm", PAGE_WASM),
            Route2::Info if get => self.info(),
            Route2::Batches if head.method == Method::POST => self.post_batch(&head, &body).await,
            Route2::Batch(id) if get || head.method == Method::DELETE => {
                let (batch, keys, counter) = match self.authenticate(&head, &body, &id) {
                    Ok(x) => x,
                    Err(reply) => return reply,
                };
                let mut inner = batch.inner.lock().await;
                if !self.enter(&batch, &mut inner, counter) {
                    return auth_failed();
                }
                if get {
                    signed(&keys, counter, 200, json_body(&self.status(&inner)))
                } else {
                    self.end_batch(&batch, &mut inner, GuestEnd::Cancelled)
                        .await;
                    signed(&keys, counter, 204, Vec::new())
                }
            }
            Route2::Chunk(id, file, n) if head.method == Method::PUT => {
                let (batch, keys, counter) = match self.authenticate(&head, &body, &id) {
                    Ok(x) => x,
                    Err(reply) => return reply,
                };
                let mut inner = batch.inner.lock().await;
                if !self.enter(&batch, &mut inner, counter) {
                    return auth_failed();
                }
                self.put_chunk(&head, &body, &batch, &mut inner, &keys, counter, file, n)
                    .await
            }
            Route2::Finish(id, file) if head.method == Method::POST => {
                let (batch, keys, counter) = match self.authenticate(&head, &body, &id) {
                    Ok(x) => x,
                    Err(reply) => return reply,
                };
                let mut inner = batch.inner.lock().await;
                if !self.enter(&batch, &mut inner, counter) {
                    return auth_failed();
                }
                self.finish_file(&body, &batch, &mut inner, &keys, counter, file)
                    .await
            }
            _ => ended(),
        }
    }
}

impl Shared {
    /// The keyed check of a request about batch `id`, and the batch.
    fn authenticate(
        &self,
        head: &RequestHead,
        body: &Bytes,
        id: &GuestBatchId,
    ) -> Result<(Arc<Batch>, BatchKeys, u64), Reply> {
        let keys = BatchKeys::derive(&self.key, id);
        let Some(counter) = self.check_auth(head, body, &keys) else {
            return Err(auth_failed());
        };
        let batch = {
            let link = self.link.lock().unwrap_or_else(|e| e.into_inner());
            link.batches.get(id).cloned()
        };
        match batch {
            Some(b) => Ok((b, keys, counter)),
            None => Err(signed_error(
                &keys,
                counter,
                404,
                GuestErrorKind::NotFound,
                None,
            )),
        }
    }

    /// The counter rule of §13.4: a repeated or lower counter is refused and changes
    /// nothing. A request that passes also shows the page is alive (a paused transfer
    /// resumes).
    fn enter(&self, batch: &Batch, inner: &mut BatchInner, counter: u64) -> bool {
        if inner.last_counter.is_some_and(|last| counter <= last) {
            return false;
        }
        inner.last_counter = Some(counter);
        inner.last_seen = Instant::now();
        if inner.paused
            && inner.announced
            && !inner.complete
            && inner.state == GuestBatchState::Allowed
        {
            inner.paused = false;
            self.emit(TransferEvent::State {
                id: batch.tid,
                state: TransferState::Receiving,
            });
        }
        true
    }
}
