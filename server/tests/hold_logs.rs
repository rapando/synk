//! Nothing secret reaches the logs during a whole hold lifecycle (create, upload,
//! complete, ranged download, delivery, cancel, refusals, sweeper), even at TRACE level:
//! no keys, session tokens, header or segment bytes.
//!
//! Its own test binary: it installs a global subscriber (see `tests/logs.rs`).

#[path = "api/support.rs"]
#[allow(dead_code)]
mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use reqwest::StatusCode;
use synk_proto::api::{
    AddContactRequest, AddContactResponse, CreateHoldRequest, HoldStatus, PROTOCOL_HEADER, paths,
};
use synk_proto::chunking::{LEAF_LOG2_V1, LeafLayout};
use synk_proto::ids::{HoldId, SessionToken};
use synk_proto::username::Username;
use tracing_subscriber::fmt::MakeWriter;

use support::{TestDevice, TestServer};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

const HEADER_MARK: &[u8] = b"SYNK-HEADER-PLAINTEXT-MARK|";
const SEGMENT_MARK: &[u8] = b"SYNK-SEGMENT-CIPHER-MARK|";

fn marked(mark: &[u8], len: u64) -> Vec<u8> {
    mark.iter().copied().cycle().take(len as usize).collect()
}

fn path(template: &str, id: &HoldId) -> String {
    template.replace("{hold_id}", &id.to_base64())
}

async fn put(srv: &TestServer, p: &str, body: Vec<u8>, s: &SessionToken) -> StatusCode {
    srv.http
        .put(format!("{}{p}", srv.base))
        .header(PROTOCOL_HEADER, "1")
        .bearer_auth(s.to_base64())
        .body(body)
        .send()
        .await
        .expect("request")
        .status()
}

#[tokio::test]
async fn hold_lifecycle_logs_nothing_secret() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("only test in this binary");

    let srv = server!();
    let sender = TestDevice::new();
    let receiver = TestDevice::new();
    let s = sender.register_ok(&srv, "holdsender").await;
    let r = receiver.register_ok(&srv, "holdreceiver").await;
    let add = |name: &str| AddContactRequest {
        username: Username::parse(name).expect("username"),
    };
    srv.post(
        paths::CONTACTS,
        Some(&add("holdreceiver")),
        Some(&s.session),
    )
    .await
    .ok::<AddContactResponse>();
    srv.post(paths::CONTACTS, Some(&add("holdsender")), Some(&r.session))
        .await
        .ok::<AddContactResponse>();

    let layout = LeafLayout::new(4 * 1024 * 1024 + 99, LEAF_LOG2_V1).expect("layout");
    let header_len = 5000;
    let req = CreateHoldRequest {
        receiver_device_key: receiver.device_key(),
        size: layout.size(),
        leaf_log2: LEAF_LOG2_V1,
        header_len,
    };
    let st: HoldStatus = srv
        .post(paths::HOLDS, Some(&req), Some(&s.session))
        .await
        .ok();
    let id = st.hold_id;
    let header = marked(HEADER_MARK, u64::from(header_len));
    assert_eq!(
        put(&srv, &path(paths::HOLD_HEADER, &id), header, &s.session).await,
        StatusCode::NO_CONTENT
    );
    for seg in 0..layout.segment_count() {
        let p = path(paths::HOLD_CHUNK, &id).replace("{index}", &seg.to_string());
        let body = marked(SEGMENT_MARK, layout.held_segment_len(seg).expect("segment"));
        assert_eq!(
            put(&srv, &p, body, &s.session).await,
            StatusCode::NO_CONTENT
        );
        // A refused upload (wrong length) too.
        put(&srv, &p, b"short".to_vec(), &s.session).await;
    }
    srv.post::<()>(&path(paths::HOLD_COMPLETE, &id), None, Some(&s.session))
        .await
        .ok::<HoldStatus>();
    let chunk0 = path(paths::HOLD_CHUNK, &id).replace("{index}", "0");
    assert_eq!(srv.get(&chunk0, &r.session).await.status, StatusCode::OK);
    srv.http
        .get(format!("{}{chunk0}", srv.base))
        .header(PROTOCOL_HEADER, "1")
        .header("range", "bytes=0-262159")
        .bearer_auth(r.session.to_base64())
        .send()
        .await
        .expect("request");
    let _ = srv.get(&chunk0, &s.session).await; // forbidden
    let receipt = synk_proto::api::HoldDeliveredRequest {
        receipt: synk_proto::ByteBuf(vec![0x5a; 200]),
    };
    srv.post(
        &path(paths::HOLD_DELIVERED, &id),
        Some(&receipt),
        Some(&r.session),
    )
    .await;
    // A cancelled one and a sweep.
    let st: HoldStatus = srv
        .post(paths::HOLDS, Some(&req), Some(&s.session))
        .await
        .ok();
    srv.delete(&path(paths::HOLD, &st.hold_id), &s.session)
        .await;
    synk_server::holds::sweep(&srv.state).await.expect("sweep");

    let text = String::from_utf8(
        capture
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
    )
    .expect("utf-8 logs");
    assert!(text.contains("hold created"), "logs captured:\n{text}");
    assert!(text.contains("hold ready"), "logs captured:\n{text}");
    assert!(text.contains("hold delivered"), "logs captured:\n{text}");

    for mark in [HEADER_MARK, SEGMENT_MARK] {
        let m = String::from_utf8_lossy(&mark[..12]).into_owned();
        assert!(!text.contains(&m), "object bytes in the logs:\n{text}");
        assert!(!text.contains(&HEXLOWER.encode(&mark[..8])));
        assert!(!text.contains(&BASE64URL_NOPAD.encode(&mark[..9])));
    }
    let secrets: Vec<(&str, Vec<u8>)> = vec![
        ("sender device key", sender.device_key().0.to_vec()),
        ("receiver device key", receiver.device_key().0.to_vec()),
        ("sender transport key", sender.transport_key().0.to_vec()),
        ("receiver hold key", receiver.hold.0.to_vec()),
        ("sender session", s.session.0.to_vec()),
        ("receiver session", r.session.0.to_vec()),
    ];
    for (what, bytes) in &secrets {
        let b64 = BASE64URL_NOPAD.encode(bytes);
        let hex = HEXLOWER.encode(bytes);
        for needle in [b64.as_str(), &b64[..12], hex.as_str(), &hex[..8]] {
            assert!(
                !text.contains(needle),
                "{what} appears in the logs ({needle}):\n{text}"
            );
        }
    }
}
