//! `transfer_reports`: what apps report about finished transfers, for the admin
//! dashboard (`migrations/0008_transfer_reports.sql`). Never contents.

use sqlx::PgPool;
use synk_proto::api::{ReportDirection, ReportOutcome, ReportRoute};
use synk_proto::ids::TransferId;
use synk_proto::username::Username;

use crate::error::ApiErr;

/// A validated report, ready to store.
#[derive(Debug, Clone)]
pub struct NewReport {
    /// Client-chosen per-file transfer id.
    pub transfer_id: TransferId,
    /// `devices.id` of the reporter (from the session).
    pub reporter: i64,
    /// The peer's username, resolved to an active device if one has it.
    pub peer: Option<Username>,
    /// Reporter's side.
    pub direction: ReportDirection,
    /// File name (already checked).
    pub file_name: String,
    /// Lowercase extension without the dot.
    pub file_ext: String,
    /// Bytes.
    pub size_bytes: i64,
    /// Route.
    pub route: ReportRoute,
    /// Start, Unix seconds.
    pub started_at: i64,
    /// End, Unix seconds.
    pub finished_at: i64,
    /// Duration.
    pub duration_ms: i64,
    /// Average speed.
    pub avg_bytes_per_sec: i64,
    /// Outcome.
    pub outcome: ReportOutcome,
    /// When the server received it.
    pub reported_at: i64,
}

fn direction(d: ReportDirection) -> &'static str {
    match d {
        ReportDirection::Sent => "sent",
        ReportDirection::Received => "received",
    }
}

fn route(r: ReportRoute) -> &'static str {
    match r {
        ReportRoute::Direct => "direct",
        ReportRoute::Relayed => "relayed",
        ReportRoute::Held => "held",
    }
}

fn outcome(o: ReportOutcome) -> &'static str {
    match o {
        ReportOutcome::Delivered => "delivered",
        ReportOutcome::Saved => "saved",
        ReportOutcome::Failed => "failed",
        ReportOutcome::Cancelled => "cancelled",
        ReportOutcome::Expired => "expired",
    }
}

/// Stores a report; a repeat of the same (transfer id, reporter) is ignored. Returns
/// whether a row was added.
pub async fn insert(db: &PgPool, r: &NewReport) -> Result<bool, ApiErr> {
    let done = sqlx::query(
        "INSERT INTO transfer_reports
           (transfer_id, reporter_device, peer_device, direction, file_name, file_ext,
            size_bytes, route, started_at, finished_at, duration_ms, avg_bytes_per_sec,
            outcome, reported_at)
         VALUES ($1, $2,
                 (SELECT id FROM devices
                  WHERE released_at IS NULL AND username = $3 AND id <> $2),
                 $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
         ON CONFLICT (transfer_id, reporter_device) DO NOTHING",
    )
    .bind(r.transfer_id.as_bytes().as_slice())
    .bind(r.reporter)
    .bind(r.peer.as_ref().map(Username::as_str))
    .bind(direction(r.direction))
    .bind(&r.file_name)
    .bind(&r.file_ext)
    .bind(r.size_bytes)
    .bind(route(r.route))
    .bind(r.started_at)
    .bind(r.finished_at)
    .bind(r.duration_ms)
    .bind(r.avg_bytes_per_sec)
    .bind(outcome(r.outcome))
    .bind(r.reported_at)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// One report as the Transfers page shows it.
#[derive(Debug, Clone)]
pub struct ReportRow {
    /// Sender's username (`None`: unknown or deleted).
    pub sender: Option<String>,
    /// Receiver's username (`None`: unknown or deleted).
    pub receiver: Option<String>,
    /// Who reported it.
    pub reporter: String,
    /// File name as reported (untrusted text).
    pub file_name: String,
    /// Lowercase extension.
    pub file_ext: String,
    /// Bytes.
    pub size_bytes: i64,
    /// `direct` / `relayed` / `held`.
    pub route: String,
    /// Milliseconds.
    pub duration_ms: i64,
    /// Bytes per second.
    pub avg_bytes_per_sec: i64,
    /// `delivered` / `saved` / `failed` / `cancelled` / `expired`.
    pub outcome: String,
    /// When the server got it, Unix seconds.
    pub reported_at: i64,
}

type Raw = (
    String,
    String,
    Option<String>,
    String,
    String,
    i64,
    String,
    i64,
    i64,
    String,
    i64,
);

/// Reports newest first, optionally only those where `username` (normalised) is the
/// reporter or the peer. `limit + 1` rows are read by the caller's choice of `limit`.
pub async fn list(
    db: &PgPool,
    username: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Vec<ReportRow>, ApiErr> {
    let rows: Vec<Raw> = sqlx::query_as(
        "SELECT r.direction, rep.username, peer.username, r.file_name, r.file_ext,
                r.size_bytes, r.route, r.duration_ms, r.avg_bytes_per_sec, r.outcome,
                r.reported_at
         FROM transfer_reports r
         JOIN devices rep ON rep.id = r.reporter_device
         LEFT JOIN devices peer ON peer.id = r.peer_device
         WHERE ($1::text IS NULL OR rep.username = $1 OR peer.username = $1)
         ORDER BY r.reported_at DESC, r.id DESC
         LIMIT $2 OFFSET $3",
    )
    .bind(username)
    .bind(limit)
    .bind(offset)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(dir, reporter, peer, file_name, file_ext, size, route, dur, avg, outcome, at)| {
                let (sender, receiver) = if dir == "sent" {
                    (Some(reporter.clone()), peer)
                } else {
                    (peer, Some(reporter.clone()))
                };
                ReportRow {
                    sender,
                    receiver,
                    reporter,
                    file_name,
                    file_ext,
                    size_bytes: size,
                    route,
                    duration_ms: dur,
                    avg_bytes_per_sec: avg,
                    outcome,
                    reported_at: at,
                }
            },
        )
        .collect())
}

/// Deletes reports received before `cutoff` (Unix seconds). Idempotent. Returns the
/// count.
pub async fn delete_older_than(db: &PgPool, cutoff: i64) -> Result<u64, sqlx::Error> {
    let r = sqlx::query("DELETE FROM transfer_reports WHERE reported_at < $1")
        .bind(cutoff)
        .execute(db)
        .await?;
    Ok(r.rows_affected())
}
