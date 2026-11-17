//! Hold store endpoints (PROTOCOL §7.3): an end-to-end-encrypted file waits here for an
//! offline receiver, for 24 hours after its upload completes.
//!
//! Access: only the sender uploads, completes, and cancels; only the receiver downloads
//! and confirms (the other party gets 403). Anyone else gets 404, as does the receiver
//! before the upload completes (it learns of a hold from `HoldReady`). Every read and
//! write checks the deadlines itself, so an expired hold is refused even when the
//! sweeper has not run yet.
//!
//! Logs carry hold ids (random, short form), sizes, and indices; never keys, tokens, or
//! object bytes.

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use futures_util::TryStreamExt;
use std::io;
use synk_proto::FromBase64;
use synk_proto::api::{
    ApiErrorCode, CreateHoldRequest, HoldDeliveredRequest, HoldList, HoldState, HoldStatus,
    OCTET_STREAM,
};
use synk_proto::chunking::{LEAF_LOG2_V1, LeafLayout};
use synk_proto::hold::{MAX_HEADER_LEN, MAX_RECEIPT_LEN};
use synk_proto::ids::HoldId;

use crate::auth::Authed;
use crate::crypto;
use crate::db::contacts;
use crate::db::holds::{self as db, CreateOutcome, HoldRow, ListRole, NewHold};
use crate::error::{ApiErr, ApiJson};
use crate::holds::delete_objects;
use crate::state::AppState;
use crate::storage::{ByteStream, ObjectKey, StorageError, drain_exact};

/// Most holds one list call returns (newest first).
const LIST_LIMIT: i64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Sender,
    Receiver,
}

fn forbidden(message: &str) -> ApiErr {
    ApiErr::new(StatusCode::FORBIDDEN, ApiErrorCode::Forbidden, message)
}

fn quota(status: StatusCode, message: &str) -> ApiErr {
    ApiErr::new(status, ApiErrorCode::QuotaExceeded, message)
}

fn storage_failed(e: &StorageError, op: &'static str) -> ApiErr {
    tracing::warn!(op, error = %e, "hold storage failed");
    ApiErr::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ApiErrorCode::Internal,
        "hold storage unavailable; retry later",
    )
}

fn limit(state: &AppState, authed: &Authed) -> Result<(), ApiErr> {
    state.limiter.check(
        "holds_device",
        state.config.rate_limits.holds_device,
        &authed.device_id.to_be_bytes(),
    )
}

/// The hold and the caller's role in it, or 404.
async fn load(state: &AppState, authed: &Authed, raw_id: &str) -> Result<(HoldRow, Role), ApiErr> {
    let id = HoldId::from_base64(raw_id).map_err(|_| ApiErr::not_found())?;
    let row = db::get(&state.db, &id)
        .await?
        .ok_or_else(ApiErr::not_found)?;
    if !row.devices_active {
        return Err(ApiErr::not_found());
    }
    let role = if row.sender_device == authed.device_id {
        Role::Sender
    } else if row.receiver_device == authed.device_id && row.completed_at.is_some() {
        Role::Receiver
    } else {
        return Err(ApiErr::not_found());
    };
    Ok((row, role))
}

fn require(role: Role, want: Role) -> Result<(), ApiErr> {
    match (role, want) {
        (a, b) if a == b => Ok(()),
        (_, Role::Sender) => Err(forbidden("only the sender can do this")),
        (_, Role::Receiver) => Err(forbidden("only the receiver can do this")),
    }
}

/// The error for a hold that is not in the state an operation needs.
fn wrong_state(state: HoldState) -> ApiErr {
    match state {
        HoldState::Expired => ApiErr::expired("hold expired"),
        HoldState::Ready => ApiErr::conflict("upload already complete"),
        HoldState::Uploading => ApiErr::conflict("upload not complete"),
        HoldState::Delivered => ApiErr::conflict("hold was delivered"),
        HoldState::Cancelled | HoldState::Unknown => ApiErr::conflict("hold was cancelled"),
    }
}

fn require_state(row: &HoldRow, state: &AppState, want: HoldState) -> Result<(), ApiErr> {
    match row.effective_state(state.hold_deadlines()) {
        s if s == want => Ok(()),
        s => Err(wrong_state(s)),
    }
}

fn layout(row: &HoldRow) -> Result<LeafLayout, ApiErr> {
    LeafLayout::new(row.size, row.leaf_log2).map_err(|_| {
        tracing::error!(hold = ?row.id, "stored hold layout is not valid");
        ApiErr::internal()
    })
}

fn parse_index(raw: &str) -> Result<u64, ApiErr> {
    raw.parse()
        .map_err(|_| ApiErr::bad_request("segment index must be a decimal number"))
}

/// Checks that `Content-Length` declares exactly `expected` bytes (so a wrong length
/// is refused before any byte is read).
fn check_length(headers: &HeaderMap, expected: u64) -> Result<(), ApiErr> {
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    match declared {
        None => Err(ApiErr::new(
            StatusCode::LENGTH_REQUIRED,
            ApiErrorCode::BadRequest,
            "Content-Length is required",
        )),
        Some(n) if n != expected => Err(ApiErr::bad_request(format!(
            "body must be exactly {expected} bytes"
        ))),
        Some(_) => Ok(()),
    }
}

/// The request body as a [`ByteStream`] (read as the storage consumes it; never
/// buffered whole here).
fn body_stream(body: Body) -> ByteStream {
    Box::pin(body.into_data_stream().map_err(io::Error::other))
}

/// Streams a body of exactly `expected` bytes (already declared by `Content-Length`)
/// into `key`, or, when `already_stored`, reads and checks it without rewriting the
/// object (stored objects are never rewritten; a repeat is a no-op).
async fn store_body(
    state: &AppState,
    key: ObjectKey,
    body: Body,
    expected: u64,
    already_stored: bool,
    op: &'static str,
) -> Result<(), ApiErr> {
    let body = body_stream(body);
    let result = if already_stored {
        drain_exact(body, expected).await
    } else {
        state.hold_storage.put_stream(key, expected, body).await
    };
    result.map_err(|e| match e {
        StorageError::Body(e) if e.kind() == io::ErrorKind::InvalidData => {
            ApiErr::bad_request(format!("body must be exactly {expected} bytes"))
        }
        StorageError::Body(_) => ApiErr::bad_request("body could not be read"),
        other => storage_failed(&other, op),
    })
}

/// After a write whose bookkeeping `UPDATE` matched nothing: the hold ended (or
/// completed) while the bytes were in flight. A terminal hold's objects are deleted
/// again so the late object does not linger; a ready hold is left alone (its object
/// under this key is the one that was counted).
async fn write_refused(state: &AppState, id: HoldId) -> ApiErr {
    let row = match db::get(&state.db, &id).await {
        Ok(Some(row)) => row,
        Ok(None) => return ApiErr::not_found(),
        Err(e) => return e,
    };
    let now = row.effective_state(state.hold_deadlines());
    if matches!(
        row.state,
        HoldState::Delivered | HoldState::Expired | HoldState::Cancelled
    ) && let Err(e) = state.hold_storage.delete_hold(id).await
    {
        tracing::warn!(hold = ?id, error = %e, "deleting a late hold object failed");
    }
    wrong_state(now)
}

/// `POST /v1/holds` → 201 [`HoldStatus`]. Quotas are checked here, before any data.
pub(super) async fn create(
    State(state): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<CreateHoldRequest>,
) -> Result<(StatusCode, ApiJson<HoldStatus>), ApiErr> {
    let cfg = &state.config.holds;
    state.limiter.check(
        "hold_create_device",
        state.config.rate_limits.hold_create_device,
        &authed.device_id.to_be_bytes(),
    )?;
    if req.leaf_log2 != LEAF_LOG2_V1 {
        return Err(ApiErr::bad_request(format!(
            "leaf_log2 must be {LEAF_LOG2_V1}"
        )));
    }
    let layout = LeafLayout::new(req.size, req.leaf_log2)
        .map_err(|_| ApiErr::bad_request("size is out of range"))?;
    if req.header_len == 0 || req.header_len as usize > MAX_HEADER_LEN {
        return Err(ApiErr::bad_request(format!(
            "header_len must be 1 to {MAX_HEADER_LEN}"
        )));
    }
    if req.size > cfg.max_file_bytes {
        return Err(quota(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file is larger than the hold limit per file",
        ));
    }
    let receiver = db::active_device_id(&state.db, &req.receiver_device_key).await?;
    let connected = match receiver {
        Some(r) if r != authed.device_id => {
            contacts::are_connected(&state.db, authed.device_id, r).await?
        }
        _ => false,
    };
    let (Some(receiver), true) = (receiver, connected) else {
        // Same answer for unknown keys and strangers.
        return Err(forbidden("the receiver is not a connected contact"));
    };
    let id = HoldId(crypto::random().map_err(|e| {
        tracing::error!(error = %e, "hold id generation failed");
        ApiErr::internal()
    })?);
    let new = NewHold {
        id,
        sender_device: authed.device_id,
        receiver_device: receiver,
        size: req.size,
        leaf_log2: req.leaf_log2,
        chunk_count: layout.segment_count(),
        header_len: req.header_len,
    };
    let d = state.hold_deadlines();
    match db::create(&state.db, &new, cfg.max_sender_bytes, d).await? {
        CreateOutcome::Created(row) => {
            tracing::info!(
                hold = ?id,
                sender = authed.device_id,
                receiver,
                size = req.size,
                chunks = new.chunk_count,
                "hold created"
            );
            Ok((StatusCode::CREATED, ApiJson(row.status(d))))
        }
        CreateOutcome::OverQuota { held } => {
            tracing::info!(
                sender = authed.device_id,
                held,
                size = req.size,
                "hold quota"
            );
            Err(quota(
                StatusCode::CONFLICT,
                "the sender's held files would exceed the hold limit per sender",
            ))
        }
    }
}

/// `GET /v1/holds?role=sender|receiver` → [`HoldList`].
pub(super) async fn list(
    State(state): State<AppState>,
    authed: Authed,
    RawQuery(query): RawQuery,
) -> Result<ApiJson<HoldList>, ApiErr> {
    limit(&state, &authed)?;
    let role = query
        .as_deref()
        .unwrap_or("")
        .split('&')
        .find_map(|kv| kv.strip_prefix("role="));
    let role = match role {
        Some("sender") => ListRole::Sender,
        Some("receiver") => ListRole::Receiver,
        _ => return Err(ApiErr::bad_request("role must be sender or receiver")),
    };
    let d = state.hold_deadlines();
    let rows = db::list(&state.db, authed.device_id, role, d.now, LIST_LIMIT).await?;
    Ok(ApiJson(HoldList {
        holds: rows.iter().map(|r| r.status(d)).collect(),
    }))
}

/// `GET /v1/holds/{hold_id}` → [`HoldStatus`] (sender, or receiver once complete).
pub(super) async fn status(
    State(state): State<AppState>,
    authed: Authed,
    Path(raw_id): Path<String>,
) -> Result<ApiJson<HoldStatus>, ApiErr> {
    limit(&state, &authed)?;
    let (row, _) = load(&state, &authed, &raw_id).await?;
    Ok(ApiJson(row.status(state.hold_deadlines())))
}

/// `PUT /v1/holds/{hold_id}/header` → 204. Sender; body exactly `header_len` bytes.
pub(super) async fn put_header(
    State(state): State<AppState>,
    authed: Authed,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode, ApiErr> {
    limit(&state, &authed)?;
    let (row, role) = load(&state, &authed, &raw_id).await?;
    require(role, Role::Sender)?;
    require_state(&row, &state, HoldState::Uploading)?;
    let expected = u64::from(row.header_len);
    check_length(&headers, expected)?;
    store_body(
        &state,
        ObjectKey::header(row.id),
        body,
        expected,
        row.header_uploaded,
        "put header",
    )
    .await?;
    if !db::mark_header(&state.db, &row.id, state.hold_deadlines()).await? {
        return Err(write_refused(&state, row.id).await);
    }
    tracing::debug!(hold = ?row.id, "hold header stored");
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /v1/holds/{hold_id}/chunks/{index}` → 204. Sender; body exactly
/// `held_segment_len(index)` bytes; idempotent; any order.
pub(super) async fn put_chunk(
    State(state): State<AppState>,
    authed: Authed,
    Path((raw_id, raw_index)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode, ApiErr> {
    limit(&state, &authed)?;
    let index = parse_index(&raw_index)?;
    let (row, role) = load(&state, &authed, &raw_id).await?;
    require(role, Role::Sender)?;
    let expected = layout(&row)?
        .held_segment_len(index)
        .ok_or_else(|| ApiErr::bad_request("segment index out of range"))?;
    require_state(&row, &state, HoldState::Uploading)?;
    check_length(&headers, expected)?;
    store_body(
        &state,
        ObjectKey::segment(row.id, index),
        body,
        expected,
        row.has_segment(index),
        "put segment",
    )
    .await?;
    if !db::mark_segment(&state.db, &row.id, index, state.hold_deadlines()).await? {
        return Err(write_refused(&state, row.id).await);
    }
    tracing::debug!(hold = ?row.id, index, "hold segment stored");
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/holds/{hold_id}/complete` → [`HoldStatus`]. Sender; needs the header and
/// every segment. Starts the 24 h clock and tells the receiver. Repeating it on a ready
/// hold returns the status again.
pub(super) async fn complete(
    State(state): State<AppState>,
    authed: Authed,
    Path(raw_id): Path<String>,
) -> Result<ApiJson<HoldStatus>, ApiErr> {
    limit(&state, &authed)?;
    let (row, role) = load(&state, &authed, &raw_id).await?;
    require(role, Role::Sender)?;
    let d = state.hold_deadlines();
    match row.effective_state(d) {
        HoldState::Ready => return Ok(ApiJson(row.status(d))),
        HoldState::Uploading => {}
        s => return Err(wrong_state(s)),
    }
    if !row.header_uploaded {
        return Err(ApiErr::conflict("header not uploaded"));
    }
    let missing = row.chunk_count - row.uploaded_count().min(row.chunk_count);
    if missing > 0 {
        return Err(ApiErr::conflict(format!(
            "{missing} of {} segments not uploaded",
            row.chunk_count
        )));
    }
    if !contacts::are_connected(&state.db, row.sender_device, row.receiver_device).await? {
        return Err(forbidden("the receiver is not a connected contact"));
    }
    let Some(done) = db::complete(&state.db, &row.id, d, state.config.holds.ttl_secs).await? else {
        // Changed meanwhile (completed by a parallel call, cancelled, or expired).
        let again = db::get(&state.db, &row.id)
            .await?
            .ok_or_else(ApiErr::not_found)?;
        return match again.effective_state(d) {
            HoldState::Ready => Ok(ApiJson(again.status(d))),
            s => Err(wrong_state(s)),
        };
    };
    let status = done.status(d);
    tracing::info!(hold = ?done.id, expires_at = ?done.expires_at, "hold ready");
    state
        .hold_notifier
        .hold_ready(done.receiver_device, &status);
    // Task 18: wake the receiver by push if it has no open event connection (the
    // message carries only a wake signal; it lists its holds after waking).
    crate::push::wake(&state, done.receiver_device);
    Ok(ApiJson(status))
}

/// `GET /v1/holds/{hold_id}/header` → the envelope (octet-stream). Receiver; ready only.
pub(super) async fn get_header(
    State(state): State<AppState>,
    authed: Authed,
    Path(raw_id): Path<String>,
) -> Result<Response, ApiErr> {
    limit(&state, &authed)?;
    let (row, role) = load(&state, &authed, &raw_id).await?;
    require(role, Role::Receiver)?;
    require_state(&row, &state, HoldState::Ready)?;
    let stream = state
        .hold_storage
        .get(ObjectKey::header(row.id), None)
        .await
        .map_err(|e| missing_object(&e, row.id, "get header"))?;
    Ok(octet_response(
        StatusCode::OK,
        Body::from_stream(stream),
        u64::from(row.header_len),
        None,
    ))
}

/// `GET /v1/holds/{hold_id}/chunks/{index}` → the segment, or one run of whole sealed
/// leaves of it with `Range: bytes=a-b` (206). Receiver; ready only.
pub(super) async fn get_chunk(
    State(state): State<AppState>,
    authed: Authed,
    Path((raw_id, raw_index)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    limit(&state, &authed)?;
    let index = parse_index(&raw_index)?;
    let (row, role) = load(&state, &authed, &raw_id).await?;
    require(role, Role::Receiver)?;
    let layout = layout(&row)?;
    let total = layout
        .held_segment_len(index)
        .ok_or_else(|| ApiErr::bad_request("segment index out of range"))?;
    require_state(&row, &state, HoldState::Ready)?;
    let range = match headers.get(header::RANGE) {
        None => None,
        Some(v) => {
            let r = parse_range(v, total)
                .filter(|r| layout.held_range_is_aligned(index, r))
                .ok_or_else(|| range_not_satisfiable(total))?;
            Some(r)
        }
    };
    let stream = state
        .hold_storage
        .get(ObjectKey::segment(row.id, index), range.clone())
        .await
        .map_err(|e| missing_object(&e, row.id, "get segment"))?;
    Ok(match range {
        None => octet_response(StatusCode::OK, Body::from_stream(stream), total, None),
        Some(r) => octet_response(
            StatusCode::PARTIAL_CONTENT,
            Body::from_stream(stream),
            r.end - r.start,
            Some(format!("bytes {}-{}/{total}", r.start, r.end - 1)),
        ),
    })
}

/// A single `bytes=a-b` or `bytes=a-` range inside `0..total`, as a half-open range
/// (`b` past the end is clamped, as RFC 9110 allows). Anything else is `None`.
fn parse_range(v: &HeaderValue, total: u64) -> Option<std::ops::Range<u64>> {
    let spec = v.to_str().ok()?.trim().strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    let start: u64 = a.trim().parse().ok()?;
    let end = match b.trim() {
        "" => total,
        b => b.parse::<u64>().ok()?.checked_add(1)?.min(total),
    };
    (start < end).then_some(start..end)
}

fn range_not_satisfiable(total: u64) -> ApiErr {
    ApiErr::new(
        StatusCode::RANGE_NOT_SATISFIABLE,
        ApiErrorCode::BadRequest,
        format!("Range must be one run of whole sealed leaves within 0-{total}"),
    )
}

/// A ready hold whose object is missing is a server fault (the database said it was
/// stored); other failures are retryable.
fn missing_object(e: &StorageError, id: HoldId, op: &'static str) -> ApiErr {
    match e {
        StorageError::NotFound => {
            tracing::error!(hold = ?id, op, "stored hold object is missing");
            ApiErr::internal()
        }
        other => storage_failed(other, op),
    }
}

fn octet_response(status: StatusCode, body: Body, len: u64, range: Option<String>) -> Response {
    let mut res = Response::new(body);
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(OCTET_STREAM));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(r) = range.and_then(|r| HeaderValue::from_str(&r).ok()) {
        h.insert(header::CONTENT_RANGE, r);
    }
    res
}

/// `POST /v1/holds/{hold_id}/delivered` `HoldDeliveredRequest` → 204. Receiver, after
/// the whole-file check; stores its signed receipt (opaque, 1..=`MAX_RECEIPT_LEN`
/// bytes; required, security review M1) on the tombstone, deletes the objects at once,
/// and tells the sender with the receipt. A repeat is a no-op (the first receipt stays).
pub(super) async fn delivered(
    State(state): State<AppState>,
    authed: Authed,
    Path(raw_id): Path<String>,
    ApiJson(req): ApiJson<HoldDeliveredRequest>,
) -> Result<StatusCode, ApiErr> {
    limit(&state, &authed)?;
    let receipt = req.receipt.0;
    if receipt.is_empty() || receipt.len() > MAX_RECEIPT_LEN {
        return Err(ApiErr::bad_request("receipt must be 1 to 4096 bytes"));
    }
    let (row, role) = load(&state, &authed, &raw_id).await?;
    require(role, Role::Receiver)?;
    let d = state.hold_deadlines();
    match row.effective_state(d) {
        HoldState::Delivered => return Ok(StatusCode::NO_CONTENT),
        HoldState::Ready => {}
        s => return Err(wrong_state(s)),
    }
    if !db::deliver(&state.db, &row.id, d.now, &receipt).await? {
        let again = db::get(&state.db, &row.id)
            .await?
            .ok_or_else(ApiErr::not_found)?;
        return match again.effective_state(d) {
            HoldState::Delivered => Ok(StatusCode::NO_CONTENT),
            s => Err(wrong_state(s)),
        };
    }
    tracing::info!(hold = ?row.id, "hold delivered");
    state
        .hold_notifier
        .hold_delivered(row.sender_device, row.id, &receipt);
    delete_objects(&state, row.id).await;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /v1/holds/{hold_id}` → 204. Sender; deletes the objects. Cancelling a hold
/// that already ended is a no-op.
pub(super) async fn cancel(
    State(state): State<AppState>,
    authed: Authed,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiErr> {
    limit(&state, &authed)?;
    let (row, role) = load(&state, &authed, &raw_id).await?;
    require(role, Role::Sender)?;
    if db::cancel(&state.db, &row.id, state.now()).await? {
        tracing::info!(hold = ?row.id, "hold cancelled");
        delete_objects(&state, row.id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        let v = |s: &'static str| HeaderValue::from_static(s);
        assert_eq!(parse_range(&v("bytes=0-99"), 1000), Some(0..100));
        assert_eq!(parse_range(&v("bytes=100-"), 1000), Some(100..1000));
        assert_eq!(parse_range(&v("bytes=900-5000"), 1000), Some(900..1000));
        for bad in [
            "bytes=-100",
            "bytes=5-4",
            "bytes=1000-",
            "bytes=0-1,5-6",
            "items=0-1",
            "bytes=x-1",
        ] {
            assert_eq!(parse_range(&v(bad), 1000), None, "{bad}");
        }
    }
}
