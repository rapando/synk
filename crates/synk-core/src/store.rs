//! Where transfer state is recorded (`docs/PROTOCOL.md` §6).
//!
//! Two implementations of [`TransferStore`]:
//!
//! - [`FileStore`]: one directory per transfer, every file written with temp file +
//!   fsync + rename + directory fsync. This is what survives a kill or a reboot.
//! - [`MemoryStore`]: for tests and one-shot runs; nothing survives a restart.
//!
//! What is stored, per transfer:
//!
//! | Side | Immutable | Mutable |
//! |---|---|---|
//! | Sender | [`OutgoingRecord`] (`offer.cbor` + `source.cbor`), manifests (`m<i>.cvs`), sealed held headers (`h<i>.sealed`) | [`OutgoingState`] (`state.cbor`, with each file's [`HoldUpload`]) |
//! | Receiver | [`IncomingRecord`] (`offer.cbor`, rewritten once when names are reserved), manifests | [`IncomingState`] (`state.cbor`) |
//!
//! The engine keeps the order that makes the state trustworthy: a receiver's
//! `state.cbor` never claims a leaf whose bytes were not `fdatasync`ed first, and a leaf
//! is requested only after the window containing it was persisted in `reserved`.
//!
//! Records are CBOR maps. Adding a field needs `#[serde(default)]`; unknown fields are
//! ignored on load, so the state is extended without a migration (as the held route did).
//!
//! Beside the transfers, two small files serve the held route (PROTOCOL §6 "Held
//! route"): the holds this device must still delete on the server, and the incoming
//! transfers that ended (replay check).

mod file;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use synk_proto::chunking::{CV_LEN, IndexSet};
use synk_proto::identity::{DeviceKey, HoldKey};
use synk_proto::ids::{AlbumId, HoldId, TransferId};
use synk_proto::peer::{CancelReason, DeferReason, ErrorCode, Note, Offer};

pub use file::{FaultHook, FileStore, WriteStep, tmp_path};

/// Store failure.
#[derive(Debug, thiserror::Error)]
#[error("transfer store: {message}")]
pub struct StoreError {
    /// What failed (paths, never contents).
    pub message: String,
    /// The device is out of space (the transfer pauses with `storage_full`).
    pub storage_full: bool,
}

impl StoreError {
    /// A failure that is not "out of space".
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            storage_full: false,
        }
    }

    pub(crate) fn io(what: &str, e: &io::Error) -> Self {
        Self {
            message: format!("{what}: {e}"),
            storage_full: e.kind() == io::ErrorKind::StorageFull,
        }
    }
}

/// Paths are stored as raw bytes, so names that are not UTF-8 survive.
pub(crate) mod path_bytes {
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use synk_proto::ByteBuf;

    pub fn serialize<S: Serializer>(path: &Path, s: S) -> Result<S::Ok, S::Error> {
        ByteBuf(path.as_os_str().as_bytes().to_vec()).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<PathBuf, D::Error> {
        Ok(PathBuf::from(OsString::from_vec(
            ByteBuf::deserialize(d)?.0,
        )))
    }

    pub mod opt {
        use super::*;

        #[derive(Serialize, Deserialize)]
        struct Wrapped(#[serde(with = "super")] PathBuf);

        pub fn serialize<S: Serializer>(path: &Option<PathBuf>, s: S) -> Result<S::Ok, S::Error> {
            path.clone().map(Wrapped).serialize(s)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<PathBuf>, D::Error> {
            Ok(Option::<Wrapped>::deserialize(d)?.map(|w| w.0))
        }
    }
}

/// How the sender finds a source file again after a restart. Today only `path` is
/// written. The platform layers add what they need to re-open a file after a reboot
/// (PROTOCOL R4): a macOS security-scoped bookmark, an Android persisted content URI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRef {
    /// File-system path.
    #[serde(default, with = "path_bytes::opt")]
    pub path: Option<PathBuf>,
    /// macOS security-scoped bookmark data (task 17).
    #[serde(default)]
    pub bookmark: Option<synk_proto::ByteBuf>,
    /// Android persisted content URI (task 17).
    #[serde(default)]
    pub content_uri: Option<String>,
    /// The name the sender chose for the receiver to see; `None` is the file's own
    /// name. The file on disk is never renamed.
    #[serde(default)]
    pub name: Option<String>,
}

/// One source file as it was when it was hashed for the offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFile {
    /// Where the file is.
    pub reference: SourceRef,
    /// Size at offer time.
    pub size: u64,
    /// Modification time at offer time: seconds and nanoseconds since the Unix epoch.
    #[serde(default)]
    pub mtime: Option<(i64, u32)>,
}

/// Sender record: the offer and where each file is read from. Written once, before the
/// `Offer` is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingRecord {
    /// The offer as sent.
    pub offer: Offer,
    /// Receiver device key.
    pub peer: DeviceKey,
    /// One entry per file of the offer (`source.cbor`).
    pub sources: Vec<SourceFile>,
}

/// A send that was asked for and is still being hashed (`intent.cbor`, PROTOCOL §6
/// "Sender"): enough to start it again after a kill. Written before hashing starts;
/// replaced by the [`OutgoingRecord`] once the offer exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendIntent {
    /// Receiver device key.
    pub peer: DeviceKey,
    /// One entry per file, in the order of the send.
    pub sources: Vec<SourceRef>,
    /// The note, if any.
    #[serde(default)]
    pub note: Option<Note>,
    /// The album the send is filed in, if any.
    #[serde(default)]
    pub album: Option<AlbumId>,
}

/// Sender-side lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutgoingStatus {
    /// Offered, no answer yet.
    Offered,
    /// Accepted by the receiver.
    Accepted,
    /// Accepted but deferred by the receiver.
    Deferred,
    /// Every file delivered (or failed); kept only until the directory is removed.
    Delivered,
}

/// A cancellation this side started and the peer has not acknowledged yet: the
/// tombstone of PROTOCOL §4.4. The `Cancel` is sent again after every reconnect until
/// `CancelAck` arrives; then the transfer's directory is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelRecord {
    /// Why.
    pub reason: CancelReason,
    /// Detail when the reason is `Failed`.
    #[serde(default)]
    pub code: Option<ErrorCode>,
}

/// Sender state of one file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingFileState {
    /// The receiver reported it verified and saved.
    #[serde(default)]
    pub delivered: bool,
    /// The file can no longer be sent (changed or gone).
    #[serde(default)]
    pub failed: Option<ErrorCode>,
    /// Leaves the receiver last reported as durably verified.
    #[serde(default)]
    pub verified: IndexSet,
    /// The file's hold on the server, while there is one (PROTOCOL §7).
    #[serde(default)]
    pub hold: Option<HoldUpload>,
    /// The server reported a hold of this file delivered without a valid receipt from
    /// the receiver (security review M1): not counted as delivered, and never uploaded
    /// to the hold store again; the send waits for the receiver's own `Delivered`.
    #[serde(default)]
    pub unconfirmed: bool,
}

/// Sender state of one file's hold (PROTOCOL §6 "Sender", §7.3). Everything needed to
/// continue the upload after a kill; nothing in it is usable without this device's
/// transport secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldUpload {
    /// The hold. Recorded as soon as the server created it, before anything else.
    pub hold_id: HoldId,
    /// Length of the stored header object, as stated when the hold was created.
    pub header_len: u32,
    /// HPKE encapsulated key; empty until the header was sealed.
    #[serde(default)]
    pub enc: synk_proto::ByteBuf,
    /// The content key, wrapped under a key derived from the transport secret; empty
    /// until the header was sealed, and emptied again when the upload completed (the
    /// key is not needed after that).
    #[serde(default)]
    pub wrapped_key: synk_proto::ByteBuf,
    /// BLAKE3 of the sealed header stored beside the state (`h<i>.sealed`).
    #[serde(default)]
    pub sealed_digest: Option<synk_proto::Hash>,
    /// The receiver's hold key the header was sealed to.
    #[serde(default)]
    pub hold_key: Option<HoldKey>,
    /// The server confirmed the header object.
    #[serde(default)]
    pub header_uploaded: bool,
    /// Segments the server confirmed.
    #[serde(default)]
    pub uploaded: IndexSet,
    /// Unix seconds the hold expires; set when the upload completed.
    #[serde(default)]
    pub expires_at: Option<i64>,
}

impl HoldUpload {
    /// A hold the server just created.
    pub fn new(hold_id: HoldId, header_len: u32) -> Self {
        Self {
            hold_id,
            header_len,
            enc: synk_proto::ByteBuf::default(),
            wrapped_key: synk_proto::ByteBuf::default(),
            sealed_digest: None,
            hold_key: None,
            header_uploaded: false,
            uploaded: IndexSet::new(),
            expires_at: None,
        }
    }

    /// The upload completed: the file waits on the server until `expires_at`.
    pub fn ready(&self) -> bool {
        self.expires_at.is_some()
    }
}

/// Sender `state.cbor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingState {
    /// Lifecycle.
    pub status: OutgoingStatus,
    /// Why the receiver deferred, while `status` is `Deferred`.
    #[serde(default)]
    pub deferred: Option<DeferReason>,
    /// Per file, in offer order.
    pub files: Vec<OutgoingFileState>,
    /// Paused by the person using this device.
    #[serde(default)]
    pub paused: bool,
    /// Tombstone: cancelled here, `CancelAck` outstanding.
    #[serde(default)]
    pub cancel: Option<CancelRecord>,
}

impl OutgoingState {
    /// The state of a transfer just offered.
    pub fn new(files: usize) -> Self {
        Self {
            status: OutgoingStatus::Offered,
            deferred: None,
            files: vec![OutgoingFileState::default(); files],
            paused: false,
            cancel: None,
        }
    }
}

/// Receiver record: the offer and where each file goes. Written when the offer is
/// accepted or deferred, and once more (with `names`) before `Accept` is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingRecord {
    /// The offer as received.
    pub offer: Offer,
    /// Sender device key.
    pub peer: DeviceKey,
    /// Save directory.
    #[serde(with = "path_bytes")]
    pub save_dir: PathBuf,
    /// Sanitised, collision-free name per file; empty until the offer is accepted. Each
    /// name owns `<name>.synkpart` in `save_dir` until the file is saved or removed.
    #[serde(default)]
    pub names: Vec<String>,
    /// Why the start was deferred, while it is.
    #[serde(default)]
    pub deferred: Option<DeferReason>,
}

impl IncomingRecord {
    /// Accepted (names reserved), as opposed to deferred.
    pub fn accepted(&self) -> bool {
        !self.names.is_empty()
    }
}

/// Receiver state of one file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingFileState {
    /// Leaves verified and `fdatasync`ed in the partial file.
    #[serde(default)]
    pub verified: IndexSet,
    /// Leaves that may have been requested. Only these are ever read back from the
    /// partial file after a restart (and only trusted once they verify).
    #[serde(default)]
    pub reserved: IndexSet,
    /// The final name the verified partial file is being moved to. Written before the
    /// move so a kill between the move and the next state write is recognised.
    #[serde(default)]
    pub saving_as: Option<String>,
    /// The final name the file was saved under.
    #[serde(default)]
    pub saved: Option<String>,
    /// The sender can no longer provide this file.
    #[serde(default)]
    pub failed: Option<ErrorCode>,
    /// A hold of this file seen on the server. Its delivery is confirmed there
    /// (`POST delivered`) once the file is saved, by whatever route it came.
    #[serde(default)]
    pub hold: Option<HoldId>,
    /// The server answered the confirmation for `hold` (or can never accept it).
    #[serde(default)]
    pub hold_confirmed: bool,
}

/// Receiver `state.cbor`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingState {
    /// Per file, in offer order.
    #[serde(default)]
    pub files: Vec<IncomingFileState>,
    /// Paused by the person using this device.
    #[serde(default)]
    pub paused: bool,
    /// Tombstone: cancelled here, `CancelAck` outstanding.
    #[serde(default)]
    pub cancel: Option<CancelRecord>,
    /// When every file was saved or failed (Unix seconds): the start of the wait for
    /// the sender's `DeliveredAck`, which is bounded (PROTOCOL §6 "Receiver").
    #[serde(default)]
    pub settled_at: Option<i64>,
}

impl IncomingState {
    /// Empty state for `files` files.
    pub fn new(files: usize) -> Self {
        Self {
            files: vec![IncomingFileState::default(); files],
            paused: false,
            cancel: None,
            settled_at: None,
        }
    }
}

/// A transfer found in the store at start-up. `state` is `None` when `state.cbor` was
/// never written, is missing, or cannot be decoded: nothing is trusted then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredTransfer {
    /// One of this device's sends.
    Outgoing {
        /// The send.
        id: TransferId,
        /// Offer and sources.
        record: OutgoingRecord,
        /// Last state written.
        state: Option<OutgoingState>,
    },
    /// A send from a contact.
    Incoming {
        /// The send.
        id: TransferId,
        /// Offer and destination.
        record: IncomingRecord,
        /// Last state written.
        state: Option<IncomingState>,
    },
    /// One of this device's sends that was still being hashed (no offer yet): it is
    /// hashed again and offered.
    Preparing {
        /// The send.
        id: TransferId,
        /// Receiver, sources, and note.
        intent: SendIntent,
    },
}

impl StoredTransfer {
    /// The send.
    pub fn id(&self) -> TransferId {
        match self {
            StoredTransfer::Outgoing { id, .. }
            | StoredTransfer::Incoming { id, .. }
            | StoredTransfer::Preparing { id, .. } => *id,
        }
    }
}

/// Random access to a stored manifest (the leaf CVs of one file), so a 5 GB file's
/// manifest is looked up 32 bytes at a time instead of being held in memory.
pub trait ManifestRead: Send + Sync + fmt::Debug {
    /// Reads the CVs of leaves `start..end` into `buf` (resized to `32 × count`).
    fn read(&self, start: u64, end: u64, buf: &mut Vec<u8>) -> io::Result<()>;

    /// The CV of one leaf.
    fn cv(&self, index: u64) -> io::Result<[u8; CV_LEN as usize]> {
        let mut buf = Vec::with_capacity(CV_LEN as usize);
        self.read(index, index + 1, &mut buf)?;
        buf.as_slice()
            .try_into()
            .map_err(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "short manifest"))
    }
}

/// Transfer state storage. Calls block (file-backed stores fsync); the engine runs them
/// on the blocking pool. Each transfer is written by one task at a time.
pub trait TransferStore: Send + Sync + fmt::Debug {
    /// Writes a send's intent before it is hashed: from here on the send survives a
    /// kill ([`StoredTransfer::Preparing`]).
    fn save_send_intent(&self, id: TransferId, intent: &SendIntent) -> Result<(), StoreError>;
    /// Writes a sender record. The record is the commit point of the offer and
    /// replaces the send's intent, if any.
    fn save_outgoing(&self, id: TransferId, record: &OutgoingRecord) -> Result<(), StoreError>;
    /// Writes (replaces) a sender state.
    fn save_outgoing_state(&self, id: TransferId, state: &OutgoingState) -> Result<(), StoreError>;
    /// Writes (replaces) a receiver record.
    fn save_incoming(&self, id: TransferId, record: &IncomingRecord) -> Result<(), StoreError>;
    /// Writes (replaces) a receiver state.
    fn save_incoming_state(&self, id: TransferId, state: &IncomingState) -> Result<(), StoreError>;
    /// Writes the manifest (leaf CVs) of file `file_index`. Receivers call this only
    /// with a manifest already verified against the file's root.
    fn save_manifest(&self, id: TransferId, file_index: u32, cvs: &[u8]) -> Result<(), StoreError>;
    /// Opens a stored manifest; `None` if there is none.
    fn manifest(
        &self,
        id: TransferId,
        file_index: u32,
    ) -> Result<Option<Arc<dyn ManifestRead>>, StoreError>;
    /// Removes everything recorded for the transfer.
    fn remove(&self, id: TransferId) -> Result<(), StoreError>;
    /// Every transfer in the store. Leftovers of interrupted writes are cleaned up.
    fn load(&self) -> Result<Vec<StoredTransfer>, StoreError>;
    /// Highest certificate generation seen for a pinned device key (rollback check,
    /// PROTOCOL §4.2 step 3).
    fn peer_generation(&self, device: &DeviceKey) -> Result<Option<u32>, StoreError>;
    /// Records a newer certificate generation for a pinned device key. Safe to call from
    /// two tasks at once (two connections to the same device were established at the
    /// same time), and never lowers what is stored.
    fn save_peer_generation(&self, device: &DeviceKey, generation: u32) -> Result<(), StoreError>;
    /// Writes the sealed held header of file `file_index` (sender; ciphertext only).
    /// Written before the state that refers to it.
    fn save_hold_sealed(
        &self,
        id: TransferId,
        file_index: u32,
        sealed: &[u8],
    ) -> Result<(), StoreError>;
    /// Reads a stored sealed header; `None` if there is none.
    fn hold_sealed(&self, id: TransferId, file_index: u32) -> Result<Option<Vec<u8>>, StoreError>;
    /// Replaces the list of holds this device must still delete on the server (sender:
    /// cancelled, delivered direct, or abandoned). Survives the transfers they were for.
    fn save_hold_deletes(&self, holds: &[HoldId]) -> Result<(), StoreError>;
    /// The holds still to delete.
    fn hold_deletes(&self) -> Result<Vec<HoldId>, StoreError>;
    /// Records that an incoming transfer ended (`saved`: every file was saved). Kept
    /// after the transfer is forgotten, so a held copy presented again later is
    /// recognised (PROTOCOL §7.1 "Replay").
    fn note_ended(&self, id: TransferId, saved: bool) -> Result<(), StoreError>;
    /// Every incoming transfer recorded with [`TransferStore::note_ended`].
    fn ended(&self) -> Result<Vec<(TransferId, bool)>, StoreError>;
}

#[derive(Debug, Default)]
struct MemoryState {
    intents: HashMap<TransferId, SendIntent>,
    outgoing: HashMap<TransferId, (OutgoingRecord, Option<OutgoingState>)>,
    incoming: HashMap<TransferId, (IncomingRecord, Option<IncomingState>)>,
    manifests: HashMap<(TransferId, u32), Arc<Vec<u8>>>,
    generations: HashMap<DeviceKey, u32>,
    sealed: HashMap<(TransferId, u32), Vec<u8>>,
    hold_deletes: Vec<HoldId>,
    ended: Vec<(TransferId, bool)>,
}

/// In-memory [`TransferStore`] (lost on exit).
#[derive(Debug, Default)]
pub struct MemoryStore {
    state: Mutex<MemoryState>,
}

impl MemoryStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Transfers with any recorded state.
    pub fn transfer_ids(&self) -> Vec<TransferId> {
        let s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ids: Vec<TransferId> = s
            .outgoing
            .keys()
            .chain(s.incoming.keys())
            .chain(s.intents.keys())
            .chain(s.manifests.keys().map(|(id, _)| id))
            .copied()
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    fn with<T>(&self, f: impl FnOnce(&mut MemoryState) -> T) -> T {
        f(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[derive(Debug)]
struct MemoryManifest(Arc<Vec<u8>>);

impl ManifestRead for MemoryManifest {
    fn read(&self, start: u64, end: u64, buf: &mut Vec<u8>) -> io::Result<()> {
        let range = (start * CV_LEN) as usize..(end * CV_LEN) as usize;
        let cvs = self
            .0
            .get(range)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "short manifest"))?;
        buf.clear();
        buf.extend_from_slice(cvs);
        Ok(())
    }
}

impl TransferStore for MemoryStore {
    fn save_send_intent(&self, id: TransferId, intent: &SendIntent) -> Result<(), StoreError> {
        self.with(|s| s.intents.insert(id, intent.clone()));
        Ok(())
    }

    fn save_outgoing(&self, id: TransferId, record: &OutgoingRecord) -> Result<(), StoreError> {
        self.with(|s| {
            s.intents.remove(&id);
            let state = s.outgoing.remove(&id).and_then(|(_, state)| state);
            s.outgoing.insert(id, (record.clone(), state));
        });
        Ok(())
    }

    fn save_outgoing_state(&self, id: TransferId, state: &OutgoingState) -> Result<(), StoreError> {
        self.with(|s| match s.outgoing.get_mut(&id) {
            Some(entry) => {
                entry.1 = Some(state.clone());
                Ok(())
            }
            None => Err(StoreError::new("state for an unknown outgoing transfer")),
        })
    }

    fn save_incoming(&self, id: TransferId, record: &IncomingRecord) -> Result<(), StoreError> {
        self.with(|s| {
            let state = s.incoming.remove(&id).and_then(|(_, state)| state);
            s.incoming.insert(id, (record.clone(), state));
        });
        Ok(())
    }

    fn save_incoming_state(&self, id: TransferId, state: &IncomingState) -> Result<(), StoreError> {
        self.with(|s| match s.incoming.get_mut(&id) {
            Some(entry) => {
                entry.1 = Some(state.clone());
                Ok(())
            }
            None => Err(StoreError::new("state for an unknown incoming transfer")),
        })
    }

    fn save_manifest(&self, id: TransferId, file_index: u32, cvs: &[u8]) -> Result<(), StoreError> {
        self.with(|s| s.manifests.insert((id, file_index), Arc::new(cvs.to_vec())));
        Ok(())
    }

    fn manifest(
        &self,
        id: TransferId,
        file_index: u32,
    ) -> Result<Option<Arc<dyn ManifestRead>>, StoreError> {
        Ok(self.with(|s| {
            s.manifests
                .get(&(id, file_index))
                .map(|m| Arc::new(MemoryManifest(m.clone())) as Arc<dyn ManifestRead>)
        }))
    }

    fn remove(&self, id: TransferId) -> Result<(), StoreError> {
        self.with(|s| {
            s.intents.remove(&id);
            s.outgoing.remove(&id);
            s.incoming.remove(&id);
            s.manifests.retain(|(t, _), _| *t != id);
            s.sealed.retain(|(t, _), _| *t != id);
        });
        Ok(())
    }

    fn load(&self) -> Result<Vec<StoredTransfer>, StoreError> {
        Ok(self.with(|s| {
            let mut out: Vec<StoredTransfer> =
                s.outgoing
                    .iter()
                    .map(|(id, (record, state))| StoredTransfer::Outgoing {
                        id: *id,
                        record: record.clone(),
                        state: state.clone(),
                    })
                    .chain(s.incoming.iter().map(|(id, (record, state))| {
                        StoredTransfer::Incoming {
                            id: *id,
                            record: record.clone(),
                            state: state.clone(),
                        }
                    }))
                    .chain(
                        s.intents
                            .iter()
                            .filter(|(id, _)| !s.outgoing.contains_key(id))
                            .map(|(id, intent)| StoredTransfer::Preparing {
                                id: *id,
                                intent: intent.clone(),
                            }),
                    )
                    .collect();
            out.sort_by_key(StoredTransfer::id);
            out
        }))
    }

    fn peer_generation(&self, device: &DeviceKey) -> Result<Option<u32>, StoreError> {
        Ok(self.with(|s| s.generations.get(device).copied()))
    }

    fn save_peer_generation(&self, device: &DeviceKey, generation: u32) -> Result<(), StoreError> {
        self.with(|s| {
            let g = s.generations.entry(*device).or_insert(generation);
            *g = (*g).max(generation);
        });
        Ok(())
    }

    fn save_hold_sealed(
        &self,
        id: TransferId,
        file_index: u32,
        sealed: &[u8],
    ) -> Result<(), StoreError> {
        self.with(|s| s.sealed.insert((id, file_index), sealed.to_vec()));
        Ok(())
    }

    fn hold_sealed(&self, id: TransferId, file_index: u32) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.with(|s| s.sealed.get(&(id, file_index)).cloned()))
    }

    fn save_hold_deletes(&self, holds: &[HoldId]) -> Result<(), StoreError> {
        self.with(|s| s.hold_deletes = holds.to_vec());
        Ok(())
    }

    fn hold_deletes(&self) -> Result<Vec<HoldId>, StoreError> {
        Ok(self.with(|s| s.hold_deletes.clone()))
    }

    fn note_ended(&self, id: TransferId, saved: bool) -> Result<(), StoreError> {
        self.with(|s| s.ended.push((id, saved)));
        Ok(())
    }

    fn ended(&self) -> Result<Vec<(TransferId, bool)>, StoreError> {
        Ok(self.with(|s| s.ended.clone()))
    }
}
