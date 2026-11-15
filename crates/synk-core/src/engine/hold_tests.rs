//! The held route with two in-process engines and an in-memory hold store
//! (`docs/PROTOCOL.md` §4.4 "Route changes", §7). The store here behaves like the
//! server's (states, exact lengths, idempotent writes, expiry, quota, events) and can
//! misbehave on request: go away, stall, and serve tampered objects. The same flows
//! against the real server are in `crates/synk-link-tests/tests/held.rs`.
//!
//! "Offline" for a device means: its engine is not running, or the other device has no
//! address for it and the store reports it as offline.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use synk_proto::ByteBuf;
use synk_proto::api::{CreateHoldRequest, HoldState, HoldStatus, ServerEvent};
use synk_proto::chunking::{IndexSet, LEAF_LOG2_V1, LeafLayout};
use synk_proto::identity::{DeviceCert, DeviceKey};
use synk_proto::ids::{HoldId, TransferId};
use synk_proto::peer::ErrorCode;

use super::hold::{HoldBody, HoldError, HoldFuture, HoldService, HoldSide, PeerPresence};
use super::*;
use crate::contacts::MemoryDirectory;
use crate::events::{PauseReason, Route, TransferEvent, TransferState};
use crate::identity::{
    DeviceSigner, HoldSecret, LocalIdentity, SoftwareDeviceSigner, TransportSecret,
};
use crate::names::PART_SUFFIX;
use crate::store::{FaultHook, FileStore, StoredTransfer, WriteStep};

const LEAF: u64 = 1 << LEAF_LOG2_V1;
const SEGMENT: u64 = 16 * LEAF;
const WAIT: Duration = Duration::from_secs(60);
const DAY: i64 = 86_400;

/// A directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = u64::from_be_bytes(random_bytes().expect("rng"));
        let dir = std::env::temp_dir().join(format!("synk-held-{tag}-{n:016x}"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// How the store misbehaves when a segment is read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tamper {
    /// Flip one bit of every body served for this segment.
    Flip { segment: u64 },
    /// Serve another segment of the same hold (same length) instead.
    Swap { segment: u64, with: u64 },
    /// End the body early.
    Truncate { segment: u64 },
    /// Serve the same range of another hold.
    OtherHold { other: HoldId },
}

#[derive(Debug, Clone)]
struct Row {
    sender: DeviceKey,
    receiver: DeviceKey,
    size: u64,
    header_len: u32,
    header: Option<Vec<u8>>,
    segments: BTreeMap<u64, Vec<u8>>,
    state: HoldState,
    created_at: i64,
    expires_at: Option<i64>,
    /// The receiver's receipt, once delivered.
    receipt: Option<ByteBuf>,
}

impl Row {
    fn layout(&self) -> LeafLayout {
        LeafLayout::new(self.size, LEAF_LOG2_V1).expect("layout")
    }

    fn status(&self, id: HoldId) -> HoldStatus {
        let mut uploaded = IndexSet::new();
        for s in self.segments.keys() {
            uploaded.insert(*s);
        }
        if matches!(self.state, HoldState::Ready) {
            uploaded = IndexSet::full(self.layout().segment_count());
        }
        HoldStatus {
            hold_id: id,
            sender_device_key: self.sender,
            receiver_device_key: self.receiver,
            size: self.size,
            leaf_log2: LEAF_LOG2_V1,
            chunk_count: self.layout().segment_count(),
            uploaded,
            header_uploaded: self.header.is_some() || self.state == HoldState::Ready,
            state: self.state,
            created_at: self.created_at,
            completed_at: self.expires_at.map(|e| e - DAY),
            expires_at: self.expires_at,
            receipt: self.receipt.clone(),
        }
    }
}

#[derive(Default)]
struct CloudState {
    holds: HashMap<HoldId, Row>,
    created: u8,
    online: HashSet<DeviceKey>,
    certs: HashMap<DeviceKey, DeviceCert>,
    contacts: HashSet<(DeviceKey, DeviceKey)>,
    links: HashMap<DeviceKey, EngineControl>,
    down: bool,
    now: i64,
    max_file: u64,
    max_sender: u64,
    tamper: Vec<Tamper>,
    /// Segment uploads accepted, in order.
    puts: Vec<(HoldId, u64)>,
    /// Segment ranges served, in order.
    gets: Vec<(HoldId, u64, Range<u64>)>,
    /// Stop accepting segment uploads once this many were accepted, until released.
    stall_puts_after: Option<usize>,
    /// Stop serving segment downloads once this many were served, until released.
    stall_gets_after: Option<usize>,
    /// Old header objects by hold, served instead of the current one when set.
    header_override: HashMap<HoldId, Vec<u8>>,
}

/// The in-memory hold store shared by the devices of a test.
struct Cloud {
    st: Mutex<CloudState>,
    released: tokio::sync::Notify,
}

impl std::fmt::Debug for Cloud {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cloud")
    }
}

impl Cloud {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            st: Mutex::new(CloudState {
                now: 1_763_100_000,
                max_file: 5_000_000_000,
                max_sender: 20_000_000_000,
                ..CloudState::default()
            }),
            released: tokio::sync::Notify::new(),
        })
    }

    fn with<T>(&self, f: impl FnOnce(&mut CloudState) -> T) -> T {
        f(&mut lock(&self.st))
    }

    /// Sends a server event to a device whose link is up.
    fn notify(&self, to: &DeviceKey, event: ServerEvent) {
        let control = self.with(|s| {
            if s.down {
                None
            } else {
                s.links.get(to).cloned()
            }
        });
        if let Some(c) = control {
            c.hold_event(&event);
        }
    }

    /// The device's server link is up: it reads its holds.
    fn link(&self, device: DeviceKey, control: EngineControl) {
        self.with(|s| s.links.insert(device, control.clone()));
        if !self.with(|s| s.down) {
            control.link_connected();
        }
    }

    fn unlink(&self, device: &DeviceKey) {
        self.with(|s| s.links.remove(device));
    }

    /// The server goes away (every call fails as unreachable) or comes back.
    fn set_down(&self, down: bool) {
        self.with(|s| s.down = down);
        if !down {
            for c in self.with(|s| s.links.values().cloned().collect::<Vec<_>>()) {
                c.link_connected();
            }
        }
        self.released.notify_waiters();
    }

    /// Presence of `device`, announced to the linked devices.
    fn set_online(&self, device: DeviceKey, online: bool) {
        let links = self.with(|s| {
            if online {
                s.online.insert(device);
            } else {
                s.online.remove(&device);
            }
            s.links.clone()
        });
        for (other, control) in links {
            if other != device {
                control.peer_presence(&device, online);
                if online {
                    control.retry_peer(&device);
                }
            }
        }
    }

    /// Moves the clock and expires what is due (the server's sweeper).
    fn advance(&self, secs: i64) {
        let expired: Vec<(HoldId, DeviceKey)> = self.with(|s| {
            s.now += secs;
            let now = s.now;
            let mut out = Vec::new();
            for (id, row) in s.holds.iter_mut() {
                let due = match row.state {
                    HoldState::Ready => row.expires_at.is_some_and(|e| e <= now),
                    HoldState::Uploading => row.created_at + DAY <= now,
                    _ => false,
                };
                if due {
                    row.state = HoldState::Expired;
                    row.header = None;
                    row.segments.clear();
                    out.push((*id, row.sender));
                }
            }
            out
        });
        for (hold_id, sender) in expired {
            self.notify(&sender, ServerEvent::HoldExpired { hold_id });
        }
    }

    fn release(&self) {
        self.with(|s| {
            s.stall_puts_after = None;
            s.stall_gets_after = None;
        });
        self.released.notify_waiters();
    }

    /// Every byte the store holds, for the ciphertext check.
    fn stored_bytes(&self) -> Vec<u8> {
        self.with(|s| {
            let mut out = Vec::new();
            for row in s.holds.values() {
                out.extend(row.header.iter().flatten());
                for seg in row.segments.values() {
                    out.extend_from_slice(seg);
                }
            }
            out
        })
    }

    fn holds(&self) -> Vec<(HoldId, Row)> {
        self.with(|s| s.holds.iter().map(|(id, r)| (*id, r.clone())).collect())
    }

    fn states(&self) -> Vec<HoldState> {
        let mut v: Vec<(i64, u8, HoldState)> = self
            .holds()
            .into_iter()
            .map(|(id, r)| (r.created_at, id.0[0], r.state))
            .collect();
        v.sort_by_key(|(at, n, _)| (*at, *n));
        v.into_iter().map(|(_, _, s)| s).collect()
    }

    async fn until(&self, what: &str, mut ok: impl FnMut(&CloudState) -> bool) {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if self.with(|s| ok(s)) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// One device's view of the store.
struct View {
    cloud: Arc<Cloud>,
    me: DeviceKey,
    hold: HoldSecret,
}

impl std::fmt::Debug for View {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("View")
    }
}

struct Body {
    data: Bytes,
    piece: usize,
}

impl HoldBody for Body {
    fn chunk(&mut self) -> HoldFuture<'_, Option<Bytes>> {
        Box::pin(async move {
            if self.data.is_empty() {
                return Ok(None);
            }
            // Odd-sized pieces, like a network would deliver them.
            let n = self.piece.min(self.data.len());
            Ok(Some(self.data.split_to(n)))
        })
    }
}

impl View {
    fn up(&self) -> Result<(), HoldError> {
        if self.cloud.with(|s| s.down) {
            Err(HoldError::Unavailable("the server is away".into()))
        } else {
            Ok(())
        }
    }

    /// The row for a call by its sender (`true`) or receiver; errors like the server's.
    fn row(s: &CloudState, me: &DeviceKey, id: &HoldId, as_sender: bool) -> Result<Row, HoldError> {
        let row = s.holds.get(id).ok_or(HoldError::Gone)?;
        let role_ok = if as_sender {
            row.sender == *me
        } else {
            row.receiver == *me
        };
        if role_ok {
            Ok(row.clone())
        } else if row.sender == *me || row.receiver == *me {
            Err(HoldError::Forbidden)
        } else {
            Err(HoldError::Gone)
        }
    }

    fn wrong_state(state: HoldState) -> HoldError {
        match state {
            HoldState::Expired => HoldError::Expired,
            other => HoldError::Conflict(format!("{other:?}")),
        }
    }
}

impl HoldService for View {
    fn peer_presence(&self, peer: &DeviceKey) -> PeerPresence {
        self.cloud.with(|s| {
            if s.down || !s.links.contains_key(&self.me) {
                PeerPresence::Unknown
            } else if s.online.contains(peer) {
                PeerPresence::Online
            } else {
                PeerPresence::Offline
            }
        })
    }

    fn peer_cert(&self, peer: &DeviceKey) -> Option<DeviceCert> {
        self.cloud.with(|s| {
            s.contacts
                .contains(&(self.me, *peer))
                .then(|| s.certs.get(peer).cloned())
                .flatten()
        })
    }

    fn hold_secret(&self) -> Option<HoldSecret> {
        Some(self.hold.clone())
    }

    fn create(&self, req: CreateHoldRequest) -> HoldFuture<'_, HoldStatus> {
        Box::pin(async move {
            self.up()?;
            self.cloud.with(|s| {
                if !s.contacts.contains(&(self.me, req.receiver_device_key)) {
                    return Err(HoldError::Forbidden);
                }
                if req.size > s.max_file {
                    return Err(HoldError::QuotaExceeded);
                }
                let held: u64 = s
                    .holds
                    .values()
                    .filter(|r| {
                        r.sender == self.me
                            && matches!(r.state, HoldState::Uploading | HoldState::Ready)
                    })
                    .map(|r| r.size)
                    .sum();
                if held + req.size > s.max_sender {
                    return Err(HoldError::QuotaExceeded);
                }
                s.created += 1;
                let mut id = [0u8; 16];
                id[0] = s.created;
                id[1..].copy_from_slice(&random_bytes::<15>().expect("rng"));
                let id = HoldId(id);
                let row = Row {
                    sender: self.me,
                    receiver: req.receiver_device_key,
                    size: req.size,
                    header_len: req.header_len,
                    header: None,
                    segments: BTreeMap::new(),
                    state: HoldState::Uploading,
                    created_at: s.now,
                    expires_at: None,
                    receipt: None,
                };
                let status = row.status(id);
                s.holds.insert(id, row);
                Ok(status)
            })
        })
    }

    fn status(&self, id: HoldId) -> HoldFuture<'_, HoldStatus> {
        Box::pin(async move {
            self.up()?;
            self.cloud.with(|s| {
                let row = s.holds.get(&id).ok_or(HoldError::Gone)?;
                let visible = row.sender == self.me
                    || (row.receiver == self.me && row.state != HoldState::Uploading);
                if !visible {
                    return Err(HoldError::Gone);
                }
                Ok(row.status(id))
            })
        })
    }

    fn put_header(&self, id: HoldId, body: Bytes) -> HoldFuture<'_, ()> {
        Box::pin(async move {
            self.up()?;
            self.cloud.with(|s| {
                let row = Self::row(s, &self.me, &id, true)?;
                if row.state != HoldState::Uploading {
                    return Err(Self::wrong_state(row.state));
                }
                if body.len() != row.header_len as usize {
                    return Err(HoldError::Rejected("header length".into()));
                }
                let row = s.holds.get_mut(&id).ok_or(HoldError::Gone)?;
                // Stored objects are never rewritten.
                if row.header.is_none() {
                    row.header = Some(body.to_vec());
                }
                Ok(())
            })
        })
    }

    fn put_segment(&self, id: HoldId, segment: u64, body: Bytes) -> HoldFuture<'_, ()> {
        Box::pin(async move {
            loop {
                self.up()?;
                let released = self.cloud.released.notified();
                tokio::pin!(released);
                released.as_mut().enable();
                let stalled = self
                    .cloud
                    .with(|s| s.stall_puts_after.is_some_and(|n| s.puts.len() >= n));
                if !stalled {
                    break;
                }
                released.await;
            }
            self.cloud.with(|s| {
                let row = Self::row(s, &self.me, &id, true)?;
                if row.state != HoldState::Uploading {
                    return Err(Self::wrong_state(row.state));
                }
                let expected = row
                    .layout()
                    .held_segment_len(segment)
                    .ok_or_else(|| HoldError::Rejected("segment index".into()))?;
                if body.len() as u64 != expected {
                    return Err(HoldError::Rejected("segment length".into()));
                }
                let row = s.holds.get_mut(&id).ok_or(HoldError::Gone)?;
                row.segments.entry(segment).or_insert_with(|| body.to_vec());
                s.puts.push((id, segment));
                Ok(())
            })
        })
    }

    fn complete(&self, id: HoldId) -> HoldFuture<'_, HoldStatus> {
        Box::pin(async move {
            self.up()?;
            let (status, first) = self.cloud.with(|s| {
                let row = Self::row(s, &self.me, &id, true)?;
                match row.state {
                    HoldState::Ready => return Ok((row.status(id), false)),
                    HoldState::Uploading => {}
                    other => return Err(Self::wrong_state(other)),
                }
                if row.header.is_none() || row.segments.len() as u64 != row.layout().segment_count()
                {
                    return Err(HoldError::Conflict("parts missing".into()));
                }
                let now = s.now;
                let row = s.holds.get_mut(&id).ok_or(HoldError::Gone)?;
                row.state = HoldState::Ready;
                row.expires_at = Some(now + DAY);
                Ok((row.status(id), true))
            })?;
            if first {
                self.cloud.notify(
                    &status.receiver_device_key,
                    ServerEvent::HoldReady {
                        hold: status.clone(),
                    },
                );
            }
            Ok(status)
        })
    }

    fn cancel(&self, id: HoldId) -> HoldFuture<'_, ()> {
        Box::pin(async move {
            self.up()?;
            self.cloud.with(|s| {
                Self::row(s, &self.me, &id, true)?;
                let row = s.holds.get_mut(&id).ok_or(HoldError::Gone)?;
                if matches!(row.state, HoldState::Uploading | HoldState::Ready) {
                    row.state = HoldState::Cancelled;
                    row.header = None;
                    row.segments.clear();
                }
                Ok(())
            })
        })
    }

    fn list(&self, side: HoldSide) -> HoldFuture<'_, Vec<HoldStatus>> {
        Box::pin(async move {
            self.up()?;
            Ok(self.cloud.with(|s| {
                s.holds
                    .iter()
                    .filter(|(_, r)| match side {
                        HoldSide::Sender => r.sender == self.me,
                        HoldSide::Receiver => r.receiver == self.me && r.state == HoldState::Ready,
                    })
                    .map(|(id, r)| r.status(*id))
                    .collect()
            }))
        })
    }

    fn get_header(&self, id: HoldId, max: usize) -> HoldFuture<'_, Vec<u8>> {
        Box::pin(async move {
            self.up()?;
            self.cloud.with(|s| {
                let row = Self::row(s, &self.me, &id, false)?;
                if row.state != HoldState::Ready {
                    return Err(Self::wrong_state(row.state));
                }
                let header = s
                    .header_override
                    .get(&id)
                    .cloned()
                    .or(row.header)
                    .ok_or(HoldError::Gone)?;
                if header.len() > max {
                    return Err(HoldError::Rejected("too large".into()));
                }
                Ok(header)
            })
        })
    }

    fn get_segment(
        &self,
        id: HoldId,
        segment: u64,
        range: Range<u64>,
    ) -> HoldFuture<'_, Box<dyn HoldBody>> {
        Box::pin(async move {
            loop {
                self.up()?;
                let released = self.cloud.released.notified();
                tokio::pin!(released);
                released.as_mut().enable();
                let stalled = self
                    .cloud
                    .with(|s| s.stall_gets_after.is_some_and(|n| s.gets.len() >= n));
                if !stalled {
                    break;
                }
                released.await;
            }
            let data = self.cloud.with(|s| {
                let row = Self::row(s, &self.me, &id, false)?;
                if row.state != HoldState::Ready {
                    return Err(Self::wrong_state(row.state));
                }
                if !row.layout().held_range_is_aligned(segment, &range) {
                    return Err(HoldError::Rejected("range".into()));
                }
                let slice = |row: &Row, seg: u64| -> Result<Vec<u8>, HoldError> {
                    let data = row.segments.get(&seg).ok_or(HoldError::Gone)?;
                    data.get(range.start as usize..range.end as usize)
                        .map(<[u8]>::to_vec)
                        .ok_or_else(|| HoldError::Rejected("range".into()))
                };
                let mut data = slice(&row, segment)?;
                for t in &s.tamper {
                    match t {
                        Tamper::Flip { segment: seg } if *seg == segment => data[7] ^= 0x10,
                        Tamper::Swap { segment: seg, with } if *seg == segment => {
                            data = slice(&row, *with)?;
                        }
                        Tamper::Truncate { segment: seg } if *seg == segment => {
                            data.truncate(data.len() / 2);
                        }
                        Tamper::OtherHold { other } => {
                            let other = s.holds.get(other).ok_or(HoldError::Gone)?;
                            data = slice(other, segment)?;
                        }
                        _ => {}
                    }
                }
                s.gets.push((id, segment, range.clone()));
                Ok(data)
            })?;
            Ok(Box::new(Body {
                data: Bytes::from(data),
                piece: 70_001,
            }) as Box<dyn HoldBody>)
        })
    }

    fn delivered(&self, id: HoldId, receipt: ByteBuf) -> HoldFuture<'_, ()> {
        Box::pin(async move {
            self.up()?;
            let sender = self.cloud.with(|s| {
                let row = Self::row(s, &self.me, &id, false)?;
                match row.state {
                    HoldState::Delivered => return Ok(None),
                    HoldState::Ready => {}
                    other => return Err(Self::wrong_state(other)),
                }
                let row = s.holds.get_mut(&id).ok_or(HoldError::Gone)?;
                row.state = HoldState::Delivered;
                row.header = None;
                row.segments.clear();
                row.receipt = Some(receipt.clone());
                Ok(Some(row.sender))
            })?;
            if let Some(sender) = sender {
                self.cloud.notify(
                    &sender,
                    ServerEvent::HoldDelivered {
                        hold_id: id,
                        receipt: Some(receipt),
                    },
                );
            }
            Ok(())
        })
    }
}

/// What a device moved, by route.
#[derive(Debug, Default)]
struct Counts {
    /// Leaves put on lanes (sender, direct route): `(file, leaf)`.
    served: Mutex<Vec<(u32, u64)>>,
    /// Segments stored by the server (sender): `(file, segment)`.
    uploaded: Mutex<Vec<(u32, u64)>>,
    /// Leaves fetched from the hold store and verified (receiver): `(file, leaf)`.
    downloaded: Mutex<Vec<(u32, u64)>>,
}

impl TransferObserver for Counts {
    fn leaf_served(&self, _id: TransferId, file_index: u32, leaf: u64, _bytes: u64) {
        lock(&self.served).push((file_index, leaf));
    }

    fn hold_segment_uploaded(&self, _id: TransferId, file_index: u32, segment: u64, _bytes: u64) {
        lock(&self.uploaded).push((file_index, segment));
    }

    fn hold_leaf_downloaded(&self, _id: TransferId, file_index: u32, leaf: u64, _bytes: u64) {
        lock(&self.downloaded).push((file_index, leaf));
    }
}

/// One device: identity, directories, and (while running) an engine linked to the
/// cloud. Everything but the engine survives a kill.
struct Dev {
    tag: &'static str,
    signer: SoftwareDeviceSigner,
    transport: TransportSecret,
    hold: HoldSecret,
    device: DeviceKey,
    state: TempDir,
    save: TempDir,
    dir: Arc<MemoryDirectory>,
    hooks: Arc<TestHooks>,
    counts: Arc<Counts>,
    cloud: Arc<Cloud>,
    grace: Duration,
    policy: Option<Arc<dyn AcceptPolicy>>,
    engine: Option<Engine>,
    events: Option<EventReceiver>,
    log: Vec<TransferEvent>,
}

impl Dev {
    fn new(tag: &'static str, cloud: &Arc<Cloud>) -> Self {
        let signer = SoftwareDeviceSigner::generate().expect("signer");
        let device = signer.device_key();
        let dev = Self {
            tag,
            signer,
            transport: TransportSecret::generate().expect("transport"),
            hold: HoldSecret::generate().expect("hold"),
            device,
            state: TempDir::new(tag),
            save: TempDir::new(tag),
            dir: Arc::new(MemoryDirectory::new()),
            hooks: Arc::new(TestHooks::default()),
            counts: Arc::new(Counts::default()),
            cloud: cloud.clone(),
            // Long: uploads start because the receiver is known to be offline.
            grace: Duration::from_secs(3600),
            policy: None,
            engine: None,
            events: None,
            log: Vec::new(),
        };
        let cert = dev.identity().cert().clone();
        cloud.with(|s| s.certs.insert(device, cert));
        dev
    }

    fn identity(&self) -> LocalIdentity {
        LocalIdentity::certify(
            &self.signer,
            self.transport.clone(),
            &self.hold,
            1,
            1_763_000_000,
        )
        .expect("certify")
    }

    /// Starts (or restarts) the engine and links it to the cloud. The device is not
    /// announced as online: see [`Dev::appear`].
    async fn start(&mut self) {
        self.start_with(None).await;
    }

    /// [`Dev::start`], optionally with a fault hook in the store's atomic writes.
    async fn start_with(&mut self, fault: Option<FaultHook>) {
        assert!(self.engine.is_none(), "{} already runs", self.tag);
        let mut cfg = EngineConfig::new(
            self.identity(),
            self.dir.clone(),
            self.save.path().to_path_buf(),
        );
        let mut store = FileStore::open(self.state.path()).expect("store opens");
        if let Some(hook) = fault {
            store = store.with_fault_hook(hook);
        }
        cfg.store = Arc::new(store);
        cfg.checkpoint = Checkpointing {
            interval: Duration::from_millis(40),
            bytes: 1 << 20,
            reserve_window: 2 << 20,
        };
        cfg.retry = Retry {
            reconnect_min: Duration::from_millis(20),
            reconnect_max: Duration::from_millis(200),
            error_min: Duration::from_millis(40),
            error_max: Duration::from_millis(200),
        };
        cfg.hooks = self.hooks.clone();
        cfg.observer = Some(self.counts.clone());
        cfg.hold = Some(Arc::new(View {
            cloud: self.cloud.clone(),
            me: self.device,
            hold: self.hold.clone(),
        }));
        cfg.held = HeldTuning {
            offline_grace: self.grace,
            resync: Duration::from_secs(3600),
            ..HeldTuning::default()
        };
        if let Some(policy) = &self.policy {
            cfg.accept_policy = policy.clone();
        }
        let (engine, events) = Engine::start(cfg).await.expect("engine starts");
        self.cloud.link(self.device, engine.control());
        self.engine = Some(engine);
        self.events = Some(events);
    }

    fn engine(&self) -> &Engine {
        self.engine.as_ref().expect("engine runs")
    }

    /// Stops the engine like a process kill: no checkpoint, nothing told to anyone.
    async fn kill(&mut self) {
        self.cloud.unlink(&self.device);
        self.cloud.with(|s| s.online.remove(&self.device));
        self.events = None;
        self.engine.take().expect("engine runs").kill(|| {}).await;
    }

    /// `other` stays a contact of this device, but has no address (it is offline).
    fn forget_address(&self, other: &Dev) {
        self.dir.insert(
            other.device,
            synk_proto::api::PeerAddr {
                transport_key: other.transport.public().expect("key"),
                relay_url: None,
                direct_addrs: Vec::new(),
            },
        );
    }

    /// The device comes online for `other`: presence, and its address.
    fn appear(&self, other: &Dev) {
        other.dir.insert(self.device, self.engine().addr());
        self.cloud.set_online(self.device, true);
    }

    /// After a kill: the other device loses the connection and the address, and the
    /// server reports this one as offline.
    fn vanish_killed(&self, other: &Dev) {
        other.forget_address(self);
        self.cloud.set_online(self.device, false);
        other.engine().drop_connections();
    }

    /// Waits for an event of `id` that satisfies `want`; returns the events of `id`
    /// seen on the way, the match included.
    async fn until(
        &mut self,
        id: TransferId,
        mut want: impl FnMut(&TransferEvent) -> bool,
    ) -> Vec<TransferEvent> {
        let mut seen = Vec::new();
        loop {
            let events = self.events.as_mut().expect("engine runs");
            let ev = match tokio::time::timeout(WAIT, events.recv()).await {
                Ok(ev) => ev.expect("event stream open"),
                Err(_) => panic!(
                    "{}: waited {WAIT:?}; events of the transfer: {seen:#?}; all events: {:#?}; \
                     stored: {:#?}; holds: {:?}",
                    self.tag,
                    self.log,
                    self.stored(),
                    self.cloud.states()
                ),
            };
            self.log.push(ev.clone());
            if ev.id() != id {
                continue;
            }
            seen.push(ev.clone());
            if want(&ev) {
                return seen;
            }
        }
    }

    async fn until_state(
        &mut self,
        id: TransferId,
        want: impl Fn(&TransferState) -> bool,
    ) -> Vec<TransferEvent> {
        self.until(
            id,
            |e| matches!(e, TransferEvent::State { state, .. } if want(state)),
        )
        .await
    }

    async fn until_terminal(&mut self, id: TransferId) -> (TransferState, Vec<TransferEvent>) {
        let seen = self.until_state(id, TransferState::is_terminal).await;
        match seen.last() {
            Some(TransferEvent::State { state, .. }) => (*state, seen),
            other => panic!("last event was {other:?}"),
        }
    }

    /// The first incoming transfer announced.
    async fn incoming(&mut self) -> TransferId {
        loop {
            let events = self.events.as_mut().expect("engine runs");
            let ev = match tokio::time::timeout(WAIT, events.recv()).await {
                Ok(ev) => ev.expect("event stream open"),
                Err(_) => panic!("{}: no incoming transfer", self.tag),
            };
            self.log.push(ev.clone());
            if let TransferEvent::Added {
                id,
                direction: Direction::Incoming,
                ..
            } = ev
            {
                return id;
            }
        }
    }

    /// Events that arrive within `wait`.
    async fn quiet(&mut self, wait: Duration) -> Vec<TransferEvent> {
        let mut seen = Vec::new();
        let deadline = tokio::time::Instant::now() + wait;
        let events = self.events.as_mut().expect("engine runs");
        while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, events.recv()).await {
            self.log.push(ev.clone());
            seen.push(ev);
        }
        seen
    }

    fn saved_names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.save.path())
            .expect("read dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn stored(&self) -> Vec<StoredTransfer> {
        FileStore::open(self.state.path())
            .expect("store")
            .snapshot()
            .expect("snapshot")
    }

    /// Waits until the state directory holds no transfer.
    async fn store_drains(&self) {
        for _ in 0..400 {
            if self.stored().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{}: store still holds {:?}", self.tag, self.stored());
    }
}

use crate::events::Direction;

/// Sender and receiver that are each other's contact; neither runs yet.
fn devices(cloud: &Arc<Cloud>) -> (Dev, Dev) {
    let (a, b) = (Dev::new("s", cloud), Dev::new("r", cloud));
    cloud.with(|s| {
        s.contacts.insert((a.device, b.device));
        s.contacts.insert((b.device, a.device));
    });
    // Each knows the other as a contact, without an address (offline).
    a.forget_address(&b);
    b.forget_address(&a);
    (a, b)
}

/// Deterministic pseudo-random content (BLAKE3 output stream seeded by `seed`).
fn write_file(dir: &Path, name: &str, size: u64, seed: &str) -> PathBuf {
    let path = dir.join(name);
    let mut out = std::fs::File::create(&path).expect("create");
    let mut xof = blake3::Hasher::new().update(seed.as_bytes()).finalize_xof();
    let mut buf = vec![0u8; 1 << 16];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        xof.fill(&mut buf[..n]);
        out.write_all(&buf[..n]).expect("write");
        left -= n as u64;
    }
    path
}

fn file_hash(path: &Path) -> blake3::Hash {
    let mut h = blake3::Hasher::new();
    h.update_reader(std::fs::File::open(path).expect("open"))
        .expect("read");
    h.finalize()
}

fn is_held(s: &TransferState) -> bool {
    matches!(s, TransferState::Held { .. })
}

fn never_failed(events: &[TransferEvent]) {
    for e in events {
        if let TransferEvent::State { state, .. } = e {
            assert!(
                !matches!(
                    state,
                    TransferState::Failed(_) | TransferState::Cancelled { .. }
                ),
                "unexpected {state:?} in {events:#?}"
            );
        }
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// The receiver was offline when the files were sent: they are uploaded encrypted, the
/// send shows Held, the receiver fetches them when it starts, the server's copies go,
/// and the sender shows Delivered. Sizes cover empty, one byte, exactly one segment,
/// and several segments with a short last leaf.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_receiver_fetches_held_files() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let files = vec![
        write_file(
            src.path(),
            "holiday-secret-name.bin",
            2 * SEGMENT + 3 * LEAF + 17,
            "big",
        ),
        write_file(src.path(), "empty.txt", 0, "empty"),
        write_file(src.path(), "one.txt", 1, "one"),
        write_file(src.path(), "segment.bin", SEGMENT, "segment"),
    ];
    a.start().await;
    let id = a
        .engine()
        .send(b.device, files.clone(), Some("a private note".into()))
        .await
        .expect("send");
    let sent = a.until_state(id, is_held).await;
    never_failed(&sent);
    assert!(
        sent.iter().any(|e| matches!(
            e,
            TransferEvent::Route {
                route: Route::Held,
                ..
            }
        )),
        "{sent:#?}"
    );
    let total: u64 = files
        .iter()
        .map(|f| std::fs::metadata(f).expect("meta").len())
        .sum();
    assert!(
        sent.iter().any(|e| matches!(
            e,
            TransferEvent::HoldProgress { done, total: t, .. } if *done == total && *t == total
        )),
        "{sent:#?}"
    );
    let Some(TransferEvent::State {
        state: TransferState::Held { expires_at },
        ..
    }) = sent.last()
    else {
        panic!("not held: {sent:#?}");
    };
    assert_eq!(*expires_at, cloud.with(|s| s.now) + DAY);
    // The upload's durable state has no content key left once it is complete.
    for t in a.stored() {
        let StoredTransfer::Outgoing { state, .. } = t else {
            panic!("an incoming transfer on the sender");
        };
        for f in state.expect("state").files {
            let hold = f.hold.expect("hold");
            assert!(hold.ready() && hold.wrapped_key.is_empty());
        }
    }
    // What the server stores is ciphertext: no content, no name, no note; and every
    // header is padded to the same block size.
    let stored = cloud.stored_bytes();
    let plain = std::fs::read(&files[0]).expect("read");
    for at in [0usize, 4096, LEAF as usize, plain.len() - 64] {
        assert!(!contains(&stored, &plain[at..at + 48]), "plaintext at {at}");
    }
    assert!(!contains(&stored, b"holiday-secret-name"));
    assert!(!contains(&stored, b"a private note"));
    assert!(!contains(&stored, &id.0));
    assert_eq!(cloud.states(), vec![HoldState::Ready; 4]);
    for (_, row) in cloud.holds() {
        let header: synk_proto::hold::HeldHeaderEnvelope =
            synk_proto::codec::from_cbor(row.header.as_deref().expect("header")).expect("cbor");
        assert_eq!((header.sealed.len() - 16) % 4096, 0);
    }
    // The receiver starts (its sender stays unreachable for it): everything comes
    // from the hold store.
    b.start().await;
    let rid = b.incoming().await;
    assert_eq!(rid, id);
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved, "{received:#?}");
    assert!(received.iter().any(|e| matches!(
        e,
        TransferEvent::Route {
            route: Route::Held,
            ..
        }
    )));
    assert!(received.iter().any(|e| matches!(
        e,
        TransferEvent::HoldProgress { done, .. } if *done == total
    )));
    for f in &files {
        let name = f.file_name().expect("name").to_string_lossy().into_owned();
        assert_eq!(
            file_hash(&b.save.path().join(&name)),
            file_hash(f),
            "{name}"
        );
    }
    assert_eq!(b.saved_names().len(), 4, "{:?}", b.saved_names());
    assert!(!b.saved_names().iter().any(|n| n.ends_with(PART_SUFFIX)));
    let (state, sent) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered, "{sent:#?}");
    assert_eq!(cloud.states(), vec![HoldState::Delivered; 4]);
    assert!(cloud.stored_bytes().is_empty());
    a.store_drains().await;
    b.store_drains().await;
    // Every leaf came from the hold store exactly once; nothing went direct.
    assert!(lock(&a.counts.served).is_empty());
    let mut got = lock(&b.counts.downloaded).clone();
    let n = got.len();
    got.sort_unstable();
    got.dedup();
    assert_eq!(got.len(), n);
    assert_eq!(n as u64, (2 * 16 + 4) + 1 + 16);
}

/// A hold that reaches the transfer while its first pull from the hold store sets up is
/// fetched too. The first file's hold starts the pull; the second file's hold arrives
/// during the pull's setup, and storing its manifest is slow here (it can be on a busy
/// disk). Before, the setup finishing first dropped that hold halfway through being
/// attached: the file never got a source, the other files were fetched, and the
/// transfer waited Paused(Offline) for its sender with the file still on the server
/// (CI run 43633471571, `offline_receiver_fetches_held_files`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hold_attached_while_the_pull_sets_up_is_fetched() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let files = vec![
        write_file(src.path(), "one.txt", 1, "one"),
        write_file(src.path(), "segment.bin", SEGMENT, "segment"),
    ];
    a.start().await;
    let id = a
        .engine()
        .send(b.device, files.clone(), None)
        .await
        .expect("send");
    let sent = a.until_state(id, is_held).await;
    never_failed(&sent);
    // The receiver stores the second file's manifest (the hold's, `m1.cvs`) slowly.
    let slowed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hook: FaultHook = {
        let slowed = slowed.clone();
        Arc::new(move |path: &Path, step: WriteStep| {
            if step == WriteStep::TempWritten
                && path.file_name().is_some_and(|n| n == "m1.cvs")
                && !slowed.swap(true, Ordering::SeqCst)
            {
                std::thread::sleep(Duration::from_millis(500));
            }
            Ok(())
        })
    };
    b.start_with(Some(hook)).await;
    assert_eq!(b.incoming().await, id);
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved, "{received:#?}");
    assert!(
        slowed.load(Ordering::SeqCst),
        "the manifest write was not slowed"
    );
    for f in &files {
        let name = f.file_name().expect("name").to_string_lossy().into_owned();
        assert_eq!(
            file_hash(&b.save.path().join(&name)),
            file_hash(f),
            "{name}"
        );
    }
    let (state, sent) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered, "{sent:#?}");
    assert_eq!(cloud.states(), vec![HoldState::Delivered; 2]);
    assert!(lock(&a.counts.served).is_empty());
}

/// A hold attached while the pull's recovery reads the store keeps the manifest it
/// brings, and its file is fetched. The first file's hold starts the pull; the second
/// file's hold is attached during the pull's setup, after recovery read the store (no
/// manifest of that file there yet) and before recovery used what it read. Before,
/// recovery then put back "no manifest": the file had a hold but was never fetched from
/// the hold store, and the transfer waited Paused(Offline) for its sender with the file
/// still on the server (CI run 43709753927, `offline_receiver_fetches_held_files`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hold_attached_while_recovery_reads_the_store_is_fetched() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let files = vec![
        write_file(src.path(), "one.txt", 1, "one"),
        write_file(src.path(), "segment.bin", SEGMENT, "segment"),
    ];
    a.start().await;
    let id = a
        .engine()
        .send(b.device, files.clone(), None)
        .await
        .expect("send");
    let sent = a.until_state(id, is_held).await;
    never_failed(&sent);
    // The receiver's first recovery waits, once it has read the store, until both holds
    // are attached; the second file's manifest (the hold's, `m1.cvs`) is stored only
    // after that read.
    *lock(&b.hooks.recovery_waits_for) = Some(2);
    let hook: FaultHook = {
        let hooks = b.hooks.clone();
        Arc::new(move |path: &Path, step: WriteStep| {
            if step == WriteStep::TempWritten && path.file_name().is_some_and(|n| n == "m1.cvs") {
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while !hooks.recovery_read.load(Ordering::SeqCst)
                    && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            Ok(())
        })
    };
    b.start_with(Some(hook)).await;
    assert_eq!(b.incoming().await, id);
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved, "{received:#?}");
    assert!(
        b.hooks.recovery_read.load(Ordering::SeqCst),
        "recovery did not wait"
    );
    for f in &files {
        let name = f.file_name().expect("name").to_string_lossy().into_owned();
        assert_eq!(
            file_hash(&b.save.path().join(&name)),
            file_hash(f),
            "{name}"
        );
    }
    let (state, sent) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered, "{sent:#?}");
    assert_eq!(cloud.states(), vec![HoldState::Delivered; 2]);
    assert!(lock(&a.counts.served).is_empty());
}

/// A hold whose manifest cannot be stored when it reaches its transfer is no source, and
/// the manager offers it again at its next look (here: the link reconnects); then its
/// file is fetched. Before, the manager counted the hold as taken for good: the file had
/// a hold it could not be fetched from, and the transfer waited for its sender.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hold_whose_manifest_could_not_be_stored_is_offered_again() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let files = vec![
        write_file(src.path(), "one.txt", 1, "one"),
        write_file(src.path(), "segment.bin", SEGMENT, "segment"),
    ];
    a.start().await;
    let id = a
        .engine()
        .send(b.device, files.clone(), None)
        .await
        .expect("send");
    let sent = a.until_state(id, is_held).await;
    never_failed(&sent);
    // The receiver's first write of the second file's manifest fails.
    let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hook: FaultHook = {
        let failed = failed.clone();
        Arc::new(move |path: &Path, step: WriteStep| {
            if step == WriteStep::TempWritten
                && path.file_name().is_some_and(|n| n == "m1.cvs")
                && !failed.swap(true, Ordering::SeqCst)
            {
                return Err(std::io::Error::other("disk trouble"));
            }
            Ok(())
        })
    };
    b.start_with(Some(hook)).await;
    assert_eq!(b.incoming().await, id);
    // The first file comes from the hold store; then the transfer waits.
    let (mut receiving, mut first, mut waiting) = (false, false, false);
    b.until(id, |e| {
        match e {
            TransferEvent::State {
                state: TransferState::Receiving,
                ..
            } => receiving = true,
            TransferEvent::State {
                state: TransferState::Paused(PauseReason::Offline),
                ..
            } if receiving => waiting = true,
            TransferEvent::FileDone { file_index: 0, .. } => first = true,
            _ => {}
        }
        first && waiting
    })
    .await;
    assert!(
        failed.load(Ordering::SeqCst),
        "the manifest write did not fail"
    );
    assert_eq!(b.saved_names(), vec!["one.txt", "segment.bin.synkpart"]);
    // The link reconnects: the manager reads the list of holds again.
    cloud.set_down(false);
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved, "{received:#?}");
    for f in &files {
        let name = f.file_name().expect("name").to_string_lossy().into_owned();
        assert_eq!(
            file_hash(&b.save.path().join(&name)),
            file_hash(f),
            "{name}"
        );
    }
    let (state, sent) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered, "{sent:#?}");
    assert_eq!(cloud.states(), vec![HoldState::Delivered; 2]);
    assert!(lock(&a.counts.served).is_empty());
}

/// The sender is killed in the middle of the upload and started again: it asks the
/// server what it has and uploads only the rest, with the same hold and keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killed_sender_resumes_the_upload() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let file = write_file(src.path(), "f.bin", 9 * SEGMENT + 5, "resume-upload");
    cloud.with(|s| s.stall_puts_after = Some(4));
    a.start().await;
    let id = a
        .engine()
        .send(b.device, vec![file.clone()], None)
        .await
        .expect("send");
    cloud.until("four segments", |s| s.puts.len() >= 4).await;
    // Progress reported so far is on the server.
    let before = a.quiet(Duration::from_millis(200)).await;
    never_failed(&before);
    a.kill().await;
    let hold_before = cloud.holds()[0].0;
    cloud.release();
    a.start().await;
    let sent = a.until_state(id, is_held).await;
    never_failed(&sent);
    // The same hold was continued, and no stored segment was sent again: at most the
    // segments that were in flight at the kill.
    assert_eq!(cloud.holds().len(), 1);
    assert_eq!(cloud.holds()[0].0, hold_before);
    let puts = cloud.with(|s| s.puts.clone());
    let mut distinct: Vec<u64> = puts.iter().map(|(_, s)| *s).collect();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), 10);
    assert!(puts.len() <= 10 + 3, "{puts:?}");
    b.start().await;
    let (state, _) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved);
    assert_eq!(file_hash(&b.save.path().join("f.bin")), file_hash(&file));
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered);
    a.store_drains().await;
    b.store_drains().await;
}

/// The receiver is killed in the middle of the download and started again: verified
/// leaves are kept, the rest is fetched with ranged downloads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killed_receiver_resumes_the_download() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let file = write_file(src.path(), "f.bin", 9 * SEGMENT + 5, "resume-download");
    a.start().await;
    let id = a
        .engine()
        .send(b.device, vec![file.clone()], None)
        .await
        .expect("send");
    a.until_state(id, is_held).await;
    cloud.with(|s| s.stall_gets_after = Some(5));
    b.start().await;
    cloud.until("five downloads", |s| s.gets.len() >= 5).await;
    // What was reported as progress is durable.
    let seen = b.quiet(Duration::from_millis(300)).await;
    let reported = seen
        .iter()
        .filter_map(|e| match e {
            TransferEvent::Progress { done, .. } => Some(*done),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    b.kill().await;
    let first = lock(&b.counts.downloaded).len() as u64;
    assert!(
        first * LEAF >= reported,
        "{first} leaves, {reported} reported"
    );
    cloud.release();
    b.start().await;
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved, "{received:#?}");
    assert_eq!(file_hash(&b.save.path().join("f.bin")), file_hash(&file));
    // No leaf that was verified and checkpointed is fetched again: in total at most
    // the leaves of the file plus what was in flight (not yet checkpointed) at the kill.
    // (A leaf written just before the kill may be found on disk without ever being
    // counted, so a few can be missing from the count.)
    let leaves = 9 * 16 + 1;
    let mut got = lock(&b.counts.downloaded).clone();
    let total = got.len() as u64;
    got.sort_unstable();
    got.dedup();
    let distinct = got.len() as u64;
    assert!(
        distinct <= leaves && distinct + 4 * 16 >= leaves,
        "{distinct}"
    );
    assert!(
        total - distinct <= 4 * 16,
        "{total} fetched, {distinct} distinct"
    );
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered);
    assert!(cloud.stored_bytes().is_empty());
    a.store_drains().await;
    b.store_drains().await;
}

/// Starts both devices, sends one file of `size` from `a` while `b` is offline, and
/// waits until it is held.
async fn hold_one(
    a: &mut Dev,
    b: &Dev,
    src: &TempDir,
    size: u64,
    seed: &str,
) -> (TransferId, PathBuf) {
    let file = write_file(src.path(), "f.bin", size, seed);
    if a.engine.is_none() {
        a.start().await;
    }
    let id = a
        .engine()
        .send(b.device, vec![file.clone()], None)
        .await
        .expect("send");
    let sent = a.until_state(id, is_held).await;
    never_failed(&sent);
    (id, file)
}

fn routes(events: &[TransferEvent]) -> Vec<Route> {
    events
        .iter()
        .filter_map(|e| match e {
            TransferEvent::Route { route, .. } => Some(*route),
            _ => None,
        })
        .collect()
}

fn no_duplicates(v: &[(u32, u64)]) -> bool {
    let mut sorted = v.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    sorted.len() == v.len()
}

/// The server goes away in the middle of the upload and of the download: both sides
/// show Paused, never Failed, and continue when it is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_outage_pauses_and_continues() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let file = write_file(src.path(), "f.bin", 8 * SEGMENT, "outage");
    cloud.with(|s| s.stall_puts_after = Some(3));
    a.start().await;
    let id = a
        .engine()
        .send(b.device, vec![file.clone()], None)
        .await
        .expect("send");
    cloud.until("three segments", |s| s.puts.len() >= 3).await;
    cloud.set_down(true);
    cloud.release();
    let paused = a
        .until_state(id, |s| *s == TransferState::Paused(PauseReason::Offline))
        .await;
    never_failed(&paused);
    tokio::time::sleep(Duration::from_millis(300)).await;
    cloud.set_down(false);
    let sent = a.until_state(id, is_held).await;
    never_failed(&sent);
    let puts = cloud.with(|s| s.puts.len());
    assert!((8..=8 + 3).contains(&puts), "{puts} uploads for 8 segments");

    cloud.with(|s| s.stall_gets_after = Some(3));
    b.start().await;
    cloud.until("three downloads", |s| s.gets.len() >= 3).await;
    cloud.set_down(true);
    cloud.release();
    let paused = b
        .until_state(id, |s| *s == TransferState::Paused(PauseReason::Offline))
        .await;
    never_failed(&paused);
    tokio::time::sleep(Duration::from_millis(300)).await;
    cloud.set_down(false);
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved, "{received:#?}");
    assert_eq!(file_hash(&b.save.path().join("f.bin")), file_hash(&file));
    assert!(no_duplicates(&lock(&b.counts.downloaded)));
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered);
    a.store_drains().await;
    b.store_drains().await;
}

/// The receiver comes online in the middle of the upload: the upload stops, the rest
/// goes direct, the unfinished hold is deleted, and nothing is fetched twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_appearing_mid_upload_pulls_direct() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let file = write_file(src.path(), "f.bin", 8 * SEGMENT + 9, "appear");
    cloud.with(|s| s.stall_puts_after = Some(3));
    a.start().await;
    let id = a
        .engine()
        .send(b.device, vec![file.clone()], None)
        .await
        .expect("send");
    cloud.until("three segments", |s| s.puts.len() >= 3).await;
    b.start().await;
    a.appear(&b);
    b.appear(&a);
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved, "{received:#?}");
    let (state, sent) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered, "{sent:#?}");
    never_failed(&sent);
    let r = routes(
        &a.log
            .iter()
            .filter(|e| e.id() == id)
            .cloned()
            .collect::<Vec<_>>(),
    );
    assert_eq!(r.first(), Some(&Route::Held), "{r:?}");
    assert!(r.contains(&Route::Direct), "{r:?}");
    assert_eq!(file_hash(&b.save.path().join("f.bin")), file_hash(&file));
    // Everything came direct, each leaf once; the hold is gone from the server.
    assert!(lock(&b.counts.downloaded).is_empty());
    let served = lock(&a.counts.served).clone();
    assert_eq!(served.len(), 8 * 16 + 1);
    assert!(no_duplicates(&served));
    cloud.release();
    cloud
        .until("the hold is cancelled", |s| {
            s.holds.values().all(|r| r.state == HoldState::Cancelled)
        })
        .await;
    assert!(cloud.stored_bytes().is_empty());
    assert!(cloud.with(|s| s.puts.len()) <= 3 + 3);
    a.store_drains().await;
    b.store_drains().await;
}

/// The sender comes online while the receiver downloads from the hold store: the rest
/// comes direct. The sender disappears again: the receiver goes on from the hold
/// store. Verified leaves are never fetched again by the other route.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn routes_switch_both_ways_during_a_download() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let (id, file) = hold_one(&mut a, &b, &src, 12 * SEGMENT + 77, "switch").await;
    let leaves = 12 * 16 + 1;
    cloud.with(|s| s.stall_gets_after = Some(4));
    b.start().await;
    cloud.until("four downloads", |s| s.gets.len() >= 4).await;
    let first = b.until_state(id, |s| *s == TransferState::Receiving).await;
    assert_eq!(routes(&first), vec![Route::Held]);
    // The sender appears: it serves slowly, and only some leaves.
    *lock(&a.hooks.hold_after) = Some(40);
    a.appear(&b);
    let direct = b
        .until(id, |e| {
            matches!(
                e,
                TransferEvent::Route {
                    route: Route::Direct,
                    ..
                }
            )
        })
        .await;
    never_failed(&direct);
    for _ in 0..400 {
        if a.hooks.served.load(Ordering::SeqCst) >= 40 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(a.hooks.served.load(Ordering::SeqCst) >= 40);
    // What the receiver has by now is checkpointed before the sender disappears.
    b.quiet(Duration::from_millis(200)).await;
    let from_hold_before = lock(&b.counts.downloaded).len();
    // The sender goes away again (killed: the endpoint remembers addresses, so only a
    // stopped engine is really out of reach).
    a.kill().await;
    b.forget_address(&a);
    cloud.release();
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved, "{received:#?}");
    assert!(
        routes(&received).contains(&Route::Held),
        "back to the hold store: {received:#?}"
    );
    assert_eq!(file_hash(&b.save.path().join("f.bin")), file_hash(&file));
    let from_hold = lock(&b.counts.downloaded).clone();
    assert!(no_duplicates(&from_hold));
    assert!(from_hold.len() > from_hold_before && (from_hold.len() as u64) < leaves);
    // A leaf the sender put on a lane and the hold store delivered too can only be one
    // that was in flight when the connection went (at most 32 by the pull's cap).
    let served: HashSet<(u32, u64)> = lock(&a.counts.served).iter().copied().collect();
    let both = from_hold.iter().filter(|l| served.contains(l)).count();
    assert!(both <= 32, "{both} leaves by both routes");
    // Together the two routes delivered the file. (A leaf that was written when a
    // download was stopped for the switch is found on disk afterwards and verified
    // there, without being fetched or counted again: a few per switch.)
    let counted = served.len() as u64 + from_hold.len() as u64 - both as u64;
    assert!(
        counted + 8 >= leaves,
        "{counted} of {leaves} leaves counted"
    );
    *lock(&a.hooks.hold_after) = None;
    a.hooks.gate.add_permits(1000);
    // The sender starts again and learns that its hold was fetched.
    a.start().await;
    let (state, sent) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered, "{sent:#?}");
    assert!(cloud.stored_bytes().is_empty());
    a.store_drains().await;
    b.store_drains().await;
}

/// Unclaimed for 24 hours: the sender shows Expired and forgets the send; a receiver
/// that starts afterwards sees nothing at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unclaimed_hold_expires() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let (id, _) = hold_one(&mut a, &b, &src, SEGMENT + 5, "expire").await;
    cloud.advance(DAY - 10);
    assert!(a.quiet(Duration::from_millis(200)).await.is_empty());
    cloud.advance(11);
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Expired);
    a.store_drains().await;
    assert_eq!(cloud.states(), vec![HoldState::Expired]);
    assert!(cloud.stored_bytes().is_empty());
    b.start().await;
    assert!(b.quiet(Duration::from_millis(500)).await.is_empty());
    assert!(b.saved_names().is_empty());
    assert!(b.stored().is_empty());
}

/// The 24 hours run out while the receiver is downloading (its sender is away): the
/// download stops cleanly as Expired, nothing partial is left, and the sender's side
/// ends Expired too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expiry_during_a_download_stops_cleanly() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let (id, _) = hold_one(&mut a, &b, &src, 6 * SEGMENT, "expire-mid").await;
    cloud.with(|s| s.stall_gets_after = Some(3));
    b.start().await;
    cloud.until("three downloads", |s| s.gets.len() >= 3).await;
    cloud.advance(DAY + 1);
    cloud.release();
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Expired, "{received:#?}");
    assert!(b.saved_names().is_empty(), "{:?}", b.saved_names());
    b.store_drains().await;
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Expired);
    a.store_drains().await;
    // The receiver does not start over when it restarts: the hold is gone.
    b.kill().await;
    b.start().await;
    assert!(b.quiet(Duration::from_millis(400)).await.is_empty());
}

/// The server's limits per file and per sender fail the send with the quota code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quota_fails_the_send() {
    let cloud = Cloud::new();
    let (mut a, b) = devices(&cloud);
    cloud.with(|s| {
        s.max_file = 3 * LEAF;
        s.max_sender = 5 * LEAF;
    });
    let src = TempDir::new("src");
    a.start().await;
    let big = write_file(src.path(), "big.bin", 3 * LEAF + 1, "big");
    let id = a
        .engine()
        .send(b.device, vec![big], None)
        .await
        .expect("send");
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Failed(ErrorCode::QuotaExceeded));
    assert!(cloud.holds().is_empty());
    // Two files of 3 leaves each: the second is over the sender's total.
    let one = write_file(src.path(), "one.bin", 3 * LEAF, "one");
    let two = write_file(src.path(), "two.bin", 3 * LEAF, "two");
    let first = a
        .engine()
        .send(b.device, vec![one], None)
        .await
        .expect("send");
    a.until_state(first, is_held).await;
    let second = a
        .engine()
        .send(b.device, vec![two], None)
        .await
        .expect("send");
    let (state, _) = a.until_terminal(second).await;
    assert_eq!(state, TransferState::Failed(ErrorCode::QuotaExceeded));
    assert_eq!(cloud.states(), vec![HoldState::Ready]);
}

/// Cancelling a held send deletes the hold: a receiver that starts later never sees it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_while_held_deletes_the_hold() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let (id, _) = hold_one(&mut a, &b, &src, 2 * SEGMENT, "cancel").await;
    a.engine().cancel(id).expect("cancel");
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Cancelled { by_peer: false });
    cloud
        .until("the hold is cancelled", |s| {
            s.holds.values().all(|r| r.state == HoldState::Cancelled)
        })
        .await;
    assert!(cloud.stored_bytes().is_empty());
    b.start().await;
    assert!(b.quiet(Duration::from_millis(500)).await.is_empty());
    assert!(b.saved_names().is_empty());
}

/// A cancel that could not reach the server is finished after a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hold_deletion_survives_an_outage_and_a_restart() {
    let cloud = Cloud::new();
    let (mut a, b) = devices(&cloud);
    let src = TempDir::new("src");
    let (id, _) = hold_one(&mut a, &b, &src, SEGMENT, "cancel-later").await;
    cloud.set_down(true);
    a.engine().cancel(id).expect("cancel");
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Cancelled { by_peer: false });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(cloud.states(), vec![HoldState::Ready]);
    a.kill().await;
    cloud.set_down(false);
    a.start().await;
    cloud
        .until("the hold is cancelled", |s| {
            s.holds.values().all(|r| r.state == HoldState::Cancelled)
        })
        .await;
}

/// The receiver cancels in the middle of a download from the hold store: partial data
/// goes, the hold is not fetched again (not even after a restart), and the sender
/// learns of the cancel when the two connect, and deletes its hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_cancels_mid_download() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let (id, _) = hold_one(&mut a, &b, &src, 6 * SEGMENT, "r-cancel").await;
    cloud.with(|s| s.stall_gets_after = Some(3));
    b.start().await;
    cloud.until("three downloads", |s| s.gets.len() >= 3).await;
    b.until_state(id, |s| *s == TransferState::Receiving).await;
    b.engine().cancel(id).expect("cancel");
    let (state, _) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Cancelled { by_peer: false });
    cloud.release();
    assert!(b.saved_names().is_empty(), "{:?}", b.saved_names());
    let gets = cloud.with(|s| s.gets.len());
    b.kill().await;
    b.start().await;
    assert!(b.quiet(Duration::from_millis(500)).await.is_empty());
    assert!(cloud.with(|s| s.gets.len()) <= gets + 4);
    assert_eq!(cloud.states(), vec![HoldState::Ready]);
    // The two meet: the cancel arrives, the sender ends and deletes the hold.
    b.appear(&a);
    a.appear(&b);
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Cancelled { by_peer: true });
    cloud
        .until("the hold is cancelled", |s| {
            s.holds.values().all(|r| r.state == HoldState::Cancelled)
        })
        .await;
    a.store_drains().await;
    b.store_drains().await;
}

/// A server that serves falsified segments never gets anything saved: every such leaf
/// is refused, the hold store is given up for the transfer, and the file arrives
/// intact from the sender when it is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tampered_segments_are_refused() {
    for case in 0..4 {
        let cloud = Cloud::new();
        let (mut a, mut b) = devices(&cloud);
        let src = TempDir::new("src");
        let (id, file) = hold_one(&mut a, &b, &src, 3 * SEGMENT, "tamper").await;
        let tamper = match case {
            0 => Tamper::Flip { segment: 1 },
            1 => Tamper::Swap {
                segment: 0,
                with: 2,
            },
            2 => Tamper::Truncate { segment: 2 },
            _ => {
                // Another hold of the same size (another send): its segments are
                // served for this one.
                let other = write_file(src.path(), "other.bin", 3 * SEGMENT, "tamper-other");
                let other_id = a
                    .engine()
                    .send(b.device, vec![other], None)
                    .await
                    .expect("send");
                a.until_state(other_id, is_held).await;
                let first = cloud
                    .holds()
                    .into_iter()
                    .min_by_key(|(h, _)| h.0[0])
                    .expect("hold")
                    .0;
                Tamper::OtherHold { other: first }
            }
        };
        cloud.with(|s| s.tamper.push(tamper.clone()));
        b.start().await;
        // The receiver gives the hold store up and waits for its sender; nothing was
        // saved, and it never fails.
        let mut seen = Vec::new();
        let waited = tokio::time::timeout(WAIT, async {
            loop {
                let ev = b
                    .events
                    .as_mut()
                    .expect("events")
                    .recv()
                    .await
                    .expect("open");
                seen.push(ev.clone());
                if matches!(
                    ev,
                    TransferEvent::State {
                        state: TransferState::Paused(PauseReason::Offline),
                        ..
                    }
                ) && seen.iter().any(|e| {
                    matches!(
                        e,
                        TransferEvent::Route {
                            route: Route::Held,
                            ..
                        }
                    )
                }) {
                    break;
                }
            }
        })
        .await;
        assert!(waited.is_ok(), "{tamper:?}: {seen:#?}");
        never_failed(&seen);
        let quiet = b.quiet(Duration::from_millis(300)).await;
        never_failed(&quiet);
        let names = b.saved_names();
        assert!(
            names.iter().all(|n| n.ends_with(PART_SUFFIX)),
            "{tamper:?}: {names:?}"
        );
        if case == 3 {
            // (The other send's hold was refused the same way.)
            continue;
        }
        // Nothing unverified is in the partial file: when the sender is back, the
        // missing leaves come direct and the file is intact.
        b.appear(&a);
        a.appear(&b);
        let (state, received) = b.until_terminal(id).await;
        assert_eq!(state, TransferState::Saved, "{tamper:?}: {received:#?}");
        assert_eq!(file_hash(&b.save.path().join("f.bin")), file_hash(&file));
        let (state, _) = a.until_terminal(id).await;
        assert_eq!(state, TransferState::Delivered, "{tamper:?}");
    }
}

/// Holds whose header does not check out are not transfers: a stranger's, one
/// attributed to another contact, one for another receiver's key, and an old header
/// served for a new hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unacceptable_headers_are_ignored() {
    for case in 0..4 {
        let cloud = Cloud::new();
        let (mut a, mut b) = devices(&cloud);
        let c = Dev::new("c", &cloud);
        cloud.with(|s| {
            s.contacts.insert((b.device, c.device));
            s.contacts.insert((c.device, b.device));
        });
        let src = TempDir::new("src");
        let (_, _) = hold_one(&mut a, &b, &src, LEAF + 5, "header").await;
        match case {
            // The sender is not (any longer) a contact of the receiver.
            0 => cloud.with(|s| {
                s.contacts.remove(&(b.device, a.device));
            }),
            // The server says the hold is from another contact.
            1 => cloud.with(|s| {
                for row in s.holds.values_mut() {
                    row.sender = c.device;
                }
            }),
            // The receiver has another hold key than the one sealed to.
            2 => b.hold = HoldSecret::generate().expect("hold"),
            // The header of an older hold is served for this one.
            _ => {
                let old = cloud.holds()[0].1.header.clone().expect("header");
                let second = write_file(src.path(), "g.bin", LEAF + 5, "header-2");
                let id2 = a
                    .engine()
                    .send(b.device, vec![second], None)
                    .await
                    .expect("send");
                a.until_state(id2, is_held).await;
                cloud.with(|s| {
                    let ids: Vec<HoldId> = s.holds.keys().copied().collect();
                    for id in ids {
                        s.header_override.insert(id, old.clone());
                    }
                });
            }
        }
        b.start().await;
        let seen = b.quiet(Duration::from_millis(600)).await;
        if case == 3 {
            // The first hold's own header is genuine: that send arrives. The second,
            // served with the first one's header, is refused.
            let added = seen
                .iter()
                .filter(|e| matches!(e, TransferEvent::Added { .. }))
                .count();
            assert_eq!(added, 1, "{seen:#?}");
            let id = seen.first().expect("event").id();
            let saved = |events: &[TransferEvent]| {
                events.iter().any(|e| {
                    matches!(
                        e,
                        TransferEvent::State {
                            state: TransferState::Saved,
                            ..
                        }
                    )
                })
            };
            if !saved(&seen) {
                let (state, _) = b.until_terminal(id).await;
                assert_eq!(state, TransferState::Saved);
            }
            let more = b.quiet(Duration::from_millis(300)).await;
            assert!(more.is_empty(), "{more:#?}");
            assert_eq!(b.saved_names(), vec!["f.bin".to_string()]);
        } else {
            assert!(seen.is_empty(), "case {case}: {seen:#?}");
            assert!(b.saved_names().is_empty());
            assert!(b.stored().is_empty());
        }
    }
}

/// A send of several files is partly delivered direct, then the receiver goes
/// offline: only the files it does not have yet are uploaded, and it fetches exactly
/// those from the hold store.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_undelivered_files_are_held() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let files = vec![
        write_file(src.path(), "first.bin", 4 * LEAF, "m0"),
        write_file(src.path(), "second.bin", SEGMENT + 3 * LEAF, "m1"),
        write_file(src.path(), "third.bin", 5 * LEAF + 1, "m2"),
    ];
    a.start().await;
    b.start().await;
    a.appear(&b);
    b.appear(&a);
    // The first file and a little of the second go direct, then serving stops.
    *lock(&a.hooks.hold_after) = Some(8);
    let id = a
        .engine()
        .send(b.device, files.clone(), None)
        .await
        .expect("send");
    b.until(id, |e| {
        matches!(e, TransferEvent::FileDone { file_index: 0, .. })
    })
    .await;
    a.until(id, |e| {
        matches!(e, TransferEvent::FileDone { file_index: 0, .. })
    })
    .await;
    b.quiet(Duration::from_millis(200)).await;
    // The receiver goes offline (killed); the sender notices.
    b.kill().await;
    b.vanish_killed(&a);
    *lock(&a.hooks.hold_after) = None;
    a.hooks.gate.add_permits(1000);
    let sent = a.until_state(id, is_held).await;
    never_failed(&sent);
    // Two holds: the first file was delivered and is not on the server.
    let holds = cloud.holds();
    assert_eq!(holds.len(), 2, "{:?}", cloud.states());
    let mut sizes: Vec<u64> = holds.iter().map(|(_, r)| r.size).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, vec![5 * LEAF + 1, SEGMENT + 3 * LEAF]);
    assert!(lock(&a.counts.uploaded).iter().all(|(file, _)| *file != 0));
    // The receiver comes back while its sender is unreachable for it.
    b.start().await;
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved, "{received:#?}");
    for f in &files {
        let name = f.file_name().expect("name").to_string_lossy().into_owned();
        assert_eq!(
            file_hash(&b.save.path().join(&name)),
            file_hash(f),
            "{name}"
        );
    }
    assert_eq!(b.saved_names().len(), 3);
    // Nothing of the first file came from the hold store, and what the receiver had
    // verified of the second before going offline was not fetched again.
    let got = lock(&b.counts.downloaded).clone();
    assert!(got.iter().all(|(file, _)| *file != 0));
    assert!(no_duplicates(&got));
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered);
    assert!(cloud.stored_bytes().is_empty());
    a.store_drains().await;
    b.store_drains().await;
}

/// A server that presents a delivered hold again (its copy was never deleted) does
/// not make the receiver download or save anything twice, also after a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replayed_hold_of_a_delivered_send_is_ignored() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let (id, _) = hold_one(&mut a, &b, &src, SEGMENT + 9, "replay").await;
    let (hold_id, kept) = cloud.holds().remove(0);
    b.start().await;
    let (state, _) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved);
    let (state, _) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered);
    b.store_drains().await;
    let gets = cloud.with(|s| s.gets.len());
    for restart in [false, true] {
        if restart {
            b.kill().await;
        }
        // The same hold, ready again, with everything it had.
        cloud.with(|s| s.holds.insert(hold_id, kept.clone()));
        if restart {
            b.start().await;
        } else {
            cloud.notify(
                &b.device,
                ServerEvent::HoldReady {
                    hold: kept.status(hold_id),
                },
            );
        }
        let seen = b.quiet(Duration::from_millis(500)).await;
        assert!(seen.is_empty(), "{seen:#?}");
        assert_eq!(b.saved_names(), vec!["f.bin".to_string()]);
        assert_eq!(
            cloud.with(|s| s.gets.len()),
            gets,
            "segments were fetched again"
        );
        if restart {
            // Known from the durable list of ended transfers: it says "delivered" once
            // more, so an honest server would drop the copy.
            cloud
                .until("the replayed hold is confirmed", |s| {
                    s.holds[&hold_id].state == HoldState::Delivered
                })
                .await;
        }
    }
}

/// A delivery that happened while the sender was not running is learned when it
/// starts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_learns_of_a_delivery_at_restart() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let (id, file) = hold_one(&mut a, &b, &src, SEGMENT + 9, "late").await;
    a.kill().await;
    b.start().await;
    let (state, _) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved);
    assert_eq!(file_hash(&b.save.path().join("f.bin")), file_hash(&file));
    b.store_drains().await;
    a.start().await;
    // Announced again as held, then found delivered.
    let seen = a.until_state(id, TransferState::is_terminal).await;
    assert!(
        matches!(
            seen.last(),
            Some(TransferEvent::State {
                state: TransferState::Delivered,
                ..
            })
        ),
        "{seen:#?}"
    );
    a.store_drains().await;
}

/// Security review M1: the server says a held file was delivered, but the receiver
/// never fetched it and no valid receipt comes with the claim (a forged one in the
/// event, none in the status). The sender does not show Delivered, keeps the send
/// across a restart, does not upload the file again, and delivers it direct when the
/// receiver appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delivery_without_the_receivers_receipt_is_not_believed() {
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    let src = TempDir::new("src");
    let (id, file) = hold_one(&mut a, &b, &src, SEGMENT + 5, "lie").await;
    let (hold_id, sender) = cloud.with(|s| {
        let (hold_id, row) = s.holds.iter_mut().next().expect("one hold");
        row.state = HoldState::Delivered;
        row.header = None;
        row.segments.clear();
        row.receipt = None;
        (*hold_id, row.sender)
    });
    let is_delivered = |e: &TransferEvent| {
        matches!(
            e,
            TransferEvent::State {
                state: TransferState::Delivered,
                ..
            }
        )
    };
    cloud.notify(
        &sender,
        ServerEvent::HoldDelivered {
            hold_id,
            receipt: Some(ByteBuf(vec![0xa1; 200])),
        },
    );
    let seen = a
        .until_state(id, |s| *s == TransferState::Paused(PauseReason::Offline))
        .await;
    assert!(!seen.iter().any(is_delivered), "{seen:#?}");
    // The sender's list after a reconnect says the same, without a receipt.
    cloud.set_down(true);
    cloud.set_down(false);
    let later = a.quiet(Duration::from_millis(600)).await;
    assert!(!later.iter().any(is_delivered), "{later:#?}");
    // Kept across a restart, and never uploaded again.
    a.kill().await;
    assert_eq!(a.stored().len(), 1);
    a.start().await;
    let later = a.quiet(Duration::from_millis(600)).await;
    assert!(!later.iter().any(is_delivered), "{later:#?}");
    assert_eq!(cloud.with(|s| s.holds.len()), 1, "uploaded again");
    assert_eq!(a.stored().len(), 1);
    // The receiver appears: the file goes direct and only then is it delivered.
    b.start().await;
    a.appear(&b);
    b.appear(&a);
    let (state, received) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved, "{received:#?}");
    let (state, sent) = a.until_terminal(id).await;
    assert_eq!(state, TransferState::Delivered, "{sent:#?}");
    assert_eq!(file_hash(&b.save.path().join("f.bin")), file_hash(&file));
    assert!(lock(&b.counts.downloaded).is_empty());
    a.store_drains().await;
    b.store_drains().await;
}

/// A receiver that deferred the offer (its policy) does not download from the hold
/// store until the person accepts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deferred_offers_wait_for_the_person() {
    #[derive(Debug)]
    struct DeferAll;
    impl AcceptPolicy for DeferAll {
        fn decide(&self, _peer: &DeviceKey, _offer: &synk_proto::peer::Offer) -> AcceptDecision {
            AcceptDecision::Defer(synk_proto::peer::DeferReason::WaitingForWifi)
        }
    }
    let cloud = Cloud::new();
    let (mut a, mut b) = devices(&cloud);
    b.policy = Some(Arc::new(DeferAll));
    let src = TempDir::new("src");
    let (id, file) = hold_one(&mut a, &b, &src, SEGMENT + 9, "defer").await;
    b.start().await;
    let rid = b.incoming().await;
    assert_eq!(rid, id);
    b.until_state(id, |s| {
        matches!(s, TransferState::Paused(PauseReason::Deferred(_)))
    })
    .await;
    assert!(b.quiet(Duration::from_millis(300)).await.is_empty());
    assert_eq!(cloud.with(|s| s.gets.len()), 0);
    b.engine().accept(id).expect("accept");
    let (state, _) = b.until_terminal(id).await;
    assert_eq!(state, TransferState::Saved);
    assert_eq!(file_hash(&b.save.path().join("f.bin")), file_hash(&file));
}

/// Without a known presence (no server link yet) the upload starts after the grace
/// time; and a send paused by the person is not uploaded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_starts_after_the_grace_time_when_presence_is_unknown() {
    let cloud = Cloud::new();
    let (mut a, b) = devices(&cloud);
    a.grace = Duration::from_millis(600);
    let src = TempDir::new("src");
    let file = write_file(src.path(), "f.bin", LEAF, "grace");
    a.start().await;
    // The receiver looks online to the server, but cannot be reached.
    cloud.with(|s| s.online.insert(b.device));
    let started = std::time::Instant::now();
    let id = a
        .engine()
        .send(b.device, vec![file.clone()], None)
        .await
        .expect("send");
    let sent = a.until_state(id, is_held).await;
    assert!(started.elapsed() >= Duration::from_millis(550), "{sent:#?}");
    assert!(
        sent.iter().any(|e| matches!(
            e,
            TransferEvent::State {
                state: TransferState::Paused(PauseReason::Offline),
                ..
            }
        )),
        "{sent:#?}"
    );
    // Paused by the person: nothing is uploaded, however long the receiver is away.
    let other = write_file(src.path(), "g.bin", LEAF, "grace-2");
    let id2 = a
        .engine()
        .send(b.device, vec![other], None)
        .await
        .expect("send");
    a.until_state(id2, |s| *s == TransferState::Paused(PauseReason::Offline))
        .await;
    a.engine().pause(id2).expect("pause");
    a.until_state(id2, |s| *s == TransferState::Paused(PauseReason::User))
        .await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(cloud.holds().len(), 1);
    a.engine().resume(id2).expect("resume");
    a.until_state(id2, is_held).await;
    assert_eq!(cloud.holds().len(), 2);
}

/// Starting never depends on the relay: with the relay unreachable the engine starts
/// and reports that it is still connecting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn engine_starts_without_its_relay() {
    let signer = SoftwareDeviceSigner::generate().expect("signer");
    let id = LocalIdentity::certify(
        &signer,
        TransportSecret::generate().expect("transport"),
        &HoldSecret::generate().expect("hold"),
        1,
        1_763_000_000,
    )
    .expect("certify");
    let save = TempDir::new("start");
    let mut cfg = EngineConfig::new(
        id,
        Arc::new(MemoryDirectory::new()),
        save.path().to_path_buf(),
    );
    // Nothing listens there.
    cfg.relay_url = Some("http://127.0.0.1:9".into());
    cfg.relay_wait = Duration::from_millis(400);
    let started = std::time::Instant::now();
    let (engine, _events) = Engine::start(cfg).await.expect("starts without the relay");
    assert!(started.elapsed() < Duration::from_secs(5));
    let status = engine.control().net_status().expect("status");
    assert_ne!(status.relay, crate::net::RelayState::Connected);
    assert_ne!(status.relay, crate::net::RelayState::Disabled);
    engine.shutdown().await;
    let _ = signer.device_key();
}
