//! `GET /healthz`: 200 when the database answers.

use axum::extract::State;
use axum::http::StatusCode;

use crate::error::ApiErr;
use crate::state::AppState;

pub(super) async fn healthz(State(state): State<AppState>) -> Result<&'static str, ApiErr> {
    sqlx::query("SELECT 1")
        .execute(&state.db)
        .await
        .map_err(|e| {
            tracing::warn!(
                kind = crate::error::db_error_kind(&e),
                "health check failed"
            );
            ApiErr::new(
                StatusCode::SERVICE_UNAVAILABLE,
                synk_proto::api::ApiErrorCode::Internal,
                "database unavailable",
            )
        })?;
    Ok("ok")
}
