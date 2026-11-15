//! Every non-2xx response is an [`ApiError`] body (PROTOCOL §8.2). Handlers return
//! [`ApiErr`]; [`ApiJson`] replaces axum's `Json` extractor so that malformed or
//! oversized bodies also answer with an `ApiError`.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Request};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;
use synk_proto::api::{ApiError, ApiErrorCode};

/// An error response. The message must never contain keys, tokens, nonces, signatures,
/// or usernames (it may be logged by clients).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiErr {
    /// HTTP status.
    pub status: StatusCode,
    /// Body.
    pub body: ApiError,
}

impl ApiErr {
    /// Any code with an explicit status.
    pub fn new(status: StatusCode, code: ApiErrorCode, message: impl Into<String>) -> Self {
        Self {
            status,
            body: ApiError {
                code,
                message: message.into(),
                retry_after_secs: None,
            },
        }
    }

    /// 400 `bad_request`.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest, message)
    }

    /// 401 `unauthorized`.
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            ApiErrorCode::Unauthorized,
            message,
        )
    }

    /// 403 `not_approved`: the account is pending, rejected, or disabled.
    pub fn not_approved() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            ApiErrorCode::NotApproved,
            "this account is not approved",
        )
    }

    /// 404 `not_found`.
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, ApiErrorCode::NotFound, "not found")
    }

    /// 409 `conflict`.
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, ApiErrorCode::Conflict, message)
    }

    /// 410 `expired`.
    pub fn expired(message: impl Into<String>) -> Self {
        Self::new(StatusCode::GONE, ApiErrorCode::Expired, message)
    }

    /// 413 `payload_too_large`.
    pub fn payload_too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            ApiErrorCode::PayloadTooLarge,
            "request body too large",
        )
    }

    /// 429 `rate_limited` with `retry_after_secs` (also sent as `Retry-After`).
    pub fn rate_limited(retry_after_secs: u32) -> Self {
        let mut e = Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            ApiErrorCode::RateLimited,
            "too many requests",
        );
        e.body.retry_after_secs = Some(retry_after_secs.max(1));
        e
    }

    /// 400 `unsupported_version`.
    pub fn unsupported_version(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::UnsupportedVersion,
            message,
        )
    }

    /// 500 `internal`. Callers log the cause (without secrets) before returning this.
    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiErrorCode::Internal,
            "internal error",
        )
    }
}

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        let retry = self.body.retry_after_secs;
        let mut res = (self.status, Json(self.body)).into_response();
        if let Some(secs) = retry {
            res.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(secs));
        }
        res
    }
}

impl From<sqlx::Error> for ApiErr {
    fn from(e: sqlx::Error) -> Self {
        // Database error text can quote row values (keys, usernames), so only the
        // error class and SQLSTATE are logged.
        let code = match &e {
            sqlx::Error::Database(db) => db.code().map(|c| c.into_owned()),
            _ => None,
        };
        tracing::error!(kind = db_error_kind(&e), sqlstate = ?code, "database error");
        Self::internal()
    }
}

/// A short, value-free name for a sqlx error.
pub(crate) fn db_error_kind(e: &sqlx::Error) -> &'static str {
    match e {
        sqlx::Error::Database(_) => "database",
        sqlx::Error::PoolTimedOut => "pool_timed_out",
        sqlx::Error::PoolClosed => "pool_closed",
        sqlx::Error::Io(_) => "io",
        sqlx::Error::Tls(_) => "tls",
        sqlx::Error::Protocol(_) => "protocol",
        sqlx::Error::RowNotFound => "row_not_found",
        sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_) => "decode",
        _ => "other",
    }
}

/// `Json<T>` whose rejections are [`ApiErr`]s.
#[derive(Debug, Clone, Copy, Default)]
pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiErr;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(Self(v)),
            Err(rejection) => Err(json_rejection(rejection)),
        }
    }
}

fn json_rejection(r: JsonRejection) -> ApiErr {
    if r.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return ApiErr::payload_too_large();
    }
    match r {
        JsonRejection::MissingJsonContentType(_) => {
            ApiErr::bad_request("expected Content-Type: application/json")
        }
        // serde's message names the field and the rule ("username is not normalised"),
        // and only echoes what the caller sent.
        other => ApiErr::bad_request(other.body_text()),
    }
}

impl<T: serde::Serialize> IntoResponse for ApiJson<T> {
    fn into_response(self) -> Response {
        Json(self.0).into_response()
    }
}
