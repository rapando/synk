//! Downloading from the hold store (`docs/PROTOCOL.md` §7.3, receiver side).
//!
//! The receiving task ([`super::receive`]) runs a few of these workers in place of the
//! lanes of a connection. They share everything else with the direct route: the same
//! schedule hands out leaf ranges (only leaves inside the persisted reservation), every
//! leaf is verified against the file's manifest before it is written into the
//! `.synkpart`, and the same checkpoints and whole-file check follow. So a leaf fetched
//! here is never asked of the sender, and the other way round.
//!
//! A range of leaves is one ranged `GET` (whole sealed leaves of one segment). The body
//! is read as it arrives and cut into sealed leaves of known length, so each leaf is
//! opened (ChaCha20-Poly1305, bound to its index, length, and the file's content key),
//! verified, written, and counted on its own: a download that breaks loses the leaf it
//! was in, nothing more.
//!
//! What the server sends is untrusted. A leaf that does not open or does not match its
//! chaining value is dropped and asked for again, at most three times, like a bad leaf
//! on a connection; the task then stops using the hold store for the transfer.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use synk_proto::chunking::HOLD_AEAD_TAG_LEN;
use synk_proto::ids::HoldId;
use synk_proto::peer::LeafRange;

use super::hold::{HoldBody, HoldError, Runtime, Sample, is_slow};
use super::hold_crypto::LeafCipher;
use super::receive::{Next, Shared};
use super::{Inner, TransferError, lock};
use crate::net::NetError;

/// A hold one file can be fetched from.
#[derive(Debug)]
pub(crate) struct Source {
    pub hold_id: HoldId,
    pub cipher: LeafCipher,
}

fn from_hold(e: HoldError) -> TransferError {
    match e {
        // Shown as Paused; the task tries again with backoff or when the link is back.
        HoldError::Unavailable(m) => TransferError::Net(NetError::Lost(m)),
        HoldError::Expired => TransferError::HoldExpired,
        HoldError::Gone
        | HoldError::Forbidden
        | HoldError::Conflict(_)
        | HoldError::QuotaExceeded
        | HoldError::Rejected(_) => TransferError::HoldGone,
    }
}

/// Reads exactly `out.len()` bytes of `body`, keeping what a piece has beyond them in
/// `rest`. A body that ends early is a broken download.
async fn fill(
    body: &mut Box<dyn HoldBody>,
    rest: &mut bytes::Bytes,
    out: &mut [u8],
) -> Result<(), HoldError> {
    let mut at = 0;
    while at < out.len() {
        if rest.is_empty() {
            *rest = body
                .chunk()
                .await?
                .ok_or_else(|| HoldError::Unavailable("the download ended early".into()))?;
            continue;
        }
        let n = rest.len().min(out.len() - at);
        out[at..at + n].copy_from_slice(&rest.split_to(n));
        at += n;
    }
    Ok(())
}

/// Fetches leaves `leaves` of file `fi` (all in hold segment `segment`) with one ranged
/// download. Each leaf is settled on its own; on an error the leaves not reached are
/// handed back to the schedule untouched.
#[allow(clippy::too_many_arguments)]
async fn fetch_run(
    inner: &Arc<Inner>,
    rt: &Runtime,
    sh: &Arc<Shared>,
    source: &Arc<Source>,
    fi: u32,
    segment: u64,
    leaves: Range<u64>,
    buf: &mut Vec<u8>,
) -> Result<(), TransferError> {
    let layout = sh.files[fi as usize].layout;
    let put_back = |from: u64| {
        sh.requeue_quiet(vec![LeafRange {
            file_index: fi,
            start: from,
            end: leaves.end,
        }]);
    };
    let range = match (
        layout.held_leaf_range(leaves.start),
        layout.held_leaf_range(leaves.end - 1),
    ) {
        (Some((s1, first)), Some((s2, last))) if s1 == segment && s2 == segment => {
            first.start..last.end
        }
        _ => {
            put_back(leaves.start);
            return Err(TransferError::Protocol(
                "leaf range outside its segment".into(),
            ));
        }
    };
    let mut body = match rt.service.get_segment(source.hold_id, segment, range).await {
        Ok(body) => body,
        Err(e) => {
            put_back(leaves.start);
            return Err(from_hold(e));
        }
    };
    let mut rest = bytes::Bytes::new();
    for leaf in leaves.clone() {
        let len = layout.leaf_len(leaf).unwrap_or(0);
        let sealed_len = (len + HOLD_AEAD_TAG_LEN) as usize;
        buf.resize(sealed_len, 0);
        if let Err(e) = fill(&mut body, &mut rest, buf).await {
            put_back(leaf);
            return Err(from_hold(e));
        }
        let (sh2, source2) = (sh.clone(), source.clone());
        let mut taken = std::mem::take(buf);
        let settled = inner
            .blocking(move || {
                // Opened first (wrong key, index, length, or any changed bit fails),
                // then verified against the manifest like every leaf, then written.
                let good = match source2.cipher.open(&layout, leaf, &mut taken) {
                    Ok(()) => sh2.verify_and_write(fi, leaf, &taken),
                    Err(_) => Ok(false),
                };
                (taken, good)
            })
            .await;
        let good = match settled {
            Ok((back, good)) => {
                *buf = back;
                good
            }
            Err(e) => {
                put_back(leaf);
                return Err(TransferError::Io(e));
            }
        };
        match good {
            Ok(true) => {
                if sh.wants_leaf(fi, leaf) {
                    sh.leaf_held(len);
                    if let Some(observer) = &inner.cfg.observer {
                        observer.hold_leaf_downloaded(sh.id, fi, leaf, sealed_len as u64);
                    }
                }
                sh.leaf_ok(fi, leaf, len, sealed_len as u64);
            }
            Ok(false) => {
                // Counted; after three more tries the pull ends with a verification
                // error and the task stops trusting the hold store for this transfer.
                if let Err(e) = sh.requeue(fi, &[leaf]) {
                    put_back(leaf + 1);
                    return Err(e);
                }
            }
            Err(e) => {
                put_back(leaf);
                return Err(e);
            }
        }
    }
    Ok(())
}

/// One download worker, number `index` of the pull: takes leaf ranges from the
/// schedule and fetches them. Ends when nothing is left to ask for; returns its index.
/// Every request that succeeded is added to `stats` (for the pull's adaptive window).
pub(crate) async fn worker(
    inner: Arc<Inner>,
    rt: Arc<Runtime>,
    sh: Arc<Shared>,
    sources: Arc<HashMap<u32, Arc<Source>>>,
    index: usize,
    stats: Arc<Mutex<Sample>>,
) -> Result<usize, TransferError> {
    // Counted as active until the worker is gone, so shutdown waits for its last write.
    let _active = inner.active.enter();
    let mut buf = Vec::new();
    loop {
        // Registered before looking at the schedule, so no wake-up is missed.
        let notified = sh.work.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let items = match sh.next(index) {
            Next::Batch(items) => items,
            Next::Wait => {
                notified.await;
                continue;
            }
            Next::Done | Next::Retire => return Ok(index),
        };
        // Cut at segment boundaries: one download never crosses a stored object.
        let mut runs: Vec<(u32, u64, Range<u64>)> = Vec::new();
        for item in &items {
            let mut start = item.start;
            while start < item.end {
                let segment = start / synk_proto::chunking::HOLD_LEAVES_PER_SEGMENT;
                let segment_end = (segment + 1) * synk_proto::chunking::HOLD_LEAVES_PER_SEGMENT;
                let end = item.end.min(segment_end);
                runs.push((item.file_index, segment, start..end));
                start = end;
            }
        }
        let started = Instant::now();
        let mut failed = None;
        for (n, (fi, segment, leaves)) in runs.iter().enumerate() {
            let result = match sources.get(fi) {
                Some(source) => {
                    fetch_run(
                        &inner,
                        &rt,
                        &sh,
                        source,
                        *fi,
                        *segment,
                        leaves.clone(),
                        &mut buf,
                    )
                    .await
                }
                None => {
                    // Not a file of this pull (cannot happen: only they are queued).
                    Err(TransferError::Protocol(
                        "leaf of a file without a hold".into(),
                    ))
                }
            };
            if let Err(e) = result {
                // What this request still owed goes back before it counts as done.
                let rest: Vec<LeafRange> = runs[n + 1..]
                    .iter()
                    .map(|(fi, _, r)| LeafRange {
                        file_index: *fi,
                        start: r.start,
                        end: r.end,
                    })
                    .collect();
                sh.requeue_quiet(rest);
                failed = Some(e);
                break;
            }
        }
        sh.batch_done();
        if let Some(e) = failed {
            return Err(e);
        }
        let bytes: u64 = runs
            .iter()
            .filter_map(|(fi, _, leaves)| {
                let layout = sh.files.get(*fi as usize)?.layout;
                Some(
                    leaves
                        .clone()
                        .filter_map(|leaf| layout.leaf_len(leaf))
                        .sum::<u64>(),
                )
            })
            .sum();
        lock(&stats).add(Sample {
            completed: 1,
            bytes,
            slow: usize::from(is_slow(bytes, started.elapsed())),
            ..Sample::default()
        });
    }
}
