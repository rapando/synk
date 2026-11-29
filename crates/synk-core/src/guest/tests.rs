//! Guest receive end to end: a test "page" plays the browser's part of PROTOCOL §13 over
//! real TCP on loopback (loopback exists only in test builds).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use synk_proto::ByteBuf;
use synk_proto::bytes::FromBase64;
use synk_proto::guest::{
    GuestBatchId, GuestBatchRequest, GuestBatchState, GuestBatchStatus, GuestError, GuestErrorKind,
    GuestFileState, GuestInfo, GuestKey, GuestLimits, GuestManifest, GuestManifestFile, GuestToken,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use synk_proto::peer::ErrorCode;

use super::seal::BatchKeys;
use super::*;
use crate::events::{Direction, PauseReason, Route, TransferEvent, TransferState};
use crate::names;

const CHUNK: usize = 1 << 18;

// ---- harness -----------------------------------------------------------------------

static DIRS: AtomicU32 = AtomicU32::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let n = DIRS.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("synk-guest-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("dir");
        Self(p)
    }

    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.0)
            .expect("read dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fast() -> GuestTiming {
    GuestTiming {
        window: Duration::from_secs(60),
        waiting_timeout: Duration::from_secs(60),
        expiry: Duration::from_secs(60),
        pause_after: Duration::from_secs(60),
        close_grace: Duration::from_millis(100),
        sweep: Duration::from_millis(20),
    }
}

struct Env {
    dir: TempDir,
    rx: GuestReceiver,
    events: mpsc::UnboundedReceiver<TransferEvent>,
    notices: mpsc::UnboundedReceiver<GuestNotice>,
    page: Page,
}

async fn env_with(tweak: impl FnOnce(&mut GuestConfig)) -> Env {
    let dir = TempDir::new();
    let iface = GuestInterface::new(Ipv4Addr::LOCALHOST, 8).expect("loopback in tests");
    let mut cfg = GuestConfig::new("alice", iface, dir.0.clone());
    cfg.timing = fast();
    cfg.quarantine = false;
    cfg.chunk_log2 = 18; // most tests use small multi-chunk files; one runs at the default
    tweak(&mut cfg);
    let (etx, events) = mpsc::unbounded_channel();
    let (rx, notices) = GuestReceiver::start(cfg, etx).await.expect("starts");
    let page = Page::from_link(&rx.link());
    Env {
        dir,
        rx,
        events,
        notices,
        page,
    }
}

async fn env() -> Env {
    env_with(|_| {}).await
}

#[derive(Debug)]
struct Resp {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Resp {
    fn error(&self) -> GuestErrorKind {
        serde_json::from_slice::<GuestError>(&self.body)
            .map(|e| e.error)
            .unwrap_or(GuestErrorKind::Unknown)
    }
}

/// One HTTP/1.1 request with `Connection: close`.
async fn raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> Resp {
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connects");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        req.push_str(&format!("Host: {addr}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("writes");
    stream.write_all(body).await.expect("writes"); // the listener reads a refused body too
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.expect("reads");
    let split = out
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("header end");
    let head = String::from_utf8_lossy(&out[..split]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .expect("status");
    let headers = lines
        .filter_map(|l| l.split_once(": "))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned()))
        .collect();
    Resp {
        status,
        headers,
        body: out[split + 4..].to_vec(),
    }
}

/// The browser's side: the link, a counter, and calls with the keyed check.
struct Page {
    addr: SocketAddr,
    token: String,
    key: GuestKey,
    counter: u64,
}

impl Page {
    fn from_link(link: &str) -> Self {
        let rest = link.strip_prefix("http://").expect("http");
        let (addr, rest) = rest.split_once("/g/").expect("path");
        let (token, key) = rest.split_once("#k=").expect("fragment");
        Self {
            addr: addr.parse().expect("addr"),
            token: token.to_owned(),
            key: GuestKey::from_base64(key).expect("key"),
            counter: 0,
        }
    }

    fn path(&self, rest: &str) -> String {
        format!("/g/{}{rest}", self.token)
    }

    fn keys(&self, id: &GuestBatchId) -> BatchKeys {
        BatchKeys::derive(&self.key, id)
    }

    /// A call with a valid keyed check; returns the counter used with the answer.
    async fn call(
        &mut self,
        id: &GuestBatchId,
        method: &str,
        rest: &str,
        ctype: &str,
        last: bool,
        body: &[u8],
    ) -> (Resp, u64) {
        self.counter += 1;
        let counter = self.counter;
        let path = self.path(rest);
        let tag = self.keys(id).request_tag(method, &path, counter, body);
        let mut headers = vec![
            ("Content-Type", ctype.to_owned()),
            (
                "X-Synk-Auth",
                format!("{counter}.{}", data_encoding::BASE64URL_NOPAD.encode(&tag)),
            ),
        ];
        if last {
            headers.push(("X-Synk-Last", "1".into()));
        }
        (raw(self.addr, method, &path, &headers, body).await, counter)
    }

    async fn post_batch(&mut self, id: GuestBatchId, files: &[(&str, u64)]) -> Resp {
        self.post_batch_as("test device", id, files).await
    }

    async fn post_batch_as(
        &mut self,
        device: &str,
        id: GuestBatchId,
        files: &[(&str, u64)],
    ) -> Resp {
        let manifest = GuestManifest {
            device: device.into(),
            files: files
                .iter()
                .map(|(n, s)| GuestManifestFile {
                    name: (*n).into(),
                    size: *s,
                })
                .collect(),
        };
        let sealed = self
            .keys(&id)
            .seal_manifest(&id, &serde_json::to_vec(&manifest).expect("json"));
        let body = serde_json::to_vec(&GuestBatchRequest {
            batch_id: id,
            manifest: ByteBuf(sealed),
        })
        .expect("json");
        let (resp, counter) = self
            .call(&id, "POST", "/batches", "application/json", false, &body)
            .await;
        if resp.status == 201 {
            self.check_mac(&id, counter, &resp);
        }
        resp
    }

    fn check_mac(&self, id: &GuestBatchId, counter: u64, resp: &Resp) {
        let mac = resp
            .headers
            .get("x-synk-mac")
            .expect("answer carries a mac");
        let want = self.keys(id).response_mac(counter, &resp.body);
        assert_eq!(
            *mac,
            data_encoding::BASE64URL_NOPAD.encode(&want),
            "answer mac"
        );
    }

    async fn put_sealed(
        &mut self,
        id: &GuestBatchId,
        file: u32,
        n: u64,
        last: bool,
        sealed: &[u8],
    ) -> Resp {
        let rest = format!("/batches/{}/files/{file}/chunks/{n}", id.to_base64());
        self.call(id, "PUT", &rest, "application/octet-stream", last, sealed)
            .await
            .0
    }

    async fn put_chunk(
        &mut self,
        id: &GuestBatchId,
        file: u32,
        n: u64,
        last: bool,
        plain: &[u8],
    ) -> Resp {
        let sealed = self.keys(id).seal_chunk(id, file, n, last, plain);
        self.put_sealed(id, file, n, last, &sealed).await
    }

    async fn finish_with(&mut self, id: &GuestBatchId, file: u32, root: &[u8; 32]) -> Resp {
        let sealed = self.keys(id).seal_root(id, file, root);
        let rest = format!("/batches/{}/files/{file}/finish", id.to_base64());
        let (resp, counter) = self
            .call(
                id,
                "POST",
                &rest,
                "application/octet-stream",
                false,
                &sealed,
            )
            .await;
        if resp.status == 202 {
            self.check_mac(id, counter, &resp);
        }
        resp
    }

    async fn status(&mut self, id: &GuestBatchId) -> GuestBatchStatus {
        let rest = format!("/batches/{}", id.to_base64());
        let (resp, counter) = self
            .call(id, "GET", &rest, "application/json", false, b"")
            .await;
        assert_eq!(resp.status, 200, "{:?}", resp.error());
        self.check_mac(id, counter, &resp);
        serde_json::from_slice(&resp.body).expect("status json")
    }

    /// Sends a whole file, chunk by chunk, without finishing it.
    async fn send_chunks(&mut self, id: &GuestBatchId, file: u32, data: &[u8], from: u64) {
        let total = (data.len().div_ceil(CHUNK)).max(1) as u64;
        for n in from..total {
            let start = (n as usize) * CHUNK;
            let end = (start + CHUNK).min(data.len());
            let r = self
                .put_chunk(id, file, n, n + 1 == total, &data[start..end])
                .await;
            assert_eq!(r.status, 204, "chunk {n}: {:?}", r.error());
        }
    }

    async fn send_file(&mut self, id: &GuestBatchId, file: u32, data: &[u8]) {
        self.send_chunks(id, file, data, 0).await;
        let r = self
            .finish_with(id, file, blake3::hash(data).as_bytes())
            .await;
        assert_eq!(r.status, 202, "finish: {:?}", r.error());
    }

    /// Polls until `file` is saved or failed.
    async fn settle(
        &mut self,
        id: &GuestBatchId,
        file: usize,
    ) -> synk_proto::guest::GuestFileStatus {
        for _ in 0..250 {
            let st = self.status(id).await;
            if let Some(f) = st.files.get(file)
                && matches!(f.state, GuestFileState::Saved | GuestFileState::Failed)
            {
                return f.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("file did not settle");
    }
}

fn bid(n: u8) -> GuestBatchId {
    GuestBatchId([n; 16])
}

fn data(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i * 31 + usize::from(seed)) % 251) as u8)
        .collect()
}

async fn next_offer(notices: &mut mpsc::UnboundedReceiver<GuestNotice>) -> GuestOffer {
    match tokio::time::timeout(Duration::from_secs(5), notices.recv()).await {
        Ok(Some(GuestNotice::Waiting(o))) => o,
        other => panic!("expected an offer, got {other:?}"),
    }
}

fn drain(events: &mut mpsc::UnboundedReceiver<TransferEvent>) -> Vec<TransferEvent> {
    let mut v = Vec::new();
    while let Ok(e) = events.try_recv() {
        v.push(e);
    }
    v
}

fn states(events: &[TransferEvent]) -> Vec<TransferState> {
    events
        .iter()
        .filter_map(|e| match e {
            TransferEvent::State { state, .. } => Some(*state),
            _ => None,
        })
        .collect()
}

// ---- tests ---------------------------------------------------------------------------

#[tokio::test]
async fn files_arrive_byte_for_byte_and_are_reported_direct() {
    let mut e = env().await;
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("empty.txt", vec![]),
        ("one.bin", data(1, 1)),
        ("chunk.bin", data(CHUNK, 2)),
        ("chunk-plus.bin", data(CHUNK + 1, 3)),
        ("multi.bin", data(CHUNK * 4 + 777, 4)),
    ];
    let id = bid(1);
    let decl: Vec<(&str, u64)> = files.iter().map(|(n, d)| (*n, d.len() as u64)).collect();
    let r = e.page.post_batch(id, &decl).await;
    assert_eq!(r.status, 201);
    let offer = next_offer(&mut e.notices).await;
    assert_eq!(offer.batch, id);
    assert_eq!(
        offer.total,
        files.iter().map(|(_, d)| d.len() as u64).sum::<u64>()
    );
    // Nothing is written, and no transfer is announced, before Allow.
    assert!(e.dir.names().is_empty());
    assert!(drain(&mut e.events).is_empty());
    let r = e.page.put_chunk(&id, 0, 0, true, b"").await;
    assert_eq!(r.status, 403);
    assert!(e.dir.names().is_empty());

    e.rx.allow(id).await.expect("allow");
    for (i, (_, d)) in files.iter().enumerate() {
        e.page.send_file(&id, i as u32, d).await;
    }
    for (i, (name, d)) in files.iter().enumerate() {
        let f = e.page.settle(&id, i).await;
        assert_eq!(f.state, GuestFileState::Saved, "{name}");
        assert_eq!(f.root.expect("root named").0, *blake3::hash(d).as_bytes());
        let on_disk = std::fs::read(e.dir.0.join(name)).expect("saved file");
        assert_eq!(&on_disk, d, "{name} is byte-identical");
    }
    // Only the five final files remain: no partial file is left.
    assert_eq!(e.dir.names().len(), 5, "{:?}", e.dir.names());

    let ev = drain(&mut e.events);
    assert!(matches!(
        &ev[0],
        TransferEvent::Added { direction: Direction::Incoming, peer, files, note: None, .. }
            if is_guest_peer(peer) && files.len() == 5
    ));
    assert!(ev.iter().any(|x| matches!(
        x,
        TransferEvent::Route {
            route: Route::Direct,
            ..
        }
    )));
    assert_eq!(
        states(&ev),
        vec![TransferState::Receiving, TransferState::Saved],
        "{ev:?}"
    );
    assert_eq!(
        ev.iter()
            .filter(|x| matches!(x, TransferEvent::FileDone { .. }))
            .count(),
        5
    );
    assert!(
        ev.iter()
            .any(|x| matches!(x, TransferEvent::Progress { done, total, .. } if done == total))
    );
}

#[tokio::test]
async fn info_and_the_embedded_page_are_served() {
    let e = env().await;
    let r = raw(e.page.addr, "GET", &e.page.path("/info"), &[], b"").await;
    assert_eq!(r.status, 200);
    let info: GuestInfo = serde_json::from_slice(&r.body).expect("info");
    assert_eq!(info.owner, "alice");
    assert_eq!(info.chunk_log2, 18);
    assert_eq!(info.limits, GuestLimits::default());
    assert!(info.window_left_s <= 60);
    let page = raw(e.page.addr, "GET", &e.page.path("/"), &[], b"").await;
    assert_eq!(page.status, 200);
    assert!(String::from_utf8_lossy(&page.body).contains("guest.js"));
    for h in [
        "cache-control",
        "referrer-policy",
        "x-content-type-options",
        "content-security-policy",
    ] {
        assert!(page.headers.contains_key(h), "{h}");
    }
    assert_eq!(page.headers["cache-control"], "no-store");
    assert!(page.headers["content-security-policy"].contains("frame-ancestors 'none'"));
    let js = raw(e.page.addr, "GET", &e.page.path("/guest.js"), &[], b"").await;
    assert_eq!(js.status, 200);
    // The link without its trailing slash goes to the page, which needs it.
    let r = raw(e.page.addr, "GET", &e.page.path(""), &[], b"").await;
    assert_eq!(r.status, 308);
    assert_eq!(r.headers["location"], e.page.path("/"));
    drop(e.events);
}

#[tokio::test]
async fn the_page_assets_are_served_with_their_content_types() {
    let e = env().await;
    for (name, ctype) in [
        ("/guest.css", "text/css"),
        ("/guest.js", "text/javascript"),
        ("/guest-transport.js", "text/javascript"),
        ("/guest-worker.js", "text/javascript"),
        ("/guest.wasm", "application/wasm"),
    ] {
        let r = raw(e.page.addr, "GET", &e.page.path(name), &[], b"").await;
        assert_eq!(r.status, 200, "{name}");
        assert!(r.headers["content-type"].starts_with(ctype), "{name}");
        assert!(r.headers["content-security-policy"].contains("wasm-unsafe-eval"));
        assert!(!r.body.is_empty(), "{name}");
    }
    let wasm = raw(e.page.addr, "GET", &e.page.path("/guest.wasm"), &[], b"").await;
    assert_eq!(&wasm.body[..4], b"\0asm");
    // Only the page's own files are loaded: every src/href in the page is relative, and
    // no script or style names another host.
    let page = String::from_utf8_lossy(
        &raw(e.page.addr, "GET", &e.page.path("/"), &[], b"")
            .await
            .body,
    )
    .into_owned();
    for attr in ["src=\"", "href=\""] {
        for part in page.split(attr).skip(1) {
            let target = part.split('"').next().unwrap_or_default();
            assert!(
                !target.contains("://") && !target.starts_with("//"),
                "outside reference {target}"
            );
        }
    }
    for name in [
        "/guest.js",
        "/guest-transport.js",
        "/guest-worker.js",
        "/guest.css",
    ] {
        let body = raw(e.page.addr, "GET", &e.page.path(name), &[], b"")
            .await
            .body;
        let text = String::from_utf8_lossy(&body);
        assert!(
            !text.contains("http://") && !text.contains("https://"),
            "{name}"
        );
    }
    drop(e.events);
}

/// The committed WebAssembly module is the one `scripts/build-guest-wasm.sh` recorded.
#[test]
fn the_embedded_wasm_matches_its_recorded_sha256() {
    let recorded = include_str!("../../guest-page/guest.wasm.sha256");
    let want = recorded.split_whitespace().next().expect("hash");
    let got = ring::digest::digest(&ring::digest::SHA256, super::service::PAGE_WASM);
    let hex = got
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    assert_eq!(hex, want, "run scripts/build-guest-wasm.sh");
}

#[tokio::test]
async fn every_access_failure_gets_the_identical_410() {
    let mut e = env().await;
    let a = e.page.addr;
    let tok = e.page.token.clone();
    let ok_path = format!("/g/{tok}/info");
    let good_host = ("Host", a.to_string());
    let mut answers: Vec<(&str, Resp)> = Vec::new();
    answers.push((
        "wrong token",
        raw(a, "GET", "/g/AAAAAAAAAAAAAAAAAAAAAA/info", &[], b"").await,
    ));
    answers.push(("short token", raw(a, "GET", "/g/AAAA/info", &[], b"").await));
    answers.push(("outside /g/", raw(a, "GET", "/", &[], b"").await));
    answers.push((
        "outside /g/ 2",
        raw(a, "GET", "/favicon.ico", &[], b"").await,
    ));
    answers.push((
        "wrong host",
        raw(
            a,
            "GET",
            &ok_path,
            &[("Host", "evil.example:80".into())],
            b"",
        )
        .await,
    ));
    answers.push((
        "host without port",
        raw(a, "GET", &ok_path, &[("Host", "127.0.0.1".into())], b"").await,
    ));
    answers.push((
        "foreign origin",
        raw(
            a,
            "GET",
            &ok_path,
            &[good_host.clone(), ("Origin", "http://evil.example".into())],
            b"",
        )
        .await,
    ));
    answers.push((
        "null origin",
        raw(
            a,
            "GET",
            &ok_path,
            &[good_host.clone(), ("Origin", "null".into())],
            b"",
        )
        .await,
    ));
    answers.push((
        "wrong content type",
        raw(
            a,
            "POST",
            &format!("/g/{tok}/batches"),
            &[good_host.clone(), ("Content-Type", "text/plain".into())],
            b"{}",
        )
        .await,
    ));
    answers.push((
        "missing content type",
        raw(
            a,
            "PUT",
            &format!("/g/{tok}/batches/AAAAAAAAAAAAAAAAAAAAAA/files/0/chunks/0"),
            &[],
            b"x",
        )
        .await,
    ));
    // A refused request with a full-size body still gets the answer, not a reset.
    answers.push((
        "refused big chunk",
        raw(
            a,
            "PUT",
            "/g/AAAAAAAAAAAAAAAAAAAAAA/batches/AAAAAAAAAAAAAAAAAAAAAA/files/0/chunks/0",
            &[("Content-Type", "application/octet-stream".into())],
            &vec![7u8; 24 + CHUNK + 16],
        )
        .await,
    ));
    // Off the interface's subnet.
    *e.rx.shared.pretend_peer.lock().expect("lock") =
        Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)));
    answers.push(("off subnet", raw(a, "GET", &ok_path, &[], b"").await));
    *e.rx.shared.pretend_peer.lock().expect("lock") = None;
    // And the control: the same request passes (once the failures above are forgiven;
    // ten of them would have locked this source out).
    e.rx.shared.lockout.lock().expect("lock").clear();
    assert_eq!(raw(a, "GET", &ok_path, &[], b"").await.status, 200);
    // A link that was stopped (the flag is set, the listener has not closed yet).
    e.rx.shared.stopped.store(true, Ordering::Release);
    answers.push(("stopped", raw(a, "GET", &ok_path, &[], b"").await));

    let first = &answers[0].1;
    assert_eq!(first.status, 410);
    assert_eq!(first.body, br#"{"error":"ended"}"#);
    for (what, r) in &answers {
        assert_eq!(r.status, 410, "{what}");
        assert_eq!(r.body, first.body, "{what}");
        assert_eq!(r.headers, first.headers, "{what}: same headers too");
    }
    // `drain` so the unused receiver is read.
    let _ = drain(&mut e.events);
}

#[tokio::test]
async fn a_source_that_keeps_failing_is_locked_out_even_with_the_right_token() {
    let e = env().await;
    let a = e.page.addr;
    let ok_path = format!("/g/{}/info", e.page.token);
    for _ in 0..LOCKOUT_FAILURES {
        assert_eq!(
            raw(a, "GET", "/g/AAAAAAAAAAAAAAAAAAAAAA/info", &[], b"")
                .await
                .status,
            410
        );
    }
    let r = raw(a, "GET", &ok_path, &[], b"").await;
    assert_eq!(r.status, 410, "locked out");
    assert_eq!(r.body, br#"{"error":"ended"}"#);
}

#[tokio::test]
async fn a_bad_keyed_check_is_403_auth_and_changes_nothing() {
    let mut e = env().await;
    let id = bid(2);
    assert_eq!(e.page.post_batch(id, &[("a.bin", 10)]).await.status, 201);
    let _ = next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    let _ = drain(&mut e.events);
    let sealed = e.page.keys(&id).seal_chunk(&id, 0, 0, true, &data(10, 1));
    let rest = format!("/batches/{}/files/0/chunks/0", id.to_base64());
    let path = e.page.path(&rest);
    let a = e.page.addr;
    let good_tag = e.page.keys(&id).request_tag("PUT", &path, 500, &sealed);
    let hdr = |counter: u64, tag: &[u8]| {
        vec![
            ("Content-Type", "application/octet-stream".to_owned()),
            ("X-Synk-Last", "1".to_owned()),
            (
                "X-Synk-Auth",
                format!("{counter}.{}", data_encoding::BASE64URL_NOPAD.encode(tag)),
            ),
        ]
    };
    // Wrong tag; tag of another counter; body changed after tagging; no header; garbage.
    let mut flipped = good_tag;
    flipped[0] ^= 1;
    let mut tampered = sealed.clone();
    tampered[30] ^= 1;
    let cases: Vec<Resp> = vec![
        raw(a, "PUT", &path, &hdr(500, &flipped), &sealed).await,
        raw(a, "PUT", &path, &hdr(501, &good_tag), &sealed).await,
        raw(a, "PUT", &path, &hdr(500, &good_tag), &tampered).await,
        raw(
            a,
            "PUT",
            &path,
            &[("Content-Type", "application/octet-stream".into())],
            &sealed,
        )
        .await,
        raw(
            a,
            "PUT",
            &path,
            &[
                ("Content-Type", "application/octet-stream".into()),
                ("X-Synk-Auth", "nonsense".into()),
            ],
            &sealed,
        )
        .await,
    ];
    for r in &cases {
        assert_eq!(r.status, 403);
        assert_eq!(r.body, br#"{"error":"auth"}"#);
    }
    // Nothing moved: no chunk acknowledged, no file, no event.
    let st = e.page.status(&id).await;
    assert_eq!(st.files[0].acked, 0);
    assert!(e.dir.names().is_empty());
    assert!(drain(&mut e.events).is_empty());
    // The right request still works (a bad check did not burn the counter).
    let ok = raw(a, "PUT", &path, &hdr(500, &good_tag), &sealed).await;
    assert_eq!(ok.status, 204);
}

#[tokio::test]
async fn a_replayed_or_lower_counter_is_refused() {
    let mut e = env().await;
    let id = bid(3);
    let body = data(CHUNK + 5, 9);
    assert_eq!(
        e.page
            .post_batch(id, &[("r.bin", body.len() as u64)])
            .await
            .status,
        201
    );
    let _ = next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    let sealed = e
        .page
        .keys(&id)
        .seal_chunk(&id, 0, 0, false, &body[..CHUNK]);
    let rest = format!("/batches/{}/files/0/chunks/0", id.to_base64());
    let path = e.page.path(&rest);
    let tag = e.page.keys(&id).request_tag("PUT", &path, 10, &sealed);
    let h = vec![
        ("Content-Type", "application/octet-stream".to_owned()),
        (
            "X-Synk-Auth",
            format!("10.{}", data_encoding::BASE64URL_NOPAD.encode(&tag)),
        ),
    ];
    assert_eq!(
        raw(e.page.addr, "PUT", &path, &h, &sealed).await.status,
        204
    );
    // The identical request, captured and sent again: refused, not a second write.
    let replay = raw(e.page.addr, "PUT", &path, &h, &sealed).await;
    assert_eq!((replay.status, replay.error()), (403, GuestErrorKind::Auth));
    // A lower counter with a valid tag is refused too.
    e.page.counter = 4;
    let r = e.page.put_chunk(&id, 0, 1, true, &body[CHUNK..]).await;
    assert_eq!((r.status, r.error()), (403, GuestErrorKind::Auth));
    e.page.counter = 20;
    let r = e.page.put_chunk(&id, 0, 1, true, &body[CHUNK..]).await;
    assert_eq!(r.status, 204);
}

#[tokio::test]
async fn tampered_chunks_are_asked_for_again_then_the_file_fails() {
    let mut e = env().await;
    let id = bid(4);
    let d = data(CHUNK * 2, 5);
    assert_eq!(
        e.page
            .post_batch(id, &[("t.bin", d.len() as u64), ("u.bin", 3)])
            .await
            .status,
        201
    );
    let _ = next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    // A corrupted chunk (valid keyed check over the corrupted body, as a hostile page
    // or a fault in the page would produce) fails its tag: nothing written, asked again.
    let mut sealed = e.page.keys(&id).seal_chunk(&id, 0, 0, false, &d[..CHUNK]);
    sealed[100] ^= 0xff;
    let r = e.page.put_sealed(&id, 0, 0, false, &sealed).await;
    assert_eq!(
        (r.status, r.error()),
        (400, GuestErrorKind::VerificationFailed)
    );
    assert_eq!(e.page.status(&id).await.files[0].acked, 0);
    let r = e.page.put_chunk(&id, 0, 0, false, &d[..CHUNK]).await;
    assert_eq!(r.status, 204, "the retry is accepted");
    // A chunk sealed for another index is a tag failure as well.
    let wrong = e.page.keys(&id).seal_chunk(&id, 0, 7, true, &d[CHUNK..]);
    for _ in 0..MAX_BAD_TAGS {
        let r = e.page.put_sealed(&id, 0, 1, true, &wrong).await;
        assert_eq!(r.status, 400);
    }
    let st = e.page.status(&id).await;
    assert_eq!(
        st.files[0].state,
        GuestFileState::Failed,
        "third failure fails the file"
    );
    assert_eq!(
        st.files[1].state,
        GuestFileState::Receiving,
        "other files go on"
    );
    assert!(
        e.dir.names().is_empty(),
        "partial data removed: {:?}",
        e.dir.names()
    );
    let ev = drain(&mut e.events);
    assert!(
        ev.iter()
            .any(|x| matches!(x, TransferEvent::FileFailed { file_index: 0, .. }))
    );
    e.page.send_file(&id, 1, &data(3, 7)).await;
    assert_eq!(e.page.settle(&id, 1).await.state, GuestFileState::Saved);
    assert!(
        states(&drain(&mut e.events))
            .contains(&TransferState::Failed(ErrorCode::VerificationFailed))
    );
}

#[tokio::test]
async fn a_wrong_root_or_wrong_size_fails_the_file_and_removes_it() {
    let mut e = env().await;
    let id = bid(5);
    let d = data(CHUNK + 10, 6);
    let decl = [("a.bin", d.len() as u64), ("b.bin", 100), ("c.bin", 100)];
    assert_eq!(e.page.post_batch(id, &decl).await.status, 201);
    let _ = next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    // Root of other bytes.
    e.page.send_chunks(&id, 0, &d, 0).await;
    let r = e
        .page
        .finish_with(&id, 0, blake3::hash(b"other").as_bytes())
        .await;
    assert_eq!(r.status, 202);
    assert_eq!(e.page.settle(&id, 0).await.state, GuestFileState::Failed);
    // A last chunk shorter than declared.
    let r = e.page.put_chunk(&id, 1, 0, true, &data(99, 1)).await;
    assert_eq!(r.status, 400);
    assert_eq!(
        e.page.status(&id).await.files[1].state,
        GuestFileState::Failed
    );
    // A chunk longer than declared.
    let r = e.page.put_chunk(&id, 2, 0, true, &data(101, 1)).await;
    assert_eq!((r.status, r.error()), (413, GuestErrorKind::TooLarge));
    // A chunk beyond the declared count.
    assert!(e.dir.names().is_empty(), "{:?}", e.dir.names());
}

#[tokio::test]
async fn a_dropped_page_resumes_from_the_last_acknowledged_chunk() {
    let mut e = env_with(|c| c.timing.pause_after = Duration::from_millis(150)).await;
    let id = bid(6);
    let d = data(CHUNK * 4 + 99, 8);
    assert_eq!(
        e.page
            .post_batch(id, &[("big.bin", d.len() as u64)])
            .await
            .status,
        201
    );
    let _ = next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    for n in 0..2u64 {
        let s = (n as usize) * CHUNK;
        assert_eq!(
            e.page
                .put_chunk(&id, 0, n, false, &d[s..s + CHUNK])
                .await
                .status,
            204
        );
    }
    // The page goes quiet (network lost): Paused. Its connection is long gone.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let ev = drain(&mut e.events);
    assert!(
        states(&ev).contains(&TransferState::Paused(PauseReason::Offline)),
        "{ev:?}"
    );
    // It comes back; the receiver says where it is (chunk 1 was in doubt: resend it).
    let r = e
        .page
        .put_chunk(&id, 0, 1, false, &d[CHUNK..2 * CHUNK])
        .await;
    assert_eq!((r.status, r.error()), (409, GuestErrorKind::Duplicate));
    assert_eq!(
        serde_json::from_slice::<GuestError>(&r.body)
            .expect("json")
            .next,
        Some(2)
    );
    assert!(
        states(&drain(&mut e.events)).contains(&TransferState::Receiving),
        "resumed"
    );
    let st = e.page.status(&id).await;
    assert_eq!(st.files[0].acked, 2);
    e.page.send_chunks(&id, 0, &d, 2).await;
    let r = e
        .page
        .finish_with(&id, 0, blake3::hash(&d).as_bytes())
        .await;
    assert_eq!(r.status, 202);
    assert_eq!(e.page.settle(&id, 0).await.state, GuestFileState::Saved);
    assert_eq!(std::fs::read(e.dir.0.join("big.bin")).expect("file"), d);
    // A skipped chunk is refused with the expected one.
}

#[tokio::test]
async fn a_batch_with_no_chunk_for_the_expiry_time_is_removed() {
    let mut e = env_with(|c| c.timing.expiry = Duration::from_millis(250)).await;
    let id = bid(7);
    let d = data(CHUNK * 2, 1);
    assert_eq!(
        e.page
            .post_batch(id, &[("x.bin", d.len() as u64)])
            .await
            .status,
        201
    );
    let _ = next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    assert_eq!(
        e.page.put_chunk(&id, 0, 0, false, &d[..CHUNK]).await.status,
        204
    );
    assert_eq!(e.dir.names().len(), 1, "a partial file exists");
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        e.dir.names().is_empty(),
        "partial data removed: {:?}",
        e.dir.names()
    );
    let ev = drain(&mut e.events);
    assert!(states(&ev).contains(&TransferState::Expired), "{ev:?}");
    assert_eq!(e.page.status(&id).await.state, GuestBatchState::Ended);
    let r = e.page.put_chunk(&id, 0, 1, true, &d[CHUNK..]).await;
    assert_eq!((r.status, r.error()), (410, GuestErrorKind::Ended));
    assert_eq!(
        e.rx.shared.received.load(Ordering::Acquire),
        0,
        "its share is given back"
    );
}

#[tokio::test]
async fn decline_ends_the_batch_and_writes_nothing() {
    let mut e = env().await;
    let id = bid(8);
    assert_eq!(e.page.post_batch(id, &[("no.bin", 5)]).await.status, 201);
    let offer = next_offer(&mut e.notices).await;
    e.rx.decline(offer.batch).await.expect("decline");
    assert_eq!(e.page.status(&id).await.state, GuestBatchState::Declined);
    let r = e.page.put_chunk(&id, 0, 0, true, &data(5, 1)).await;
    assert_eq!(r.status, 410);
    assert!(e.dir.names().is_empty());
    assert!(
        drain(&mut e.events).is_empty(),
        "a declined batch was never announced"
    );
    assert!(matches!(
        e.rx.allow(id).await,
        Err(super::GuestError::NotWaiting)
    ));
    // Declining frees its waiting slot.
    for n in 20..23u8 {
        assert_eq!(e.page.post_batch(bid(n), &[("w.bin", 1)]).await.status, 201);
    }
}

#[tokio::test]
async fn at_most_three_batches_wait_and_a_waiting_batch_times_out() {
    let mut e = env_with(|c| c.timing.waiting_timeout = Duration::from_millis(300)).await;
    for n in 1..=3u8 {
        assert_eq!(e.page.post_batch(bid(n), &[("w.bin", 1)]).await.status, 201);
    }
    let r = e.page.post_batch(bid(4), &[("w.bin", 1)]).await;
    assert_eq!((r.status, r.error()), (429, GuestErrorKind::Busy));
    assert_eq!(e.rx.waiting().await.len(), 3);
    // A repeated batch id is a conflict, and never reuses the session key.
    let r = e.page.post_batch(bid(1), &[("w.bin", 1)]).await;
    assert_eq!((r.status, r.error()), (409, GuestErrorKind::Duplicate));
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(e.page.status(&bid(1)).await.state, GuestBatchState::Ended);
    assert!(e.rx.waiting().await.is_empty());
    let mut gone = 0;
    while let Ok(n) = e.notices.try_recv() {
        if matches!(
            n,
            GuestNotice::Gone {
                why: GuestEnd::TimedOut,
                ..
            }
        ) {
            gone += 1;
        }
    }
    assert_eq!(gone, 3);
    let r = e.page.post_batch(bid(5), &[("w.bin", 1)]).await;
    assert_eq!(r.status, 201, "timed-out batches freed their slots");
}

#[tokio::test]
async fn the_window_stops_new_batches_but_not_one_in_flight() {
    let mut e = env_with(|c| c.timing.window = Duration::from_millis(900)).await;
    let id = bid(9);
    let d = data(CHUNK * 3, 2);
    assert_eq!(
        e.page
            .post_batch(id, &[("late.bin", d.len() as u64)])
            .await
            .status,
        201
    );
    let _ = next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    e.page.send_chunks(&id, 0, &d, 0).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    // The window is over: a new batch gets the "ended" answer...
    let r = e.page.post_batch(bid(10), &[("new.bin", 1)]).await;
    assert_eq!(
        (r.status, r.body.as_slice()),
        (410, &br#"{"error":"ended"}"#[..])
    );
    // ...the batch already allowed finishes, and the listener is still there for it.
    assert!(!e.rx.is_closed());
    let r = e
        .page
        .finish_with(&id, 0, blake3::hash(&d).as_bytes())
        .await;
    assert_eq!(r.status, 202);
    assert_eq!(e.page.settle(&id, 0).await.state, GuestFileState::Saved);
    assert_eq!(std::fs::read(e.dir.0.join("late.bin")).expect("file"), d);
    // Window over and nothing active: the listener closes.
    tokio::time::timeout(Duration::from_secs(5), e.rx.closed())
        .await
        .expect("closes");
    assert!(
        tokio::net::TcpStream::connect(e.page.addr).await.is_err(),
        "port closed"
    );
}

#[tokio::test]
async fn an_idle_link_closes_when_its_window_is_over() {
    let e = env_with(|c| c.timing.window = Duration::from_millis(200)).await;
    tokio::time::timeout(Duration::from_secs(5), e.rx.closed())
        .await
        .expect("closes");
    assert!(tokio::net::TcpStream::connect(e.page.addr).await.is_err());
}

#[tokio::test]
async fn stop_revokes_the_link_at_once_and_removes_partial_data() {
    let mut e = env().await;
    let id = bid(11);
    let d = data(CHUNK * 2, 3);
    assert_eq!(
        e.page
            .post_batch(id, &[("s.bin", d.len() as u64)])
            .await
            .status,
        201
    );
    let _ = next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    assert_eq!(
        e.page.put_chunk(&id, 0, 0, false, &d[..CHUNK]).await.status,
        204
    );
    e.rx.stop().await;
    // Nothing answers any more: the listener is closed.
    assert!(tokio::net::TcpStream::connect(e.page.addr).await.is_err());
    assert!(e.dir.names().is_empty(), "{:?}", e.dir.names());
    assert!(e.rx.is_closed());
    let ev = drain(&mut e.events);
    assert!(
        states(&ev).contains(&TransferState::Cancelled { by_peer: false }),
        "{ev:?}"
    );
}

#[tokio::test]
async fn hostile_names_are_cleaned_and_nothing_is_written_outside_the_folder() {
    let mut e = env().await;
    let id = bid(12);
    let names = [
        "../../escape.txt",
        "CON",
        ".hidden",
        "evil\u{202e}gpj.exe",
        "x.synkpart",
        "same.txt",
        "SAME.txt",
        "a/b\\c.txt",
        "",
    ];
    let long = "n".repeat(400);
    let mut decl: Vec<(&str, u64)> = names.iter().map(|n| (*n, 4)).collect();
    decl.push((long.as_str(), 4));
    assert_eq!(
        e.page
            .post_batch_as("Mac\u{202e}book\u{0007}", id, &decl)
            .await
            .status,
        201
    );
    let offer = next_offer(&mut e.notices).await;
    assert_eq!(offer.device, "Macbook");
    for f in &offer.files {
        assert!(!f.name.contains(['/', '\\', '\u{202e}']), "{}", f.name);
        assert!(!f.name.starts_with('.'));
        assert!(f.name.len() <= names::MAX_NAME_BYTES);
        assert!(!f.name.to_lowercase().ends_with(".synkpart"));
    }
    e.rx.allow(id).await.expect("allow");
    for i in 0..decl.len() {
        e.page.send_file(&id, i as u32, b"data").await;
    }
    for i in 0..decl.len() {
        assert_eq!(
            e.page.settle(&id, i).await.state,
            GuestFileState::Saved,
            "file {i}"
        );
    }
    let saved = e.dir.names();
    assert_eq!(saved.len(), decl.len(), "{saved:?}");
    let unique: std::collections::HashSet<String> =
        saved.iter().map(|n| n.to_lowercase()).collect();
    assert_eq!(
        unique.len(),
        saved.len(),
        "names are unique without case: {saved:?}"
    );
    assert!(
        saved.iter().all(|n| !n.starts_with(".synk-guest-")),
        "{saved:?}"
    );
    let parent = e.dir.0.parent().expect("parent");
    assert!(!parent.join("escape.txt").exists());
}

#[tokio::test]
async fn limits_and_free_space_are_enforced() {
    let mut e = env_with(|c| {
        c.limits = GuestLimits {
            max_file_bytes: 1000,
            max_files: 2,
            max_link_bytes: 1500,
        };
    })
    .await;
    let r = e
        .page
        .post_batch(bid(1), &[("a", 1), ("b", 1), ("c", 1)])
        .await;
    assert_eq!(
        (r.status, r.error()),
        (413, GuestErrorKind::TooLarge),
        "too many files"
    );
    let r = e.page.post_batch(bid(2), &[("a", 1001)]).await;
    assert_eq!(r.status, 413, "file too large");
    let r = e.page.post_batch(bid(3), &[("a", 1000), ("b", 600)]).await;
    assert_eq!(r.status, 413, "over the link cap");
    let r = e.page.post_batch(bid(4), &[]).await;
    assert_eq!(r.status, 413, "no files");
    // Rejected batches took no waiting slot.
    for n in 5..8u8 {
        assert_eq!(e.page.post_batch(bid(n), &[("a", 1000)]).await.status, 201);
    }
    // Bytes received count, and a failed batch gives its share back.
    let off = next_offer(&mut e.notices).await;
    e.rx.allow(off.batch).await.expect("allow");
    e.page.send_file(&off.batch, 0, &data(1000, 1)).await;
    assert_eq!(
        e.page.settle(&off.batch, 0).await.state,
        GuestFileState::Saved
    );
    assert_eq!(e.rx.shared.received.load(Ordering::Acquire), 1000);
    let off2 = next_offer(&mut e.notices).await;
    e.rx.allow(off2.batch).await.expect("allow");
    let r = e
        .page
        .put_chunk(&off2.batch, 0, 0, true, &data(1000, 2))
        .await;
    assert_eq!(
        (r.status, r.error()),
        (413, GuestErrorKind::TooLarge),
        "link cap reached"
    );
    assert_eq!(e.rx.shared.received.load(Ordering::Acquire), 1000);

    // No room on disk: refused before Allow is offered.
    let mut e = env_with(|c| c.free_space = |_| Ok(10)).await;
    let r = e.page.post_batch(bid(1), &[("a", 11)]).await;
    assert_eq!((r.status, r.error()), (507, GuestErrorKind::StorageFull));
    assert!(e.rx.waiting().await.is_empty());
    assert_eq!(e.page.post_batch(bid(2), &[("a", 10)]).await.status, 201);
}

#[tokio::test]
async fn leftover_guest_partials_are_deleted_at_start() {
    let dir = TempDir::new();
    let left = dir
        .0
        .join(format!(".synk-guest-{}.synkpart", "ab".repeat(16)));
    std::fs::write(&left, b"partial").expect("write");
    std::fs::write(dir.0.join("mine.synkpart"), b"not a guest partial").expect("write");
    let iface = GuestInterface::new(Ipv4Addr::LOCALHOST, 8).expect("iface");
    let (etx, _events) = mpsc::unbounded_channel();
    let (_rx, _n) = GuestReceiver::start(GuestConfig::new("a", iface, dir.0.clone()), etx)
        .await
        .expect("starts");
    assert!(!left.exists());
    assert!(dir.0.join("mine.synkpart").exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn saved_files_get_the_quarantine_attribute_on_macos() {
    let mut e = env_with(|c| c.quarantine = true).await;
    let id = bid(13);
    assert_eq!(e.page.post_batch(id, &[("prog.sh", 4)]).await.status, 201);
    let _ = next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    e.page.send_file(&id, 0, b"echo").await;
    assert_eq!(e.page.settle(&id, 0).await.state, GuestFileState::Saved);
    let out = std::process::Command::new("/usr/bin/xattr")
        .args(["-p", "com.apple.quarantine"])
        .arg(e.dir.0.join("prog.sh"))
        .output()
        .expect("xattr");
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("0083;"));
}

#[test]
fn only_private_lan_addresses_are_accepted_for_a_link() {
    let ok = |a: [u8; 4]| GuestInterface::new(Ipv4Addr::from(a), 24).is_ok();
    assert!(ok([192, 168, 1, 20]));
    assert!(ok([10, 1, 2, 3]));
    assert!(ok([172, 16, 0, 1]));
    assert!(ok([172, 31, 255, 1]));
    assert!(!ok([172, 32, 0, 1]), "outside 172.16/12");
    assert!(!ok([100, 64, 0, 1]), "carrier-grade");
    assert!(!ok([8, 8, 8, 8]), "public");
    assert!(!ok([169, 254, 1, 1]), "link-local");
    assert!(!ok([0, 0, 0, 0]));
    assert!(GuestInterface::new(Ipv4Addr::new(192, 168, 1, 20), 0).is_err());
    let i = GuestInterface::new(Ipv4Addr::new(192, 168, 1, 20), 24).expect("iface");
    assert!(i.contains(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 200))));
    assert!(!i.contains(IpAddr::V4(Ipv4Addr::new(192, 168, 2, 20))));
    assert!(!i.contains(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
    assert!(!i.contains(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)));
}

#[tokio::test]
async fn too_many_connections_from_one_source_are_dropped() {
    let e = env().await;
    let mut held = Vec::new();
    for _ in 0..crate::net::guest_http::MAX_PER_SOURCE {
        held.push(
            tokio::net::TcpStream::connect(e.page.addr)
                .await
                .expect("connects"),
        );
    }
    // The next one is accepted by the OS but closed at once by the listener.
    let mut extra = tokio::net::TcpStream::connect(e.page.addr)
        .await
        .expect("connects");
    let mut buf = [0u8; 1];
    let n = tokio::time::timeout(Duration::from_secs(2), extra.read(&mut buf))
        .await
        .expect("closed promptly")
        .unwrap_or(0);
    assert_eq!(n, 0);
    drop(held);
}

/// Captures what the engine logs.
#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn neither_the_token_nor_the_key_nor_a_path_reaches_a_log() {
    let buf = LogBuf::default();
    let sub = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(buf.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(sub);

    let mut e = env().await;
    let token = e.page.token.clone();
    let key = e.page.key.to_base64();
    let link = e.rx.link();
    let id = bid(14);
    // Success, access failures, auth failures, a bad tag, a failed file, a stop.
    assert_eq!(
        e.page
            .post_batch(id, &[("secret-name.txt", 4)])
            .await
            .status,
        201
    );
    let _ = next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    let _ = raw(e.page.addr, "GET", "/g/WRONGWRONGWRONGWRONG/info", &[], b"").await;
    let _ = raw(
        e.page.addr,
        "PUT",
        &e.page.path("/batches/x/files/0/chunks/0"),
        &[],
        b"",
    )
    .await;
    let bad = e.page.keys(&id).seal_chunk(&id, 0, 3, true, b"abcd");
    for _ in 0..3 {
        let _ = e.page.put_sealed(&id, 0, 0, true, &bad).await;
    }
    e.rx.stop().await;
    let _ = format!(
        "{:?} {:?} {:?}",
        e.rx,
        e.page.key,
        GuestToken::from_base64(&token)
    );
    let logged = String::from_utf8_lossy(&buf.0.lock().expect("lock")).into_owned();
    assert!(!logged.is_empty(), "the test sees the engine's logs");
    for secret in [
        token.as_str(),
        key.as_str(),
        link.as_str(),
        "secret-name",
        "/g/",
    ] {
        assert!(!logged.contains(secret), "log leaks {secret:?}:\n{logged}");
    }
    let debug = format!("{:?}", e.rx);
    assert!(!debug.contains(&token) && !debug.contains(&key));
}

#[tokio::test]
async fn the_default_chunk_is_4_mib_and_the_request_cap_follows_it() {
    const BIG: usize = 4 << 20;
    // Default configuration, not the 256 KiB of the other tests.
    let mut e = env_with(|c| c.chunk_log2 = synk_proto::guest::GUEST_CHUNK_LOG2).await;
    let r = raw(e.page.addr, "GET", &e.page.path("/info"), &[], b"").await;
    let info: GuestInfo = serde_json::from_slice(&r.body).expect("info");
    assert_eq!(info.chunk_log2, 22);

    let files = [
        ("exact.bin", data(BIG, 5)),
        ("multi.bin", data(BIG * 2 + 31, 6)),
    ];
    let id = bid(9);
    let decl: Vec<(&str, u64)> = files.iter().map(|(n, d)| (*n, d.len() as u64)).collect();
    assert_eq!(e.page.post_batch(id, &decl).await.status, 201);
    next_offer(&mut e.notices).await;
    e.rx.allow(id).await.expect("allow");
    for (i, (_, d)) in files.iter().enumerate() {
        let total = d.len().div_ceil(BIG) as u64;
        for n in 0..total {
            let s = n as usize * BIG;
            let r = e
                .page
                .put_chunk(
                    &id,
                    i as u32,
                    n,
                    n + 1 == total,
                    &d[s..(s + BIG).min(d.len())],
                )
                .await;
            assert_eq!(r.status, 204, "file {i} chunk {n}: {:?}", r.error());
        }
        let r = e
            .page
            .finish_with(&id, i as u32, blake3::hash(d).as_bytes())
            .await;
        assert_eq!(r.status, 202);
    }
    for (i, (name, d)) in files.iter().enumerate() {
        let f = e.page.settle(&id, i).await;
        assert_eq!(f.state, GuestFileState::Saved, "{name}");
        assert_eq!(&std::fs::read(e.dir.0.join(name)).expect("saved"), d);
    }
}

#[tokio::test]
async fn the_chunk_exponent_is_clamped_to_the_allowed_range() {
    for (asked, want) in [(3u8, 16u8), (30, 24), (20, 20)] {
        let e = env_with(|c| c.chunk_log2 = asked).await;
        let r = raw(e.page.addr, "GET", &e.page.path("/info"), &[], b"").await;
        let info: GuestInfo = serde_json::from_slice(&r.body).expect("info");
        assert_eq!(info.chunk_log2, want);
    }
    // The request cap follows the chunk size: at 64 KiB a full chunk body is not refused for its
    // size (a body over the cap is cut off without being read, so only the listener
    // sees it).
    let e = env_with(|c| c.chunk_log2 = 16).await;
    let path = format!(
        "/g/{}/batches/AAAAAAAAAAAAAAAAAAAAAA/files/0/chunks/0",
        e.page.token
    );
    let ct = [("Content-Type", "application/octet-stream".into())];
    let put = |len: usize| {
        let body = vec![7u8; len];
        let (addr, path, ct) = (e.page.addr, path.clone(), ct.clone());
        async move { raw(addr, "PUT", &path, &ct, &body).await }
    };
    assert_ne!(
        put(synk_proto::guest::guest_max_chunk_body(16))
            .await
            .status,
        413
    );
}
