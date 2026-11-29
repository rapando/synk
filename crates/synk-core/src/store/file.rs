//! File-backed [`TransferStore`] (`docs/PROTOCOL.md` §6).
//!
//! ```text
//! <root>/transfers/<transfer id, hex>/offer.cbor    commit point: no offer.cbor = no transfer
//!                                    /intent.cbor   sender only, while hashing (no offer.cbor yet)
//!                                    /source.cbor   sender only, written before offer.cbor
//!                                    /m<i>.cvs      manifest of file i (raw leaf CVs)
//!                                    /state.cbor    replaced at every checkpoint
//!                                    /h<i>.sealed   sender: sealed held header of file i
//! <root>/peers/<hash of device key, hex>.cbor       highest certificate generation seen
//! <root>/holds/deletes.cbor                         holds still to delete on the server
//! <root>/holds/ended.log                            incoming transfers that ended (17 bytes each)
//! ```
//!
//! Every file is written by [`FileStore::atomic_write`]: write `<file>.tmp`, fsync it,
//! rename it over `<file>`, fsync the directory. A reader therefore sees the old file or
//! the new one, never a mixture, whenever the process or the machine stops. Removal
//! deletes `intent.cbor` and then `offer.cbor` first, so a half-removed directory is
//! recognised as garbage. A send that is still being hashed exists through its
//! `intent.cbor` alone; writing `offer.cbor` deletes the intent (a directory found with
//! both is an offered send whose intent was not deleted yet).

use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use synk_proto::chunking::CV_LEN;
use synk_proto::codec::{from_cbor, to_cbor};
use synk_proto::identity::DeviceKey;
use synk_proto::ids::{HoldId, TransferId};
use synk_proto::peer::{DeferReason, Offer};

use super::{
    IncomingRecord, IncomingState, ManifestRead, OutgoingRecord, OutgoingState, SendIntent,
    SourceFile, StoreError, StoredTransfer, TransferStore, path_bytes,
};

const OFFER_FILE: &str = "offer.cbor";
const INTENT_FILE: &str = "intent.cbor";
const SOURCE_FILE: &str = "source.cbor";
const STATE_FILE: &str = "state.cbor";
const TMP_SUFFIX: &str = ".tmp";
const FORMAT_VERSION: u16 = 1;
/// Open manifest files kept for look-ups (a send may have thousands of files).
const MANIFEST_HANDLES: usize = 32;

/// The steps of one atomic write, in order. A fault hook is called after each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteStep {
    /// `<file>.tmp` holds the new content, not yet fsynced.
    TempWritten,
    /// `<file>.tmp` is fsynced.
    TempSynced,
    /// `<file>.tmp` was renamed over `<file>`; the directory is not fsynced yet.
    Renamed,
    /// The directory is fsynced: the write is durable.
    DirSynced,
}

impl WriteStep {
    /// All steps, in order.
    pub const ALL: [WriteStep; 4] = [
        WriteStep::TempWritten,
        WriteStep::TempSynced,
        WriteStep::Renamed,
        WriteStep::DirSynced,
    ];
}

/// Fault injection for tests: called with the target path after each step of an atomic
/// write. Returning an error stops the write exactly there (as a kill would); a hook
/// may also abort the process.
pub type FaultHook = Arc<dyn Fn(&Path, WriteStep) -> io::Result<()> + Send + Sync>;

/// The temporary file an atomic write of `path` goes through.
pub fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(TMP_SUFFIX);
    path.with_file_name(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    Sender,
    Receiver,
}

/// `offer.cbor` on either side.
#[derive(Serialize, Deserialize)]
struct OfferDoc {
    version: u16,
    role: Role,
    offer: Offer,
    peer: DeviceKey,
    #[serde(default, with = "path_bytes::opt")]
    save_dir: Option<PathBuf>,
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    deferred: Option<DeferReason>,
}

/// `intent.cbor`.
#[derive(Serialize, Deserialize)]
struct IntentDoc {
    version: u16,
    intent: SendIntent,
}

/// `source.cbor`.
#[derive(Serialize, Deserialize)]
struct SourceDoc {
    version: u16,
    files: Vec<SourceFile>,
}

/// `peers/<hash>.cbor`.
#[derive(Serialize, Deserialize)]
struct PeerDoc {
    device_key: DeviceKey,
    generation: u32,
}

/// `holds/deletes.cbor`.
#[derive(Serialize, Deserialize)]
struct HoldDeletesDoc {
    version: u16,
    holds: Vec<HoldId>,
}

/// Bytes of one `holds/ended.log` record: transfer id and a "saved" flag.
const ENDED_RECORD: usize = 17;

/// Recently used open manifest files, shared by the store and its manifests. Bounded,
/// so a send with thousands of multi-leaf files never holds thousands of descriptors.
#[derive(Default)]
struct HandleCache(Mutex<VecDeque<(PathBuf, Arc<File>)>>);

impl HandleCache {
    fn get(&self, path: &Path) -> io::Result<Arc<File>> {
        let mut handles = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pos) = handles.iter().position(|(p, _)| p == path)
            && let Some(entry) = handles.remove(pos)
        {
            let file = entry.1.clone();
            handles.push_back(entry);
            return Ok(file);
        }
        let file = Arc::new(File::open(path)?);
        if handles.len() >= MANIFEST_HANDLES {
            handles.pop_front();
        }
        handles.push_back((path.to_path_buf(), file.clone()));
        Ok(file)
    }

    /// Closes the handles of `path` and of everything under it.
    fn forget(&self, path: &Path) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(p, _)| !p.starts_with(path));
    }
}

/// File-backed transfer store.
pub struct FileStore {
    root: PathBuf,
    fault: Option<FaultHook>,
    handles: Arc<HandleCache>,
    /// Serialises `peers/<key>.cbor` writes: the one file two tasks write at once (two
    /// connections to the same device, both sides having dialled; PROTOCOL §4.1 (c)).
    /// Every other file belongs to one transfer task or holds its own lock.
    peers: Mutex<()>,
}

impl fmt::Debug for FileStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FileStore({})", self.root.display())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn parse_id(name: &str) -> Option<TransferId> {
    if name.len() != 32 || !name.is_ascii() {
        return None;
    }
    let mut id = [0u8; 16];
    for (i, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&name[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(TransferId(id))
}

/// Makes the entries of `dir` (creations, renames, removals) durable.
fn sync_dir(dir: &Path) -> io::Result<()> {
    match File::open(dir)?.sync_all() {
        // Some file systems cannot fsync a directory; there is nothing more to do there.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn decode<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    // A file that does not decode is treated like a missing one: nothing in it is
    // trusted. Atomic writes never leave one behind; a damaged disk can.
    Ok(read_optional(path)?.and_then(|bytes| from_cbor(&bytes).ok()))
}

impl FileStore {
    /// Opens (creating if needed) the store under `root`.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let store = Self {
            root: root.into(),
            fault: None,
            handles: Arc::new(HandleCache::default()),
            peers: Mutex::new(()),
        };
        for dir in [store.transfers_dir(), store.peers_dir(), store.holds_dir()] {
            fs::create_dir_all(&dir)
                .and_then(|()| sync_dir(&dir))
                .map_err(|e| StoreError::io(&format!("creating {}", dir.display()), &e))?;
        }
        sync_dir(&store.root).map_err(|e| StoreError::io("syncing the state directory", &e))?;
        Ok(store)
    }

    /// Installs a fault hook (tests only).
    pub fn with_fault_hook(mut self, hook: FaultHook) -> Self {
        self.fault = Some(hook);
        self
    }

    /// The state directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory of one transfer.
    pub fn transfer_dir(&self, id: TransferId) -> PathBuf {
        self.transfers_dir().join(hex(id.as_bytes()))
    }

    /// Transfers that have a directory (whatever is in it).
    pub fn transfer_ids(&self) -> Vec<TransferId> {
        let mut ids: Vec<TransferId> = fs::read_dir(self.transfers_dir())
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .filter_map(|e| parse_id(&e.file_name().to_string_lossy()))
                    .collect()
            })
            .unwrap_or_default();
        ids.sort();
        ids
    }

    fn transfers_dir(&self) -> PathBuf {
        self.root.join("transfers")
    }

    fn peers_dir(&self) -> PathBuf {
        self.root.join("peers")
    }

    fn holds_dir(&self) -> PathBuf {
        self.root.join("holds")
    }

    fn sealed_path(&self, id: TransferId, file_index: u32) -> PathBuf {
        self.transfer_dir(id).join(format!("h{file_index}.sealed"))
    }

    fn peer_path(&self, device: &DeviceKey) -> PathBuf {
        let hash = blake3::hash(device.as_bytes());
        self.peers_dir()
            .join(format!("{}.cbor", hex(&hash.as_bytes()[..16])))
    }

    fn fault(&self, path: &Path, step: WriteStep) -> io::Result<()> {
        match &self.fault {
            Some(hook) => hook(path, step),
            None => Ok(()),
        }
    }

    /// Replaces `path` with `bytes` so that a reader sees the old or the new content,
    /// never a mixture, and the new content is durable on return.
    fn atomic_write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent directory"))?;
        let tmp = tmp_path(path);
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        self.fault(path, WriteStep::TempWritten)?;
        file.sync_all()?;
        drop(file);
        self.fault(path, WriteStep::TempSynced)?;
        fs::rename(&tmp, path)?;
        self.fault(path, WriteStep::Renamed)?;
        sync_dir(dir)?;
        self.fault(path, WriteStep::DirSynced)
    }

    fn write_doc<T: Serialize>(&self, path: &Path, doc: &T) -> Result<(), StoreError> {
        let bytes = to_cbor(doc).map_err(|e| StoreError::new(e.to_string()))?;
        self.atomic_write(path, &bytes)
            .map_err(|e| StoreError::io(&format!("writing {}", path.display()), &e))
    }

    /// The transfer's directory, created (durably) if missing.
    fn ensure_dir(&self, id: TransferId) -> Result<PathBuf, StoreError> {
        let dir = self.transfer_dir(id);
        if !dir.is_dir() {
            fs::create_dir_all(&dir)
                .and_then(|()| sync_dir(&self.transfers_dir()))
                .map_err(|e| StoreError::io(&format!("creating {}", dir.display()), &e))?;
        }
        Ok(dir)
    }

    /// The directory of a transfer that must already have its record.
    fn existing_dir(&self, id: TransferId) -> Result<PathBuf, StoreError> {
        let dir = self.transfer_dir(id);
        if dir.join(OFFER_FILE).is_file() {
            Ok(dir)
        } else {
            Err(StoreError::new("state for a transfer without a record"))
        }
    }

    /// Every transfer in the store, without touching anything: safe while an engine
    /// uses the same directory (for listings). [`TransferStore::load`] is the variant
    /// for start-up, which also removes what interrupted writes left behind.
    pub fn snapshot(&self) -> Result<Vec<StoredTransfer>, StoreError> {
        self.read_all(false)
    }

    fn read_all(&self, clean: bool) -> Result<Vec<StoredTransfer>, StoreError> {
        let dir = self.transfers_dir();
        let listing = (|| {
            let mut out = Vec::new();
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let Some(id) = parse_id(&entry.file_name().to_string_lossy()) else {
                    continue;
                };
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                if let Some(t) = self.load_one(id, &entry.path(), clean)? {
                    out.push(t);
                }
            }
            out.sort_by_key(StoredTransfer::id);
            Ok(out)
        })();
        listing.map_err(|e: io::Error| StoreError::io(&format!("loading {}", dir.display()), &e))
    }

    /// Loads one transfer directory; `None` if it holds no usable record. With `clean`,
    /// temp files and directories without a record are removed.
    fn load_one(
        &self,
        id: TransferId,
        dir: &Path,
        clean: bool,
    ) -> io::Result<Option<StoredTransfer>> {
        let offer_path = dir.join(OFFER_FILE);
        let intent_path = dir.join(INTENT_FILE);
        if clean {
            // Leftovers of writes that never reached their rename.
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if path.to_string_lossy().ends_with(TMP_SUFFIX) {
                    fs::remove_file(&path)?;
                }
            }
        }
        if !offer_path.exists() {
            // A send killed while it was being hashed: hashed again and offered.
            if let Some(doc) = decode::<IntentDoc>(&intent_path)? {
                return Ok(Some(StoredTransfer::Preparing {
                    id,
                    intent: doc.intent,
                }));
            }
            if clean {
                // Never committed, or half removed.
                fs::remove_dir_all(dir)?;
                sync_dir(&self.transfers_dir())?;
            }
            return Ok(None);
        }
        if clean && intent_path.exists() {
            // Offered: the intent was about to be deleted.
            fs::remove_file(&intent_path)?;
            sync_dir(dir)?;
        }
        let Some(doc) = decode::<OfferDoc>(&offer_path)? else {
            return Ok(None);
        };
        Ok(Some(match doc.role {
            Role::Sender => StoredTransfer::Outgoing {
                id,
                record: OutgoingRecord {
                    offer: doc.offer,
                    peer: doc.peer,
                    sources: decode::<SourceDoc>(&dir.join(SOURCE_FILE))?
                        .map(|s| s.files)
                        .unwrap_or_default(),
                },
                state: decode(&dir.join(STATE_FILE))?,
            },
            Role::Receiver => {
                let Some(save_dir) = doc.save_dir else {
                    return Ok(None);
                };
                StoredTransfer::Incoming {
                    id,
                    record: IncomingRecord {
                        offer: doc.offer,
                        peer: doc.peer,
                        save_dir,
                        names: doc.names,
                        deferred: doc.deferred,
                    },
                    state: decode(&dir.join(STATE_FILE))?,
                }
            }
        }))
    }
}

/// A manifest file, read 32 bytes per leaf through the store's handle cache.
struct FileManifest {
    path: PathBuf,
    handles: Arc<HandleCache>,
}

impl fmt::Debug for FileManifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FileManifest({})", self.path.display())
    }
}

impl ManifestRead for FileManifest {
    fn read(&self, start: u64, end: u64, buf: &mut Vec<u8>) -> io::Result<()> {
        let len = end
            .checked_sub(start)
            .and_then(|n| n.checked_mul(CV_LEN))
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad manifest range"))?;
        buf.resize(len, 0);
        self.handles
            .get(&self.path)?
            .read_exact_at(buf, start * CV_LEN)
    }
}

impl TransferStore for FileStore {
    fn save_send_intent(&self, id: TransferId, intent: &SendIntent) -> Result<(), StoreError> {
        let dir = self.ensure_dir(id)?;
        self.write_doc(
            &dir.join(INTENT_FILE),
            &IntentDoc {
                version: FORMAT_VERSION,
                intent: intent.clone(),
            },
        )
    }

    fn save_outgoing(&self, id: TransferId, record: &OutgoingRecord) -> Result<(), StoreError> {
        let dir = self.ensure_dir(id)?;
        self.write_doc(
            &dir.join(SOURCE_FILE),
            &SourceDoc {
                version: FORMAT_VERSION,
                files: record.sources.clone(),
            },
        )?;
        self.write_doc(
            &dir.join(OFFER_FILE),
            &OfferDoc {
                version: FORMAT_VERSION,
                role: Role::Sender,
                offer: record.offer.clone(),
                peer: record.peer,
                save_dir: None,
                names: Vec::new(),
                deferred: None,
            },
        )?;
        // The offer is the commit point now; the intent only said "hash this".
        let intent = dir.join(INTENT_FILE);
        match fs::remove_file(&intent) {
            Ok(()) => sync_dir(&dir),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
        .map_err(|e| StoreError::io(&format!("removing {}", intent.display()), &e))
    }

    fn save_outgoing_state(&self, id: TransferId, state: &OutgoingState) -> Result<(), StoreError> {
        let dir = self.existing_dir(id)?;
        self.write_doc(&dir.join(STATE_FILE), state)
    }

    fn save_incoming(&self, id: TransferId, record: &IncomingRecord) -> Result<(), StoreError> {
        let dir = self.ensure_dir(id)?;
        self.write_doc(
            &dir.join(OFFER_FILE),
            &OfferDoc {
                version: FORMAT_VERSION,
                role: Role::Receiver,
                offer: record.offer.clone(),
                peer: record.peer,
                save_dir: Some(record.save_dir.clone()),
                names: record.names.clone(),
                deferred: record.deferred,
            },
        )
    }

    fn save_incoming_state(&self, id: TransferId, state: &IncomingState) -> Result<(), StoreError> {
        let dir = self.existing_dir(id)?;
        self.write_doc(&dir.join(STATE_FILE), state)
    }

    fn save_manifest(&self, id: TransferId, file_index: u32, cvs: &[u8]) -> Result<(), StoreError> {
        let dir = self.ensure_dir(id)?;
        let path = dir.join(format!("m{file_index}.cvs"));
        // A cached handle would keep reading the replaced file.
        self.handles.forget(&path);
        self.atomic_write(&path, cvs)
            .map_err(|e| StoreError::io(&format!("writing {}", path.display()), &e))
    }

    fn manifest(
        &self,
        id: TransferId,
        file_index: u32,
    ) -> Result<Option<Arc<dyn ManifestRead>>, StoreError> {
        let path = self.transfer_dir(id).join(format!("m{file_index}.cvs"));
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(Arc::new(FileManifest {
            path,
            handles: self.handles.clone(),
        })))
    }

    fn remove(&self, id: TransferId) -> Result<(), StoreError> {
        let dir = self.transfer_dir(id);
        self.handles.forget(&dir);
        let removal = (|| {
            if !dir.exists() {
                return Ok(());
            }
            // The commit points first: what is left after a kill is garbage.
            for name in [INTENT_FILE, OFFER_FILE] {
                match fs::remove_file(dir.join(name)) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
            }
            sync_dir(&dir)?;
            fs::remove_dir_all(&dir)?;
            sync_dir(&self.transfers_dir())
        })();
        removal.map_err(|e: io::Error| StoreError::io(&format!("removing {}", dir.display()), &e))
    }

    fn load(&self) -> Result<Vec<StoredTransfer>, StoreError> {
        self.read_all(true)
    }

    fn peer_generation(&self, device: &DeviceKey) -> Result<Option<u32>, StoreError> {
        let path = self.peer_path(device);
        let doc: Option<PeerDoc> = decode(&path)
            .map_err(|e| StoreError::io(&format!("reading {}", path.display()), &e))?;
        Ok(doc
            .filter(|d| d.device_key == *device)
            .map(|d| d.generation))
    }

    fn save_peer_generation(&self, device: &DeviceKey, generation: u32) -> Result<(), StoreError> {
        // Two sessions with the same device can be established at the same time (both
        // sides dialled), and each wants to record the generation it saw. Both went
        // through the same `<file>.tmp` before, so one rename failed with ENOENT and
        // that connection was dropped. Serialised here; and the floor only rises, so the
        // second writer finds its generation recorded and writes nothing.
        let _one_at_a_time = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
        if self
            .peer_generation(device)?
            .is_some_and(|stored| stored >= generation)
        {
            return Ok(());
        }
        self.write_doc(
            &self.peer_path(device),
            &PeerDoc {
                device_key: *device,
                generation,
            },
        )
    }

    fn save_hold_sealed(
        &self,
        id: TransferId,
        file_index: u32,
        sealed: &[u8],
    ) -> Result<(), StoreError> {
        self.existing_dir(id)?;
        let path = self.sealed_path(id, file_index);
        self.atomic_write(&path, sealed)
            .map_err(|e| StoreError::io(&format!("writing {}", path.display()), &e))
    }

    fn hold_sealed(&self, id: TransferId, file_index: u32) -> Result<Option<Vec<u8>>, StoreError> {
        let path = self.sealed_path(id, file_index);
        read_optional(&path).map_err(|e| StoreError::io(&format!("reading {}", path.display()), &e))
    }

    fn save_hold_deletes(&self, holds: &[HoldId]) -> Result<(), StoreError> {
        self.write_doc(
            &self.holds_dir().join("deletes.cbor"),
            &HoldDeletesDoc {
                version: FORMAT_VERSION,
                holds: holds.to_vec(),
            },
        )
    }

    fn hold_deletes(&self) -> Result<Vec<HoldId>, StoreError> {
        let path = self.holds_dir().join("deletes.cbor");
        let doc: Option<HoldDeletesDoc> = decode(&path)
            .map_err(|e| StoreError::io(&format!("reading {}", path.display()), &e))?;
        Ok(doc.map(|d| d.holds).unwrap_or_default())
    }

    fn note_ended(&self, id: TransferId, saved: bool) -> Result<(), StoreError> {
        let path = self.holds_dir().join("ended.log");
        let mut record = [0u8; ENDED_RECORD];
        record[..16].copy_from_slice(id.as_bytes());
        record[16] = u8::from(saved);
        let append = (|| {
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            // A record cut short by a kill is dropped here, so records stay aligned.
            let len = file.metadata()?.len();
            let whole = len - len % ENDED_RECORD as u64;
            if whole != len {
                file.set_len(whole)?;
            }
            file.write_all(&record)?;
            file.sync_all()?;
            if len == 0 {
                sync_dir(&self.holds_dir())?;
            }
            Ok(())
        })();
        append.map_err(|e: io::Error| StoreError::io(&format!("writing {}", path.display()), &e))
    }

    fn ended(&self) -> Result<Vec<(TransferId, bool)>, StoreError> {
        let path = self.holds_dir().join("ended.log");
        let bytes = read_optional(&path)
            .map_err(|e| StoreError::io(&format!("reading {}", path.display()), &e))?
            .unwrap_or_default();
        Ok(bytes
            .as_chunks::<ENDED_RECORD>()
            .0
            .iter()
            .filter_map(|r| {
                let id = TransferId::from_slice(&r[..16]).ok()?;
                Some((id, r[16] != 0))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use synk_proto::Hash;
    use synk_proto::chunking::IndexSet;
    use synk_proto::peer::{CancelReason, ErrorCode, FileEntry};

    use super::*;
    use crate::store::{
        CancelRecord, IncomingFileState, OutgoingFileState, OutgoingStatus, SourceRef,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = u64::from_be_bytes(crate::identity::random_bytes().expect("rng"));
            let dir = std::env::temp_dir().join(format!("synk-store-{tag}-{n:016x}"));
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn offer(id: TransferId) -> Offer {
        Offer {
            transfer_id: id,
            sent_at: 1_763_000_000,
            files: vec![FileEntry {
                name: "a.bin".into(),
                size: 3 << 18,
                root: Hash([7; 32]),
                leaf_log2: 18,
                modified_at: Some(5),
            }],
            note: None,
            album: None,
        }
    }

    fn incoming(id: TransferId) -> IncomingRecord {
        IncomingRecord {
            offer: offer(id),
            peer: DeviceKey([4; 65]),
            save_dir: PathBuf::from("/tmp/save"),
            names: vec!["a.bin".into()],
            deferred: None,
        }
    }

    fn incoming_state(verified: std::ops::Range<u64>) -> IncomingState {
        let mut v = IndexSet::new();
        v.insert_range(verified);
        IncomingState {
            files: vec![IncomingFileState {
                verified: v,
                reserved: IndexSet::full(3),
                saving_as: None,
                saved: None,
                failed: None,
                hold: None,
                hold_confirmed: false,
            }],
            paused: false,
            cancel: None,
            settled_at: None,
        }
    }

    #[test]
    fn records_and_states_round_trip() {
        let dir = TempDir::new("roundtrip");
        let store = FileStore::open(&dir.0).expect("open");
        let (a, b) = (TransferId([1; 16]), TransferId([2; 16]));
        // A source path that is not UTF-8 survives.
        use std::os::unix::ffi::OsStringExt;
        let odd = PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', b't', 0xff, b'x']));
        let out = OutgoingRecord {
            offer: offer(a),
            peer: DeviceKey([4; 65]),
            sources: vec![SourceFile {
                reference: SourceRef {
                    path: Some(odd),
                    ..SourceRef::default()
                },
                size: 3 << 18,
                mtime: Some((1_763_000_000, 123_456_789)),
            }],
        };
        store.save_outgoing(a, &out).expect("save");
        let out_state = OutgoingState {
            status: OutgoingStatus::Accepted,
            deferred: None,
            files: vec![OutgoingFileState {
                delivered: false,
                failed: Some(ErrorCode::SourceChanged),
                verified: IndexSet::full(2),
                hold: None,
                unconfirmed: true,
            }],
            paused: true,
            cancel: Some(CancelRecord {
                reason: CancelReason::Failed,
                code: Some(ErrorCode::SourceChanged),
            }),
        };
        store.save_outgoing_state(a, &out_state).expect("state");
        let inc = incoming(b);
        store.save_incoming(b, &inc).expect("save");
        // A transfer without a state file loads with `None`.
        let loaded = store.load().expect("load");
        assert_eq!(
            loaded,
            vec![
                StoredTransfer::Outgoing {
                    id: a,
                    record: out,
                    state: Some(out_state)
                },
                StoredTransfer::Incoming {
                    id: b,
                    record: inc.clone(),
                    state: None
                },
            ]
        );
        let state = incoming_state(0..2);
        store.save_incoming_state(b, &state).expect("state");
        assert_eq!(
            store.snapshot().expect("snapshot")[1],
            StoredTransfer::Incoming {
                id: b,
                record: inc,
                state: Some(state)
            }
        );
        // State for a transfer that has no record is refused, not created.
        assert!(
            store
                .save_incoming_state(TransferId([9; 16]), &incoming_state(0..1))
                .is_err()
        );
        store.remove(a).expect("remove");
        store.remove(a).expect("removing twice is fine");
        assert_eq!(store.transfer_ids(), vec![b]);
    }

    #[test]
    fn manifests_are_read_by_leaf_and_replaced_atomically() {
        let dir = TempDir::new("manifest");
        let store = FileStore::open(&dir.0).expect("open");
        let id = TransferId([3; 16]);
        assert!(store.manifest(id, 0).expect("none").is_none());
        let cvs: Vec<u8> = (0..5u8).flat_map(|i| [i; 32]).collect();
        store.save_manifest(id, 0, &cvs).expect("save");
        let m = store.manifest(id, 0).expect("open").expect("present");
        assert_eq!(m.cv(3).expect("cv"), [3u8; 32]);
        let mut buf = Vec::new();
        m.read(1, 3, &mut buf).expect("range");
        assert_eq!(buf, cvs[32..96]);
        assert!(m.cv(5).is_err(), "past the end");
        // A replaced manifest is what readers see next (no stale handle).
        let other: Vec<u8> = (10..15u8).flat_map(|i| [i; 32]).collect();
        store.save_manifest(id, 0, &other).expect("replace");
        assert_eq!(m.cv(3).expect("cv"), [13u8; 32]);
        // More manifests than cached handles.
        for i in 1..=(MANIFEST_HANDLES as u32 + 8) {
            store.save_manifest(id, i, &[i as u8; 64]).expect("save");
        }
        for i in 1..=(MANIFEST_HANDLES as u32 + 8) {
            let m = store.manifest(id, i).expect("open").expect("present");
            assert_eq!(m.cv(1).expect("cv"), [i as u8; 32]);
        }
        // A directory with manifests but no record is not a transfer; loading removes it.
        assert!(store.snapshot().expect("snapshot").is_empty());
        assert!(store.load().expect("load").is_empty());
        assert!(store.transfer_ids().is_empty());
    }

    #[test]
    fn peer_generations_are_kept_per_device() {
        let dir = TempDir::new("peers");
        let (a, b) = (DeviceKey([1; 65]), DeviceKey([2; 65]));
        {
            let store = FileStore::open(&dir.0).expect("open");
            assert_eq!(store.peer_generation(&a).expect("read"), None);
            store.save_peer_generation(&a, 3).expect("save");
            store.save_peer_generation(&b, 1).expect("save");
            store.save_peer_generation(&a, 4).expect("save");
        }
        let store = FileStore::open(&dir.0).expect("reopen");
        assert_eq!(store.peer_generation(&a).expect("read"), Some(4));
        assert_eq!(store.peer_generation(&b).expect("read"), Some(1));
    }

    /// The atomic write stopped after each of its steps: a reader sees the complete old
    /// state or the complete new one, and the leftovers are cleaned up at load.
    #[test]
    fn interrupted_state_write_leaves_old_or_new() {
        for stop_at in WriteStep::ALL {
            let dir = TempDir::new("atomic");
            let id = TransferId([5; 16]);
            let old = incoming_state(0..1);
            let new = incoming_state(0..3);
            {
                let store = FileStore::open(&dir.0).expect("open");
                store.save_incoming(id, &incoming(id)).expect("record");
                store.save_incoming_state(id, &old).expect("old state");
            }
            let armed = Arc::new(AtomicBool::new(true));
            let flag = armed.clone();
            let hook: FaultHook = Arc::new(move |path: &Path, step: WriteStep| {
                let state = path.file_name().is_some_and(|n| n == STATE_FILE);
                if state && step == stop_at && flag.swap(false, Ordering::SeqCst) {
                    return Err(io::Error::other("injected kill"));
                }
                Ok(())
            });
            let store = FileStore::open(&dir.0).expect("open").with_fault_hook(hook);
            assert!(store.save_incoming_state(id, &new).is_err(), "{stop_at:?}");
            let state_path = store.transfer_dir(id).join(STATE_FILE);
            let tmp = tmp_path(&state_path);
            // The rename is the switch: before it the old state, from it on the new.
            let expected = match stop_at {
                WriteStep::TempWritten | WriteStep::TempSynced => &old,
                WriteStep::Renamed | WriteStep::DirSynced => &new,
            };
            assert_eq!(
                tmp.exists(),
                matches!(stop_at, WriteStep::TempWritten | WriteStep::TempSynced),
                "{stop_at:?}"
            );
            // A torn temp file never matters: only complete files are renamed.
            if tmp.exists() {
                fs::write(&tmp, b"torn").expect("tear");
            }
            let fresh = FileStore::open(&dir.0).expect("reopen");
            match fresh.load().expect("load").as_slice() {
                [StoredTransfer::Incoming { state, .. }] => {
                    assert_eq!(state.as_ref(), Some(expected), "{stop_at:?}");
                }
                other => panic!("{stop_at:?}: {other:?}"),
            }
            assert!(!tmp.exists(), "{stop_at:?}: temp file cleaned up at load");
            // The store works again afterwards.
            fresh.save_incoming_state(id, &new).expect("write again");
        }
    }

    /// A transfer exists from its record on, and stops existing when the record is
    /// gone, wherever a kill falls in between.
    #[test]
    fn the_record_is_the_commit_point() {
        let dir = TempDir::new("commit");
        let id = TransferId([6; 16]);
        // Killed while the very first record was being written: nothing to resume.
        let hook: FaultHook = Arc::new(|path: &Path, step: WriteStep| {
            if path.file_name().is_some_and(|n| n == OFFER_FILE) && step == WriteStep::TempSynced {
                return Err(io::Error::other("injected kill"));
            }
            Ok(())
        });
        let store = FileStore::open(&dir.0).expect("open").with_fault_hook(hook);
        assert!(store.save_incoming(id, &incoming(id)).is_err());
        assert_eq!(
            store.transfer_ids(),
            vec![id],
            "a directory without a record"
        );
        let store = FileStore::open(&dir.0).expect("reopen");
        assert!(store.load().expect("load").is_empty());
        assert!(store.transfer_ids().is_empty(), "removed as garbage");
        // Killed while removing: the record goes first, so the rest is garbage too.
        store.save_incoming(id, &incoming(id)).expect("record");
        store
            .save_incoming_state(id, &incoming_state(0..2))
            .expect("state");
        fs::remove_file(store.transfer_dir(id).join(OFFER_FILE)).expect("first step of remove");
        assert!(store.load().expect("load").is_empty());
        assert!(store.transfer_ids().is_empty());
        // A state file that does not decode is treated as missing, never as progress.
        store.save_incoming(id, &incoming(id)).expect("record");
        fs::write(store.transfer_dir(id).join(STATE_FILE), b"\xff\xff").expect("garbage");
        match store.load().expect("load").as_slice() {
            [StoredTransfer::Incoming { state: None, .. }] => {}
            other => panic!("{other:?}"),
        }
    }

    /// A send exists from its intent on (while it is hashed), then from its offer; the
    /// offer replaces the intent, and removal leaves nothing a restart could revive.
    #[test]
    fn a_send_intent_survives_until_the_offer_replaces_it() {
        let dir = TempDir::new("intent");
        let store = FileStore::open(&dir.0).expect("open");
        let id = TransferId([8; 16]);
        let intent = SendIntent {
            peer: DeviceKey([4; 65]),
            sources: vec![SourceRef {
                path: Some(PathBuf::from("/tmp/a.bin")),
                ..SourceRef::default()
            }],
            note: Some(synk_proto::peer::Note::new("hi".into()).expect("note")),
            album: None,
        };
        store.save_send_intent(id, &intent).expect("intent");
        store
            .save_manifest(id, 0, &[1; 64])
            .expect("manifest while hashing");
        let expected = StoredTransfer::Preparing {
            id,
            intent: intent.clone(),
        };
        assert_eq!(store.snapshot().expect("snapshot"), vec![expected.clone()]);
        assert_eq!(store.load().expect("load"), vec![expected]);
        // Offered: the record replaces the intent.
        let record = OutgoingRecord {
            offer: offer(id),
            peer: intent.peer,
            sources: Vec::new(),
        };
        store.save_outgoing(id, &record).expect("record");
        assert!(!store.transfer_dir(id).join(INTENT_FILE).exists());
        assert!(matches!(
            store.load().expect("load").as_slice(),
            [StoredTransfer::Outgoing { .. }]
        ));
        // Killed between writing the offer and deleting the intent: the offer wins.
        fs::write(store.transfer_dir(id).join(INTENT_FILE), b"stale").expect("stale intent");
        assert!(matches!(
            store.load().expect("load").as_slice(),
            [StoredTransfer::Outgoing { .. }]
        ));
        assert!(!store.transfer_dir(id).join(INTENT_FILE).exists());
        store.remove(id).expect("remove");
        assert!(store.load().expect("load").is_empty());
        // Cancelled while hashing: nothing left.
        store.save_send_intent(id, &intent).expect("intent");
        store.remove(id).expect("remove");
        assert!(store.load().expect("load").is_empty());
        assert!(store.transfer_ids().is_empty());
    }

    /// Two connections to the same device established at once both record the
    /// generation they saw: no write fails (before, both used the same `<file>.tmp`
    /// and one rename found it gone), and what is stored never goes down.
    #[test]
    fn peer_generation_written_by_several_threads_at_once() {
        let dir = TempDir::new("peers");
        let store = Arc::new(FileStore::open(&dir.0).expect("open"));
        let device = DeviceKey([7; 65]);
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let store = store.clone();
                std::thread::spawn(move || {
                    for i in 0..40u32 {
                        // Generations arrive in any order; the highest must win.
                        let generation = 1 + (i * 8 + t) % 5;
                        store
                            .save_peer_generation(&device, generation)
                            .unwrap_or_else(|e| panic!("thread {t}, write {i}: {e}"));
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().expect("thread");
        }
        assert_eq!(store.peer_generation(&device).expect("read"), Some(5));
        // Lower than what is stored: left alone.
        store.save_peer_generation(&device, 2).expect("write");
        assert_eq!(store.peer_generation(&device).expect("read"), Some(5));
        assert!(
            fs::read_dir(store.peers_dir())
                .expect("peers dir")
                .all(|e| !e
                    .expect("entry")
                    .path()
                    .to_string_lossy()
                    .ends_with(TMP_SUFFIX)),
            "no temp file left behind"
        );
    }
}
