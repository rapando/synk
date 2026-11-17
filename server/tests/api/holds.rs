//! Hold store (task 9): upload, resume, complete, download (full and ranged), delivery,
//! cancel, quotas (including racing creates), expiry on read and by the sweeper, idle
//! uploads, released devices, notifications (recorded, and delivered over the real
//! `/v1/events` WebSocket), a 64 MiB hold end to end, and one storage
//! contract suite run against the filesystem store and a real S3-compatible server
//! (MinIO in Docker).

use std::ops::Range;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::TryStreamExt;
use reqwest::StatusCode;
use synk_proto::api::{
    ApiErrorCode, CreateHoldRequest, HoldDeliveredRequest, HoldList, HoldState, HoldStatus,
    PROTOCOL_HEADER, ServerEvent, paths,
};
use synk_proto::chunking::{LEAF_LOG2_V1, LeafLayout};
use synk_proto::identity::DeviceKey;
use synk_proto::ids::{HoldId, SessionToken};
use synk_server::clock::Clock;
use synk_server::holds;
use synk_server::storage::{
    FsStorage, HoldStorage, ObjectKey, ObjectName, S3Config, S3Storage, Secret, StorageError,
};

use crate::contacts::User;
use crate::live::EventClient;
use crate::server;
use crate::support::{Resp, TestServer, docker, docker_available};

const MIB: u64 = 1024 * 1024;
const DAY: i64 = 86_400;
/// Sealed leaf (256 KiB + tag).
const SEALED: u64 = 256 * 1024 + 16;

// --- helpers ---

/// Sessions outlive the days these tests skip (the default is 12 h).
fn long_sessions(c: &mut synk_server::config::Config) {
    c.session_ttl_secs = 60 * DAY;
}

fn hold_path(template: &str, id: &HoldId) -> String {
    template.replace("{hold_id}", &id.to_base64())
}

fn chunk_path(id: &HoldId, index: u64) -> String {
    hold_path(paths::HOLD_CHUNK, id).replace("{index}", &index.to_string())
}

/// Deterministic bytes for (seed, index).
fn fill(seed: u64, index: u64, len: u64) -> Vec<u8> {
    let mut x = seed
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(index.wrapping_mul(0xD1B5_4A32_D192_ED03))
        | 1;
    let mut out = Vec::with_capacity(len as usize);
    while (out.len() as u64) < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len as usize);
    out
}

async fn put_bytes(srv: &TestServer, path: &str, body: Vec<u8>, s: &SessionToken) -> Resp {
    let req = srv
        .http
        .put(format!("{}{path}", srv.base))
        .header(PROTOCOL_HEADER, "1")
        .bearer_auth(s.to_base64())
        .body(body);
    Resp::from_reqwest(req.send().await.expect("request")).await
}

async fn get_range(srv: &TestServer, path: &str, s: &SessionToken, range: &str) -> Resp {
    let req = srv
        .http
        .get(format!("{}{path}", srv.base))
        .header(PROTOCOL_HEADER, "1")
        .header("range", range)
        .bearer_auth(s.to_base64());
    Resp::from_reqwest(req.send().await.expect("request")).await
}

async fn post_empty(srv: &TestServer, path: &str, s: &SessionToken) -> Resp {
    srv.post::<()>(path, None, Some(s)).await
}

/// Two connected users.
pub(crate) async fn pair(srv: &TestServer) -> (User, User) {
    let s = User::new(srv, "sender").await;
    let r = User::new(srv, "receiver").await;
    s.add_ok(srv, "receiver").await;
    r.add_ok(srv, "sender").await;
    (s, r)
}

fn key(u: &User) -> DeviceKey {
    u.dev.device_key()
}

/// A file being held: its layout and the bytes the sender uploads.
pub(crate) struct Held {
    seed: u64,
    layout: LeafLayout,
    header_len: u32,
}

impl Held {
    pub(crate) fn new(seed: u64, size: u64) -> Self {
        Self {
            seed,
            layout: LeafLayout::new(size, LEAF_LOG2_V1).expect("layout"),
            header_len: 4096 + (seed % 7) as u32,
        }
    }

    fn header(&self) -> Vec<u8> {
        fill(self.seed, u64::MAX, u64::from(self.header_len))
    }

    fn segment(&self, s: u64) -> Vec<u8> {
        fill(
            self.seed,
            s,
            self.layout.held_segment_len(s).expect("segment"),
        )
    }

    fn request(&self, to: &User) -> CreateHoldRequest {
        CreateHoldRequest {
            receiver_device_key: key(to),
            size: self.layout.size(),
            leaf_log2: LEAF_LOG2_V1,
            header_len: self.header_len,
        }
    }

    async fn create(&self, srv: &TestServer, from: &User, to: &User) -> Resp {
        srv.post(paths::HOLDS, Some(&self.request(to)), Some(from.s()))
            .await
    }

    pub(crate) async fn create_ok(&self, srv: &TestServer, from: &User, to: &User) -> HoldId {
        let r = self.create(srv, from, to).await;
        assert_eq!(r.status, StatusCode::CREATED);
        let st: HoldStatus = r.ok();
        assert_eq!(st.state, HoldState::Uploading);
        assert_eq!(st.chunk_count, self.layout.segment_count());
        assert!(st.uploaded.is_empty() && !st.header_uploaded);
        assert_eq!(st.expires_at, None);
        st.hold_id
    }

    async fn put_header(&self, srv: &TestServer, id: &HoldId, from: &User) -> Resp {
        put_bytes(
            srv,
            &hold_path(paths::HOLD_HEADER, id),
            self.header(),
            from.s(),
        )
        .await
    }

    async fn put_segment(&self, srv: &TestServer, id: &HoldId, s: u64, from: &User) -> Resp {
        put_bytes(srv, &chunk_path(id, s), self.segment(s), from.s()).await
    }

    /// Uploads the header and every segment (in reverse order) and completes.
    pub(crate) async fn upload_all(
        &self,
        srv: &TestServer,
        id: &HoldId,
        from: &User,
    ) -> HoldStatus {
        assert_eq!(
            self.put_header(srv, id, from).await.status,
            StatusCode::NO_CONTENT
        );
        for s in (0..self.layout.segment_count()).rev() {
            let r = self.put_segment(srv, id, s, from).await;
            assert_eq!(r.status, StatusCode::NO_CONTENT, "segment {s}");
        }
        complete(srv, id, from).await.ok()
    }
}

async fn complete(srv: &TestServer, id: &HoldId, u: &User) -> Resp {
    post_empty(srv, &hold_path(paths::HOLD_COMPLETE, id), u.s()).await
}

async fn status(srv: &TestServer, id: &HoldId, u: &User) -> Resp {
    srv.get(&hold_path(paths::HOLD, id), u.s()).await
}

async fn list(srv: &TestServer, u: &User, role: &str) -> HoldList {
    srv.get(&format!("{}?role={role}", paths::HOLDS), u.s())
        .await
        .ok()
}

/// The opaque receipt the tests upload (the server never reads it).
fn receipt_of(id: &HoldId) -> Vec<u8> {
    let mut r = b"receipt:".to_vec();
    r.extend_from_slice(id.as_bytes());
    r
}

async fn delivered(srv: &TestServer, id: &HoldId, u: &User) -> Resp {
    delivered_with(srv, id, u, &receipt_of(id)).await
}

async fn delivered_with(srv: &TestServer, id: &HoldId, u: &User, receipt: &[u8]) -> Resp {
    let body = HoldDeliveredRequest {
        receipt: synk_proto::ByteBuf(receipt.to_vec()),
    };
    srv.post(
        &hold_path(paths::HOLD_DELIVERED, id),
        Some(&body),
        Some(u.s()),
    )
    .await
}

async fn cancel(srv: &TestServer, id: &HoldId, u: &User) -> Resp {
    srv.delete(&hold_path(paths::HOLD, id), u.s()).await
}

pub(crate) async fn objects(srv: &TestServer, id: &HoldId) -> Vec<ObjectName> {
    srv.state
        .hold_storage
        .list(*id)
        .await
        .expect("list objects")
}

fn assert_status(r: &Resp, status: StatusCode, code: ApiErrorCode) {
    r.assert_err(status, code);
}

impl Resp {
    async fn from_reqwest(r: reqwest::Response) -> Self {
        let status = r.status();
        let headers = r.headers().clone();
        let body = r.bytes().await.expect("body").to_vec();
        Self {
            status,
            headers,
            body,
        }
    }
}

// --- the API ---

#[tokio::test]
async fn happy_path_out_of_order_with_repeat_then_ranged_download_and_delivery() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let s_id = s.id(&srv).await;
    let r_id = r.id(&srv).await;
    // Three segments: two full (16 leaves) and one of 5 leaves, the last one short.
    let held = Held::new(1, 36 * 256 * 1024 + 1000);
    assert_eq!(held.layout.segment_count(), 3);
    let id = held.create_ok(&srv, &s, &r).await;

    // Segments out of order, one repeated, header in the middle.
    for seg in [2, 0] {
        let resp = held.put_segment(&srv, &id, seg, &s).await;
        assert_eq!(resp.status, StatusCode::NO_CONTENT);
    }
    assert_eq!(
        held.put_header(&srv, &id, &s).await.status,
        StatusCode::NO_CONTENT
    );
    for seg in [0, 1] {
        let resp = held.put_segment(&srv, &id, seg, &s).await;
        assert_eq!(resp.status, StatusCode::NO_CONTENT);
    }
    // The receiver does not see the hold before it completes.
    status(&srv, &id, &r)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    assert!(list(&srv, &r, "receiver").await.holds.is_empty());
    assert!(srv.notifier.events().is_empty());

    let t0 = srv.clock.now();
    let st: HoldStatus = complete(&srv, &id, &s).await.ok();
    assert_eq!(st.state, HoldState::Ready);
    assert_eq!(st.completed_at, Some(t0));
    assert_eq!(st.expires_at, Some(t0 + DAY));
    assert_eq!(st.uploaded.ranges(), std::slice::from_ref(&(0..3)));
    assert_eq!(srv.notifier.events(), vec![(r_id, "ready", id)]);
    // Completing again answers the same status and tells nobody again.
    let again: HoldStatus = complete(&srv, &id, &s).await.ok();
    assert_eq!(again, st);
    assert_eq!(srv.notifier.events().len(), 1);

    let found = list(&srv, &r, "receiver").await.holds;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].hold_id, id);
    assert_eq!(found[0].sender_device_key, key(&s));
    let st_r: HoldStatus = status(&srv, &id, &r).await.ok();
    assert_eq!(st_r.state, HoldState::Ready);

    // Downloads: header, every segment in full, and ranged runs of sealed leaves.
    let h = srv.get(&hold_path(paths::HOLD_HEADER, &id), r.s()).await;
    assert_eq!(h.status, StatusCode::OK);
    assert_eq!(h.body, held.header());
    for seg in 0..3 {
        let g = srv.get(&chunk_path(&id, seg), r.s()).await;
        assert_eq!(g.status, StatusCode::OK);
        assert_eq!(g.headers["content-type"], "application/octet-stream");
        assert_eq!(g.body, held.segment(seg), "segment {seg}");
    }
    let full = held.segment(0);
    let g = get_range(
        &srv,
        &chunk_path(&id, 0),
        r.s(),
        &format!("bytes={}-{}", SEALED, 3 * SEALED - 1),
    )
    .await;
    assert_eq!(g.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        g.headers["content-range"],
        format!("bytes {}-{}/{}", SEALED, 3 * SEALED - 1, full.len()).as_str()
    );
    assert_eq!(g.body, full[SEALED as usize..3 * SEALED as usize]);
    // The last leaf of the file through an open-ended range, located by the proto helper.
    let last_leaf = held.layout.leaf_count() - 1;
    let (seg, lr) = held.layout.held_leaf_range(last_leaf).expect("leaf");
    let g = get_range(
        &srv,
        &chunk_path(&id, seg),
        r.s(),
        &format!("bytes={}-", lr.start),
    )
    .await;
    assert_eq!(g.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        g.body,
        held.segment(seg)[lr.start as usize..lr.end as usize]
    );
    // Not on sealed-leaf boundaries, several ranges, suffix ranges: 416.
    for bad in [
        "bytes=1-100",
        "bytes=0-262158",
        "bytes=0-9,20-29",
        "bytes=-16",
    ] {
        let g = get_range(&srv, &chunk_path(&id, 0), r.s(), bad).await;
        assert_status(
            &g,
            StatusCode::RANGE_NOT_SATISFIABLE,
            ApiErrorCode::BadRequest,
        );
    }

    // Delivery needs the receiver's receipt (security review M1): none, an empty one,
    // or an oversized one is refused and changes nothing.
    let bad = |resp: Resp| resp.assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    bad(post_empty(&srv, &hold_path(paths::HOLD_DELIVERED, &id), r.s()).await);
    bad(delivered_with(&srv, &id, &r, &[]).await);
    bad(delivered_with(
        &srv,
        &id,
        &r,
        &vec![1; synk_proto::hold::MAX_RECEIPT_LEN + 1],
    )
    .await);
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert_eq!((st.state, st.receipt), (HoldState::Ready, None));
    // Delivery deletes every object at once and tells the sender.
    assert_eq!(objects(&srv, &id).await.len(), 4);
    assert_eq!(
        delivered(&srv, &id, &r).await.status,
        StatusCode::NO_CONTENT
    );
    // The receipt stays on the tombstone, for the status and the sender's list.
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert_eq!(st.state, HoldState::Delivered);
    assert_eq!(st.receipt, Some(synk_proto::ByteBuf(receipt_of(&id))));
    assert!(objects(&srv, &id).await.is_empty());
    assert_eq!(
        srv.notifier.events(),
        vec![(r_id, "ready", id), (s_id, "delivered", id)]
    );
    // A second confirmation is a no-op success.
    assert_eq!(
        delivered(&srv, &id, &r).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(srv.notifier.events().len(), 2);
    // A repeat with another receipt does not replace the first.
    assert_eq!(
        delivered_with(&srv, &id, &r, b"other").await.status,
        StatusCode::NO_CONTENT
    );
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert_eq!(st.receipt, Some(synk_proto::ByteBuf(receipt_of(&id))));
    // Nothing is served any more; the sender sees the tombstone.
    srv.get(&chunk_path(&id, 0), r.s())
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    assert!(list(&srv, &r, "receiver").await.holds.is_empty());
    let sent = list(&srv, &s, "sender").await.holds;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].state, HoldState::Delivered);
    assert_eq!(sent[0].receipt, Some(synk_proto::ByteBuf(receipt_of(&id))));
    // The sweeper has nothing left to delete; the tombstone goes after 7 days.
    let report = holds::sweep(&srv.state).await.expect("sweep");
    assert_eq!((report.objects_deleted, report.tombstones_purged), (0, 0));
    srv.clock.advance(7 * DAY + 1);
    let report = holds::sweep(&srv.state).await.expect("sweep");
    assert_eq!(report.tombstones_purged, 1);
    status(&srv, &id, &s)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
}

#[tokio::test]
async fn half_finished_upload_resumes_from_status() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let held = Held::new(2, 4 * 4 * MIB - 3);
    assert_eq!(held.layout.segment_count(), 4);
    let id = held.create_ok(&srv, &s, &r).await;
    for seg in [0, 2] {
        held.put_segment(&srv, &id, seg, &s).await;
    }
    // "Crash": the sender only knows the hold id; status says what is missing.
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert_eq!(st.state, HoldState::Uploading);
    assert!(!st.header_uploaded);
    assert_eq!(st.uploaded.ranges(), &[0..1, 2..3]);
    let missing = st.uploaded.missing(st.chunk_count);
    assert_eq!(missing, vec![1..2, 3..4]);
    complete(&srv, &id, &s)
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    for seg in missing.into_iter().flatten() {
        assert_eq!(
            held.put_segment(&srv, &id, seg, &s).await.status,
            StatusCode::NO_CONTENT
        );
    }
    // Header still missing.
    let e = complete(&srv, &id, &s)
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    assert!(e.message.contains("header"), "{}", e.message);
    held.put_header(&srv, &id, &s).await;
    let st: HoldStatus = complete(&srv, &id, &s).await.ok();
    assert_eq!(st.state, HoldState::Ready);
    for seg in 0..4 {
        assert_eq!(
            srv.get(&chunk_path(&id, seg), r.s()).await.body,
            held.segment(seg)
        );
    }
}

#[tokio::test]
async fn uploads_are_checked() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let held = Held::new(3, 4 * MIB + 1); // segments: 4 MiB + 256, then 17 bytes
    let id = held.create_ok(&srv, &s, &r).await;

    // Wrong lengths, out-of-range or malformed index.
    let mut short = held.segment(0);
    short.pop();
    put_bytes(&srv, &chunk_path(&id, 0), short, s.s())
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    let mut long = held.segment(1);
    long.push(0);
    put_bytes(&srv, &chunk_path(&id, 1), long, s.s())
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    put_bytes(&srv, &chunk_path(&id, 2), vec![0; 17], s.s())
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    let bad_index = hold_path(paths::HOLD_CHUNK, &id).replace("{index}", "-1");
    put_bytes(&srv, &bad_index, vec![0; 17], s.s())
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    put_bytes(
        &srv,
        &hold_path(paths::HOLD_HEADER, &id),
        vec![0; 10],
        s.s(),
    )
    .await
    .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    // Nothing of that was stored.
    assert!(objects(&srv, &id).await.is_empty());
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert!(st.uploaded.is_empty());

    // Missing segment: complete refused.
    held.put_header(&srv, &id, &s).await;
    held.put_segment(&srv, &id, 1, &s).await;
    let e = complete(&srv, &id, &s)
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    assert!(e.message.contains("1 of 2"), "{}", e.message);
    held.put_segment(&srv, &id, 0, &s).await;
    complete(&srv, &id, &s).await.ok::<HoldStatus>();

    // After completion nothing more is accepted.
    held.put_segment(&srv, &id, 0, &s)
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    held.put_header(&srv, &id, &s)
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);

    // Create validation: leaf size, header length.
    let mut req = held.request(&r);
    req.leaf_log2 = 20;
    srv.post(paths::HOLDS, Some(&req), Some(s.s()))
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    let mut req = held.request(&r);
    req.header_len = 0;
    srv.post(paths::HOLDS, Some(&req), Some(s.s()))
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    req.header_len = 8 * 1024 * 1024 + 1;
    srv.post(paths::HOLDS, Some(&req), Some(s.s()))
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
}

/// A raw HTTP/1.1 `PUT` (reqwest always sends a length for a byte body): `body` is
/// sent chunked when given, otherwise the request has no body and no length at all.
/// Returns the response status.
async fn put_without_length(
    srv: &TestServer,
    path: &str,
    s: &SessionToken,
    body: Option<&[u8]>,
) -> u16 {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let addr = srv.base.trim_start_matches("http://");
    let mut conn = tokio::net::TcpStream::connect(addr).await.expect("connect");
    let mut req = format!(
        "PUT {path} HTTP/1.1\r\nhost: {addr}\r\n{PROTOCOL_HEADER}: 1\r\n\
         authorization: Bearer {}\r\nconnection: close\r\n",
        s.to_base64()
    )
    .into_bytes();
    match body {
        Some(b) => {
            req.extend_from_slice(b"transfer-encoding: chunked\r\n\r\n");
            req.extend_from_slice(format!("{:x}\r\n", b.len()).as_bytes());
            req.extend_from_slice(b);
            req.extend_from_slice(b"\r\n0\r\n\r\n");
        }
        None => req.extend_from_slice(b"\r\n"),
    }
    conn.write_all(&req).await.expect("write");
    let mut resp = Vec::new();
    // The server answers 411 without reading the body and closes; take what arrives.
    let _ = tokio::time::timeout(Duration::from_secs(15), conn.read_to_end(&mut resp)).await;
    let head = String::from_utf8_lossy(&resp);
    let line = head.lines().next().unwrap_or_default();
    line.split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or_else(|| panic!("no HTTP status line in {head:?}"))
}

/// A raw HTTP/1.1 `PUT` that declares `declared` bytes but sends only `sent`, then
/// closes its sending side (a client that drops mid-upload). Returns the response
/// status line's code, if the server answered at all.
async fn put_truncated(
    srv: &TestServer,
    path: &str,
    s: &SessionToken,
    declared: u64,
    sent: &[u8],
) -> Option<u16> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let addr = srv.base.trim_start_matches("http://");
    let mut conn = tokio::net::TcpStream::connect(addr).await.expect("connect");
    let mut req = format!(
        "PUT {path} HTTP/1.1\r\nhost: {addr}\r\n{PROTOCOL_HEADER}: 1\r\n\
         authorization: Bearer {}\r\ncontent-length: {declared}\r\n\r\n",
        s.to_base64()
    )
    .into_bytes();
    req.extend_from_slice(sent);
    conn.write_all(&req).await.expect("write");
    conn.shutdown().await.expect("shutdown");
    let mut resp = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(15), conn.read_to_end(&mut resp)).await;
    let head = String::from_utf8_lossy(&resp);
    head.lines()
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|c| c.parse().ok())
}

/// Segment bodies are streamed to storage (p5-17): a body that stops short of its
/// declared length, or a client that drops mid-upload, stores nothing and marks
/// nothing; the full body is accepted afterwards.
#[tokio::test]
async fn truncated_or_dropped_uploads_store_nothing() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let held = Held::new(16, 4 * MIB + 1);
    let id = held.create_ok(&srv, &s, &r).await;
    let seg = held.segment(0);
    let len = seg.len() as u64;

    // Half of segment 0, then the connection's sending side closes.
    let code = put_truncated(&srv, &chunk_path(&id, 0), s.s(), len, &seg[..seg.len() / 2]).await;
    assert!(
        matches!(code, None | Some(400)),
        "a truncated body is refused or the connection dropped: {code:?}"
    );
    // A header cut short, likewise.
    let header = held.header();
    let path = hold_path(paths::HOLD_HEADER, &id);
    let code = put_truncated(&srv, &path, s.s(), header.len() as u64, &header[..3]).await;
    assert!(matches!(code, None | Some(400)), "header: {code:?}");

    // Nothing stored or counted (the handler may still be unwinding; give it a moment).
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let st: HoldStatus = status(&srv, &id, &s).await.ok();
        assert!(st.uploaded.is_empty() && !st.header_uploaded);
        if objects(&srv, &id).await.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "a partial object became visible");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The whole body is accepted afterwards and reads back byte for byte.
    assert_eq!(
        held.put_segment(&srv, &id, 0, &s).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(objects(&srv, &id).await, vec![ObjectName::Segment(0)]);
    assert_eq!(
        read_all(&*srv.state.hold_storage, ObjectKey::segment(id, 0), None).await,
        seg
    );
    // A repeat with a short body is still refused (the body is checked even when the
    // object is already stored) and leaves the stored object as it was.
    let code = put_truncated(&srv, &chunk_path(&id, 0), s.s(), len, &seg[..10]).await;
    assert!(matches!(code, None | Some(400)), "repeat: {code:?}");
    assert_eq!(
        read_all(&*srv.state.hold_storage, ObjectKey::segment(id, 0), None).await,
        seg
    );
}

#[tokio::test]
async fn uploads_without_content_length_are_refused_with_411() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let held = Held::new(15, 4 * MIB + 1);
    let id = held.create_ok(&srv, &s, &r).await;

    // Chunked transfer encoding (the right bytes, but no length up front).
    let seg = held.segment(1);
    let code = put_without_length(&srv, &chunk_path(&id, 1), s.s(), Some(&seg)).await;
    assert_eq!(code, 411, "chunked segment");
    let header = held.header();
    let path = hold_path(paths::HOLD_HEADER, &id);
    let code = put_without_length(&srv, &path, s.s(), Some(&header)).await;
    assert_eq!(code, 411, "chunked header");
    // No length and no body.
    let code = put_without_length(&srv, &chunk_path(&id, 0), s.s(), None).await;
    assert_eq!(code, 411, "no Content-Length");

    // Nothing was stored, and the same bytes with a length are accepted.
    assert!(objects(&srv, &id).await.is_empty());
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert!(st.uploaded.is_empty() && !st.header_uploaded);
    assert_eq!(
        held.put_segment(&srv, &id, 1, &s).await.status,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn empty_file_needs_only_the_header() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let held = Held::new(4, 0);
    let id = held.create_ok(&srv, &s, &r).await;
    let st = held.upload_all(&srv, &id, &s).await;
    assert_eq!((st.state, st.chunk_count), (HoldState::Ready, 0));
    put_bytes(&srv, &chunk_path(&id, 0), vec![], s.s())
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    assert_eq!(
        srv.get(&hold_path(paths::HOLD_HEADER, &id), r.s())
            .await
            .body,
        held.header()
    );
}

#[tokio::test]
async fn only_the_two_parties_and_each_in_its_role() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let eve = User::new(&srv, "eve").await;
    // Eve adds the receiver (one-sided): still not a contact.
    eve.add_ok(&srv, "receiver").await;
    let held = Held::new(5, 300_000);

    // Non-contacts, unknown keys, and yourself: 403 before anything is stored.
    held.create(&srv, &eve, &r)
        .await
        .assert_err(StatusCode::FORBIDDEN, ApiErrorCode::Forbidden);
    held.create(&srv, &s, &s)
        .await
        .assert_err(StatusCode::FORBIDDEN, ApiErrorCode::Forbidden);
    let mut req = held.request(&r);
    req.receiver_device_key = DeviceKey([4; 65]);
    srv.post(paths::HOLDS, Some(&req), Some(s.s()))
        .await
        .assert_err(StatusCode::FORBIDDEN, ApiErrorCode::Forbidden);

    let id = held.create_ok(&srv, &s, &r).await;
    held.put_header(&srv, &id, &s).await;
    held.put_segment(&srv, &id, 0, &s).await;
    complete(&srv, &id, &s).await.ok::<HoldStatus>();

    // A third party gets 404 on everything.
    let nf = |r: Resp| r.assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    nf(status(&srv, &id, &eve).await);
    nf(held.put_header(&srv, &id, &eve).await);
    nf(held.put_segment(&srv, &id, 0, &eve).await);
    nf(complete(&srv, &id, &eve).await);
    nf(srv.get(&hold_path(paths::HOLD_HEADER, &id), eve.s()).await);
    nf(srv.get(&chunk_path(&id, 0), eve.s()).await);
    nf(delivered(&srv, &id, &eve).await);
    nf(cancel(&srv, &id, &eve).await);
    assert!(list(&srv, &eve, "receiver").await.holds.is_empty());
    assert!(list(&srv, &eve, "sender").await.holds.is_empty());
    // Unknown and malformed ids look the same.
    nf(status(&srv, &HoldId([7; 16]), &s).await);
    nf(srv
        .get(&paths::HOLD.replace("{hold_id}", "not-an-id"), s.s())
        .await);

    // The sender cannot download or confirm; the receiver cannot upload, complete, or
    // cancel.
    let fb = |r: Resp| r.assert_err(StatusCode::FORBIDDEN, ApiErrorCode::Forbidden);
    fb(srv.get(&hold_path(paths::HOLD_HEADER, &id), s.s()).await);
    fb(srv.get(&chunk_path(&id, 0), s.s()).await);
    fb(delivered(&srv, &id, &s).await);
    fb(held.put_header(&srv, &id, &r).await);
    fb(held.put_segment(&srv, &id, 0, &r).await);
    fb(complete(&srv, &id, &r).await);
    fb(cancel(&srv, &id, &r).await);
    // Still intact for the receiver.
    assert_eq!(
        srv.get(&chunk_path(&id, 0), r.s()).await.body,
        held.segment(0)
    );

    // Without a session: 401; list needs a role.
    let anon = srv
        .http
        .get(format!("{}{}", srv.base, hold_path(paths::HOLD, &id)))
        .header(PROTOCOL_HEADER, "1")
        .send()
        .await
        .expect("request");
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);
    srv.get(paths::HOLDS, s.s())
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
}

#[tokio::test]
async fn hold_create_is_rate_limited() {
    let srv =
        server!(|c| c.rate_limits.hold_create_device = synk_server::rate_limit::Limit::per_hour(2));
    let (s, r) = pair(&srv).await;
    let held = Held::new(6, 1);
    held.create_ok(&srv, &s, &r).await;
    held.create_ok(&srv, &s, &r).await;
    let e = held
        .create(&srv, &s, &r)
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    assert!(e.retry_after_secs.is_some());
}

#[tokio::test]
async fn quotas_per_file_and_per_sender_are_freed_by_delivery_expiry_and_cancel() {
    let srv = server!(|c| {
        long_sessions(c);
        c.holds.max_file_bytes = 10 * MIB;
        c.holds.max_sender_bytes = 20 * MIB;
    });
    let (s, r) = pair(&srv).await;
    let big = Held::new(7, 10 * MIB + 1);
    big.create(&srv, &s, &r)
        .await
        .assert_err(StatusCode::PAYLOAD_TOO_LARGE, ApiErrorCode::QuotaExceeded);

    let a = Held::new(8, 10 * MIB);
    let b = Held::new(9, 10 * MIB);
    let one = Held::new(10, 1);
    let id_a = a.create_ok(&srv, &s, &r).await;
    let id_b = b.create_ok(&srv, &s, &r).await;
    let over = |resp: Resp| resp.assert_err(StatusCode::CONFLICT, ApiErrorCode::QuotaExceeded);
    over(one.create(&srv, &s, &r).await);
    // Nothing was stored by the refused creates.
    assert_eq!(list(&srv, &s, "sender").await.holds.len(), 2);

    // Cancel frees it.
    assert_eq!(cancel(&srv, &id_b, &s).await.status, StatusCode::NO_CONTENT);
    let id_c = b.create_ok(&srv, &s, &r).await;
    over(one.create(&srv, &s, &r).await);

    // Delivery frees it.
    a.upload_all(&srv, &id_a, &s).await;
    over(one.create(&srv, &s, &r).await);
    assert_eq!(
        delivered(&srv, &id_a, &r).await.status,
        StatusCode::NO_CONTENT
    );
    let id_d = a.create_ok(&srv, &s, &r).await;
    over(one.create(&srv, &s, &r).await);

    // Expiry frees it, before the sweeper has run.
    b.upload_all(&srv, &id_c, &s).await;
    a.upload_all(&srv, &id_d, &s).await;
    over(one.create(&srv, &s, &r).await);
    srv.clock.advance(DAY);
    one.create_ok(&srv, &s, &r).await;
}

#[tokio::test]
async fn concurrent_creates_cannot_both_pass_the_sender_limit() {
    let srv = server!(|c| c.holds.max_sender_bytes = 10 * MIB);
    let (s, r) = pair(&srv).await;
    let srv = Arc::new(srv);
    let req = Held::new(11, 4 * MIB).request(&r);
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let srv = srv.clone();
        let req = req.clone();
        let session = *s.s();
        tasks.spawn(async move {
            srv.post(paths::HOLDS, Some(&req), Some(&session))
                .await
                .status
        });
    }
    let mut created = 0;
    let mut refused = 0;
    while let Some(status) = tasks.join_next().await {
        match status.expect("task") {
            StatusCode::CREATED => created += 1,
            StatusCode::CONFLICT => refused += 1,
            other => panic!("unexpected {other}"),
        }
    }
    assert_eq!((created, refused), (2, 10));
}

#[tokio::test]
async fn expiry_is_enforced_on_read_before_the_sweeper_and_then_by_it() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let s_id = s.id(&srv).await;
    let held = Held::new(12, 5 * MIB);
    let id = held.create_ok(&srv, &s, &r).await;
    srv.clock.advance(3600); // the clock starts at completion, not creation
    let st = held.upload_all(&srv, &id, &s).await;
    let expires = st.expires_at.expect("expires_at");

    srv.clock.advance(DAY - 1);
    assert_eq!(
        srv.get(&chunk_path(&id, 1), r.s()).await.status,
        StatusCode::OK
    );
    srv.clock.advance(1);
    assert_eq!(srv.clock.now(), expires);
    // Refused on every read even though the sweeper has not run.
    let gone = |r: Resp| r.assert_err(StatusCode::GONE, ApiErrorCode::Expired);
    gone(srv.get(&hold_path(paths::HOLD_HEADER, &id), r.s()).await);
    gone(srv.get(&chunk_path(&id, 0), r.s()).await);
    gone(
        get_range(
            &srv,
            &chunk_path(&id, 0),
            r.s(),
            &format!("bytes=0-{}", SEALED - 1),
        )
        .await,
    );
    gone(delivered(&srv, &id, &r).await);
    assert!(list(&srv, &r, "receiver").await.holds.is_empty());
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert_eq!(st.state, HoldState::Expired);
    assert_eq!(
        list(&srv, &s, "sender").await.holds[0].state,
        HoldState::Expired
    );
    // The objects are still there until the sweeper runs.
    assert_eq!(objects(&srv, &id).await.len(), 3);
    assert!(
        !srv.notifier
            .events()
            .iter()
            .any(|(_, what, _)| *what == "expired")
    );

    let report = holds::sweep(&srv.state).await.expect("sweep");
    assert_eq!((report.expired, report.objects_deleted), (1, 1));
    assert!(objects(&srv, &id).await.is_empty());
    assert!(srv.notifier.events().contains(&(s_id, "expired", id)));
    // Idempotent: a second run (or another instance) changes nothing and notifies once.
    let again = holds::sweep(&srv.state).await.expect("sweep");
    assert_eq!(again, holds::SweepReport::default());
    let expired_events = srv
        .notifier
        .events()
        .iter()
        .filter(|(_, what, _)| *what == "expired")
        .count();
    assert_eq!(expired_events, 1);
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert_eq!(st.state, HoldState::Expired);
    gone(srv.get(&chunk_path(&id, 0), r.s()).await);
}

#[tokio::test]
async fn idle_incomplete_upload_is_dropped_after_24_hours() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let s_id = s.id(&srv).await;
    let held = Held::new(13, 9 * MIB);
    let id = held.create_ok(&srv, &s, &r).await;
    held.put_segment(&srv, &id, 0, &s).await;
    // Activity keeps it alive.
    srv.clock.advance(DAY - 1);
    assert_eq!(
        held.put_segment(&srv, &id, 1, &s).await.status,
        StatusCode::NO_CONTENT
    );
    srv.clock.advance(DAY - 1);
    assert_eq!(
        holds::sweep(&srv.state).await.expect("sweep").idle_dropped,
        0
    );
    srv.clock.advance(1);
    // Refused at once, before the sweeper.
    held.put_segment(&srv, &id, 2, &s)
        .await
        .assert_err(StatusCode::GONE, ApiErrorCode::Expired);
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert_eq!(st.state, HoldState::Expired);
    assert_eq!(objects(&srv, &id).await.len(), 2);
    let report = holds::sweep(&srv.state).await.expect("sweep");
    assert_eq!((report.idle_dropped, report.objects_deleted), (1, 1));
    assert!(objects(&srv, &id).await.is_empty());
    assert_eq!(srv.notifier.events(), vec![(s_id, "expired", id)]);
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert_eq!((st.state, st.completed_at), (HoldState::Expired, None));
}

#[tokio::test]
async fn cancel_mid_upload_deletes_objects() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let held = Held::new(14, 9 * MIB);
    let id = held.create_ok(&srv, &s, &r).await;
    held.put_header(&srv, &id, &s).await;
    held.put_segment(&srv, &id, 1, &s).await;
    assert_eq!(objects(&srv, &id).await.len(), 2);
    assert_eq!(cancel(&srv, &id, &s).await.status, StatusCode::NO_CONTENT);
    assert!(objects(&srv, &id).await.is_empty());
    let st: HoldStatus = status(&srv, &id, &s).await.ok();
    assert_eq!(st.state, HoldState::Cancelled);
    held.put_segment(&srv, &id, 0, &s)
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    assert!(objects(&srv, &id).await.is_empty());
    // Idempotent, and the receiver never learns of it.
    assert_eq!(cancel(&srv, &id, &s).await.status, StatusCode::NO_CONTENT);
    status(&srv, &id, &r)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    assert!(srv.notifier.events().is_empty());
    // Cancelling a ready hold works too; the receiver then gets a conflict.
    let id2 = held.create_ok(&srv, &s, &r).await;
    held.upload_all(&srv, &id2, &s).await;
    assert_eq!(cancel(&srv, &id2, &s).await.status, StatusCode::NO_CONTENT);
    assert!(objects(&srv, &id2).await.is_empty());
    srv.get(&chunk_path(&id2, 0), r.s())
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
}

#[tokio::test]
async fn released_devices_holds_are_removed() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let held = Held::new(15, MIB);
    let ready = held.create_ok(&srv, &s, &r).await;
    held.upload_all(&srv, &ready, &s).await;
    let open = held.create_ok(&srv, &s, &r).await;
    held.put_segment(&srv, &open, 0, &s).await;
    // Release the receiver only (the 90-day job sets the same column).
    sqlx::query("UPDATE devices SET released_at = $2 WHERE id = $1")
        .bind(r.id(&srv).await)
        .bind(srv.clock.now())
        .execute(&srv.state.db)
        .await
        .expect("release");
    // Before the sweeper, nobody can use them.
    status(&srv, &ready, &s)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    let report = holds::sweep(&srv.state).await.expect("sweep");
    assert_eq!(report.released, 2);
    assert_eq!(report.objects_deleted, 2);
    assert_eq!(report.tombstones_purged, 2);
    assert!(objects(&srv, &ready).await.is_empty());
    assert!(objects(&srv, &open).await.is_empty());
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM held_files")
        .fetch_one(&srv.state.db)
        .await
        .expect("count");
    assert_eq!(rows, 0);
    assert!(srv.notifier.events().iter().all(|(_, w, _)| *w == "ready"));
}

#[tokio::test]
async fn hold_of_64_mib_streams_end_to_end() {
    let srv = server!(long_sessions);
    let (s, r) = pair(&srv).await;
    let held = Held::new(16, 64 * MIB + 12_345);
    assert_eq!(held.layout.segment_count(), 17);
    let id = held.create_ok(&srv, &s, &r).await;
    held.upload_all(&srv, &id, &s).await;
    let mut total = 0u64;
    for seg in 0..held.layout.segment_count() {
        // Streamed by the client too: chunks are compared as they arrive.
        let res = srv
            .http
            .get(format!("{}{}", srv.base, chunk_path(&id, seg)))
            .header(PROTOCOL_HEADER, "1")
            .bearer_auth(r.s().to_base64())
            .send()
            .await
            .expect("request");
        assert_eq!(res.status(), StatusCode::OK);
        let want = held.segment(seg);
        let mut off = 0usize;
        let mut pieces = 0;
        let mut res = res;
        while let Some(piece) = res.chunk().await.expect("chunk") {
            assert_eq!(&want[off..off + piece.len()], &piece[..], "segment {seg}");
            off += piece.len();
            pieces += 1;
        }
        assert_eq!(off, want.len());
        if want.len() > 1 << 20 {
            assert!(pieces > 1, "segment {seg} arrived in one piece");
        }
        total += off as u64;
    }
    assert_eq!(total, held.layout.held_total_len());
    assert_eq!(
        delivered(&srv, &id, &r).await.status,
        StatusCode::NO_CONTENT
    );
    assert!(objects(&srv, &id).await.is_empty());
}

// --- storage contract: filesystem and S3-compatible ---

async fn read_all(storage: &dyn HoldStorage, key: ObjectKey, range: Option<Range<u64>>) -> Vec<u8> {
    let stream = storage.get(key, range).await.expect("get");
    let pieces: Vec<Bytes> = stream.try_collect().await.expect("stream");
    pieces.concat()
}

/// What every `HoldStorage` must do.
async fn storage_contract(storage: Arc<dyn HoldStorage>) {
    let a = HoldId(synk_server::crypto::random().expect("rng"));
    let b = HoldId(synk_server::crypto::random().expect("rng"));
    assert!(storage.list(a).await.expect("list").is_empty());
    assert_eq!(storage.delete_hold(a).await.expect("delete"), 0);
    assert!(matches!(
        storage.get(ObjectKey::header(a), None).await,
        Err(StorageError::NotFound)
    ));

    let seg = Bytes::from(fill(99, 0, 4 * MIB + 256));
    let small = Bytes::from(fill(99, 1, 17));
    storage
        .put(ObjectKey::header(a), Bytes::from_static(b"header v1"))
        .await
        .expect("put");
    storage
        .put(ObjectKey::segment(a, 0), seg.clone())
        .await
        .expect("put");
    storage
        .put(ObjectKey::segment(a, 10), small.clone())
        .await
        .expect("put");
    storage
        .put(ObjectKey::segment(b, 0), small.clone())
        .await
        .expect("put");
    assert_eq!(
        storage.list(a).await.expect("list"),
        vec![
            ObjectName::Header,
            ObjectName::Segment(0),
            ObjectName::Segment(10)
        ]
    );
    assert_eq!(
        read_all(&*storage, ObjectKey::segment(a, 0), None).await,
        seg
    );
    assert_eq!(
        read_all(&*storage, ObjectKey::segment(a, 10), None).await,
        small
    );
    let r = SEALED..3 * SEALED;
    assert_eq!(
        read_all(&*storage, ObjectKey::segment(a, 0), Some(r.clone())).await,
        seg[r.start as usize..r.end as usize]
    );
    let tail = 15 * SEALED..seg.len() as u64;
    assert_eq!(
        read_all(&*storage, ObjectKey::segment(a, 0), Some(tail.clone())).await,
        seg[tail.start as usize..]
    );
    // Replace.
    storage
        .put(ObjectKey::header(a), Bytes::from_static(b"header v2"))
        .await
        .expect("put");
    assert_eq!(
        read_all(&*storage, ObjectKey::header(a), None).await,
        b"header v2"
    );

    // Streamed puts (p5-17): exact size stored; short or long bodies fail with
    // `Body` and leave the previous object (or none) in place.
    let pieces = |v: Vec<Bytes>| -> synk_server::storage::ByteStream {
        Box::pin(futures_util::stream::iter(v.into_iter().map(Ok)))
    };
    let half = seg.len() / 2;
    storage
        .put_stream(
            ObjectKey::segment(a, 1),
            seg.len() as u64,
            pieces(vec![seg.slice(..half), seg.slice(half..)]),
        )
        .await
        .expect("put_stream");
    assert_eq!(
        read_all(&*storage, ObjectKey::segment(a, 1), None).await,
        seg
    );
    for body in [
        vec![small.slice(..10)],
        vec![small.clone(), Bytes::from_static(b"x")],
    ] {
        for key in [ObjectKey::segment(a, 1), ObjectKey::segment(a, 2)] {
            let e = storage
                .put_stream(key, small.len() as u64, pieces(body.clone()))
                .await
                .expect_err("wrong length");
            assert!(matches!(e, StorageError::Body(_)), "{e}");
        }
    }
    assert_eq!(
        read_all(&*storage, ObjectKey::segment(a, 1), None).await,
        seg
    );
    assert!(matches!(
        storage.get(ObjectKey::segment(a, 2), None).await,
        Err(StorageError::NotFound)
    ));
    assert_eq!(
        storage.list(a).await.expect("list"),
        vec![
            ObjectName::Header,
            ObjectName::Segment(0),
            ObjectName::Segment(1),
            ObjectName::Segment(10)
        ]
    );

    // Deleting a hold removes all of its objects and nothing else; idempotent.
    assert_eq!(storage.delete_hold(a).await.expect("delete"), 4);
    assert!(storage.list(a).await.expect("list").is_empty());
    assert!(matches!(
        storage.get(ObjectKey::segment(a, 0), None).await,
        Err(StorageError::NotFound)
    ));
    assert_eq!(storage.delete_hold(a).await.expect("delete"), 0);
    assert_eq!(
        storage.list(b).await.expect("list"),
        vec![ObjectName::Segment(0)]
    );
    storage.delete_hold(b).await.expect("delete");
}

#[tokio::test]
async fn filesystem_storage_contract() {
    let root = crate::support::temp_hold_root();
    storage_contract(Arc::new(FsStorage::new(&root))).await;
    let _ = std::fs::remove_dir_all(root);
}

const S3_IMAGE: &str = "bitnamilegacy/minio:2025.7.23";
const S3_USER: &str = "synktest";
const S3_PASSWORD: &str = "synktest-secret";
const S3_BUCKET: &str = "synk-holds";

/// Endpoint of a throwaway MinIO (or `SYNK_TEST_S3_ENDPOINT`, which must accept the test
/// credentials and have the bucket), or `None` without Docker.
fn s3_endpoint() -> Option<String> {
    static URL: OnceLock<Option<String>> = OnceLock::new();
    URL.get_or_init(|| {
        if let Ok(url) = std::env::var("SYNK_TEST_S3_ENDPOINT")
            && !url.is_empty()
        {
            return Some(url);
        }
        if !docker_available() {
            assert!(
                std::env::var("SYNK_TEST_REQUIRE_DB").is_err(),
                "SYNK_TEST_REQUIRE_DB is set but Docker is not available for the S3 tests"
            );
            return None;
        }
        let id = docker(&[
            "run",
            "-d",
            "--rm",
            "--label",
            "synk-server-test=1",
            "-e",
            &format!("MINIO_ROOT_USER={S3_USER}"),
            "-e",
            &format!("MINIO_ROOT_PASSWORD={S3_PASSWORD}"),
            "-e",
            &format!("MINIO_DEFAULT_BUCKETS={S3_BUCKET}"),
            "-p",
            "127.0.0.1::9000",
            S3_IMAGE,
        ]);
        let watchdog = format!(
            "while kill -0 {} 2>/dev/null; do sleep 1; done; docker rm -f {} >/dev/null 2>&1",
            std::process::id(),
            id
        );
        let _ = std::process::Command::new("sh")
            .args(["-c", &watchdog])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        let port_line = docker(&["port", &id, "9000/tcp"]);
        let port = port_line
            .lines()
            .next()
            .and_then(|l| l.rsplit(':').next())
            .expect("mapped port")
            .to_owned();
        Some(format!("http://127.0.0.1:{port}"))
    })
    .clone()
}

/// An S3 store under a fresh prefix, once the bucket accepts writes.
async fn s3_storage() -> Option<Arc<dyn HoldStorage>> {
    let endpoint = s3_endpoint()?;
    let config = S3Config {
        endpoint,
        region: "us-east-1".into(),
        bucket: std::env::var("SYNK_TEST_S3_BUCKET").unwrap_or_else(|_| S3_BUCKET.into()),
        access_key_id: Secret(
            std::env::var("SYNK_TEST_S3_ACCESS_KEY_ID").unwrap_or_else(|_| S3_USER.into()),
        ),
        secret_access_key: Secret(
            std::env::var("SYNK_TEST_S3_SECRET_ACCESS_KEY").unwrap_or_else(|_| S3_PASSWORD.into()),
        ),
        path_style: true,
        allow_http: true,
        prefix: format!(
            "test-{}",
            data_encoding::HEXLOWER.encode(&synk_server::crypto::random::<6>().expect("rng"))
        ),
    };
    let storage = Arc::new(S3Storage::new(&config).expect("s3 config"));
    // MinIO answers before its bucket exists; wait until a write works.
    let probe = HoldId([0; 16]);
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match storage.put(ObjectKey::header(probe), Bytes::new()).await {
            Ok(()) => break,
            Err(e) => {
                assert!(Instant::now() < deadline, "S3 test server not ready: {e}");
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
    storage.delete_hold(probe).await.expect("cleanup");
    Some(storage)
}

macro_rules! s3 {
    () => {
        match s3_storage().await {
            Some(s) => s,
            None => {
                eprintln!("SKIPPED {}: Docker is not available", module_path!());
                return;
            }
        }
    };
}

#[tokio::test]
async fn s3_storage_contract() {
    let storage = s3!();
    storage_contract(storage).await;
}

#[tokio::test]
async fn s3_backed_server_round_trip() {
    let storage = s3!();
    let Some(srv) = TestServer::start_with_storage(|_| {}, Some(storage)).await else {
        eprintln!("SKIPPED: no PostgreSQL");
        return;
    };
    let (s, r) = pair(&srv).await;
    let held = Held::new(17, 9 * MIB + 5);
    let id = held.create_ok(&srv, &s, &r).await;
    held.upload_all(&srv, &id, &s).await;
    for seg in 0..3 {
        assert_eq!(
            srv.get(&chunk_path(&id, seg), r.s()).await.body,
            held.segment(seg)
        );
    }
    let g = get_range(
        &srv,
        &chunk_path(&id, 1),
        r.s(),
        &format!("bytes={}-", 14 * SEALED),
    )
    .await;
    assert_eq!(g.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(g.body, held.segment(1)[14 * SEALED as usize..]);
    assert_eq!(objects(&srv, &id).await.len(), 4);
    assert_eq!(
        delivered(&srv, &id, &r).await.status,
        StatusCode::NO_CONTENT
    );
    assert!(objects(&srv, &id).await.is_empty());
}

// --- hold events over `/v1/events` ---

/// How long "nothing arrives" is watched for.
const QUIET: Duration = Duration::from_millis(400);

/// Sender, receiver, and an onlooker connected to both, each with an open event stream
/// (opened after the contacts are made, so no contact events are pending).
async fn listening_trio(srv: &TestServer) -> ([User; 3], [EventClient; 3]) {
    let (s, r) = pair(srv).await;
    let o = User::new(srv, "onlooker").await;
    for name in ["sender", "receiver"] {
        o.add_ok(srv, name).await;
    }
    s.add_ok(srv, "onlooker").await;
    r.add_ok(srv, "onlooker").await;
    let (es, _) = EventClient::connect_ok(srv, s.s()).await;
    let (er, _) = EventClient::connect_ok(srv, r.s()).await;
    let (eo, _) = EventClient::connect_ok(srv, o.s()).await;
    ([s, r, o], [es, er, eo])
}

#[tokio::test]
async fn ready_and_delivered_events_reach_only_the_right_device() {
    let srv = server!(long_sessions);
    let ([s, r, _o], [mut es, mut er, mut eo]) = listening_trio(&srv).await;
    let held = Held::new(16, 5 * MIB);
    let id = held.create_ok(&srv, &s, &r).await;

    // Uploading tells nobody; completing tells the receiver.
    held.put_header(&srv, &id, &s).await;
    held.put_segment(&srv, &id, 0, &s).await;
    er.quiet(QUIET).await;
    held.put_segment(&srv, &id, 1, &s).await;
    let st: HoldStatus = complete(&srv, &id, &s).await.ok();
    assert_eq!(er.event().await, ServerEvent::HoldReady { hold: st });
    es.quiet(QUIET).await;
    eo.quiet(QUIET).await;
    // Completing again tells nobody again.
    complete(&srv, &id, &s).await.ok::<HoldStatus>();
    er.quiet(QUIET).await;

    // Confirmation tells the sender, once, with the receiver's receipt.
    assert_eq!(
        delivered(&srv, &id, &r).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        es.event().await,
        ServerEvent::HoldDelivered {
            hold_id: id,
            receipt: Some(synk_proto::ByteBuf(receipt_of(&id)))
        }
    );
    assert_eq!(
        delivered(&srv, &id, &r).await.status,
        StatusCode::NO_CONTENT
    );
    es.quiet(QUIET).await;
    er.quiet(QUIET).await;
    eo.quiet(QUIET).await;
}

#[tokio::test]
async fn expired_events_reach_only_the_sender() {
    let srv = server!(long_sessions);
    let ([s, r, _o], [mut es, mut er, mut eo]) = listening_trio(&srv).await;

    // A completed hold passes 24 h unclaimed; the sweeper expires it.
    let held = Held::new(17, 5 * MIB);
    let ready = held.create_ok(&srv, &s, &r).await;
    let st = held.upload_all(&srv, &ready, &s).await;
    assert_eq!(er.event().await, ServerEvent::HoldReady { hold: st });
    srv.clock.advance(DAY);
    // Refused on read before the sweeper runs, but the event comes from the sweeper.
    srv.get(&chunk_path(&ready, 0), r.s())
        .await
        .assert_err(StatusCode::GONE, ApiErrorCode::Expired);
    es.quiet(QUIET).await;
    let report = holds::sweep(&srv.state).await.expect("sweep");
    assert_eq!(report.expired, 1);
    assert_eq!(
        es.event().await,
        ServerEvent::HoldExpired { hold_id: ready }
    );
    // A second run (or another instance) tells nobody again.
    assert_eq!(
        holds::sweep(&srv.state).await.expect("sweep"),
        holds::SweepReport::default()
    );

    // An incomplete upload left idle for 24 h is dropped.
    let idle = held.create_ok(&srv, &s, &r).await;
    held.put_segment(&srv, &idle, 0, &s).await;
    srv.clock.advance(DAY);
    let report = holds::sweep(&srv.state).await.expect("sweep");
    assert_eq!(report.idle_dropped, 1);
    assert_eq!(es.event().await, ServerEvent::HoldExpired { hold_id: idle });

    es.quiet(QUIET).await;
    er.quiet(QUIET).await;
    eo.quiet(QUIET).await;
}
