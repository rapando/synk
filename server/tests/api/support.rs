//! Test fixture: a real PostgreSQL (Docker, or `SYNK_TEST_DATABASE_URL`), one fresh
//! database per test, the real server on an ephemeral port with a [`FakeClock`], and
//! software device keys.
//!
//! Without Docker (and without `SYNK_TEST_DATABASE_URL`) every test prints a SKIPPED
//! line and passes, unless `SYNK_TEST_REQUIRE_DB=1` (set by `just test-server`).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair as _};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::Connection as _;
use synk_proto::api::{
    ApiError, ApiErrorCode, ChallengeResponse, DeviceInfo, LoginChallengeRequest, LoginRequest,
    PROTOCOL_HEADER, RecoverRequest, RegisterChallengeRequest, RegisterRequest, RotateCertRequest,
    SessionResponse, paths,
};
use synk_proto::identity::{
    DEVICE_CERT_VERSION, DeviceCert, DeviceKey, EcdsaSignature, Ed25519Signature, HoldKey,
    TransportKey, cert_signing_bytes, login_proof_bytes, registration_proof_bytes,
    rotation_proof_bytes,
};
use synk_proto::ids::{Nonce, SessionToken};
use synk_proto::username::Username;
use synk_server::AppState;
use synk_server::clock::FakeClock;
use synk_server::config::{Config, RateLimits};
use synk_server::rate_limit::Limit;
use tokio::sync::oneshot;

const IMAGE: &str = "postgres:17-alpine";

/// Admin URL of the shared PostgreSQL, or `None` when none is available.
fn admin_url() -> Option<String> {
    static URL: OnceLock<Option<String>> = OnceLock::new();
    URL.get_or_init(|| {
        if let Ok(url) = std::env::var("SYNK_TEST_DATABASE_URL")
            && !url.is_empty()
        {
            return Some(url);
        }
        if !docker_available() {
            return None;
        }
        Some(start_container())
    })
    .clone()
}

pub fn docker_available() -> bool {
    Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn docker(args: &[&str]) -> String {
    let out = Command::new("docker")
        .args(args)
        .output()
        .expect("run docker");
    assert!(
        out.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Starts a throwaway PostgreSQL container. A watchdog shell removes it when this test
/// process exits.
fn start_container() -> String {
    let id = docker(&[
        "run",
        "-d",
        "--rm",
        "--label",
        "synk-server-test=1",
        "-e",
        "POSTGRES_PASSWORD=synk",
        "-p",
        "127.0.0.1::5432",
        IMAGE,
    ]);
    let watchdog = format!(
        "while kill -0 {} 2>/dev/null; do sleep 1; done; docker rm -f {} >/dev/null 2>&1",
        std::process::id(),
        id
    );
    let _ = Command::new("sh")
        .args(["-c", &watchdog])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let port_line = docker(&["port", &id, "5432/tcp"]);
    let port = port_line
        .lines()
        .next()
        .and_then(|l| l.rsplit(':').next())
        .expect("mapped port")
        .to_owned();
    // The image's init phase listens on a Unix socket only, so a TCP check passes only
    // once the real server is up.
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let ok = Command::new("docker")
            .args([
                "exec",
                &id,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-U",
                "postgres",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            break;
        }
        assert!(Instant::now() < deadline, "PostgreSQL did not start");
        std::thread::sleep(Duration::from_millis(250));
    }
    format!("postgres://postgres:synk@127.0.0.1:{port}/postgres")
}

/// Creates an empty database and returns its URL.
async fn fresh_database() -> Option<String> {
    let Some(admin) = admin_url() else {
        assert!(
            std::env::var("SYNK_TEST_REQUIRE_DB").is_err(),
            "SYNK_TEST_REQUIRE_DB is set but no PostgreSQL is available"
        );
        return None;
    };
    let name = format!(
        "synk_test_{}",
        data_encoding::HEXLOWER.encode(&synk_server::crypto::random::<8>().expect("rng"))
    );
    let mut conn = sqlx::PgConnection::connect(&admin)
        .await
        .expect("connect to test PostgreSQL");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut conn)
        .await
        .expect("create database");
    let (base, _) = admin.rsplit_once('/').expect("database URL has a path");
    Some(format!("{base}/{name}"))
}

/// Skips the test (returns) when no database is available.
#[macro_export]
macro_rules! server {
    () => {
        $crate::server!(|_c| {})
    };
    ($tweak:expr) => {
        match $crate::support::TestServer::start($tweak).await {
            Some(s) => s,
            None => {
                eprintln!(
                    "SKIPPED {}: Docker is not available and SYNK_TEST_DATABASE_URL is not set",
                    module_path!()
                );
                return;
            }
        }
    };
}

/// Rate limits high enough that only the rate-limit tests hit them.
fn relaxed_limits() -> RateLimits {
    let lots = Limit::per_minute(10_000);
    RateLimits {
        register_challenge_ip: lots,
        register_ip: lots,
        login_key: lots,
        login_ip: lots,
        certs_device: lots,
        contact_add_hour: lots,
        contact_add_day: lots,
        contact_add_ip: lots,
        invite_use_device: lots,
        invite_use_ip: lots,
        invite_create_device: lots,
        contacts_device: lots,
        hold_create_device: lots,
        holds_device: lots,
        presence_get_device: lots,
        presence_put_device: lots,
        events_connect_device: lots,
        relay_connect_key: lots,
        relay_connect_ip: lots,
        push_token_device: lots,
        me_device: lots,
        admin_login_ip: lots,
        transfer_report_device: lots,
        recover_challenge_ip: lots,
        recover_ip: lots,
        recover_status_ip: lots,
    }
}

/// A hold event seen by [`RecordingNotifier`]: (`devices.id`, what, hold id).
pub type HoldEvent = (i64, &'static str, synk_proto::ids::HoldId);

/// Records every hold notification (task 9), then forwards it to the server's event
/// bus as production does (so `/v1/events` clients see hold events too).
#[derive(Debug, Default)]
pub struct RecordingNotifier {
    seen: Mutex<Vec<HoldEvent>>,
    forward: OnceLock<synk_server::events::Events>,
}

impl RecordingNotifier {
    pub fn events(&self) -> Vec<HoldEvent> {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn push(&self, e: HoldEvent) {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(e);
    }
}

impl synk_server::holds::HoldNotifier for RecordingNotifier {
    fn hold_ready(&self, receiver: i64, hold: &synk_proto::api::HoldStatus) {
        self.push((receiver, "ready", hold.hold_id));
        if let Some(bus) = self.forward.get() {
            bus.hold_ready(receiver, hold);
        }
    }
    fn hold_delivered(&self, sender: i64, id: synk_proto::ids::HoldId, receipt: &[u8]) {
        self.push((sender, "delivered", id));
        if let Some(bus) = self.forward.get() {
            bus.hold_delivered(sender, id, receipt);
        }
    }
    fn hold_expired(&self, sender: i64, id: synk_proto::ids::HoldId) {
        self.push((sender, "expired", id));
        if let Some(bus) = self.forward.get() {
            bus.hold_expired(sender, id);
        }
    }
}

/// A fresh directory for a test's hold objects, removed when the test process exits
/// (best effort; it lives under the system temp directory).
pub fn temp_hold_root() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "synk-hold-test-{}-{}",
        std::process::id(),
        data_encoding::HEXLOWER.encode(&synk_server::crypto::random::<8>().expect("rng"))
    ));
    std::fs::create_dir_all(&dir).expect("create hold dir");
    dir
}

/// A running server with a fake clock.
#[derive(Debug)]
pub struct TestServer {
    pub base: String,
    pub clock: Arc<FakeClock>,
    pub state: AppState,
    pub http: reqwest::Client,
    /// Hold objects (filesystem store) unless started with other storage.
    pub hold_root: PathBuf,
    /// Hold notifications.
    pub notifier: Arc<RecordingNotifier>,
    _shutdown: oneshot::Sender<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.hold_root);
    }
}

impl TestServer {
    pub async fn start(tweak: impl FnOnce(&mut Config)) -> Option<Self> {
        Self::start_with_storage(tweak, None).await
    }

    /// [`Self::start`] with the given hold storage (default: a temp directory).
    pub async fn start_with_storage(
        tweak: impl FnOnce(&mut Config),
        storage: Option<Arc<dyn synk_server::storage::HoldStorage>>,
    ) -> Option<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let url = fresh_database().await?;
        let mut config = Config::with_database_url(url);
        config.db_max_connections = 5;
        config.rate_limits = relaxed_limits();
        // New accounts start approved unless a test turns approval on (approval.rs).
        config.require_approval = false;
        tweak(&mut config);
        let pool = synk_server::db::connect(&config)
            .await
            .expect("connect + migrate");
        let clock = Arc::new(FakeClock::at_system_time());
        let hold_root = temp_hold_root();
        let storage =
            storage.unwrap_or_else(|| Arc::new(synk_server::storage::FsStorage::new(&hold_root)));
        let notifier = Arc::new(RecordingNotifier::default());
        let recorder = notifier.clone();
        let state =
            AppState::with_hold_notifier(config, pool, clock.clone(), storage, move |events| {
                recorder
                    .forward
                    .set(events.clone())
                    .expect("notifier wired once");
                recorder
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let (tx, rx) = oneshot::channel::<()>();
        let served = state.clone();
        tokio::spawn(async move {
            synk_server::serve(listener, served, async {
                let _ = rx.await;
            })
            .await
            .expect("serve");
        });
        Some(Self {
            base,
            clock,
            state,
            http: reqwest::Client::new(),
            hold_root,
            notifier,
            _shutdown: tx,
        })
    }

    /// `POST path` with a JSON body, the protocol header, and an optional session.
    pub async fn post<B: Serialize>(
        &self,
        path: &str,
        body: Option<&B>,
        session: Option<&SessionToken>,
    ) -> Resp {
        let mut req = self
            .http
            .post(format!("{}{path}", self.base))
            .header(PROTOCOL_HEADER, "1");
        if let Some(b) = body {
            req = req.json(b);
        }
        if let Some(s) = session {
            req = req.bearer_auth(s.to_base64());
        }
        Resp::from(req.send().await.expect("request")).await
    }

    /// `GET path` with the protocol header and a session.
    pub async fn get(&self, path: &str, session: &SessionToken) -> Resp {
        let req = self
            .http
            .get(format!("{}{path}", self.base))
            .header(PROTOCOL_HEADER, "1")
            .bearer_auth(session.to_base64());
        Resp::from(req.send().await.expect("request")).await
    }

    /// `DELETE path` with the protocol header and a session.
    pub async fn delete(&self, path: &str, session: &SessionToken) -> Resp {
        let req = self
            .http
            .delete(format!("{}{path}", self.base))
            .header(PROTOCOL_HEADER, "1")
            .bearer_auth(session.to_base64());
        Resp::from(req.send().await.expect("request")).await
    }

    /// `POST path` with a raw body and explicit headers.
    pub async fn post_raw(&self, path: &str, body: String, headers: &[(&str, &str)]) -> Resp {
        let mut req = self.http.post(format!("{}{path}", self.base)).body(body);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        Resp::from(req.send().await.expect("request")).await
    }
}

/// A response, read fully.
#[derive(Debug)]
pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Resp {
    pub(crate) async fn from(r: reqwest::Response) -> Self {
        let status = r.status();
        let headers = r.headers().clone();
        let body = r.bytes().await.expect("body").to_vec();
        Self {
            status,
            headers,
            body,
        }
    }

    /// Decodes a 2xx body; panics with the error otherwise.
    pub fn ok<T: DeserializeOwned>(&self) -> T {
        assert!(
            self.status.is_success(),
            "expected success, got {} {}",
            self.status,
            String::from_utf8_lossy(&self.body)
        );
        serde_json::from_slice(&self.body).expect("response JSON")
    }

    /// Decodes the `ApiError` of a non-2xx response.
    pub fn err(&self) -> ApiError {
        assert!(
            !self.status.is_success(),
            "expected an error, got {}",
            self.status
        );
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "non-2xx body is not an ApiError ({e}): {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    /// Asserts status and error code.
    pub fn assert_err(&self, status: StatusCode, code: ApiErrorCode) -> ApiError {
        let e = self.err();
        assert_eq!(
            (self.status, e.code),
            (status, code),
            "message: {}",
            e.message
        );
        e
    }
}

/// A device with software keys (P-256 device key, Ed25519 transport key).
#[derive(Debug)]
pub struct TestDevice {
    rng: SystemRandom,
    device_pkcs8: Vec<u8>,
    device: EcdsaKeyPair,
    transport_pkcs8: Vec<u8>,
    transport: Ed25519KeyPair,
    pub hold: HoldKey,
}

impl TestDevice {
    pub fn new() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).expect("gen");
        let device =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                .expect("parse");
        let (transport_pkcs8, transport) = new_transport(&rng);
        Self {
            rng,
            device_pkcs8: pkcs8.as_ref().to_vec(),
            device,
            transport_pkcs8,
            transport,
            hold: HoldKey(synk_server::crypto::random().expect("rng")),
        }
    }

    /// A second handle on the same keys.
    pub fn duplicate(&self) -> Self {
        let rng = SystemRandom::new();
        let device =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &self.device_pkcs8, &rng)
                .expect("parse");
        Self {
            rng,
            device_pkcs8: self.device_pkcs8.clone(),
            device,
            transport_pkcs8: self.transport_pkcs8.clone(),
            transport: Ed25519KeyPair::from_pkcs8(&self.transport_pkcs8).expect("parse"),
            hold: self.hold,
        }
    }

    /// Uses `other`'s transport key from now on.
    pub fn take_transport_from(&mut self, other: &TestDevice) {
        self.transport_pkcs8 = other.transport_pkcs8.clone();
        self.transport = Ed25519KeyPair::from_pkcs8(&self.transport_pkcs8).expect("parse");
    }

    pub fn device_key(&self) -> DeviceKey {
        DeviceKey::from_slice(self.device.public_key().as_ref()).expect("65 bytes")
    }

    pub fn transport_key(&self) -> TransportKey {
        TransportKey::from_slice(self.transport.public_key().as_ref()).expect("32 bytes")
    }

    /// The Ed25519 seed of the transport key (an iroh `SecretKey`), task 8 relay tests.
    /// ring's PKCS#8 v2 document is a fixed 16-byte prefix, the 32-byte seed, then the
    /// public key.
    pub fn transport_seed(&self) -> [u8; 32] {
        let seed: [u8; 32] = self.transport_pkcs8[16..48].try_into().expect("32 bytes");
        assert_eq!(
            &self.transport_pkcs8[self.transport_pkcs8.len() - 32..],
            self.transport_key().as_bytes(),
            "unexpected PKCS#8 layout"
        );
        seed
    }

    /// Replaces the transport key (as a rotation would).
    pub fn new_transport_key(&mut self) {
        (self.transport_pkcs8, self.transport) = new_transport(&self.rng);
    }

    pub fn device_sign(&self, msg: &[u8]) -> EcdsaSignature {
        let sig = self.device.sign(&self.rng, msg).expect("sign");
        EcdsaSignature::from_der(sig.as_ref().to_vec()).expect("DER length")
    }

    pub fn login_sign(&self, nonce: &Nonce) -> Ed25519Signature {
        let sig = self
            .transport
            .sign(&login_proof_bytes(nonce, &self.transport_key()));
        Ed25519Signature::from_slice(sig.as_ref()).expect("64 bytes")
    }

    /// A certificate for the current keys, signed by the device key.
    pub fn cert(&self, generation: u32) -> DeviceCert {
        let (dk, tk, hk) = (self.device_key(), self.transport_key(), self.hold);
        let issued_at = 1_763_000_000;
        let bytes = cert_signing_bytes(DEVICE_CERT_VERSION, &dk, &tk, &hk, generation, issued_at);
        DeviceCert {
            version: DEVICE_CERT_VERSION,
            device_key: dk,
            transport_key: tk,
            hold_key: hk,
            generation,
            issued_at,
            signature: self.device_sign(&bytes),
        }
    }

    pub async fn register_challenge(&self, srv: &TestServer, name: &str) -> Resp {
        let req = RegisterChallengeRequest {
            username: Username::parse(name).expect("valid username"),
            device_key: self.device_key(),
        };
        srv.post(paths::REGISTER_CHALLENGE, Some(&req), None).await
    }

    /// The register request for a challenge, with a correct proof.
    pub fn register_request(&self, ch: &ChallengeResponse, name: &str) -> RegisterRequest {
        let username = Username::parse(name).expect("valid username");
        let cert = self.cert(1);
        let proof = self.device_sign(&registration_proof_bytes(&ch.nonce, &username, &cert));
        RegisterRequest {
            challenge_id: ch.challenge_id,
            username,
            cert,
            proof,
            device: None,
        }
    }

    pub async fn register(&self, srv: &TestServer, name: &str) -> Resp {
        let ch: ChallengeResponse = self.register_challenge(srv, name).await.ok();
        let req = self.register_request(&ch, name);
        srv.post(paths::REGISTER, Some(&req), None).await
    }

    /// Registers with the given device info.
    pub async fn register_with(&self, srv: &TestServer, name: &str, info: DeviceInfo) -> Resp {
        let ch: ChallengeResponse = self.register_challenge(srv, name).await.ok();
        let mut req = self.register_request(&ch, name);
        req.device = Some(info);
        srv.post(paths::REGISTER, Some(&req), None).await
    }

    /// Step 1 of recovery for `name`.
    pub async fn recover_challenge(&self, srv: &TestServer, name: &str) -> Resp {
        let req = RegisterChallengeRequest {
            username: Username::parse(name).expect("valid username"),
            device_key: self.device_key(),
        };
        srv.post(paths::RECOVER_CHALLENGE, Some(&req), None).await
    }

    /// The recover request for a challenge, with a correct proof.
    pub fn recover_request(
        &self,
        ch: &ChallengeResponse,
        name: &str,
        device: DeviceInfo,
    ) -> RecoverRequest {
        let username = Username::parse(name).expect("valid username");
        let cert = self.cert(1);
        let proof = self.device_sign(&registration_proof_bytes(&ch.nonce, &username, &cert));
        RecoverRequest {
            challenge_id: ch.challenge_id,
            username,
            cert,
            proof,
            device,
        }
    }

    /// Both steps of recovery.
    pub async fn recover(&self, srv: &TestServer, name: &str, device: DeviceInfo) -> Resp {
        let ch: ChallengeResponse = self.recover_challenge(srv, name).await.ok();
        let req = self.recover_request(&ch, name, device);
        srv.post(paths::RECOVER, Some(&req), None).await
    }

    pub async fn register_ok(&self, srv: &TestServer, name: &str) -> SessionResponse {
        self.register(srv, name).await.ok()
    }

    pub async fn login_challenge(&self, srv: &TestServer) -> ChallengeResponse {
        let req = LoginChallengeRequest {
            transport_key: self.transport_key(),
        };
        srv.post(paths::LOGIN_CHALLENGE, Some(&req), None)
            .await
            .ok()
    }

    pub fn login_request(&self, ch: &ChallengeResponse) -> LoginRequest {
        LoginRequest {
            challenge_id: ch.challenge_id,
            transport_key: self.transport_key(),
            signature: self.login_sign(&ch.nonce),
        }
    }

    pub async fn login(&self, srv: &TestServer) -> Resp {
        let ch = self.login_challenge(srv).await;
        srv.post(paths::LOGIN, Some(&self.login_request(&ch)), None)
            .await
    }

    /// Rotation request for `cert` against a fresh challenge on `session`.
    pub async fn rotate(&self, srv: &TestServer, session: &SessionToken, cert: DeviceCert) -> Resp {
        let ch: ChallengeResponse = srv
            .post::<()>(paths::CERT_CHALLENGE, None, Some(session))
            .await
            .ok();
        let proof = self.device_sign(&rotation_proof_bytes(&ch.nonce, &cert));
        let req = RotateCertRequest {
            challenge_id: ch.challenge_id,
            cert,
            proof,
        };
        srv.post(paths::CERT, Some(&req), Some(session)).await
    }
}

fn new_transport(rng: &SystemRandom) -> (Vec<u8>, Ed25519KeyPair) {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(rng).expect("gen");
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("parse");
    (pkcs8.as_ref().to_vec(), pair)
}
