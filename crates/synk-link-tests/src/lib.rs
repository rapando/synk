//! Test harness for engine ↔ server integration tests (task 22).
//!
//! - [`TestServer`]: the real `synk-server` (API + relay, plain HTTP) on fixed local
//!   ports in its own tokio runtime and thread, over a fresh PostgreSQL database
//!   (Docker container started once per test process, or `SYNK_TEST_DATABASE_URL`), with
//!   a fake clock. [`TestServer::restart`] drops the whole runtime (every connection,
//!   in-memory presence and events) and starts a new server on the same ports and
//!   database, like a process restart.
//! - [`Device`]: one device: key store and pins in a temp directory, a
//!   [`ServerLink`], and optionally a running [`Engine`]; events are collected for
//!   assertions.
//! - [`Proxy`]: a TCP proxy that can cut every connection and refuse new ones (an event
//!   stream that drops and cannot reconnect for a while).
//!
//! - Hold store (task 10): every [`TestServer`] stores held objects in a temp directory
//!   (the server's `FsStorage`) behind [`Tamper`], which logs every call and can delay,
//!   fail, or falsify what is served; [`TestServer::sweep`] runs the server's hold
//!   sweeper at the fake clock's time. [`Device`] counts leaves and segments by route.
//!
//! Without a database every test prints `SKIPPED` and passes, unless
//! `SYNK_TEST_REQUIRE_DB=1` (`just test-link`, `just test-held`).

#![allow(clippy::unwrap_used)]

use std::future::Future;
use std::net::SocketAddr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sqlx::Connection as _;
use synk_core::link::{LinkConfig, LinkEvent, RetryPolicy, ServerLink};
use synk_core::{
    DeviceSigner, Engine, EngineConfig, FileSecretStore, FileStore, KeyStore, SecretStore,
    SoftwareDeviceSigner, TransferEvent, TransferState,
};
use synk_proto::ids::{HoldId, TransferId};
use synk_server::AppState;
use synk_server::clock::FakeClock;
use synk_server::config::{Config, RateLimits, RelayCert};
use synk_server::rate_limit::Limit;
use synk_server::storage::{
    BoxFuture, ByteStream, FsStorage, HoldStorage, ObjectKey, ObjectName, StorageError,
};

/// How long a test waits for something that should happen.
pub const WAIT: Duration = Duration::from_secs(30);

const IMAGE: &str = "postgres:17-alpine";

fn docker_available() -> bool {
    Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn docker(args: &[&str]) -> String {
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

/// A throwaway PostgreSQL container, removed by a watchdog when this process exits.
fn start_container() -> String {
    let id = docker(&[
        "run",
        "-d",
        "--rm",
        "--label",
        "synk-link-test=1",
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

async fn fresh_database() -> Option<String> {
    let Some(admin) = admin_url() else {
        assert!(
            std::env::var("SYNK_TEST_REQUIRE_DB").is_err(),
            "SYNK_TEST_REQUIRE_DB is set but no PostgreSQL is available"
        );
        return None;
    };
    let name = format!(
        "synk_link_{}",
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

/// Starts a [`TestServer`], or returns from the test (SKIPPED) without a database.
#[macro_export]
macro_rules! server {
    () => {
        match $crate::TestServer::start().await {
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

/// Starts a [`TestServer`] with hold storage and the given [`ServerOpts`], or returns
/// from the test (SKIPPED) without a database.
#[macro_export]
macro_rules! held_server {
    ($opts:expr) => {
        match $crate::TestServer::start_with($crate::ServerOpts {
            holds: true,
            ..$opts
        })
        .await
        {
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

fn relaxed_limits() -> RateLimits {
    let lots = Limit::per_minute(10_000);
    RateLimits {
        register_challenge_ip: lots,
        register_ip: lots,
        recover_challenge_ip: lots,
        recover_ip: lots,
        recover_status_ip: lots,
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
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port()
}

/// One server process (a runtime on its own thread).
struct Process {
    stop: tokio::sync::oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
    handle: tokio::runtime::Handle,
    state: AppState,
}

/// How the hold storage misbehaves (a malicious or broken server), and what it saw.
#[derive(Debug, Default)]
pub struct Tamper {
    faults: Mutex<Vec<Fault>>,
    put_delay: Mutex<Option<Duration>>,
    get_delay: Mutex<Option<Duration>>,
    stall_puts_after: Mutex<Option<usize>>,
    stall_gets_after: Mutex<Option<usize>>,
    puts: Mutex<Vec<(HoldId, ObjectName)>>,
    gets: Mutex<Vec<Served>>,
}

/// One download the hold storage served: hold, object, byte range.
pub type Served = (HoldId, ObjectName, Option<Range<u64>>);

/// One way of serving something else than what was stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Flip one bit in every answer for this segment.
    Flip {
        /// Segment index.
        segment: u64,
    },
    /// Serve another segment's bytes (same range) for this segment.
    Swap {
        /// Segment asked for.
        segment: u64,
        /// Segment served.
        with: u64,
    },
    /// Serve only the first half of every answer for this segment, zero-filled to the
    /// promised length (a truncated object behind a correct `Content-Length`).
    Truncate {
        /// Segment index.
        segment: u64,
    },
    /// Serve the segments of another hold.
    OtherHold {
        /// The hold whose segments are served instead.
        from: HoldId,
    },
    /// Serve these bytes as the header of every hold (an old header replayed).
    Header(Vec<u8>),
    /// Every storage call fails (the object store is down).
    Down,
}

impl Tamper {
    /// Adds a fault.
    pub fn add(&self, fault: Fault) {
        self.faults.lock().unwrap().push(fault);
    }

    /// Removes every fault and delay.
    pub fn clear(&self) {
        self.faults.lock().unwrap().clear();
        *self.put_delay.lock().unwrap() = None;
        *self.get_delay.lock().unwrap() = None;
        *self.stall_puts_after.lock().unwrap() = None;
        *self.stall_gets_after.lock().unwrap() = None;
    }

    /// Stops storing segments once `n` were stored in total (uploads then hang, like a
    /// stuck object store), until called with `None`.
    pub fn stall_puts_after(&self, n: Option<usize>) {
        *self.stall_puts_after.lock().unwrap() = n;
    }

    /// Stops serving segments once `n` downloads were served in total, until called
    /// with `None`.
    pub fn stall_gets_after(&self, n: Option<usize>) {
        *self.stall_gets_after.lock().unwrap() = n;
    }

    fn puts_stalled(&self) -> bool {
        let limit = *self.stall_puts_after.lock().unwrap();
        limit.is_some_and(|n| self.segment_puts().len() >= n)
    }

    fn gets_stalled(&self) -> bool {
        let limit = *self.stall_gets_after.lock().unwrap();
        limit.is_some_and(|n| self.segment_gets() >= n)
    }

    /// Makes every upload take this long (a slow store), so a test can act mid-upload.
    pub fn slow_puts(&self, delay: Option<Duration>) {
        *self.put_delay.lock().unwrap() = delay;
    }

    /// Makes every download start this late.
    pub fn slow_gets(&self, delay: Option<Duration>) {
        *self.get_delay.lock().unwrap() = delay;
    }

    /// Objects stored so far, in order (repeats included).
    pub fn puts(&self) -> Vec<(HoldId, ObjectName)> {
        self.puts.lock().unwrap().clone()
    }

    /// Segments stored so far (repeats included).
    pub fn segment_puts(&self) -> Vec<(HoldId, u64)> {
        self.puts()
            .into_iter()
            .filter_map(|(h, n)| match n {
                ObjectName::Segment(i) => Some((h, i)),
                ObjectName::Header => None,
            })
            .collect()
    }

    /// Downloads served so far, in order.
    pub fn gets(&self) -> Vec<Served> {
        self.gets.lock().unwrap().clone()
    }

    /// Segment downloads served so far.
    pub fn segment_gets(&self) -> usize {
        self.gets()
            .iter()
            .filter(|(_, n, _)| matches!(n, ObjectName::Segment(_)))
            .count()
    }

    fn faults(&self) -> Vec<Fault> {
        self.faults.lock().unwrap().clone()
    }
}

/// The server's file storage behind a [`Tamper`].
#[derive(Debug)]
struct TamperStorage {
    inner: FsStorage,
    tamper: Arc<Tamper>,
}

async fn collect(mut stream: ByteStream) -> Result<Vec<u8>, StorageError> {
    use futures_util::StreamExt as _;
    let mut out = Vec::new();
    while let Some(piece) = stream.next().await {
        out.extend_from_slice(&piece.map_err(StorageError::from)?);
    }
    Ok(out)
}

fn one_piece(data: Vec<u8>) -> ByteStream {
    Box::pin(futures_util::stream::once(async move {
        Ok(bytes::Bytes::from(data))
    }))
}

impl HoldStorage for TamperStorage {
    fn put(&self, key: ObjectKey, data: bytes::Bytes) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            let delay = *self.tamper.put_delay.lock().unwrap();
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            if self.tamper.faults().contains(&Fault::Down) {
                return Err(StorageError::Backend("test: storage down".into()));
            }
            while matches!(key.name, ObjectName::Segment(_)) && self.tamper.puts_stalled() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            self.inner.put(key, data).await?;
            self.tamper.puts.lock().unwrap().push((key.hold, key.name));
            Ok(())
        })
    }

    fn get(
        &self,
        key: ObjectKey,
        range: Option<Range<u64>>,
    ) -> BoxFuture<'_, Result<ByteStream, StorageError>> {
        Box::pin(async move {
            let delay = *self.tamper.get_delay.lock().unwrap();
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let faults = self.tamper.faults();
            if faults.contains(&Fault::Down) {
                return Err(StorageError::Backend("test: storage down".into()));
            }
            while matches!(key.name, ObjectName::Segment(_)) && self.tamper.gets_stalled() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            self.tamper
                .gets
                .lock()
                .unwrap()
                .push((key.hold, key.name, range.clone()));
            let mut served: Option<Vec<u8>> = None;
            for fault in &faults {
                match (fault, key.name) {
                    (Fault::Header(bytes), ObjectName::Header) => served = Some(bytes.clone()),
                    (Fault::Flip { segment }, ObjectName::Segment(s)) if *segment == s => {
                        let mut data = collect(self.inner.get(key, range.clone()).await?).await?;
                        if let Some(b) = data.get_mut(9) {
                            *b ^= 0x04;
                        }
                        served = Some(data);
                    }
                    (Fault::Swap { segment, with }, ObjectName::Segment(s)) if *segment == s => {
                        let other = ObjectKey::segment(key.hold, *with);
                        served = Some(collect(self.inner.get(other, range.clone()).await?).await?);
                    }
                    (Fault::Truncate { segment }, ObjectName::Segment(s)) if *segment == s => {
                        let mut data = collect(self.inner.get(key, range.clone()).await?).await?;
                        let half = data.len() / 2;
                        data[half..].fill(0);
                        served = Some(data);
                    }
                    (Fault::OtherHold { from }, ObjectName::Segment(s)) => {
                        let other = ObjectKey::segment(*from, s);
                        served = Some(collect(self.inner.get(other, range.clone()).await?).await?);
                    }
                    _ => {}
                }
            }
            match served {
                Some(data) => Ok(one_piece(data)),
                None => self.inner.get(key, range).await,
            }
        })
    }

    fn list(&self, hold: HoldId) -> BoxFuture<'_, Result<Vec<ObjectName>, StorageError>> {
        self.inner.list(hold)
    }

    fn delete_hold(&self, hold: HoldId) -> BoxFuture<'_, Result<u64, StorageError>> {
        self.inner.delete_hold(hold)
    }
}

/// Hold-store settings of a [`TestServer`] (`None`: the server's defaults).
#[derive(Debug, Clone, Copy, Default)]
pub struct ServerOpts {
    /// Give the server hold storage (a temp directory behind [`Tamper`]). Without it
    /// the hold endpoints answer 503, as in the tests of task 22.
    pub holds: bool,
    /// `SYNK_HOLD_MAX_FILE_BYTES`.
    pub max_file_bytes: Option<u64>,
    /// `SYNK_HOLD_MAX_SENDER_BYTES`.
    pub max_sender_bytes: Option<u64>,
}

/// The real server on fixed local ports with a fake clock.
pub struct TestServer {
    db_url: String,
    api_port: u16,
    relay_port: u16,
    /// The server's time; advance it to expire sessions or release devices.
    pub clock: Arc<FakeClock>,
    /// The hold storage's faults and call log.
    pub tamper: Arc<Tamper>,
    storage_dir: TempDir,
    opts: ServerOpts,
    process: Mutex<Option<Process>>,
}

impl std::fmt::Debug for TestServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "TestServer(api {}, relay {})",
            self.api_port, self.relay_port
        )
    }
}

impl TestServer {
    /// A fresh database and a running server; `None` without PostgreSQL.
    pub async fn start() -> Option<Self> {
        Self::start_with(ServerOpts::default()).await
    }

    /// [`TestServer::start`] with other hold-store limits.
    pub async fn start_with(opts: ServerOpts) -> Option<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let db_url = fresh_database().await?;
        let server = Self {
            db_url,
            api_port: free_port(),
            relay_port: free_port(),
            clock: Arc::new(FakeClock::at_system_time()),
            tamper: Arc::new(Tamper::default()),
            storage_dir: TempDir::new("holds"),
            opts,
            process: Mutex::new(None),
        };
        server.launch();
        Some(server)
    }

    /// The directory the hold store keeps its objects in.
    pub fn storage_dir(&self) -> &Path {
        &self.storage_dir.0
    }

    /// Every file under the hold storage directory, with its bytes.
    pub fn stored_objects(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let path = e.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    out.push((path, bytes));
                }
            }
        }
        let mut out = Vec::new();
        walk(self.storage_dir(), &mut out);
        out.sort();
        out
    }

    /// Runs the server's hold sweeper once, at the fake clock's time.
    pub async fn sweep(&self) {
        self.run(|state| async move {
            synk_server::holds::sweep(&state).await.expect("sweep");
        })
        .await;
    }

    /// API base URL.
    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.api_port)
    }

    /// API address (for a [`Proxy`]).
    pub fn api_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.api_port))
    }

    /// The relay URL (plain HTTP; no QUIC address discovery).
    pub fn relay_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.relay_port)
    }

    fn config(&self) -> Config {
        let mut c = Config::with_database_url(self.db_url.clone());
        c.db_max_connections = 5;
        c.rate_limits = relaxed_limits();
        // New accounts start approved: approval is tested in the server's API tests.
        c.require_approval = false;
        c.listen_addr = self.api_addr();
        c.relay.http_addr = SocketAddr::from(([127, 0, 0, 1], self.relay_port));
        c.relay.https_addr = None;
        c.relay.quic_addr = None;
        c.relay.cert = RelayCert::None;
        c.relay.public_url = Some(self.relay_url());
        c.relay.audit_secs = 3600;
        // Session re-checks on the event stream every 2 s (expiry tests).
        c.presence.ping_interval = Duration::from_secs(2);
        if let Some(n) = self.opts.max_file_bytes {
            c.holds.max_file_bytes = n;
        }
        if let Some(n) = self.opts.max_sender_bytes {
            c.holds.max_sender_bytes = n;
        }
        c
    }

    fn launch(&self) {
        let config = self.config();
        let clock = self.clock.clone();
        let storage: Option<Arc<dyn HoldStorage>> = self.opts.holds.then(|| {
            Arc::new(TamperStorage {
                inner: FsStorage::new(self.storage_dir()),
                tamper: self.tamper.clone(),
            }) as Arc<dyn HoldStorage>
        });
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("server runtime");
            rt.block_on(async move {
                let pool = synk_server::db::connect(&config)
                    .await
                    .expect("connect + migrate");
                let state = match storage {
                    Some(storage) => AppState::with_holds(config.clone(), pool, clock, storage),
                    None => AppState::new(config.clone(), pool, clock),
                };
                let relay = synk_server::relay::spawn(&state).await.expect("relay");
                let listener = tokio::net::TcpListener::bind(config.listen_addr)
                    .await
                    .expect("bind API");
                ready_tx
                    .send((tokio::runtime::Handle::current(), state.clone()))
                    .expect("ready");
                synk_server::serve(listener, state, async {
                    let _ = stop_rx.await;
                })
                .await
                .expect("serve");
                drop(relay);
            });
            // Dropping the runtime ends every connection and task of this "process"
            // (event streams included), like a killed server.
            rt.shutdown_timeout(Duration::from_millis(200));
        });
        let (handle, state) = ready_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("server starts");
        *self.process.lock().unwrap() = Some(Process {
            stop,
            thread,
            handle,
            state,
        });
    }

    /// Stops the server (API, relay, presence, events).
    pub async fn stop(&self) {
        let p = self.process.lock().unwrap().take();
        if let Some(p) = p {
            let _ = p.stop.send(());
            let _ = tokio::task::spawn_blocking(move || p.thread.join()).await;
        }
    }

    /// Stops and starts the server again on the same ports and database.
    pub async fn restart(&self) {
        self.stop().await;
        self.launch();
    }

    /// Runs `f` with the server state on the server's runtime (database calls).
    pub async fn run<F, Fut, T>(&self, f: F) -> T
    where
        F: FnOnce(AppState) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (handle, state) = {
            let p = self.process.lock().unwrap();
            let p = p.as_ref().expect("server running");
            (p.handle.clone(), p.state.clone())
        };
        handle.spawn(f(state)).await.expect("server task")
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(p) = self.process.get_mut().unwrap().take() {
            let _ = p.stop.send(());
            let _ = p.thread.join();
        }
    }
}

/// A temp directory removed on drop.
#[derive(Debug)]
pub struct TempDir(pub PathBuf);

impl TempDir {
    /// A new empty directory.
    pub fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "synk-link-{tag}-{}",
            data_encoding::HEXLOWER.encode(&synk_server::crypto::random::<6>().expect("rng"))
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Engine options for [`Device::start_engine`].
#[derive(Debug, Clone, Default)]
pub struct EngineOpts {
    /// No direct paths.
    pub relay_only: bool,
    /// Reconnect backoff (default: the engine's).
    pub retry: Option<synk_core::Retry>,
    /// Slow down serving (sender): sleep this long per leaf.
    pub serve_delay: Option<Duration>,
    /// Stop serving (sender) once this many leaves were served (counted like
    /// [`Counts::served`]) until [`Device::release_serving`], so a transfer is certainly
    /// unfinished while a test acts on it, however fast or slow the machine is.
    pub hold_serving_after: Option<usize>,
    /// Held-route timing (default: the engine's).
    pub held: Option<synk_core::engine::HeldTuning>,
}

/// What a device moved, by route (every engine of the device adds to the same counts).
#[derive(Debug, Default)]
pub struct Counts {
    /// Leaves put on lanes (sender, direct or relayed): `(file, leaf)`.
    pub served: Mutex<Vec<(u32, u64)>>,
    /// Hold segments the server stored (sender): `(file, segment)`.
    pub uploaded: Mutex<Vec<(u32, u64)>>,
    /// Leaves fetched from the hold store and verified (receiver): `(file, leaf)`.
    pub downloaded: Mutex<Vec<(u32, u64)>>,
}

/// Counts what moves; optionally sleeps per leaf served (a slow sender, so a test can
/// act mid-transfer) or stops serving after some leaves until released.
#[derive(Debug)]
struct Observer {
    delay: Option<Duration>,
    hold_after: Option<usize>,
    released: Arc<AtomicBool>,
    counts: Arc<Counts>,
}

impl synk_core::TransferObserver for Observer {
    fn leaf_served(&self, _id: TransferId, file: u32, leaf: u64, _bytes: u64) {
        let served = {
            let mut served = self.counts.served.lock().unwrap();
            served.push((file, leaf));
            served.len()
        };
        if let Some(d) = self.delay {
            std::thread::sleep(d);
        }
        if self.hold_after.is_some_and(|n| served > n) {
            // Off the runtime's worker, so the endpoints and links keep running while
            // this lane waits; bounded, so a missing release cannot hang the process.
            let deadline = Instant::now() + WAIT;
            tokio::task::block_in_place(|| {
                while !self.released.load(Ordering::SeqCst) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
        }
    }

    fn hold_segment_uploaded(&self, _id: TransferId, file: u32, segment: u64, _bytes: u64) {
        self.counts.uploaded.lock().unwrap().push((file, segment));
    }

    fn hold_leaf_downloaded(&self, _id: TransferId, file: u32, leaf: u64, _bytes: u64) {
        self.counts.downloaded.lock().unwrap().push((file, leaf));
    }
}

/// One device: identity, link, optional engine, and everything they reported.
pub struct Device {
    /// For messages.
    pub name: String,
    /// Key store, pins, transfer state, received files.
    pub dir: TempDir,
    /// The key store's backing store.
    pub secrets: Arc<dyn SecretStore>,
    /// The server link.
    pub link: ServerLink,
    /// The running engine, if any.
    pub engine: Option<Engine>,
    /// What this device's engines moved, by route.
    pub counts: Arc<Counts>,
    serving: ServingRelease,
    link_events: Arc<Mutex<Vec<LinkEvent>>>,
    transfer_events: Arc<Mutex<Vec<TransferEvent>>>,
}

/// Whether serving held by [`EngineOpts::hold_serving_after`] may go on. Set when the
/// device is dropped too, so a failed test never leaves a lane blocked (the runtime
/// would wait for it on shutdown).
#[derive(Debug, Default)]
struct ServingRelease(Arc<AtomicBool>);

impl Drop for ServingRelease {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Device({})", self.name)
    }
}

/// Link settings for tests: quick reconnects.
pub fn link_config(server_url: &str, relay_url: &str, dir: &Path) -> LinkConfig {
    let mut cfg = LinkConfig::new(server_url, dir.join("link"));
    cfg.relay_url = Some(relay_url.to_owned());
    cfg.reconnect_min = Duration::from_millis(200);
    cfg.reconnect_max = Duration::from_secs(2);
    cfg.events_idle_timeout = Duration::from_secs(10);
    cfg.refresh_min_interval = Duration::from_millis(500);
    cfg.http_retry = RetryPolicy {
        attempts: 3,
        min_delay: Duration::from_millis(100),
        max_delay: Duration::from_secs(1),
        ..RetryPolicy::default()
    };
    cfg
}

impl Device {
    /// A new device (software device key) talking to `server_url`.
    pub fn new(name: &str, server_url: &str, relay_url: &str) -> Self {
        let dir = TempDir::new(name);
        let secrets: Arc<dyn SecretStore> =
            Arc::new(FileSecretStore::open(dir.0.join("keys")).expect("secrets"));
        let signer: Arc<dyn DeviceSigner> =
            Arc::new(SoftwareDeviceSigner::load_or_create(secrets.as_ref()).expect("signer"));
        Self::with_signer(name, dir, secrets, signer, server_url, relay_url)
    }

    /// A device with the given signer and store.
    pub fn with_signer(
        name: &str,
        dir: TempDir,
        secrets: Arc<dyn SecretStore>,
        signer: Arc<dyn DeviceSigner>,
        server_url: &str,
        relay_url: &str,
    ) -> Self {
        let keys = KeyStore::open(secrets.clone(), signer).expect("key store");
        let (link, mut rx) =
            ServerLink::open(link_config(server_url, relay_url, &dir.0), keys).expect("link");
        let link_events = Arc::new(Mutex::new(Vec::new()));
        let sink = link_events.clone();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                sink.lock().unwrap().push(ev);
            }
        });
        Self {
            name: name.to_owned(),
            dir,
            secrets,
            link,
            engine: None,
            counts: Arc::new(Counts::default()),
            serving: ServingRelease::default(),
            link_events,
            transfer_events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Registers the device's name as its username.
    pub async fn register(&self) {
        self.link
            .register(&self.name, &synk_core::DeviceDescriptor::default())
            .await
            .unwrap_or_else(|e| panic!("register {}: {e}", self.name));
    }

    /// Engine settings from the link, with a durable store in the device directory.
    pub fn engine_config(&self, opts: &EngineOpts) -> EngineConfig {
        let mut cfg = self
            .link
            .engine_config(self.dir.0.join("received"))
            .expect("engine config");
        cfg.store = Arc::new(FileStore::open(&self.dir.0).expect("store"));
        cfg.relay_only = opts.relay_only;
        if let Some(r) = opts.retry {
            cfg.retry = r;
        }
        cfg.observer = Some(Arc::new(Observer {
            delay: opts.serve_delay,
            hold_after: opts.hold_serving_after,
            released: self.serving.0.clone(),
            counts: self.counts.clone(),
        }));
        if let Some(held) = opts.held {
            cfg.held = held;
        }
        cfg
    }

    /// Starts the engine and attaches it to the link (presence publishing, nudges).
    pub async fn start_engine(&mut self, opts: EngineOpts) {
        assert!(
            self.engine.is_none(),
            "{}: engine already running",
            self.name
        );
        let (engine, mut rx) = Engine::start(self.engine_config(&opts))
            .await
            .unwrap_or_else(|e| panic!("{}: engine start: {e}", self.name));
        self.link.attach(engine.control());
        let sink = self.transfer_events.clone();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                sink.lock().unwrap().push(ev);
            }
        });
        self.engine = Some(engine);
    }

    /// Lets serving held by [`EngineOpts::hold_serving_after`] go on (for good).
    pub fn release_serving(&self) {
        self.serving.0.store(true, Ordering::SeqCst);
    }

    /// Stops the engine gracefully.
    pub async fn stop_engine(&mut self) {
        if let Some(e) = self.engine.take() {
            e.shutdown().await;
        }
    }

    /// Stops the engine like a kill: no checkpoint, nothing told to anyone (its tasks
    /// stop where they are; the endpoint goes with them).
    pub async fn kill_engine(&mut self) {
        drop(self.engine.take());
        // Let the tasks notice and the endpoint close.
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    /// The running engine.
    pub fn engine(&self) -> &Engine {
        self.engine.as_ref().expect("engine running")
    }

    /// Link events so far.
    pub fn link_events(&self) -> Vec<LinkEvent> {
        self.link_events.lock().unwrap().clone()
    }

    /// Transfer events so far.
    pub fn transfer_events(&self) -> Vec<TransferEvent> {
        self.transfer_events.lock().unwrap().clone()
    }

    /// States `id` went through.
    pub fn states(&self, id: TransferId) -> Vec<TransferState> {
        self.transfer_events()
            .into_iter()
            .filter_map(|e| match e {
                TransferEvent::State { id: i, state } if i == id => Some(state),
                _ => None,
            })
            .collect()
    }

    /// The id of the first incoming transfer, once one exists.
    pub async fn first_incoming(&self) -> TransferId {
        wait_until(&format!("{}: an incoming transfer", self.name), || {
            self.transfer_events().into_iter().find_map(|e| match e {
                TransferEvent::Added {
                    id,
                    direction: synk_core::Direction::Incoming,
                    ..
                } => Some(id),
                _ => None,
            })
        })
        .await
    }

    /// Waits until `id` reaches a state matching `pred`; returns it.
    pub async fn wait_state(
        &self,
        id: TransferId,
        what: &str,
        pred: impl Fn(&TransferState) -> bool,
    ) -> TransferState {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(s) = self.states(id).into_iter().find(|s| pred(s)) {
                return s;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {}: {what}; states of the transfer: {:?}; link: {:?}; \
                 link events: {:?}",
                self.name,
                self.states(id),
                self.link.state(),
                self.link_events()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits until a link event matching `pred` arrived.
    pub async fn wait_link(&self, what: &str, pred: impl Fn(&LinkEvent) -> bool) {
        wait_until(&format!("{}: {what}", self.name), || {
            self.link_events().iter().any(&pred).then_some(())
        })
        .await;
    }

    /// Clears the collected events.
    pub fn clear_events(&self) {
        self.link_events.lock().unwrap().clear();
        self.transfer_events.lock().unwrap().clear();
    }
}

/// Polls `f` every 50 ms until it returns `Some`, for at most [`WAIT`].
pub async fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Connects `a` and `b` by an invite from `a`, accepted by `b`; waits until both see
/// each other connected.
pub async fn connect_by_invite(a: &Device, b: &Device) {
    let inv = a.link.create_invite().await.expect("create invite");
    b.link.accept_invite(&inv.token).await.expect("accept");
    // Without a running event stream the inviter learns it from the contact list.
    let deadline = Instant::now() + WAIT;
    loop {
        let ok = a.link.contact(&b.name).is_some_and(|c| {
            c.status == synk_core::link::ContactStatus::Connected
                && c.device_key == b.link.keys().device_key()
        });
        if ok {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{} never saw {} connected",
            a.name,
            b.name
        );
        let _ = a.link.refresh_contacts().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Writes `len` pseudo-random bytes to `path`.
pub fn write_file(path: &Path, len: usize, seed: u8) {
    let mut data = vec![0u8; len];
    let mut x = u32::from(seed).wrapping_mul(2_654_435_761) | 1;
    for b in &mut data {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = x as u8;
    }
    std::fs::write(path, data).expect("write file");
}

/// A TCP proxy to one address that can cut all connections and refuse new ones.
pub struct Proxy {
    /// `http://127.0.0.1:<port>`.
    pub url: String,
    open: Arc<AtomicBool>,
    conns: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
    task: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Proxy({})", self.url)
    }
}

impl Proxy {
    /// Starts forwarding to `target`.
    pub async fn start(target: SocketAddr) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind proxy");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let open = Arc::new(AtomicBool::new(true));
        let conns: Arc<Mutex<Vec<tokio::task::AbortHandle>>> = Arc::new(Mutex::new(Vec::new()));
        let (o, c) = (open.clone(), conns.clone());
        let task = tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                if !o.load(Ordering::SeqCst) {
                    drop(inbound);
                    continue;
                }
                let h = tokio::spawn(async move {
                    if let Ok(mut outbound) = tokio::net::TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                });
                c.lock().unwrap().push(h.abort_handle());
            }
        });
        Self {
            url,
            open,
            conns,
            task,
        }
    }

    /// Closes every connection and refuses new ones.
    pub fn cut(&self) {
        self.open.store(false, Ordering::SeqCst);
        for h in self.conns.lock().unwrap().drain(..) {
            h.abort();
        }
    }

    /// Accepts connections again.
    pub fn restore(&self) {
        self.open.store(true, Ordering::SeqCst);
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.cut();
        self.task.abort();
    }
}
