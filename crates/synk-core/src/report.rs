//! Transfer reports (PROTOCOL §8.2 "Transfer reports", client side): the app tells the
//! server, best effort, how each finished file went, so the administrator's dashboard
//! has data. File contents and keys are never part of a report.
//!
//! The pieces here are free of the UI and the network stack:
//!
//! - [`file_transfer_id`]: the per-file id both devices of a transfer derive, so the
//!   server can pair the two reports.
//! - [`ReportQueue`]: a small durable outbox (one CBOR file, replaced atomically)
//!   plus the sender. Reports are queued without waiting for the disk or the network,
//!   sent one at a time by a background task ([`ReportQueue::run`]) through a
//!   [`ReportSink`], and kept on disk until the server answered. The outbox keeps at
//!   most [`MAX_OUTBOX`] reports (the oldest are dropped) and none older than
//!   [`MAX_AGE_SECS`]. A report is never queued twice (it remembers the ids of the
//!   last [`SEEN_CAP`] it queued), and the server ignores repeats anyway.
//!
//! A report that fails never affects a transfer: the queue only ever logs the
//! transfer id (hex), never file names, peers, keys or tokens.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use synk_proto::api::TransferReportRequest;
use synk_proto::codec::{from_cbor, to_cbor};
use synk_proto::ids::TransferId;
use tokio::sync::{Notify, watch};

use crate::keystore::write_private_atomic;

/// Most reports kept; beyond this the oldest are dropped.
pub const MAX_OUTBOX: usize = 500;
/// A report older than this (seconds since it was queued) is dropped unsent.
pub const MAX_AGE_SECS: i64 = 7 * 24 * 3600;
/// Ids remembered so a report is not queued again after it was sent.
pub const SEEN_CAP: usize = 1000;
/// Attempts after which a report that never got through is dropped.
pub const MAX_ATTEMPTS: u32 = 40;
/// First backoff, in seconds; it doubles per attempt up to [`MAX_BACKOFF_SECS`].
pub const BASE_BACKOFF_SECS: i64 = 30;
/// Longest backoff, in seconds.
pub const MAX_BACKOFF_SECS: i64 = 3600;
/// Spacing of sends while a backlog drains (the server allows about 2 a second).
const PACE: Duration = Duration::from_millis(700);

const FILE_NAME: &str = "outbox.cbor";
const VERSION: u16 = 1;
const ID_CONTEXT: &str = "synk 2026 transfer report file id v1";

/// The id of the report for file `file_index` of transfer `id`: the first 16 bytes of
/// `BLAKE3-derive-key(context, id || file_index as u32 big-endian)`. Sender and
/// receiver know the transfer id and the file order, so both compute the same value.
pub fn file_transfer_id(id: &TransferId, file_index: u32) -> TransferId {
    let mut h = blake3::Hasher::new_derive_key(ID_CONTEXT);
    h.update(id.as_bytes());
    h.update(&file_index.to_be_bytes());
    let out = h.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&out.as_bytes()[..16]);
    TransferId(b)
}

/// Why a report could not be delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportFailure {
    /// Try again later (network, server trouble, rate limit, not signed in yet).
    Transient {
        /// The server's `retry_after_secs` for a rate limit.
        retry_after_secs: Option<u32>,
    },
    /// The server will not take it (400, 403): drop it.
    Rejected,
}

/// Where reports go. `Ok` means the server accepted it (204, also for a repeat).
pub trait ReportSink: Send + Sync + 'static {
    /// Sends one report.
    fn send(
        &self,
        report: &TransferReportRequest,
    ) -> impl Future<Output = Result<(), ReportFailure>> + Send;
}

/// The real sink: the signed-in server link. A 429 or 5xx, a network failure, or a
/// session that cannot be had right now (not registered, device key locked, link
/// shut down) is transient; a 400, a 403 (also `not_approved`) or any other answer
/// the server stands behind is final.
impl ReportSink for crate::link::ServerLink {
    async fn send(&self, report: &TransferReportRequest) -> Result<(), ReportFailure> {
        use crate::link::{ApiCallError, LinkError};
        use synk_proto::api::ApiErrorCode;
        match self.report_transfer(report).await {
            Ok(()) => Ok(()),
            Err(LinkError::NotApproved) => Err(ReportFailure::Rejected),
            Err(LinkError::Api(ApiCallError::Api {
                status,
                code,
                retry_after_secs,
                ..
            })) => {
                if status == 429 || code == ApiErrorCode::RateLimited {
                    Err(ReportFailure::Transient { retry_after_secs })
                } else if status >= 500 {
                    Err(ReportFailure::Transient {
                        retry_after_secs: None,
                    })
                } else {
                    Err(ReportFailure::Rejected)
                }
            }
            Err(_) => Err(ReportFailure::Transient {
                retry_after_secs: None,
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pending {
    report: TransferReportRequest,
    /// Unix seconds it was queued.
    queued_at: i64,
    #[serde(default)]
    attempts: u32,
    /// Unix seconds before which it is not tried again.
    #[serde(default)]
    next_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Doc {
    version: u16,
    entries: Vec<Pending>,
    seen: Vec<TransferId>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hex(id: &TransferId) -> String {
    id.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

fn backoff(attempts: u32) -> i64 {
    let shift = attempts.saturating_sub(1).min(12);
    (BASE_BACKOFF_SECS << shift).min(MAX_BACKOFF_SECS)
}

#[derive(Debug, Default)]
struct Inner {
    doc: Doc,
    /// No send before this (a rate limit or an outage applies to every report).
    pause_until: i64,
    dirty: bool,
}

impl Inner {
    fn push(&mut self, report: TransferReportRequest, now: i64) {
        if self.doc.seen.contains(&report.transfer_id) {
            return;
        }
        self.doc.seen.push(report.transfer_id);
        if self.doc.seen.len() > SEEN_CAP {
            let extra = self.doc.seen.len() - SEEN_CAP;
            self.doc.seen.drain(..extra);
        }
        self.doc.entries.push(Pending {
            report,
            queued_at: now,
            attempts: 0,
            next_at: 0,
        });
        if self.doc.entries.len() > MAX_OUTBOX {
            let extra = self.doc.entries.len() - MAX_OUTBOX;
            for e in self.doc.entries.drain(..extra) {
                tracing::warn!(transfer = %hex(&e.report.transfer_id), "report dropped: the outbox is full");
            }
        }
        self.dirty = true;
    }

    fn expire(&mut self, now: i64) {
        let before = self.doc.entries.len();
        self.doc.entries.retain(|e| {
            let keep = now.saturating_sub(e.queued_at) <= MAX_AGE_SECS;
            if !keep {
                tracing::warn!(transfer = %hex(&e.report.transfer_id), "report dropped: too old");
            }
            keep
        });
        if self.doc.entries.len() != before {
            self.dirty = true;
        }
    }

    /// Index of the oldest report that may be tried now.
    fn due(&self, now: i64) -> Option<usize> {
        if now < self.pause_until {
            return None;
        }
        self.doc
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.next_at <= now)
            .min_by_key(|(_, e)| e.queued_at)
            .map(|(i, _)| i)
    }

    fn next_due(&self) -> Option<i64> {
        self.doc
            .entries
            .iter()
            .map(|e| e.next_at.max(self.pause_until))
            .min()
    }
}

/// What one [`ReportQueue::step`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    /// A send was attempted.
    pub attempted: bool,
    /// When the next report may be tried (Unix seconds); none when the outbox is empty.
    pub next_due: Option<i64>,
}

/// The outbox and its sender. See the module docs.
pub struct ReportQueue<S> {
    /// None: kept in memory only (the directory could not be used).
    path: Option<PathBuf>,
    sink: S,
    inner: Mutex<Inner>,
    incoming: Mutex<Vec<TransferReportRequest>>,
    /// One step at a time (the worker and `flush`).
    serial: tokio::sync::Mutex<()>,
    wake: Notify,
}

impl<S> std::fmt::Debug for ReportQueue<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ReportQueue")
    }
}

impl<S: ReportSink> ReportQueue<S> {
    /// Opens the outbox in `dir` (created if needed). A damaged file is ignored.
    pub fn open(dir: &Path, sink: S) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(FILE_NAME);
        let doc = match std::fs::read(&path) {
            Ok(bytes) => from_cbor::<Doc>(&bytes).unwrap_or_else(|_| {
                tracing::warn!("the report outbox is damaged; starting empty");
                Doc::default()
            }),
            Err(_) => Doc::default(),
        };
        Ok(Self::with(Some(path), doc, sink))
    }

    /// A queue that is not written to disk (the outbox directory cannot be used).
    pub fn in_memory(sink: S) -> Self {
        Self::with(None, Doc::default(), sink)
    }

    fn with(path: Option<PathBuf>, doc: Doc, sink: S) -> Self {
        Self {
            path,
            sink,
            inner: Mutex::new(Inner {
                doc,
                pause_until: 0,
                dirty: false,
            }),
            incoming: Mutex::new(Vec::new()),
            serial: tokio::sync::Mutex::new(()),
            wake: Notify::new(),
        }
    }

    /// Queues a report. Never blocks on the disk or the network.
    pub fn enqueue(&self, reports: Vec<TransferReportRequest>) {
        if reports.is_empty() {
            return;
        }
        lock(&self.incoming).extend(reports);
        self.wake.notify_one();
    }

    /// The server became reachable: forget the waiting times of an outage and try the
    /// outbox now (attempt counts are kept, so a report the server keeps failing on
    /// still ends).
    pub fn retry_now(&self) {
        {
            let mut inner = lock(&self.inner);
            inner.pause_until = 0;
            for e in &mut inner.doc.entries {
                e.next_at = 0;
            }
            inner.dirty = true;
        }
        self.wake.notify_one();
    }

    /// Reports waiting (queued and not yet taken into the outbox, plus the outbox).
    pub fn pending(&self) -> usize {
        lock(&self.incoming).len() + lock(&self.inner).doc.entries.len()
    }

    /// The ids waiting in the outbox, oldest first.
    pub fn outbox_ids(&self) -> Vec<TransferId> {
        let mut v: Vec<_> = lock(&self.inner)
            .doc
            .entries
            .iter()
            .map(|e| (e.queued_at, e.report.transfer_id))
            .collect();
        v.sort_by_key(|(t, _)| *t);
        v.into_iter().map(|(_, id)| id).collect()
    }

    fn ingest(&self, now: i64) {
        let batch = std::mem::take(&mut *lock(&self.incoming));
        let mut inner = lock(&self.inner);
        for r in batch {
            inner.push(r, now);
        }
        inner.expire(now);
    }

    async fn persist(&self) {
        let bytes = {
            let mut inner = lock(&self.inner);
            if !inner.dirty {
                return;
            }
            inner.dirty = false;
            inner.doc.version = VERSION;
            match to_cbor(&inner.doc) {
                Ok(b) => b,
                Err(_) => {
                    tracing::warn!("could not encode the report outbox");
                    return;
                }
            }
        };
        let Some(path) = self.path.clone() else {
            return;
        };
        let r = tokio::task::spawn_blocking(move || write_private_atomic(&path, &bytes)).await;
        if !matches!(r, Ok(Ok(()))) {
            lock(&self.inner).dirty = true;
            tracing::warn!("could not write the report outbox");
        }
    }

    /// Takes queued reports into the outbox and writes it (shutdown, tests).
    pub async fn flush(&self, now: i64) {
        let _serial = self.serial.lock().await;
        self.ingest(now);
        self.persist().await;
    }

    /// One unit of work at time `now` (Unix seconds): take in queued reports, drop
    /// expired ones, try the oldest report that is due, write the outbox if it changed.
    pub async fn step(&self, now: i64) -> Step {
        let _serial = self.serial.lock().await;
        self.ingest(now);
        let due = {
            let inner = lock(&self.inner);
            inner
                .due(now)
                .and_then(|i| inner.doc.entries.get(i).cloned())
        };
        let attempted = due.is_some();
        if let Some(entry) = due {
            let id = entry.report.transfer_id;
            let result = self.sink.send(&entry.report).await;
            let mut inner = lock(&self.inner);
            // The entry is still there: only this function removes entries by id.
            let pos = inner
                .doc
                .entries
                .iter()
                .position(|e| e.report.transfer_id == id);
            if let Some(pos) = pos {
                match result {
                    Ok(()) => {
                        inner.doc.entries.remove(pos);
                    }
                    Err(ReportFailure::Rejected) => {
                        inner.doc.entries.remove(pos);
                        tracing::warn!(transfer = %hex(&id), "report refused by the server; dropped");
                    }
                    Err(ReportFailure::Transient { retry_after_secs }) => {
                        let attempts = entry.attempts.saturating_add(1);
                        if attempts >= MAX_ATTEMPTS {
                            inner.doc.entries.remove(pos);
                            tracing::warn!(transfer = %hex(&id), "report dropped: too many attempts");
                        } else {
                            let wait = backoff(attempts)
                                .max(retry_after_secs.map_or(0, i64::from).min(MAX_BACKOFF_SECS));
                            let at = now.saturating_add(wait);
                            if let Some(e) = inner.doc.entries.get_mut(pos) {
                                e.attempts = attempts;
                                e.next_at = at;
                            }
                            inner.pause_until = at;
                            tracing::debug!(transfer = %hex(&id), attempts, wait, "report postponed");
                        }
                    }
                }
                inner.dirty = true;
            }
        }
        self.persist().await;
        let next_due = lock(&self.inner).next_due();
        Step {
            attempted,
            next_due,
        }
    }

    /// The background sender: runs until `stop` becomes true. Never returns an error;
    /// a failure only postpones the report.
    pub async fn run(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                break;
            }
            let now = unix_now();
            let step = self.step(now).await;
            let more_now = step.next_due.is_some_and(|t| t <= now);
            let wait = if step.attempted && more_now {
                Some(PACE)
            } else {
                step.next_due
                    .map(|t| Duration::from_secs(u64::try_from((t - now).max(1)).unwrap_or(1)))
            };
            tokio::select! {
                _ = stop.wait_for(|s| *s) => break,
                () = self.wake.notified() => {}
                () = async {
                    match wait {
                        Some(d) => tokio::time::sleep(d).await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
        }
        self.flush(unix_now()).await;
    }
}

/// Unix seconds now.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
