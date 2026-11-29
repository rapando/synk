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
//! 4. header, then segments, then `complete`. Each segment is built from leaves that
//!    are checked against the file's manifest before they are sealed; segments are
//!    built a few ahead of the uploads, which run as many at a time as an adaptive
//!    window allows ([`super::hold::Window`], [`upload_segments`]).
//!
//! The worker never writes state itself: it reports to the task, which records each
//! step durably and confirms it before the worker goes on. Server trouble is waited
//! out with backoff; only a refused quota, a changed source, or a receiver that is no
//! longer a contact end the upload.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use synk_proto::ByteBuf;
use synk_proto::Hash;
use synk_proto::api::{CreateHoldRequest, HoldState};
use synk_proto::chunking::{IndexSet, LeafLayout};
use synk_proto::hold::{HELD_HEADER_VERSION, HeldHeader};
use synk_proto::identity::{DeviceCert, DeviceKey, HoldKey};
use synk_proto::ids::{AlbumId, HoldId, TransferId};
use synk_proto::peer::{ErrorCode, FileEntry, Note};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use super::hold::{HoldError, HoldOutcome, Runtime, Sample, Window, is_slow};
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
    pub album: Option<AlbumId>,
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
            album: self.plan.album,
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
    /// `window` carries the number of uploads at a time from one attempt (and file) to
    /// the next.
    async fn upload_file(&self, job: &mut UploadJob, window: &mut Window) -> Result<(), Trouble> {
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
        // 4. Missing segments: built (read, checked, sealed) ahead of the uploads, which
        //    run as many at a time as the window allows.
        let cipher = Arc::new(key.cipher());
        drop(key);
        let missing: Vec<u64> = server_segments
            .missing(job.layout.segment_count())
            .into_iter()
            .flatten()
            .collect();
        let build = |segment: u64| {
            let (inner, t) = (self.inner.clone(), self.t.clone());
            let (cipher, layout) = (cipher.clone(), job.layout);
            let active = self.inner.active.enter();
            async move {
                let _active = active;
                let body = inner
                    .blocking(move || build_segment(&t, file, &layout, segment, &cipher))
                    .await
                    .map_err(|e| SegmentError::Source(TransferError::Io(e)))?
                    .map_err(SegmentError::Source)?;
                Ok(Bytes::from(body))
            }
        };
        let put = |segment: u64, body: Bytes| {
            let rt = self.rt.clone();
            let active = self.inner.active.enter();
            async move {
                let _active = active;
                rt.service.put_segment(hold_id, segment, body).await
            }
        };
        // Reported only once the server stored the segment: the checkpoint never runs
        // ahead of what is durably uploaded.
        let stored = |segment: u64, bytes: u64| {
            if let Some(observer) = &self.inner.cfg.observer {
                observer.hold_segment_uploaded(self.t.id, file, segment, bytes);
            }
            self.tell(UploadMsg::Segment {
                file,
                hold_id,
                segment,
            });
        };
        let mut trouble = None;
        let failed = |e: SegmentError| match e {
            SegmentError::Server(e) if e.is_transient() => {
                trouble.get_or_insert(later(&e));
            }
            SegmentError::Server(HoldError::Expired) => {
                trouble.get_or_insert(Trouble::Ended);
                self.tell(UploadMsg::Ended {
                    hold_id,
                    outcome: HoldOutcome::Expired,
                });
            }
            SegmentError::Server(_) => {
                trouble.get_or_insert(Trouble::Again);
            }
            SegmentError::Source(e) => {
                let code = e.code().unwrap_or(ErrorCode::Internal);
                trouble.get_or_insert(if code == ErrorCode::SourceChanged {
                    Trouble::Fatal(Some(file), code)
                } else {
                    Trouble::Later
                });
            }
        };
        let prefetch = self.rt.tuning.upload_prefetch;
        upload_segments(missing, window, prefetch, build, put, stored, failed).await;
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

#[derive(Debug)]
enum SegmentError {
    Source(TransferError),
    Server(HoldError),
}

/// Segments in memory at once (being built, built, being uploaded), whatever the
/// window and prefetch say: 16 × (4 MiB + 256 B) of segment bodies.
const MAX_BUFFERED_SEGMENTS: usize = 16;

/// Segments built at the same time (blocking reads of the source).
const MAX_BUILDS: usize = 4;

/// Uploads `missing` (ascending segment indices) as a bounded pipeline: segments are
/// built `prefetch` ahead of the uploads, so the next one is read, checked, and sealed
/// while the current ones are in flight; at most `window.limit()` uploads run at the
/// same time, and at most [`MAX_BUFFERED_SEGMENTS`] segments are in memory.
///
/// `stored` is called for each segment the server confirmed, and only then. The first
/// failure (a build or an upload) goes to `failed` and stops the pipeline: nothing new
/// is built or uploaded, built segments are dropped, and the uploads in flight run to
/// their end (their confirmations still count; later failures are reported too). What
/// was not confirmed is sent again by the next attempt, which asks the server what it
/// has, so no segment is ever skipped.
async fn upload_segments<B, BF, P, PF>(
    missing: Vec<u64>,
    window: &mut Window,
    prefetch: usize,
    build: B,
    put: P,
    mut stored: impl FnMut(u64, u64),
    mut failed: impl FnMut(SegmentError),
) where
    B: Fn(u64) -> BF,
    BF: Future<Output = Result<Bytes, SegmentError>> + Send + 'static,
    P: Fn(u64, Bytes) -> PF,
    PF: Future<Output = Result<(), HoldError>> + Send + 'static,
{
    let joined = |e: tokio::task::JoinError| {
        SegmentError::Source(TransferError::Io(std::io::Error::other(e.to_string())))
    };
    let mut queue: VecDeque<u64> = missing.into();
    let mut builds: JoinSet<(u64, Result<Bytes, SegmentError>)> = JoinSet::new();
    let mut puts: JoinSet<(u64, u64, Duration, Result<(), HoldError>)> = JoinSet::new();
    let mut built: BTreeMap<u64, Bytes> = BTreeMap::new();
    let mut stop = false;
    let mut last = Instant::now();
    loop {
        if !stop {
            while puts.len() < window.limit() {
                let Some((segment, body)) = built.pop_first() else {
                    break;
                };
                let bytes = body.len() as u64;
                let request = put(segment, body);
                puts.spawn(async move {
                    let started = Instant::now();
                    let result = request.await;
                    (segment, bytes, started.elapsed(), result)
                });
            }
            let cap = (window.limit() + prefetch).min(MAX_BUFFERED_SEGMENTS);
            while builds.len() < MAX_BUILDS && puts.len() + builds.len() + built.len() < cap {
                let Some(segment) = queue.pop_front() else {
                    break;
                };
                let making = build(segment);
                builds.spawn(async move { (segment, making.await) });
            }
        }
        if puts.is_empty() && builds.is_empty() {
            break;
        }
        tokio::select! {
            Some(done) = puts.join_next(), if !puts.is_empty() => {
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(last);
                last = now;
                match done {
                    Ok((segment, bytes, took, Ok(()))) => {
                        window.observe(Sample {
                            completed: 1,
                            bytes,
                            elapsed,
                            slow: usize::from(is_slow(bytes, took)),
                            ..Sample::default()
                        });
                        stored(segment, bytes);
                    }
                    Ok((_, _, _, Err(e))) => {
                        window.observe(Sample { errors: 1, elapsed, ..Sample::default() });
                        stop = true;
                        failed(SegmentError::Server(e));
                    }
                    Err(e) => {
                        window.observe(Sample { errors: 1, elapsed, ..Sample::default() });
                        stop = true;
                        failed(joined(e));
                    }
                }
            }
            Some(done) = builds.join_next(), if !builds.is_empty() => match done {
                Ok((segment, Ok(body))) => {
                    if !stop {
                        built.insert(segment, body);
                    }
                }
                Ok((_, Err(e))) => {
                    stop = true;
                    failed(e);
                }
                Err(e) => {
                    stop = true;
                    failed(joined(e));
                }
            },
        }
        if stop {
            built.clear();
        }
    }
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
    let tuning = rt.tuning;
    let mut window = Window::new(
        tuning.upload_concurrency,
        1,
        tuning.max_upload_concurrency.min(MAX_BUFFERED_SEGMENTS),
    );
    for job in &plan.files {
        let mut job = job.clone();
        let mut delay = retry.error_min;
        let mut restarts = 0u32;
        loop {
            if t.is_cancelled() {
                return;
            }
            match ctx.upload_file(&mut job, &mut window).await {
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

    use std::collections::BTreeSet;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Notify;

    fn body(segment: u64) -> Bytes {
        Bytes::from(vec![segment as u8; 64])
    }

    #[tokio::test]
    async fn next_segment_is_built_while_one_uploads() {
        // One upload at a time, one segment ahead. Upload `s` only finishes once
        // segment `s + 1` was built: a pipeline that built only after an upload ended
        // would time out here.
        let built: Arc<Vec<Notify>> = Arc::new((0..4).map(|_| Notify::new()).collect());
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let alive = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let mut window = Window::new(1, 1, 1);
        let build = |segment: u64| {
            let (built, log) = (built.clone(), log.clone());
            let now = alive.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            async move {
                log.lock().expect("lock").push(format!("built {segment}"));
                built[segment as usize].notify_one();
                Ok(body(segment))
            }
        };
        let put = |segment: u64, b: Bytes| {
            let (built, log, alive) = (built.clone(), log.clone(), alive.clone());
            async move {
                assert_eq!(b, body(segment));
                log.lock().expect("lock").push(format!("put {segment}"));
                if segment < 3 {
                    let next = built[segment as usize + 1].notified();
                    tokio::time::timeout(Duration::from_secs(10), next)
                        .await
                        .map_err(|_| HoldError::Unavailable("not pipelined".into()))?;
                }
                log.lock().expect("lock").push(format!("stored {segment}"));
                alive.fetch_sub(1, Ordering::SeqCst);
                Ok::<(), HoldError>(())
            }
        };
        let mut stored = Vec::new();
        let mut errors = Vec::new();
        upload_segments(
            vec![0, 1, 2, 3],
            &mut window,
            1,
            build,
            put,
            |s, _| stored.push(s),
            |e| errors.push(e),
        )
        .await;
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(stored, vec![0, 1, 2, 3]);
        // Built ahead: segment s + 1 was built before upload s ended.
        let log = log.lock().expect("lock").clone();
        let at = |what: &str| log.iter().position(|l| l == what).expect(what);
        for s in 0..3 {
            assert!(
                at(&format!("built {}", s + 1)) < at(&format!("stored {s}")),
                "{log:?}"
            );
        }
        // Never more than window + prefetch segments in memory.
        assert!(most.load(Ordering::SeqCst) <= 2, "{log:?}");
    }

    #[tokio::test]
    async fn a_failed_upload_is_sent_again_and_nothing_is_skipped() {
        let server = Arc::new(Mutex::new(BTreeSet::<u64>::new()));
        let fail_once = Arc::new(Mutex::new(Some(3u64)));
        let put = |segment: u64, _b: Bytes| {
            let (server, fail_once) = (server.clone(), fail_once.clone());
            async move {
                tokio::task::yield_now().await;
                if fail_once
                    .lock()
                    .expect("lock")
                    .take_if(|s| *s == segment)
                    .is_some()
                {
                    return Err(HoldError::Unavailable("connection reset".into()));
                }
                server.lock().expect("lock").insert(segment);
                Ok(())
            }
        };
        let build = |segment: u64| async move { Ok(body(segment)) };
        let mut window = Window::new(2, 1, 2);
        let mut stored = BTreeSet::new();
        let mut errors = Vec::new();
        upload_segments(
            (0..8).collect(),
            &mut window,
            2,
            build,
            put,
            |s, _| {
                // Reported (and checkpointed) only once the server has it.
                assert!(server.lock().expect("lock").contains(&s), "{s}");
                stored.insert(s);
            },
            |e| errors.push(e),
        )
        .await;
        assert!(
            matches!(
                errors.as_slice(),
                [SegmentError::Server(HoldError::Unavailable(_))]
            ),
            "{errors:?}"
        );
        assert!(!stored.contains(&3));
        assert!(stored.len() < 8);
        // The failure shrank the window.
        assert_eq!(window.limit(), 1);
        // The next attempt uploads what the server does not have, as `upload_file`
        // does after asking for the hold's status.
        let missing: Vec<u64> = (0..8)
            .filter(|s| !server.lock().expect("lock").contains(s))
            .collect();
        assert!(missing.contains(&3));
        let mut errors = Vec::new();
        upload_segments(
            missing,
            &mut window,
            2,
            build,
            put,
            |s, _| {
                assert!(server.lock().expect("lock").contains(&s), "{s}");
                stored.insert(s);
            },
            |e| errors.push(e),
        )
        .await;
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(stored, (0..8).collect::<BTreeSet<u64>>());
        assert_eq!(
            *server.lock().expect("lock"),
            (0..8).collect::<BTreeSet<u64>>()
        );
    }
}
