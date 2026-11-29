//! Builds the transfer reports (PROTOCOL §8.2 "Transfer reports") for a transfer that
//! reached a terminal state: one per file, with the per-file id both devices derive.
//! Contents are never part of a report.

use synk_core::history::{FileOutcome, HistoryDirection};
use synk_core::report::file_transfer_id;
use synk_core::{Route, TransferState};
use synk_proto::api::{ReportDirection, ReportOutcome, ReportRoute, TransferReportRequest};

use super::Entry;

/// Longest file name the server accepts, in characters.
const MAX_NAME_CHARS: usize = 255;

/// The name as the server accepts it: no control characters, at most 255 characters.
/// `None` when nothing is left.
fn report_name(name: &str) -> Option<String> {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    (!cleaned.trim().is_empty()).then_some(cleaned)
}

fn route_of(entry: &Entry) -> ReportRoute {
    match entry.route {
        Some(Route::Direct) => ReportRoute::Direct,
        Some(Route::Relayed) => ReportRoute::Relayed,
        Some(Route::Held) => ReportRoute::Held,
        // No route was ever reported: a transfer that failed before connecting. The
        // field is required; a held transfer is the one case where it is known.
        None if entry.hold.is_some() => ReportRoute::Held,
        None => ReportRoute::Direct,
    }
}

impl Entry {
    /// The reports for this transfer, which has just reached the terminal `state`
    /// (`finished_ms`: Unix milliseconds). Files cancelled before anything moved are
    /// left out.
    pub(super) fn file_reports(
        &self,
        state: TransferState,
        finished_ms: i64,
    ) -> Vec<TransferReportRequest> {
        let rec = &self.rec;
        // Guest transfers never touch the server (SPEC §4 "Guest receive").
        if synk_core::guest::is_guest_peer(&rec.peer) {
            return Vec::new();
        }
        let started_ms = self
            .stages
            .moving_since
            .map_or(rec.created_at, |(at, _)| at)
            .min(finished_ms);
        let moving_ms = self.stages.durations().1.filter(|d| *d > 0);
        let duration_ms = u64::try_from(moving_ms.unwrap_or(finished_ms - started_ms)).unwrap_or(0);
        let started = self.stages.moving_since.is_some();
        let total: u64 = rec.files.iter().map(|f| f.size).sum();
        let (direction, success) = match rec.direction {
            HistoryDirection::Outgoing => (ReportDirection::Sent, ReportOutcome::Delivered),
            HistoryDirection::Incoming => (ReportDirection::Received, ReportOutcome::Saved),
        };
        let route = route_of(self);
        let files = u64::try_from(rec.files.len()).unwrap_or(1).max(1);
        let mut out = Vec::new();
        for (i, f) in rec.files.iter().enumerate() {
            let outcome = match f.outcome {
                FileOutcome::Done => success,
                FileOutcome::Failed { .. } => ReportOutcome::Failed,
                FileOutcome::Pending | FileOutcome::Unknown => match state {
                    TransferState::Cancelled { .. } if !started => continue,
                    TransferState::Cancelled { .. } => ReportOutcome::Cancelled,
                    TransferState::Expired => ReportOutcome::Expired,
                    _ => ReportOutcome::Failed,
                },
            };
            let Some(file_name) = report_name(&f.name) else {
                continue;
            };
            let Ok(index) = u32::try_from(i) else { break };
            // The measured time is for the whole transfer; a file gets its share by size.
            let file_ms = if total == 0 {
                duration_ms / files
            } else {
                u64::try_from(u128::from(duration_ms) * u128::from(f.size) / u128::from(total))
                    .unwrap_or(0)
            };
            let avg = (outcome == success && file_ms > 0).then(|| {
                u64::try_from(u128::from(f.size) * 1000 / u128::from(file_ms)).unwrap_or(u64::MAX)
            });
            out.push(TransferReportRequest {
                transfer_id: file_transfer_id(&rec.id, index),
                direction,
                peer: rec.peer_username.clone(),
                file_name,
                size_bytes: f.size,
                route,
                started_at: started_ms.div_euclid(1000),
                finished_at: finished_ms
                    .div_euclid(1000)
                    .max(started_ms.div_euclid(1000)),
                duration_ms: file_ms,
                avg_bytes_per_sec: avg,
                outcome,
            });
        }
        out
    }
}
