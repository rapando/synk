//! Transfer reports (PROTOCOL §8.2 "Transfer reports"): `POST /v1/transfers/report`.
//! With the owner's decision, apps tell the server the file name, type, size, route,
//! timing and outcome of finished transfers so the administrator can see them; file
//! contents and keys are never part of it. The reporter is always the session's
//! device; the body never names it.

use axum::extract::State;
use axum::http::StatusCode;
use synk_proto::api::TransferReportRequest;

use crate::auth::Authed;
use crate::db;
use crate::db::transfer_reports::NewReport;
use crate::error::{ApiErr, ApiJson};
use crate::state::AppState;

/// Longest file name, in characters.
pub const MAX_FILE_NAME_CHARS: usize = 255;
/// Longest extension kept, in characters.
const MAX_EXT_CHARS: usize = 16;
/// A report may not claim to have finished more than this far in the future.
const MAX_CLOCK_SKEW_SECS: i64 = 86_400;
/// Longest transfer a report may claim (one year).
const MAX_DURATION_MS: u64 = 365 * 86_400 * 1000;

/// The lowercase extension of `name` without the dot: ASCII letters and digits only,
/// at most 16 of them, and not a leading-dot name. Empty when there is none.
pub fn extension_of(name: &str) -> String {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return String::new();
    };
    if stem.is_empty()
        || ext.is_empty()
        || ext.chars().count() > MAX_EXT_CHARS
        || !ext.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return String::new();
    }
    ext.to_ascii_lowercase()
}

/// `POST /v1/transfers/report` → 204 (also for a repeat of an already stored report).
pub(super) async fn report(
    State(state): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<TransferReportRequest>,
) -> Result<StatusCode, ApiErr> {
    state.limiter.check(
        "transfer_report_device",
        state.config.rate_limits.transfer_report_device,
        &authed.device_id.to_be_bytes(),
    )?;
    let chars = req.file_name.chars().count();
    if chars == 0 || chars > MAX_FILE_NAME_CHARS || req.file_name.chars().any(char::is_control) {
        return Err(ApiErr::bad_request(
            "file_name must be 1 to 255 characters without control characters",
        ));
    }
    let now = state.now();
    if req.started_at < 0
        || req.finished_at < req.started_at
        || req.finished_at > now + MAX_CLOCK_SKEW_SECS
    {
        return Err(ApiErr::bad_request(
            "started_at and finished_at are not plausible",
        ));
    }
    let size =
        i64::try_from(req.size_bytes).map_err(|_| ApiErr::bad_request("size_bytes too large"))?;
    if req.duration_ms > MAX_DURATION_MS {
        return Err(ApiErr::bad_request("duration_ms too large"));
    }
    let duration_ms =
        i64::try_from(req.duration_ms).map_err(|_| ApiErr::bad_request("duration_ms too large"))?;
    let avg = match req.avg_bytes_per_sec {
        Some(v) => {
            i64::try_from(v).map_err(|_| ApiErr::bad_request("avg_bytes_per_sec too large"))?
        }
        None if duration_ms > 0 => {
            i64::try_from(u128::from(req.size_bytes) * 1000 / u128::from(req.duration_ms))
                .unwrap_or(i64::MAX)
        }
        None => 0,
    };
    let row = NewReport {
        transfer_id: req.transfer_id,
        reporter: authed.device_id,
        peer: req.peer,
        direction: req.direction,
        file_ext: extension_of(&req.file_name),
        file_name: req.file_name,
        size_bytes: size,
        route: req.route,
        started_at: req.started_at,
        finished_at: req.finished_at,
        duration_ms,
        avg_bytes_per_sec: avg,
        outcome: req.outcome,
        reported_at: now,
    };
    let added = db::transfer_reports::insert(&state.db, &row).await?;
    tracing::debug!(device_id = authed.device_id, added, "transfer report");
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::extension_of;

    #[test]
    fn extensions() {
        assert_eq!(extension_of("Photo.JPG"), "jpg");
        assert_eq!(extension_of("a.tar.gz"), "gz");
        assert_eq!(extension_of(".bashrc"), "");
        assert_eq!(extension_of("noext"), "");
        assert_eq!(extension_of("trailing."), "");
        assert_eq!(extension_of("x.<script>"), "");
        assert_eq!(extension_of("x.abcdefghijklmnopq"), "");
    }
}
