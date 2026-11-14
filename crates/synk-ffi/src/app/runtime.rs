//! The engine's own Tokio runtime and the panic edge.
//!
//! Every engine, link, and app task runs on [`runtime`], a multi-thread runtime that
//! lives for the process. It does not depend on the Dart isolate: when the isolate dies
//! (hot restart, Android activity recreation) the engine keeps running and a new
//! isolate re-attaches. Bridge calls run their body here through [`run`], which turns
//! a panic into [`SynkErrorCode::Internal`] instead of letting it cross the boundary.

use std::future::Future;
use std::sync::LazyLock;
use std::time::Duration;

use crate::api::types::{SynkError, SynkErrorCode};

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .thread_name("synk-engine")
        .enable_all()
        .build()
        // Without a runtime nothing can work; this fails only if the OS refuses threads.
        .unwrap_or_else(|e| panic!("cannot start the engine runtime: {e}"))
});

/// The engine runtime.
pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    &RUNTIME
}

/// Runs `fut` on the engine runtime; a panic becomes an `Internal` error.
pub(crate) async fn run<T, F>(fut: F) -> Result<T, SynkError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, SynkError>> + Send + 'static,
{
    match runtime().spawn(fut).await {
        Ok(r) => r,
        Err(e) if e.is_panic() => {
            tracing::error!("a bridge call panicked");
            Err(SynkError::new(
                SynkErrorCode::Internal,
                "internal error (caught a panic)",
            ))
        }
        Err(_) => Err(SynkError::new(
            SynkErrorCode::ShutDown,
            "the engine stopped",
        )),
    }
}

/// Waits for `fut` from synchronous code (a [`synk_core::SecretStore`] write that needs a
/// Dart callback). The future runs on the engine runtime; this thread blocks, telling
/// Tokio first when it is one of its worker threads. `None` on timeout or panic.
pub(crate) fn block_on_engine<T, F>(fut: F, timeout: Duration) -> Option<T>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    let task = runtime().spawn(async move {
        let _ = tx.send(tokio::time::timeout(timeout, fut).await.ok());
    });
    let wait = move || rx.recv().ok().flatten();
    let out = match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(wait)
        }
        _ => wait(),
    };
    task.abort();
    out
}

impl SynkError {
    /// An error with this code and text.
    pub(crate) fn new(code: SynkErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retry_after_secs: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panics_become_internal_errors() {
        let r: Result<(), SynkError> = runtime().block_on(run(async {
            if std::hint::black_box(true) {
                panic!("boom");
            }
            Ok(())
        }));
        assert_eq!(r.map_err(|e| e.code), Err(SynkErrorCode::Internal));
        let ok = runtime().block_on(run(async { Ok(5) }));
        assert_eq!(ok, Ok(5));
    }

    #[test]
    fn blocking_waits_work_inside_and_outside_the_runtime() {
        assert_eq!(
            block_on_engine(async { 7 }, Duration::from_secs(5)),
            Some(7)
        );
        let inside = runtime().block_on(async {
            tokio::spawn(async { block_on_engine(async { 8 }, Duration::from_secs(5)) })
                .await
                .ok()
                .flatten()
        });
        assert_eq!(inside, Some(8));
        let late = block_on_engine(
            async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                1
            },
            Duration::from_millis(50),
        );
        assert_eq!(late, None);
    }
}
