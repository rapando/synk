//! Where transfer state is recorded (`docs/PROTOCOL.md` §6).
//!
//! The engine writes a record at the points PROTOCOL §6 names (offer before `Offer` /
//! `Accept`, manifests once known, delivery and cancellation) and removes it when the
//! transfer is finished and acknowledged. In task 3 the only implementation is
//! [`MemoryStore`], so nothing survives a restart.
//!
//! Extension point for task 4: a file-backed store (temp file + fsync + rename + dir
//! fsync per write), receiver checkpoints of verified/reserved leaf sets (`state.cbor`,
//! written only after the `.synkpart` data they claim is fsynced), and a `load` used at
//! start-up to resume. This trait grows those methods; the engine already calls it at
//! the right places.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use synk_proto::identity::DeviceKey;
use synk_proto::ids::TransferId;
use synk_proto::peer::Offer;

/// Store failure.
#[derive(Debug, thiserror::Error)]
#[error("transfer store: {0}")]
pub struct StoreError(pub String);

/// Sender-side lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutgoingStatus {
    /// Offered, no answer yet.
    Offered,
    /// Accepted by the receiver.
    Accepted,
    /// Accepted but deferred by the receiver.
    Deferred,
    /// Every file delivered.
    Delivered,
    /// Cancelled; kept as a tombstone until `CancelAck`.
    Cancelled,
}

/// Sender record: the offer and where each file is read from.
#[derive(Debug, Clone)]
pub struct OutgoingRecord {
    /// The offer as sent.
    pub offer: Offer,
    /// Receiver device key.
    pub peer: DeviceKey,
    /// Source path per file (platform references arrive with task 17).
    pub sources: Vec<PathBuf>,
    /// Lifecycle.
    pub status: OutgoingStatus,
}

/// Receiver-side lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncomingStatus {
    /// Accepted; pulling.
    Accepted,
    /// Accepted but deferred.
    Deferred,
    /// Every file saved; waiting for `DeliveredAck`.
    Saved,
    /// Cancelled; kept as a tombstone until `CancelAck`.
    Cancelled,
}

/// Receiver record: the accepted offer and where each file goes.
#[derive(Debug, Clone)]
pub struct IncomingRecord {
    /// The offer as received.
    pub offer: Offer,
    /// Sender device key.
    pub peer: DeviceKey,
    /// Save directory.
    pub save_dir: PathBuf,
    /// Sanitised, collision-free name per file.
    pub names: Vec<String>,
    /// Lifecycle.
    pub status: IncomingStatus,
}

/// Transfer state storage.
pub trait TransferStore: Send + Sync + fmt::Debug {
    /// Writes (or replaces) a sender record.
    fn save_outgoing(&self, id: TransferId, record: &OutgoingRecord) -> Result<(), StoreError>;
    /// Writes (or replaces) a receiver record.
    fn save_incoming(&self, id: TransferId, record: &IncomingRecord) -> Result<(), StoreError>;
    /// Writes a manifest (leaf CVs) of file `file_index`, already verified against its
    /// root on the receiver.
    fn save_manifest(&self, id: TransferId, file_index: u32, cvs: &[u8]) -> Result<(), StoreError>;
    /// Removes everything recorded for the transfer.
    fn remove(&self, id: TransferId) -> Result<(), StoreError>;
}

#[derive(Debug, Default)]
struct MemoryState {
    outgoing: HashMap<TransferId, OutgoingRecord>,
    incoming: HashMap<TransferId, IncomingRecord>,
    manifests: HashMap<(TransferId, u32), Vec<u8>>,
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

impl TransferStore for MemoryStore {
    fn save_outgoing(&self, id: TransferId, record: &OutgoingRecord) -> Result<(), StoreError> {
        self.with(|s| s.outgoing.insert(id, record.clone()));
        Ok(())
    }

    fn save_incoming(&self, id: TransferId, record: &IncomingRecord) -> Result<(), StoreError> {
        self.with(|s| s.incoming.insert(id, record.clone()));
        Ok(())
    }

    fn save_manifest(&self, id: TransferId, file_index: u32, cvs: &[u8]) -> Result<(), StoreError> {
        self.with(|s| s.manifests.insert((id, file_index), cvs.to_vec()));
        Ok(())
    }

    fn remove(&self, id: TransferId) -> Result<(), StoreError> {
        self.with(|s| {
            s.outgoing.remove(&id);
            s.incoming.remove(&id);
            s.manifests.retain(|(t, _), _| *t != id);
        });
        Ok(())
    }
}
