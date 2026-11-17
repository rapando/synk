//! Wires the transfer-report outbox (`synk_core::report`) to the app: the sink sends
//! through the app's current server link. Best effort: with no registered link a
//! report waits in the outbox.

use std::path::Path;
use std::sync::{Arc, Weak};

use synk_core::report::{ReportFailure, ReportSink};
pub(crate) use synk_core::report::{ReportQueue, unix_now};
use synk_proto::api::TransferReportRequest;

use super::App;

/// Sends through whatever link the app has at that moment.
pub(crate) struct AppSink(Weak<App>);

impl AppSink {
    #[cfg(test)]
    pub(crate) fn new(app: Weak<App>) -> Self {
        Self(app)
    }
}

impl ReportSink for AppSink {
    async fn send(&self, report: &TransferReportRequest) -> Result<(), ReportFailure> {
        let later = ReportFailure::Transient {
            retry_after_secs: None,
        };
        let link = self
            .0
            .upgrade()
            .and_then(|app| app.link())
            .filter(|l| l.keys().is_registered())
            .ok_or(later)?;
        ReportSink::send(&link, report).await
    }
}

/// Opens the outbox in `dir`. If the directory cannot be used the queue runs in
/// memory for this run: reports are optional and must never fail the app.
pub(crate) fn open(dir: &Path, app: Weak<App>) -> Arc<ReportQueue<AppSink>> {
    match ReportQueue::open(dir, AppSink(app.clone())) {
        Ok(q) => Arc::new(q),
        Err(e) => {
            tracing::warn!(error = %e, "the report outbox could not be opened; reports are kept in memory this run");
            Arc::new(ReportQueue::in_memory(AppSink(app)))
        }
    }
}
