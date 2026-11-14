//! Uploading a send to the hold store (`docs/PROTOCOL.md` §7.3, sender side).
//!
//! One worker per send, started by the send's task ([`super::send`]) when the receiver
//! is offline and stopped (dropped where it stands) when a connection to the receiver
//! appears. Per file still to deliver, in order:
//!
//! 1. an existing hold is asked for its status: the server's list of stored parts is
//!    the truth, so only missing segments are uploaded after any interruption;
//! 2. otherwise a hold is created (quota is checked there) and its id recorded;
//! 3. the header is sealed for the receiver's certified hold key — once: the sealed
//!    bytes, `enc`, and the wrapped content key are stored before anything is uploaded
//!    and used again after a restart;
//! 4. header, then segments (a few at a time, each built from leaves that are checked
//!    against the file's manifest before they are sealed), then `complete`.
//!
//! The worker never writes state itself: it reports to the task, which records each
//! step durably and confirms it before the worker goes on. Server trouble is waited
//! out with backoff; only a refused quota, a changed source, or a receiver that is no
//! longer a contact end the upload.

use std::fs::File;
use std::sync::Arc;

use bytes::Bytes;
use synk_proto::ByteBuf;
use synk_proto::Hash;
use synk_proto::api::{CreateHoldRequest, HoldState};
use synk_proto::chunking::{IndexSet, LeafLayout};
use synk_proto::hold::{HELD_HEADER_VERSION, HeldHeader};
use synk_proto::identity::{DeviceCert, DeviceKey, HoldKey};
use synk_proto::ids::{HoldId, TransferId};
use synk_proto::peer::{ErrorCode, FileEntry, Note};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use super::hold::{HoldError, HoldOutcome, Runtime};
use super::hold_crypto::{self, ContentKey, ENC_LEN};
use super::send::{self, OutMsg, OutgoingTransfer};
use super::{Inner, TransferError};
use crate::store::HoldUpload;

/// One file to put on the server.
#[derive(Debug, Clone)]
pub(crate) struct UploadJob {
    pub index: u32,
    pub entry: FileEntry,
    pub layout: LeafLayout,
    /// The file's hold so far.
    pub hold: Option<HoldUpload>,
}

/// What a worker uploads.
#[derive(Debug, Clone)]
pub(crate) struct UploadPlan {
    pub sent_at: i64,
    pub note: Option<Note>,
    pub file_count: u32,
    pub files: Vec<UploadJob>,
}

/// Reports of the worker to the send's task. Those with `ack` are recorded durably
/// before the worker continues (`false`: not recorded; the worker waits and retries).
#[derive(Debug)]
pub(crate) enum UploadMsg {
    /// The server created a hold for `file`.
    Created {
        file: u32,
        hold: HoldUpload,
        ack: oneshot::Sender<bool>,
    },
    /// The header is sealed; the sealed bytes are in the store already.
    Sealed {
        file: u32,
        hold_id: HoldId,
        enc: [u8; ENC_LEN],
        wrapped_key: Vec<u8>,
        sealed_digest: Hash,
        hold_key: HoldKey,
        ack: oneshot::Sender<bool>,
    },
    /// What the server has of the hold.
    Synced {
        file: u32,
        hold_id: HoldId,
        header_uploaded: bool,
        uploaded: IndexSet,
    },
    /// The server stored the header.
    Header { file: u32, hold_id: HoldId },
    /// The server stored a segment.
    Segment {
        file: u32,
        hold_id: HoldId,
        segment: u64,
    },
    /// The upload of `file` is complete; the hold expires at `expires_at`.
    Ready {
        file: u32,
        hold_id: HoldId,
        expires_at: i64,
        ack: oneshot::Sender<bool>,
    },
    /// The hold cannot be continued (unknown to the server, or its key material is
    /// unusable): delete it; the file gets a new one.
    Abandon {
        file: u32,
        hold_id: HoldId,
        ack: oneshot::Sender<bool>,
    },
    /// The server reports the hold as ended.
    Ended {
        hold_id: HoldId,
        outcome: HoldOutcome,
    },
    /// The server cannot be reached; the worker tries again by itself.
    Waiting,
    /// Uploading (again).
    Moving,
    /// The upload cannot go on: the send fails with `code`, or only `file` does.
    Failed { file: Option<u32>, code: ErrorCode },
    /// Every file of the plan is on the server.
    Done,
}

/// Why the upload of a file stopped.
enum Trouble {
    /// Try again after a while.
    Later,
    /// Something changed under the worker (the hold was replaced or completed
    /// meanwhile): look at the file again from the start.
    Again,
    /// The hold ended (delivered or expired); the task was told.
    Ended,
    /// Not recoverable.
    Fatal(Option<u32>, ErrorCode),
}

fn later(e: &HoldError) -> Trouble {
    tracing::debug!(error = %e, "hold upload waits");
    Trouble::Later
}

struct Ctx<'a> {
    inner: &'a Arc<Inner>,
    rt: &'a Arc<Runtime>,
    t: &'a Arc<OutgoingTransfer>,
    plan: &'a UploadPlan,
    generation: u64,
}

impl Ctx<'_> {
    fn id(&self) -> TransferId {
        self.t.id
    }

    fn peer(&self) -> DeviceKey {
        self.t.peer
    }

    fn tell(&self, msg: UploadMsg) {
        self.t.send(OutMsg::Upload(self.generation, msg));
    }

    /// Sends a report that must be durable before the worker continues.
    async fn record(
        &self,
        make: impl FnOnce(oneshot::Sender<bool>) -> UploadMsg,
    ) -> Result<(), Trouble> {
        let (ack, done) = oneshot::channel();
        self.tell(make(ack));
        match done.await {
            Ok(true) => Ok(()),
            // Not recorded (state directory trouble) or not applicable any more.
            Ok(false) => Err(Trouble::Later),
            Err(_) => Err(Trouble::Later),
        }
    }

    async fn abandon(&self, file: u32, hold_id: HoldId) -> Result<(), Trouble> {
        self.record(|ack| UploadMsg::Abandon { file, hold_id, ack })
            .await
    }

    fn header(&self, job: &UploadJob, manifest: Vec<u8>) -> HeldHeader {
        HeldHeader {
            version: HELD_HEADER_VERSION,
            transfer_id: self.id(),
            file_index: job.index,
            file_count: self.plan.file_count,
            file: job.entry.clone(),
            note: self.plan.note.clone(),
            sent_at: self.plan.sent_at,
            manifest: ByteBuf(manifest),
        }
    }

    /// The file's manifest, from the store (blocking pool).
    async fn manifest(&self, job: &UploadJob) -> Result<Vec<u8>, Trouble> {
        let (t, index) = (self.t.clone(), job.index);
        match self
            .inner
            .blocking(move || send::manifest_bytes(&t, index as usize))
            .await
        {
            Ok(Ok(m)) => Ok(m),
            _ => Err(Trouble::Later),
        }
    }

    /// The stored key material of `hold`, if it is all there and still fits: the
    /// sealed header and the content key. `Err` when it is unusable.
    async fn material(
        &self,
        job: &UploadJob,
        hold: &HoldUpload,
        cert: &DeviceCert,
    ) -> Result<Option<(Vec<u8>, ContentKey)>, ()> {
        if hold.wrapped_key.is_empty() {
            // Never sealed (and therefore nothing uploaded with a key).
            return Ok(None);
        }
        if hold.hold_key != Some(cert.hold_key) || hold.enc.len() != ENC_LEN {
            // The receiver has another hold key now: it could not open this one.
            return Err(());
        }
        let (id, index) = (self.id(), job.index);
        let sealed = self
            .inner
            .store_op(move |s| s.hold_sealed(id, index))
            .await
            .map_err(|_| ())?
            .ok_or(())?;
        if Some(hold_crypto::digest(&sealed)) != hold.sealed_digest {
            return Err(());
        }
        let key = hold_crypto::unwrap_content_key(
            self.inner.cfg.identity.transport_secret(),
            &id,
            index,
            &hold.hold_id,
            &hold.wrapped_key.0,
        )
        .map_err(|_| ())?;
        Ok(Some((sealed, key)))
    }

    /// Uploads one file. `Ok` when its hold is complete.
    async fn upload_file(&self, job: &mut UploadJob) -> Result<(), Trouble> {
        let service = &self.rt.service;
        let Some(cert) = service.peer_cert(&self.peer()) else {
            // Not known as a contact right now; the send's task ends it if that stays.
            return Err(Trouble::Later);
        };
        let file = job.index;
        // 1. What the server has, or a new hold.
        let (server_header, server_segments) = match job.hold.clone() {
            Some(hold) => {
                let st = match service.status(hold.hold_id).await {
                    Ok(st) => st,
                    Err(e) if e.is_transient() => return Err(later(&e)),
                    Err(HoldError::Expired) => {
                        self.tell(UploadMsg::Ended {
                            hold_id: hold.hold_id,
                            outcome: HoldOutcome::Expired,
                        });
                        return Err(Trouble::Ended);
                    }
                    Err(_) => {
                        self.abandon(file, hold.hold_id).await?;
                        job.hold = None;
                        return Err(Trouble::Again);
                    }
                };
                match st.state {
                    HoldState::Uploading => {}
                    HoldState::Ready => {
                        let expires_at = st.expires_at.unwrap_or(0);
                        self.record(|ack| UploadMsg::Ready {
                            file,
                            hold_id: hold.hold_id,
                            expires_at,
                            ack,
                        })
                        .await?;
                        return Ok(());
                    }
                    HoldState::Delivered | HoldState::Expired => {
                        self.tell(UploadMsg::Ended {
                            hold_id: hold.hold_id,
                            outcome: if st.state == HoldState::Delivered {
                                HoldOutcome::Delivered(st.receipt.clone())
                            } else {
                                HoldOutcome::Expired
                            },
                        });
                        return Err(Trouble::Ended);
                    }
                    HoldState::Cancelled | HoldState::Unknown => {
                        self.abandon(file, hold.hold_id).await?;
                        job.hold = None;
                        return Err(Trouble::Again);
                    }
                }
                self.tell(UploadMsg::Synced {
                    file,
                    hold_id: hold.hold_id,
                    header_uploaded: st.header_uploaded,
                    uploaded: st.uploaded.clone(),
                });
                (st.header_uploaded, st.uploaded)
            }
            None => {
                let manifest = self.manifest(job).await?;
                let header = self.header(job, manifest);
                let header_len = hold_crypto::sealed_len(&header)
                    .and_then(hold_crypto::envelope_len)
                    .ok()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(Trouble::Fatal(Some(file), ErrorCode::TooLarge))?;
                // Held until the id is recorded, so the manager never takes the new
                // hold for one nothing refers to.
                let _creating = self.rt.create_lock.lock().await;
                let st = match service
                    .create(CreateHoldRequest {
                        receiver_device_key: self.peer(),
                        size: job.layout.size(),
                        leaf_log2: job.layout.leaf_log2(),
                        header_len,
                    })
                    .await
                {
                    Ok(st) => st,
                    Err(e) if e.is_transient() => return Err(later(&e)),
                    Err(HoldError::QuotaExceeded) => {
                        return Err(Trouble::Fatal(None, ErrorCode::QuotaExceeded));
                    }
                    Err(HoldError::Forbidden) => {
                        return Err(Trouble::Fatal(None, ErrorCode::NotContact));
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "the server refused to create a hold");
                        return Err(Trouble::Fatal(None, ErrorCode::Internal));
                    }
                };
                self.rt.own(st.hold_id);
                let hold = HoldUpload::new(st.hold_id, header_len);
                let recorded = hold.clone();
                self.record(|ack| UploadMsg::Created {
                    file,
                    hold: recorded,
                    ack,
                })
                .await?;
                job.hold = Some(hold);
                (false, IndexSet::new())
            }
        };
        let Some(hold) = job.hold.clone() else {
            return Err(Trouble::Again);
        };
        let hold_id = hold.hold_id;
        // 2. The header sealed once, and the content key.
        let (sealed, key) = match self.material(job, &hold, &cert).await {
            Ok(Some(m)) => m,
            Ok(None) if !server_header && server_segments.is_empty() => {
                let manifest = self.manifest(job).await?;
                let header = self.header(job, manifest);
                let (me, peer, hold_key) = (
                    self.inner.cfg.identity.device_key(),
                    self.peer(),
                    cert.hold_key,
                );
                let sealed = self
                    .inner
                    .blocking(move || {
                        hold_crypto::seal_header(&header, &hold_id, &me, &peer, &hold_key)
                    })
                    .await
                    .map_err(|_| Trouble::Later)?;
                let sealed = match sealed {
                    Ok(s) => s,
                    Err(hold_crypto::HoldCryptoError::Random) => return Err(Trouble::Later),
                    Err(e) => {
                        // The receiver's certified hold key is unusable.
                        tracing::warn!(error = %e, "cannot seal for the receiver");
                        return Err(Trouble::Fatal(None, ErrorCode::BadCertificate));
                    }
                };
                let wrapped_key = hold_crypto::wrap_content_key(
                    self.inner.cfg.identity.transport_secret(),
                    &self.id(),
                    file,
                    &hold_id,
                    &sealed.content_key,
                )
                .map_err(|_| Trouble::Later)?;
                // The sealed bytes first, then the state that refers to them.
                let (id, bytes) = (self.id(), sealed.sealed.clone());
                self.inner
                    .store_op(move |s| s.save_hold_sealed(id, file, &bytes))
                    .await
                    .map_err(|_| Trouble::Later)?;
                let (enc, sealed_digest) = (sealed.enc, hold_crypto::digest(&sealed.sealed));
                let wrapped = wrapped_key.clone();
                self.record(|ack| UploadMsg::Sealed {
                    file,
                    hold_id,
                    enc,
                    wrapped_key: wrapped,
                    sealed_digest,
                    hold_key,
                    ack,
                })
                .await?;
                let mut recorded = hold.clone();
                recorded.enc = ByteBuf(enc.to_vec());
                recorded.wrapped_key = ByteBuf(wrapped_key);
                recorded.sealed_digest = Some(sealed_digest);
                recorded.hold_key = Some(hold_key);
                job.hold = Some(recorded);
                (sealed.sealed, sealed.content_key)
            }
            // Parts are on the server but their key is not usable here any more.
            _ => {
                self.abandon(file, hold_id).await?;
                job.hold = None;
                return Err(Trouble::Again);
            }
        };
        let Some(hold) = job.hold.clone() else {
            return Err(Trouble::Again);
        };
        let ended = |outcome| {
            self.tell(UploadMsg::Ended { hold_id, outcome });
            Trouble::Ended
        };
        // 3. The header.
        if !server_header {
            let mut enc = [0u8; ENC_LEN];
            enc.copy_from_slice(&hold.enc.0);
            let envelope = hold_crypto::sign_envelope(
                self.inner.cfg.identity.transport_secret(),
                &hold_id,
                &self.peer(),
                &enc,
                sealed,
            )
            .map_err(|_| Trouble::Later)?;
            if envelope.len() != hold.header_len as usize {
                self.abandon(file, hold_id).await?;
                job.hold = None;
                return Err(Trouble::Again);
            }
            match service.put_header(hold_id, Bytes::from(envelope)).await {
                Ok(()) => self.tell(UploadMsg::Header { file, hold_id }),
                Err(e) if e.is_transient() => return Err(later(&e)),
                Err(HoldError::Expired) => return Err(ended(HoldOutcome::Expired)),
                Err(_) => return Err(Trouble::Again),
            }
        } else {
            drop(sealed);
        }
        // 4. Missing segments, a few at a time.
        let cipher = Arc::new(key.cipher());
        drop(key);
        let mut missing: Vec<u64> = server_segments
            .missing(job.layout.segment_count())
            .into_iter()
            .flatten()
            .collect();
        missing.reverse();
        let mut running: JoinSet<Result<u64, SegmentError>> = JoinSet::new();
        let limit = self.rt.tuning.upload_concurrency.max(1);
        let mut trouble = None;
        loop {
            while trouble.is_none() && running.len() < limit {
                let Some(segment) = missing.pop() else { break };
                let (inner, rt, t) = (self.inner.clone(), self.rt.clone(), self.t.clone());
                let (cipher, layout) = (cipher.clone(), job.layout);
                let _active = self.inner.active.enter();
                running.spawn(async move {
                    let _active = _active;
                    let body = inner
                        .blocking({
                            let t = t.clone();
                            move || build_segment(&t, file, &layout, segment, &cipher)
                        })
                        .await
                        .map_err(|e| SegmentError::Source(TransferError::Io(e)))?
                        .map_err(SegmentError::Source)?;
                    let bytes = body.len() as u64;
                    rt.service
                        .put_segment(hold_id, segment, Bytes::from(body))
                        .await
                        .map_err(SegmentError::Server)?;
                    if let Some(observer) = &inner.cfg.observer {
                        observer.hold_segment_uploaded(t.id, file, segment, bytes);
                    }
                    Ok(segment)
                });
            }
            let Some(joined) = running.join_next().await else {
                break;
            };
            match joined {
                Ok(Ok(segment)) => self.tell(UploadMsg::Segment {
                    file,
                    hold_id,
                    segment,
                }),
                Ok(Err(SegmentError::Server(e))) if e.is_transient() => {
                    trouble.get_or_insert(later(&e));
                }
                Ok(Err(SegmentError::Server(HoldError::Expired))) => {
                    trouble.get_or_insert(Trouble::Ended);
                    self.tell(UploadMsg::Ended {
                        hold_id,
                        outcome: HoldOutcome::Expired,
                    });
                }
                Ok(Err(SegmentError::Server(_))) => {
                    trouble.get_or_insert(Trouble::Again);
                }
                Ok(Err(SegmentError::Source(e))) => {
                    let code = e.code().unwrap_or(ErrorCode::Internal);
                    trouble.get_or_insert(if code == ErrorCode::SourceChanged {
                        Trouble::Fatal(Some(file), code)
                    } else {
                        Trouble::Later
                    });
                }
                Err(_) => {
                    trouble.get_or_insert(Trouble::Later);
                }
            }
        }
        if let Some(trouble) = trouble {
            return Err(trouble);
        }
        // 5. Complete: the 24 h clock starts and the receiver is told.
        match service.complete(hold_id).await {
            Ok(st) => {
                let expires_at = st.expires_at.unwrap_or(0);
                self.record(|ack| UploadMsg::Ready {
                    file,
                    hold_id,
                    expires_at,
                    ack,
                })
                .await?;
                if let Some(h) = job.hold.as_mut() {
                    h.expires_at = Some(expires_at);
                }
                Ok(())
            }
            Err(e) if e.is_transient() => Err(later(&e)),
            Err(HoldError::Expired) => Err(ended(HoldOutcome::Expired)),
            Err(HoldError::Forbidden) => Err(Trouble::Fatal(None, ErrorCode::NotContact)),
            // Parts are missing after all, or it ended meanwhile: look again.
            Err(_) => Err(Trouble::Again),
        }
    }
}

enum SegmentError {
    Source(TransferError),
    Server(HoldError),
}

/// Builds hold segment `segment` of file `file`: its leaves, each read from the source,
/// checked against the file's manifest (a changed file is never sealed, and a leaf
/// sealed again is the same bytes), and sealed. Blocking; one segment in memory.
fn build_segment(
    t: &OutgoingTransfer,
    file: u32,
    layout: &LeafLayout,
    segment: u64,
    cipher: &hold_crypto::LeafCipher,
) -> Result<Vec<u8>, TransferError> {
    let leaves = layout
        .segment_leaves(segment)
        .ok_or_else(|| TransferError::Protocol("segment out of range".into()))?;
    let len = layout.held_segment_len(segment).unwrap_or(0) as usize;
    let mut out = Vec::with_capacity(len);
    let mut source: Option<Arc<File>> = None;
    let mut buf = Vec::new();
    for leaf in leaves {
        let (handle, plain) = send::read_checked(t, file as usize, leaf, source.take(), buf)?;
        cipher
            .seal(layout, leaf, &plain, &mut out)
            .map_err(|e| TransferError::Protocol(e.to_string()))?;
        source = Some(handle);
        buf = plain;
    }
    if out.len() != len {
        return Err(TransferError::Protocol("segment length".into()));
    }
    Ok(out)
}

/// Uploads every file of `plan`, waiting out server trouble, until all are on the
/// server or the upload cannot go on. The task drops the worker to stop it.
pub(crate) async fn run(
    inner: Arc<Inner>,
    t: Arc<OutgoingTransfer>,
    plan: UploadPlan,
    generation: u64,
) {
    let Some(rt) = inner.hold.clone() else {
        return;
    };
    let ctx = Ctx {
        inner: &inner,
        rt: &rt,
        t: &t,
        plan: &plan,
        generation,
    };
    let retry = inner.cfg.retry;
    for job in &plan.files {
        let mut job = job.clone();
        let mut delay = retry.error_min;
        let mut restarts = 0u32;
        loop {
            if t.is_cancelled() {
                return;
            }
            match ctx.upload_file(&mut job).await {
                Ok(()) => break,
                // The file needs no (further) upload; the task decides what follows.
                Err(Trouble::Ended) => break,
                Err(Trouble::Again) if restarts < 5 => {
                    restarts += 1;
                }
                Err(Trouble::Again) | Err(Trouble::Later) => {
                    restarts = 0;
                    ctx.tell(UploadMsg::Waiting);
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(retry.error_max);
                    ctx.tell(UploadMsg::Moving);
                }
                Err(Trouble::Fatal(file, code)) => {
                    ctx.tell(UploadMsg::Failed { file, code });
                    if file.is_none() {
                        return;
                    }
                    break;
                }
            }
        }
    }
    ctx.tell(UploadMsg::Done);
}

/// Plaintext bytes of `layout` covered by the hold segments in `uploaded`.
pub(crate) fn segment_bytes(layout: &LeafLayout, uploaded: &IndexSet) -> u64 {
    uploaded
        .ranges()
        .iter()
        .flat_map(|r| r.start..r.end.min(layout.segment_count()))
        .filter_map(|s| {
            let leaves = layout.segment_leaves(s)?;
            let first = layout.leaf_range(leaves.start)?;
            let last = layout.leaf_range(leaves.end - 1)?;
            Some(last.end - first.start)
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use synk_proto::chunking::LEAF_LOG2_V1;

    use super::*;

    #[test]
    fn segment_bytes_count_plaintext() {
        let leaf = 1u64 << LEAF_LOG2_V1;
        let layout = LeafLayout::new(20 * leaf + 5, LEAF_LOG2_V1).expect("layout");
        assert_eq!(layout.segment_count(), 2);
        let mut up = IndexSet::new();
        assert_eq!(segment_bytes(&layout, &up), 0);
        up.insert(1);
        assert_eq!(segment_bytes(&layout, &up), 4 * leaf + 5);
        up.insert(0);
        assert_eq!(segment_bytes(&layout, &up), 20 * leaf + 5);
        // Indices beyond the file count nothing.
        up.insert_range(2..9);
        assert_eq!(segment_bytes(&layout, &up), 20 * leaf + 5);
    }
}
