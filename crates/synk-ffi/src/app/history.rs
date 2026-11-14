//! Writes history records in the background, in order, latest state per transfer.
//!
//! The event pump must not wait for the disk, so changes are queued here: for each
//! transfer only the newest record (or its deletion) is kept, and one task writes them
//! one batch at a time on the blocking pool. [`HistoryWriter::flush`] waits until the
//! queue is empty (shutdown).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use synk_core::history::{HistoryRecord, HistoryStore};
use synk_proto::ids::TransferId;
use tokio::sync::Notify;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
pub(crate) struct HistoryWriter {
    store: HistoryStore,
    /// `Some`: write this record; `None`: delete.
    pending: Mutex<HashMap<TransferId, Option<HistoryRecord>>>,
    /// Serialises batches (the writer task and `flush`).
    writing: tokio::sync::Mutex<()>,
    wake: Notify,
}

impl HistoryWriter {
    pub(crate) fn new(store: HistoryStore) -> Arc<Self> {
        let w = Arc::new(Self {
            store,
            pending: Mutex::new(HashMap::new()),
            writing: tokio::sync::Mutex::new(()),
            wake: Notify::new(),
        });
        let task = w.clone();
        super::runtime::runtime().spawn(async move {
            loop {
                task.wake.notified().await;
                task.write_batch().await;
            }
        });
        w
    }

    pub(crate) fn put(&self, records: Vec<HistoryRecord>) {
        if records.is_empty() {
            return;
        }
        let mut p = lock(&self.pending);
        for r in records {
            p.insert(r.id, Some(r));
        }
        drop(p);
        self.wake.notify_one();
    }

    pub(crate) fn remove(&self, ids: &[TransferId]) {
        let mut p = lock(&self.pending);
        for id in ids {
            p.insert(*id, None);
        }
        drop(p);
        self.wake.notify_one();
    }

    async fn write_batch(&self) {
        let _serial = self.writing.lock().await;
        let batch = std::mem::take(&mut *lock(&self.pending));
        if batch.is_empty() {
            return;
        }
        let store = self.store.clone();
        let r = tokio::task::spawn_blocking(move || {
            for (id, rec) in batch {
                let r = match rec {
                    Some(rec) => store.put(&rec),
                    None => store.remove(&id).map(|_| ()),
                };
                if let Err(e) = r {
                    tracing::warn!(error = %e, "could not write the transfer history");
                }
            }
        })
        .await;
        if r.is_err() {
            tracing::warn!("the history writer stopped");
        }
    }

    /// Waits until everything queued so far is on disk.
    pub(crate) async fn flush(&self) {
        while !lock(&self.pending).is_empty() {
            self.write_batch().await;
        }
        // A batch taken by the writer task may still be in flight.
        let _done = self.writing.lock().await;
    }
}
