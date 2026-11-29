//! Local transfer history (SPEC §7: "History is local, kept until the user deletes it").
//!
//! The engine forgets a transfer once it is finished (the sender after `DeliveredAck`,
//! the receiver after its own acknowledgement, PROTOCOL §4.4), so the app keeps its own
//! record of every send it has seen: who, which files, the note, how it ended, and
//! when. [`HistoryStore`] is that record: one small CBOR file per transfer in one
//! directory, each replaced atomically and durably (temp file, fsync, rename, directory
//! fsync), so an update never leaves a half-written record and a deleted record stays
//! deleted.
//!
//! The FFI layer writes a record when a transfer first appears, when a file finishes,
//! and when the transfer ends; the person deletes records explicitly. Unfinished
//! records that the engine no longer knows after a restart are marked
//! [`HistoryOutcome::Interrupted`] by the caller.
//!
//! Records are CBOR maps; new fields need `#[serde(default)]` and unknown fields are
//! ignored on load, so later versions extend a record without a migration.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use synk_proto::codec::{from_cbor, to_cbor};
use synk_proto::identity::DeviceKey;
use synk_proto::ids::{AlbumId, TransferId};
use synk_proto::peer::ErrorCode;
use synk_proto::username::Username;

use crate::events::Direction;
use crate::keystore::{sync_dir, write_private_atomic};
use crate::store::path_bytes;

/// Version written into every record file.
pub const HISTORY_VERSION: u16 = 1;

const EXT: &str = "cbor";

/// History failures (paths, never contents).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("history: {0}")]
pub struct HistoryError(pub String);

fn io_err(what: &str, e: &io::Error) -> HistoryError {
    HistoryError(format!("{what}: {e}"))
}

/// Which way the files moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryDirection {
    /// This device sent.
    Outgoing,
    /// This device received.
    Incoming,
}

impl From<Direction> for HistoryDirection {
    fn from(d: Direction) -> Self {
        match d {
            Direction::Outgoing => HistoryDirection::Outgoing,
            Direction::Incoming => HistoryDirection::Incoming,
        }
    }
}

/// How a transfer ended (or that it had not ended when last recorded).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum HistoryOutcome {
    /// Not finished when last recorded; the engine still has it.
    Active,
    /// Outgoing: every file verified and saved by the receiver.
    Delivered,
    /// Incoming: every file verified and saved here.
    Saved,
    /// Stopped by an error.
    Failed {
        /// Why.
        code: ErrorCode,
    },
    /// Cancelled by a person.
    Cancelled {
        /// On the other device.
        by_peer: bool,
    },
    /// The held copy expired before the receiver fetched it (held route, task 10).
    Expired,
    /// Unfinished when the app last ran, and unknown to the engine since (its state was
    /// lost or it finished while the app could not record it).
    Interrupted,
    /// Written by a newer version.
    #[serde(other)]
    Unknown,
}

impl HistoryOutcome {
    /// True once nothing more happens to the transfer.
    pub fn is_final(&self) -> bool {
        !matches!(self, HistoryOutcome::Active)
    }
}

/// How one file ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum FileOutcome {
    /// Not finished.
    #[default]
    Pending,
    /// Saved here (incoming) or confirmed saved by the receiver (outgoing).
    Done,
    /// This file could not be transferred; the others went on.
    Failed {
        /// Why.
        code: ErrorCode,
    },
    /// Written by a newer version.
    #[serde(other)]
    Unknown,
}

/// One file of a recorded transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryFile {
    /// Display name (sanitised on the receiver).
    pub name: String,
    /// Bytes.
    pub size: u64,
    /// How it ended.
    #[serde(default)]
    pub outcome: FileOutcome,
    /// Incoming: where it was saved.
    #[serde(default, with = "path_bytes::opt")]
    pub saved_path: Option<PathBuf>,
    /// Outgoing: where it was read from ("Send again").
    #[serde(default, with = "path_bytes::opt")]
    pub source_path: Option<PathBuf>,
}

/// One transfer as the app remembers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRecord {
    /// The send.
    pub id: TransferId,
    /// Outgoing or incoming.
    pub direction: HistoryDirection,
    /// The other device.
    pub peer: DeviceKey,
    /// The other device's username when the record was written.
    #[serde(default)]
    pub peer_username: Option<Username>,
    /// Files in offer order.
    pub files: Vec<HistoryFile>,
    /// Optional note.
    #[serde(default)]
    pub note: Option<String>,
    /// How it ended.
    pub outcome: HistoryOutcome,
    /// Unix milliseconds the transfer first appeared on this device.
    pub created_at: i64,
    /// Unix milliseconds it ended.
    #[serde(default)]
    pub finished_at: Option<i64>,
    /// Verified bytes when last recorded.
    #[serde(default)]
    pub done_bytes: u64,
    /// The album the send is filed in (outgoing: the one it was sent into; incoming: a
    /// tag this device honoured). Records written before albums have none.
    #[serde(default)]
    pub album: Option<AlbumId>,
    /// Outgoing: this is a copy sent to another member of the album because the person
    /// sent into the album; chats do not show it.
    #[serde(default)]
    pub album_only: bool,
}

#[derive(Serialize, Deserialize)]
struct HistoryDoc {
    version: u16,
    record: HistoryRecord,
}

/// The history directory: one record file per transfer.
#[derive(Debug, Clone)]
pub struct HistoryStore {
    dir: PathBuf,
}

fn hex(id: &TransferId) -> String {
    id.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

impl HistoryStore {
    /// Opens (creating if needed) the directory.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, HistoryError> {
        let dir = dir.into();
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(&dir)
            .map_err(|e| io_err("creating the history directory", &e))?;
        Ok(Self { dir })
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, id: &TransferId) -> PathBuf {
        self.dir.join(format!("{}.{EXT}", hex(id)))
    }

    /// Every readable record, oldest first. A damaged or foreign file is skipped (and
    /// left alone); a leftover temp file of an interrupted write is removed.
    pub fn load(&self) -> Result<Vec<HistoryRecord>, HistoryError> {
        let entries = fs::read_dir(&self.dir).map_err(|e| io_err("reading the history", &e))?;
        let mut records = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| io_err("reading the history", &e))?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.ends_with(".tmp") {
                let _ = fs::remove_file(&path);
                continue;
            }
            let Some(stem) = name.strip_suffix(&format!(".{EXT}")) else {
                continue;
            };
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let Ok(doc) = from_cbor::<HistoryDoc>(&bytes) else {
                tracing::warn!("skipping a damaged history record");
                continue;
            };
            // The file name must match the record (a record copied by hand is foreign).
            if hex(&doc.record.id) != stem {
                continue;
            }
            records.push(doc.record);
        }
        records.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.as_bytes().cmp(b.id.as_bytes()))
        });
        Ok(records)
    }

    /// Creates or replaces the record of `record.id`, atomically and durably.
    pub fn put(&self, record: &HistoryRecord) -> Result<(), HistoryError> {
        let doc = HistoryDoc {
            version: HISTORY_VERSION,
            record: record.clone(),
        };
        let bytes = to_cbor(&doc).map_err(|e| HistoryError(e.to_string()))?;
        write_private_atomic(&self.path(&record.id), &bytes)
            .map_err(|e| io_err("writing a history record", &e))
    }

    /// Deletes the record of `id`. Returns false if there was none.
    pub fn remove(&self, id: &TransferId) -> Result<bool, HistoryError> {
        match fs::remove_file(self.path(id)) {
            Ok(()) => {
                sync_dir(&self.dir).map_err(|e| io_err("deleting a history record", &e))?;
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io_err("deleting a history record", &e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let n = u64::from_be_bytes(crate::identity::random_bytes().expect("rng"));
        std::env::temp_dir().join(format!("synk-history-{n:016x}"))
    }

    fn record(n: u8, created_at: i64) -> HistoryRecord {
        HistoryRecord {
            id: TransferId([n; 16]),
            direction: HistoryDirection::Incoming,
            peer: DeviceKey([7; 65]),
            peer_username: Some(Username::parse("bob").expect("name")),
            files: vec![HistoryFile {
                name: "a.txt".into(),
                size: 3,
                outcome: FileOutcome::Pending,
                saved_path: None,
                source_path: None,
            }],
            note: Some("hi".into()),
            outcome: HistoryOutcome::Active,
            created_at,
            finished_at: None,
            done_bytes: 0,
            album: None,
            album_only: false,
        }
    }

    #[test]
    fn records_round_trip_replace_and_delete() {
        let dir = temp_dir();
        let store = HistoryStore::open(&dir).expect("open");
        let mut a = record(1, 20);
        let b = record(2, 10);
        store.put(&a).expect("put a");
        store.put(&b).expect("put b");
        // Oldest first.
        assert_eq!(store.load().expect("load"), vec![b.clone(), a.clone()]);

        a.outcome = HistoryOutcome::Failed {
            code: ErrorCode::SourceChanged,
        };
        a.files[0].outcome = FileOutcome::Done;
        a.files[0].saved_path = Some(dir.join("a.txt"));
        a.finished_at = Some(30);
        store.put(&a).expect("replace a");
        let loaded = store.load().expect("load");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[1], a);

        assert!(store.remove(&a.id).expect("remove"));
        assert!(!store.remove(&a.id).expect("remove again"));
        assert_eq!(store.load().expect("load"), vec![b]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_foreign_and_temp_files_are_skipped() {
        let dir = temp_dir();
        let store = HistoryStore::open(&dir).expect("open");
        let a = record(1, 1);
        store.put(&a).expect("put");
        // A torn write leaves only a temp file; damaged and misnamed files are ignored.
        fs::write(dir.join("0101.cbor.tmp"), b"half").expect("tmp");
        fs::write(
            dir.join(format!("{}.cbor", hex(&TransferId([3; 16])))),
            b"junk",
        )
        .expect("junk");
        let copied = fs::read(store.path(&a.id)).expect("read");
        fs::write(
            dir.join(format!("{}.cbor", hex(&TransferId([4; 16])))),
            copied,
        )
        .expect("copy");
        fs::write(dir.join("notes.txt"), b"x").expect("other");
        assert_eq!(store.load().expect("load"), vec![a]);
        assert!(!dir.join("0101.cbor.tmp").exists(), "temp file removed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn outcomes_survive_and_unknown_ones_degrade() {
        for outcome in [
            HistoryOutcome::Active,
            HistoryOutcome::Delivered,
            HistoryOutcome::Saved,
            HistoryOutcome::Failed {
                code: ErrorCode::NotContact,
            },
            HistoryOutcome::Cancelled { by_peer: true },
            HistoryOutcome::Expired,
            HistoryOutcome::Interrupted,
        ] {
            let bytes = to_cbor(&outcome).expect("encode");
            assert_eq!(
                from_cbor::<HistoryOutcome>(&bytes).expect("decode"),
                outcome
            );
        }
        #[derive(Serialize)]
        struct Future {
            kind: &'static str,
        }
        let bytes = to_cbor(&Future {
            kind: "something_new",
        })
        .expect("encode");
        assert_eq!(
            from_cbor::<HistoryOutcome>(&bytes).expect("decode"),
            HistoryOutcome::Unknown
        );
        assert!(!HistoryOutcome::Active.is_final());
        assert!(HistoryOutcome::Interrupted.is_final());
    }

    /// A record written before albums existed (no `album`, no `album_only`) still
    /// loads, as "not filed"; one with the new fields keeps them.
    #[test]
    fn records_from_before_albums_load_and_tags_persist() {
        #[derive(Serialize)]
        struct OldRecord {
            id: TransferId,
            direction: HistoryDirection,
            peer: DeviceKey,
            files: Vec<HistoryFile>,
            outcome: HistoryOutcome,
            created_at: i64,
        }
        #[derive(Serialize)]
        struct OldDoc {
            version: u16,
            record: OldRecord,
        }
        let dir = temp_dir();
        let store = HistoryStore::open(&dir).expect("open");
        let id = TransferId([5; 16]);
        let old = OldDoc {
            version: 1,
            record: OldRecord {
                id,
                direction: HistoryDirection::Outgoing,
                peer: DeviceKey([7; 65]),
                files: Vec::new(),
                outcome: HistoryOutcome::Delivered,
                created_at: 9,
            },
        };
        fs::write(store.path(&id), to_cbor(&old).expect("encodes")).expect("write");
        let loaded = store.load().expect("load");
        assert_eq!(loaded.len(), 1);
        assert_eq!((loaded[0].album, loaded[0].album_only), (None, false));

        let mut tagged = loaded[0].clone();
        tagged.album = Some(AlbumId([8; 16]));
        tagged.album_only = true;
        store.put(&tagged).expect("put");
        assert_eq!(store.load().expect("load"), vec![tagged]);
        let _ = fs::remove_dir_all(&dir);
    }
}
