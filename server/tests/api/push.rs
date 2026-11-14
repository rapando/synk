//! Push (task 18; PROTOCOL §8.2 "Push"): the push-token routes, and the wake-up rule:
//! a completed hold pushes `{"t":"hold"}` to the receiver only when it has no open
//! `/v1/events` connection, at most once per interval, and a token the push service
//! rejects is deleted.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use synk_proto::api::{ApiErrorCode, PROTOCOL_HEADER, PushPlatform, PushTokenRequest, paths};
use synk_proto::ids::SessionToken;
use synk_server::push::{PushOutcome, PushSender, SendFuture};
use synk_server::{AppState, jobs};

use crate::contacts::User;
use crate::holds::{Held, pair};
use crate::live::EventClient;
use crate::server;
use crate::support::{Resp, TestServer};

const MIB: u64 = 1024 * 1024;
/// How long "no push arrives" is watched for.
const QUIET: Duration = Duration::from_millis(400);

/// Records every wake and answers with a chosen outcome.
#[derive(Debug)]
struct RecordingSender {
    sent: Mutex<Vec<String>>,
    answer: Mutex<PushOutcome>,
}

impl RecordingSender {
    fn install(state: &AppState) -> Arc<Self> {
        let s = Arc::new(Self {
            sent: Mutex::default(),
            answer: Mutex::new(PushOutcome::Sent),
        });
        state.push.set_sender(s.clone());
        s
    }

    fn sent(&self) -> Vec<String> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn answer(&self, o: PushOutcome) {
        *self.answer.lock().unwrap_or_else(PoisonError::into_inner) = o;
    }

    async fn wait_for(&self, n: usize) -> Vec<String> {
        let start = Instant::now();
        loop {
            let sent = self.sent();
            if sent.len() >= n || start.elapsed() > Duration::from_secs(10) {
                return sent;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl PushSender for RecordingSender {
    fn send_wake<'a>(&'a self, platform: PushPlatform, token: &'a str) -> SendFuture<'a> {
        assert_eq!(platform, PushPlatform::AndroidFcm);
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(token.to_owned());
        let answer = *self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        Box::pin(async move { answer })
    }
}

async fn put_token(srv: &TestServer, session: Option<&SessionToken>, token: &str) -> Resp {
    let mut req = srv
        .http
        .put(format!("{}{}", srv.base, paths::PUSH_TOKEN))
        .header(PROTOCOL_HEADER, "1")
        .json(&PushTokenRequest {
            platform: PushPlatform::AndroidFcm,
            token: token.to_owned(),
        });
    if let Some(s) = session {
        req = req.bearer_auth(s.to_base64());
    }
    Resp::from(req.send().await.expect("request")).await
}

async fn stored(srv: &TestServer, device: i64) -> Option<String> {
    synk_server::db::push_tokens::of_device(&srv.state.db, device)
        .await
        .expect("query")
        .map(|r| r.token)
}

async fn wait_disconnected(srv: &TestServer, device: i64) {
    let start = Instant::now();
    while srv.state.events.is_connected(device) {
        assert!(start.elapsed() < Duration::from_secs(10), "still connected");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn push_token_put_replace_move_and_delete() {
    let srv = server!();
    let a = User::new(&srv, "pushalice").await;
    let b = User::new(&srv, "pushbob").await;
    let (ida, idb) = (a.id(&srv).await, b.id(&srv).await);

    assert_eq!(
        put_token(&srv, None, "tok-1").await.status,
        StatusCode::UNAUTHORIZED
    );
    for bad in ["", "has space", &"x".repeat(4097)] {
        put_token(&srv, Some(a.s()), bad)
            .await
            .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    }
    assert_eq!(stored(&srv, ida).await, None);

    assert_eq!(
        put_token(&srv, Some(a.s()), "tok-1").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(stored(&srv, ida).await.as_deref(), Some("tok-1"));
    // Replaced, and repeating is fine.
    for _ in 0..2 {
        assert_eq!(
            put_token(&srv, Some(a.s()), "tok-2").await.status,
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(stored(&srv, ida).await.as_deref(), Some("tok-2"));
    // The same token registered by another device moves there.
    assert_eq!(
        put_token(&srv, Some(b.s()), "tok-2").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(stored(&srv, ida).await, None);
    assert_eq!(stored(&srv, idb).await.as_deref(), Some("tok-2"));

    // DELETE is idempotent.
    for _ in 0..2 {
        assert_eq!(
            srv.delete(paths::PUSH_TOKEN, b.s()).await.status,
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(stored(&srv, idb).await, None);
}

#[tokio::test]
async fn released_device_loses_its_push_token() {
    let srv = server!(|c| c.session_ttl_secs = 365 * 86_400);
    let a = User::new(&srv, "pushgone").await;
    let id = a.id(&srv).await;
    assert_eq!(
        put_token(&srv, Some(a.s()), "tok-gone").await.status,
        StatusCode::NO_CONTENT
    );
    srv.clock
        .advance((srv.state.config.release_after_days + 1) * 86_400);
    let report = jobs::run_once(&srv.state).await.expect("maintenance");
    assert_eq!(report.released, 1);
    assert_eq!(stored(&srv, id).await, None);
}

#[tokio::test]
async fn hold_ready_pushes_only_a_disconnected_receiver_once_per_interval() {
    let srv = server!(|c| c.session_ttl_secs = 30 * 86_400);
    let push = RecordingSender::install(&srv.state);
    let (s, r) = pair(&srv).await;
    let rid = r.id(&srv).await;
    assert_eq!(
        put_token(&srv, Some(r.s()), "tok-r").await.status,
        StatusCode::NO_CONTENT
    );

    // Connected: the event is enough, no push.
    let (mut er, _) = EventClient::connect_ok(&srv, r.s()).await;
    let held = Held::new(31, MIB);
    let id = held.create_ok(&srv, &s, &r).await;
    held.upload_all(&srv, &id, &s).await;
    er.event().await;
    tokio::time::sleep(QUIET).await;
    assert!(push.sent().is_empty(), "a connected receiver is not pushed");
    drop(er);
    wait_disconnected(&srv, rid).await;

    // Disconnected: one push with the token.
    let held = Held::new(32, MIB);
    let id = held.create_ok(&srv, &s, &r).await;
    held.upload_all(&srv, &id, &s).await;
    assert_eq!(push.wait_for(1).await, vec!["tok-r".to_owned()]);

    // A second hold within the interval: no second push.
    let held = Held::new(33, MIB);
    let id = held.create_ok(&srv, &s, &r).await;
    held.upload_all(&srv, &id, &s).await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(push.sent().len(), 1, "rate limited");

    // After the interval: pushed again. The service says the token is gone: deleted.
    srv.clock
        .advance(srv.state.config.push.min_interval_secs + 1);
    push.answer(PushOutcome::Unregistered);
    let held = Held::new(34, MIB);
    let id = held.create_ok(&srv, &s, &r).await;
    held.upload_all(&srv, &id, &s).await;
    assert_eq!(push.wait_for(2).await.len(), 2);
    let start = Instant::now();
    while stored(&srv, rid).await.is_some() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "token not deleted"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // No token: nothing is sent.
    srv.clock
        .advance(srv.state.config.push.min_interval_secs + 1);
    let held = Held::new(35, MIB);
    let id = held.create_ok(&srv, &s, &r).await;
    held.upload_all(&srv, &id, &s).await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(push.sent().len(), 2);
}

#[tokio::test]
async fn push_off_by_default_sends_nothing() {
    let srv = server!();
    assert!(!srv.state.push.sender().enabled());
    let (s, r) = pair(&srv).await;
    assert_eq!(
        put_token(&srv, Some(r.s()), "tok-off").await.status,
        StatusCode::NO_CONTENT
    );
    let held = Held::new(36, MIB);
    let id = held.create_ok(&srv, &s, &r).await;
    let rid = r.id(&srv).await;
    held.upload_all(&srv, &id, &s).await;
    assert_eq!(
        synk_server::push::wake_now(&srv.state, rid).await,
        synk_server::push::WakeResult::Disabled
    );
}
