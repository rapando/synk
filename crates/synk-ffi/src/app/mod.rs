//! The running app engine behind one bridge handle: key store, server link, transfer
//! engine, history, and the UI model, for one app data directory.
//!
//! **Lifecycle and isolates.** Engines live in a process-wide registry keyed by data
//! directory and run on their own runtime ([`runtime`]). `init` with the same config
//! returns the running engine (a new Dart isolate after hot restart or Android
//! activity recreation re-attaches; platform-key callbacks are replaced), so one
//! process never runs two engines on one directory. `shutdown` stops it and removes it
//! from the registry. Two different data directories are two independent engines
//! (tests run two devices in one process this way).
//!
//! **Threads.** Bridge calls are async; their bodies run on the engine runtime. The one
//! event pump task applies engine and link events to the [`model::Model`] and sends
//! throttled UI events to the attached `StreamSink`. Lifecycle changes (register,
//! reset, engine restart, shutdown) are serialised by one async lock; transfer
//! commands only take a read lock on the engine and never wait for a lifecycle change
//! such as an unlock prompt.

pub(crate) mod errors;
pub(crate) mod guest;
pub(crate) mod history;
pub(crate) mod keys;
pub(crate) mod model;
pub(crate) mod policy;
pub(crate) mod reports;
pub(crate) mod runtime;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use synk_core::albums::{AlbumChange, AlbumPeers, AlbumService};
use synk_core::history::HistoryStore;
use synk_core::link::{
    AddOutcome, ContactInfo, ContactStatus, LinkConfig, LinkState, TlsRoots, parse_invite,
};
use synk_core::{
    Engine, FileSecretStore, FileStore, KeyStore, LinkError, LinkEvent, RecoveryOutcome,
    SecretStore, ServerLink, SignError, SoftwareDeviceSigner, TransferEvent,
};
use synk_proto::FromBase64;
use synk_proto::api::{AccountStatus, PushPlatform};
use synk_proto::identity::DeviceKey;
use synk_proto::ids::{AlbumId, InviteId, TransferId};
use synk_proto::username::Username;
use tokio::sync::{Notify, mpsc, watch};

use self::errors::Ctx;
use self::history::HistoryWriter;
use self::keys::{CallbackSlot, DartKeys, DartSigner, SOFTWARE_KEYS_AVAILABLE, WrappedSecretStore};
use self::model::{Model, Notice, id_text, identity_status, now_ms};
use self::policy::{AppAcceptPolicy, DEFAULT_PROMPT_BYTES};
use self::reports::{AppSink, ReportQueue};
use crate::api::types::{
    AddContactResult, AlbumView, AppEvent, AppSnapshot, ContactList, ContactStatusKind,
    ContactView, DeviceDescriptor, EngineInfo, GuestLinkView, GuestStatusView, IdentityKind,
    IdentityStatus, InvitePreviewView, InviteSummaryView, InviteView, PendingRecoveryView,
    RecoveryProgress, RecoveryState, SynkConfig, SynkError, SynkErrorCode as C, TransferDetails,
    TransferView,
};
use crate::frb_generated::StreamSink;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read<T: Clone>(m: &RwLock<T>) -> T {
    m.read().unwrap_or_else(PoisonError::into_inner).clone()
}

fn write<T>(m: &RwLock<T>, v: T) -> T {
    std::mem::replace(&mut *m.write().unwrap_or_else(PoisonError::into_inner), v)
}

/// Which keys back the identity.
pub(crate) enum KeyMode {
    /// INSECURE development keys in plain files.
    Software,
    /// Hardware keys through Dart callbacks.
    Platform(DartKeys),
}

enum Backend {
    Software {
        secrets: Arc<FileSecretStore>,
    },
    Platform {
        slot: Arc<CallbackSlot>,
        secrets: Arc<WrappedSecretStore>,
    },
}

impl Backend {
    fn secrets(&self) -> Arc<dyn SecretStore> {
        match self {
            Backend::Software { secrets } => secrets.clone(),
            Backend::Platform { secrets, .. } => secrets.clone(),
        }
    }

    fn is_software(&self) -> bool {
        matches!(self, Backend::Software { .. })
    }
}

/// Directory layout under the data directory.
#[derive(Debug, Clone)]
struct Paths {
    /// Software key files (`keys/`) or wrapped key items (`keys-wrapped/`).
    keys: PathBuf,
    /// Contact pins (`link/contacts.cbor`).
    link: PathBuf,
    /// Durable transfer state (`state/transfers`, `state/peers`).
    state: PathBuf,
    /// History records.
    history: PathBuf,
    /// Shared albums (`albums.cbor`).
    albums: PathBuf,
    /// Received files.
    save: PathBuf,
}

enum Input {
    Transfer(TransferEvent),
    Link(LinkEvent),
    /// The album layer changed on a message from a peer.
    Albums,
}

/// The album layer's view of people, from the server link's contacts.
#[derive(Debug)]
struct LinkPeers {
    link: ServerLink,
}

impl AlbumPeers for LinkPeers {
    fn me(&self) -> Option<Username> {
        self.link.keys().username()
    }

    fn username_of(&self, device: &DeviceKey) -> Option<Username> {
        self.link
            .contacts()
            .contacts
            .into_iter()
            .find(|c| c.device_key == *device && matches!(c.status, ContactStatus::Connected))
            .map(|c| c.username)
    }

    fn device_of(&self, user: &Username) -> Option<DeviceKey> {
        self.link.device_of(user.as_str()).ok()
    }
}

pub(crate) struct App {
    /// This app, for background tasks it starts.
    me: std::sync::Weak<App>,
    cfg: SynkConfig,
    paths: Paths,
    backend: Backend,
    lifecycle: tokio::sync::Mutex<()>,
    link: RwLock<Option<ServerLink>>,
    engine: tokio::sync::RwLock<Option<Engine>>,
    model: Mutex<Model>,
    inputs: mpsc::UnboundedSender<Input>,
    kick: Notify,
    sink: Mutex<Option<StreamSink<AppEvent>>>,
    history: Arc<HistoryWriter>,
    /// The album layer; exists while the engine has been started for this identity.
    albums: RwLock<Option<Arc<AlbumService>>>,
    /// Transfer reports for the server (best effort, durable outbox).
    reports: Arc<ReportQueue<AppSink>>,
    policy: Arc<AppAcceptPolicy>,
    invalidated: AtomicBool,
    retrying: AtomicBool,
    stop: watch::Sender<bool>,
    /// The platform push token (task 18; a secret, never logged), sent to the server
    /// when set and again after a registration.
    push_token: Mutex<Option<(PushPlatform, String)>>,
    /// The running guest-receive link, if any (never survives a restart).
    guest: Mutex<Option<Arc<synk_core::guest::GuestReceiver>>>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "App({})", self.cfg.data_dir)
    }
}

impl std::fmt::Debug for crate::api::synk::SynkEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "SynkEngine({:?}, reattached {})",
            self.app, self.reattached
        )
    }
}

static REGISTRY: LazyLock<Mutex<HashMap<PathBuf, Arc<App>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static INIT_LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// `https://api.<domain>` → `https://relay.<domain>` (the deployment's naming).
fn default_relay(server: &str) -> Option<String> {
    let rest = server.strip_prefix("https://api.")?;
    Some(format!("https://relay.{}", rest.trim_end_matches('/')))
}

/// Security review L4: release builds refuse plain `http://` server and relay URLs
/// except on loopback (`synk_core::link::client::plain_http_allowed` has the rule).
fn check_urls(cfg: &SynkConfig) -> Result<(), SynkError> {
    let bad = |e: synk_core::link::ApiCallError| SynkError::new(C::InvalidArgument, e.to_string());
    synk_core::link::check_url(cfg.server_url.trim(), synk_core::link::UrlKind::Server)
        .map_err(bad)?;
    if let Some(relay) = cfg.relay_url.as_deref().filter(|r| !r.trim().is_empty()) {
        synk_core::link::check_url(relay.trim(), synk_core::link::UrlKind::Relay).map_err(bad)?;
    }
    Ok(())
}

fn storage(e: impl std::fmt::Display) -> SynkError {
    SynkError::new(C::Storage, e.to_string())
}

fn link_err(e: &LinkError) -> SynkError {
    errors::link(e, Ctx::General)
}

fn parse_id(id: &str) -> Result<TransferId, SynkError> {
    TransferId::from_base64(id.trim())
        .map_err(|_| SynkError::new(C::UnknownTransfer, "unknown transfer"))
}

fn parse_album(id: &str) -> Result<AlbumId, SynkError> {
    AlbumId::from_base64(id.trim()).map_err(|_| SynkError::new(C::UnknownAlbum, "unknown album"))
}

fn contact_view(c: &ContactInfo) -> ContactView {
    ContactView {
        username: c.username.to_string(),
        online: c.online,
        is_mine: c.mine,
        status: match c.status {
            ContactStatus::Connected => ContactStatusKind::Connected,
            ContactStatus::KeyChanged { .. } => ContactStatusKind::KeyChanged,
            ContactStatus::Removed => ContactStatusKind::Removed,
        },
        since: c.since.saturating_mul(1000),
    }
}

/// Starts (or re-attaches to) the engine for `cfg.data_dir`. Returns the app and
/// whether it was already running.
pub(crate) async fn init(cfg: SynkConfig, mode: KeyMode) -> Result<(Arc<App>, bool), SynkError> {
    if cfg.server_url.trim().is_empty() || cfg.data_dir.trim().is_empty() {
        return Err(SynkError::new(
            C::InvalidArgument,
            "server_url and data_dir are required",
        ));
    }
    if cfg.save_dir.trim().is_empty() {
        return Err(SynkError::new(C::InvalidArgument, "save_dir is required"));
    }
    check_urls(&cfg)?;
    if matches!(mode, KeyMode::Software) && !SOFTWARE_KEYS_AVAILABLE {
        return Err(SynkError::new(
            C::InsecureKeysDisabled,
            "software keys are not available in this build",
        ));
    }
    let _serial = INIT_LOCK.lock().await;
    let data = PathBuf::from(&cfg.data_dir);
    std::fs::create_dir_all(&data).map_err(storage)?;
    let key = data.canonicalize().map_err(storage)?;
    let existing = lock(&REGISTRY).get(&key).cloned();
    if let Some(app) = existing {
        let same_mode = matches!(
            (&mode, &app.backend),
            (KeyMode::Software, Backend::Software { .. })
                | (KeyMode::Platform(_), Backend::Platform { .. })
        );
        if app.cfg != cfg || !same_mode {
            return Err(SynkError::new(
                C::ConfigMismatch,
                "an engine with another configuration runs for this data directory; shut it down first",
            ));
        }
        if let (KeyMode::Platform(keys), Backend::Platform { slot, .. }) = (mode, &app.backend) {
            slot.replace(Some(keys));
        }
        tracing::info!("re-attached to the running engine");
        return Ok((app, true));
    }
    let app = App::start(cfg, mode, &key).await?;
    lock(&REGISTRY).insert(key, app.clone());
    Ok((app, false))
}

impl App {
    async fn start(cfg: SynkConfig, mode: KeyMode, data: &Path) -> Result<Arc<App>, SynkError> {
        let software = matches!(mode, KeyMode::Software);
        let paths = Paths {
            keys: data.join(if software { "keys" } else { "keys-wrapped" }),
            link: data.join("link"),
            state: data.join("state"),
            history: data.join("history"),
            albums: data.join("albums"),
            save: PathBuf::from(&cfg.save_dir),
        };
        std::fs::create_dir_all(&paths.save).map_err(storage)?;
        let store = HistoryStore::open(&paths.history).map_err(storage)?;
        let records = store.load().map_err(storage)?;
        let backend = match mode {
            KeyMode::Software => Backend::Software {
                secrets: Arc::new(
                    FileSecretStore::open(&paths.keys).map_err(|e| errors::key_store(&e))?,
                ),
            },
            KeyMode::Platform(keys) => {
                let slot = Arc::new(CallbackSlot::new(keys));
                let secrets = Arc::new(WrappedSecretStore::open(&paths.keys, slot.clone()).await?);
                Backend::Platform { slot, secrets }
            }
        };
        let mut model = Model::new(identity_status(None, false, None));
        model.load_history(records);
        let prompt = cfg
            .metered_prompt_bytes
            .and_then(|b| u64::try_from(b).ok())
            .unwrap_or(DEFAULT_PROMPT_BYTES);
        let (inputs, rx) = mpsc::unbounded_channel();
        let reports_dir = data.join("reports");
        let app = Arc::new_cyclic(|me| App {
            me: me.clone(),
            reports: reports::open(&reports_dir, me.clone()),
            policy: Arc::new(AppAcceptPolicy::new(prompt)),
            history: HistoryWriter::new(store),
            albums: RwLock::new(None),
            cfg,
            paths,
            backend,
            lifecycle: tokio::sync::Mutex::new(()),
            link: RwLock::new(None),
            engine: tokio::sync::RwLock::new(None),
            model: Mutex::new(model),
            inputs,
            kick: Notify::new(),
            sink: Mutex::new(None),
            invalidated: AtomicBool::new(false),
            retrying: AtomicBool::new(false),
            stop: watch::channel(false).0,
            push_token: Mutex::new(None),
            guest: Mutex::new(None),
        });
        tokio::spawn(pump(app.clone(), rx));
        tokio::spawn(app.reports.clone().run(app.stop.subscribe()));
        let opened = {
            let _l = app.lifecycle.lock().await;
            app.open_identity(false).await
        };
        if let Err(e) = opened {
            let _ = app.stop.send(true);
            return Err(e);
        }
        Ok(app)
    }

    fn check(&self) -> Result<(), SynkError> {
        if *self.stop.borrow() {
            Err(SynkError::new(C::ShutDown, "the engine has shut down"))
        } else {
            Ok(())
        }
    }

    fn model(&self) -> MutexGuard<'_, Model> {
        lock(&self.model)
    }

    fn link(&self) -> Option<ServerLink> {
        read(&self.link)
    }

    fn need_link(&self) -> Result<ServerLink, SynkError> {
        self.check()?;
        self.link()
            .filter(|l| l.keys().is_registered())
            .ok_or_else(|| SynkError::new(C::NotRegistered, "this device is not registered"))
    }

    fn changed(&self) {
        self.kick.notify_one();
    }

    // ---- identity and lifecycle (callers hold `lifecycle`) ----

    /// Opens the key store (asking the platform for the device key; `create` makes
    /// one), the link, and, when registered, the engine.
    async fn open_identity(&self, create: bool) -> Result<(), SynkError> {
        match self.open_keystore(create).await {
            Ok(Some(ks)) => {
                self.open_link(ks)?;
                if self.is_registered() && self.account_allows_engine() {
                    let _ = self.start_engine().await;
                }
                Ok(())
            }
            Ok(None) => {
                self.refresh_identity();
                Ok(())
            }
            Err(e) if e.code == C::KeyInvalidated => {
                self.reset_identity(true).await;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    async fn open_keystore(&self, create: bool) -> Result<Option<KeyStore>, SynkError> {
        let secrets = self.backend.secrets();
        match &self.backend {
            Backend::Software { secrets: files } => {
                let signer = SoftwareDeviceSigner::load_or_create(files.as_ref())
                    .map_err(|e| errors::key_store(&e))?;
                KeyStore::open(secrets, Arc::new(signer))
                    .map(Some)
                    .map_err(|e| errors::key_store(&e))
            }
            Backend::Platform { slot, .. } => match slot.device_key(create).await? {
                None => Ok(None),
                Some(key) => {
                    let signer = Arc::new(DartSigner::new(slot.clone(), key));
                    KeyStore::open(secrets, signer)
                        .map(Some)
                        .map_err(|e| errors::key_store(&e))
                }
            },
        }
    }

    fn open_link(&self, ks: KeyStore) -> Result<ServerLink, SynkError> {
        let mut lc = LinkConfig::new(self.cfg.server_url.trim(), &self.paths.link);
        lc.relay_url = self
            .cfg
            .relay_url
            .clone()
            .filter(|r| !r.trim().is_empty())
            .or_else(|| default_relay(self.cfg.server_url.trim()));
        if self.cfg.use_system_tls_roots {
            lc.tls_roots = TlsRoots::System;
        }
        let (link, mut events) = ServerLink::open(lc, ks).map_err(|e| link_err(&e))?;
        let inputs = self.inputs.clone();
        tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                if inputs.send(Input::Link(ev)).is_err() {
                    break;
                }
            }
        });
        write(&self.link, Some(link.clone()));
        // Pinned contacts are known before the server answers.
        self.refresh_contacts_model();
        self.refresh_identity();
        link.start();
        Ok(link)
    }

    fn is_registered(&self) -> bool {
        self.link().is_some_and(|l| l.keys().is_registered())
    }

    /// The engine runs only for an approved account (PROTOCOL §8.2 "Account
    /// approval"), or one whose status is not known yet (an installation from before
    /// approval existed: the server refuses it anyway if it is not approved).
    fn account_allows_engine(&self) -> bool {
        self.link()
            .is_none_or(|l| matches!(l.account_status(), None | Some(AccountStatus::Approved)))
    }

    /// The account status changed: start the engine once approved, stop it when the
    /// account is no longer approved.
    async fn apply_account_status(&self) {
        let _l = self.lifecycle.lock().await;
        if self.check().is_err() || !self.is_registered() {
            return;
        }
        let running = self.engine.read().await.is_some();
        match (self.account_allows_engine(), running) {
            (true, false) => {
                let _ = self.start_engine().await;
            }
            (false, true) => self.stop_engine().await,
            _ => {}
        }
    }

    fn refresh_identity(&self) {
        let link = self.link();
        let username = link
            .as_ref()
            .and_then(|l| l.keys().username())
            .map(|u| u.to_string());
        let pending = link
            .as_ref()
            .and_then(|l| l.pending_recovery())
            .filter(|_| username.is_none())
            .map(|r| PendingRecoveryView {
                username: r.username.to_string(),
                expires_at: r.expires_at,
            });
        let account = link.and_then(|l| l.account_status());
        let mut status =
            identity_status(username, self.invalidated.load(Ordering::SeqCst), account);
        if status.kind == IdentityKind::Unregistered {
            status.pending_recovery = pending;
        }
        self.model().set_identity(status);
        self.changed();
    }

    /// Copies the album layer's state into the UI model.
    fn refresh_albums(&self) {
        let list = read(&self.albums).map(|s| s.list()).unwrap_or_default();
        self.model().set_albums(list);
        self.changed();
    }

    fn refresh_contacts_model(&self) {
        if let Some(link) = self.link() {
            let view = link.contacts();
            let persist = self.model().set_contacts(&view);
            self.history.put(persist);
            self.changed();
        }
    }

    /// Starts the transfer engine for the registered identity. On failure the error is
    /// shown in the link status and the start is retried in the background.
    async fn start_engine(&self) -> Result<(), SynkError> {
        let r = self.try_start_engine().await;
        if let Err(e) = &r {
            tracing::warn!(error = %e.message, "the engine could not start; retrying");
            self.model().set_engine(false, Some(e.clone()));
            self.changed();
            self.schedule_engine_retry();
        }
        r
    }

    async fn try_start_engine(&self) -> Result<(), SynkError> {
        if self.engine.read().await.is_some() {
            return Ok(());
        }
        let link = self.need_link()?;
        let mut ec = link
            .engine_config(self.paths.save.clone())
            .map_err(|e| link_err(&e))?;
        ec.store = Arc::new(FileStore::open(&self.paths.state).map_err(storage)?);
        ec.accept_policy = self.policy.clone();
        let albums = AlbumService::open(
            &self.paths.albums,
            Arc::new(LinkPeers { link: link.clone() }),
        )
        .map_err(storage)?;
        let notify = self.inputs.clone();
        albums.on_change(move |_: Vec<AlbumChange>| {
            let _ = notify.send(Input::Albums);
        });
        ec.albums = Some(albums.clone());
        write(&self.albums, Some(albums));
        self.refresh_albums();
        let (engine, mut rx) = Engine::start(ec).await.map_err(|e| errors::engine(&e))?;
        // Stored transfers are announced synchronously by `start`.
        let mut restored = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            restored.push(ev);
        }
        let persist = self
            .model()
            .engine_started(restored, Instant::now(), now_ms());
        self.history.put(persist);
        self.queue_reports();
        link.attach(engine.control());
        link.start();
        let inputs = self.inputs.clone();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if inputs.send(Input::Transfer(ev)).is_err() {
                    break;
                }
            }
        });
        *self.engine.write().await = Some(engine);
        self.model().set_engine(true, None);
        self.changed();
        Ok(())
    }

    fn schedule_engine_retry(&self) {
        if self.retrying.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(app) = self.arc() else {
            self.retrying.store(false, Ordering::SeqCst);
            return;
        };
        tokio::spawn(async move {
            let mut delay = Duration::from_secs(2);
            loop {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(60));
                let _l = app.lifecycle.lock().await;
                if app.check().is_err()
                    || !app.is_registered()
                    || !app.account_allows_engine()
                    || app.engine.read().await.is_some()
                {
                    break;
                }
                if app.try_start_engine().await.is_ok() {
                    break;
                }
            }
            app.retrying.store(false, Ordering::SeqCst);
        });
    }

    /// An owned handle for a background task.
    fn arc(&self) -> Option<Arc<App>> {
        self.me.upgrade()
    }

    async fn stop_engine(&self) {
        self.guest_stop().await;
        let engine = self.engine.write().await.take();
        if let Some(engine) = engine {
            engine.shutdown().await;
        }
        let mut m = self.model();
        m.engine_stopped();
        m.set_engine(false, None);
        drop(m);
        self.changed();
    }

    /// Forgets the identity: engine and link stopped, key items and contact pins
    /// deleted (PROTOCOL §3.3: the transport and hold keys go with the device key).
    /// History and the transfer store stay.
    async fn reset_identity(&self, invalidated: bool) {
        self.stop_engine().await;
        if let Some(link) = write(&self.link, None) {
            link.shutdown().await;
        }
        if let Err(e) = KeyStore::wipe(self.backend.secrets().as_ref()) {
            tracing::warn!(error = %e, "could not delete every key item");
        }
        let _ = std::fs::remove_file(self.paths.link.join("contacts.cbor"));
        let _ = std::fs::remove_file(self.paths.link.join(synk_core::link::ACCOUNT_FILE));
        // Albums belong to the account: another username starts with none.
        write(&self.albums, None);
        let _ = std::fs::remove_file(self.paths.albums.join("albums.cbor"));
        self.model().set_albums(Vec::new());
        self.invalidated.store(invalidated, Ordering::SeqCst);
        {
            let mut m = self.model();
            m.link_reset();
            let persist = m.set_contacts(&Default::default());
            self.history.put(persist);
            if invalidated {
                m.notice(Notice::IdentityInvalidated);
            }
        }
        self.refresh_identity();
        // Software keys: a fresh device key at once, ready to register.
        if self.backend.is_software() && !invalidated {
            match self.open_keystore(false).await {
                Ok(Some(ks)) => {
                    let _ = self.open_link(ks);
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e.message, "could not create new keys"),
            }
        }
    }

    async fn restart_engine(&self) {
        let _l = self.lifecycle.lock().await;
        if self.check().is_err() {
            return;
        }
        self.stop_engine().await;
        let _ = self.start_engine().await;
    }

    // ---- guest receive (SPEC §4) ----

    /// Starts a guest-receive link on the local network, or returns the one running.
    /// `NoLocalNetwork` when there is no Wi-Fi or Ethernet address to use.
    pub(crate) async fn guest_start(&self) -> Result<GuestLinkView, SynkError> {
        self.check()?;
        let owner = self
            .model()
            .identity()
            .username
            .clone()
            .ok_or_else(|| SynkError::new(C::NotRegistered, "this device is not registered"))?;
        if let Some(r) = self.guest_running() {
            return Ok(guest_link_view(&r));
        }
        let candidates = tokio::task::spawn_blocking(guest::local_candidates)
            .await
            .map_err(|_| SynkError::new(C::Internal, "could not list the network"))?;
        let iface = guest::choose(&candidates)
            .ok_or_else(|| SynkError::new(C::NoLocalNetwork, "no local network"))?;
        let events = {
            let guard = self.engine.read().await;
            guard
                .as_ref()
                .ok_or_else(|| SynkError::new(C::EngineNotRunning, "the engine is not running"))?
                .event_sender()
        };
        let cfg = synk_core::guest::GuestConfig::new(owner, iface, self.paths.save.clone());
        let (receiver, mut notices) = synk_core::guest::GuestReceiver::start(cfg, events)
            .await
            .map_err(|e| guest_err(&e))?;
        let receiver = Arc::new(receiver);
        *lock(&self.guest) = Some(receiver.clone());
        let weak = self.me.clone();
        tokio::spawn(async move {
            while let Some(n) = notices.recv().await {
                let Some(app) = weak.upgrade() else { return };
                let notice = match n {
                    synk_core::guest::GuestNotice::Waiting(o) => {
                        Notice::GuestWaiting(guest::offer_view(&o))
                    }
                    synk_core::guest::GuestNotice::Gone { batch, .. } => {
                        Notice::GuestGone(batch.to_base64())
                    }
                };
                app.model().notice(notice);
                app.changed();
            }
        });
        let weak = self.me.clone();
        let watched = receiver.clone();
        tokio::spawn(async move {
            // The link ends with the window, with Stop, or when the address it was made
            // on is gone (Wi-Fi lost, VPN took over): checked every few seconds.
            let bound = watched.addr().ip();
            let mut tick = tokio::time::interval(GUEST_NETWORK_CHECK);
            loop {
                tokio::select! {
                    () = watched.closed() => break,
                    _ = tick.tick() => {
                        let still = tokio::task::spawn_blocking(move || {
                            match bound {
                                std::net::IpAddr::V4(ip) => {
                                    guest::still_usable(&guest::local_candidates(), ip)
                                }
                                std::net::IpAddr::V6(_) => false,
                            }
                        })
                        .await
                        .unwrap_or(true);
                        if !still {
                            watched.stop().await;
                        }
                    }
                }
            }
            if let Some(app) = weak.upgrade() {
                {
                    let mut slot = lock(&app.guest);
                    if slot.as_ref().is_some_and(|r| Arc::ptr_eq(r, &watched)) {
                        *slot = None;
                    }
                }
                app.model().notice(Notice::GuestEnded);
                app.changed();
            }
        });
        Ok(guest_link_view(&receiver))
    }

    fn guest_running(&self) -> Option<Arc<synk_core::guest::GuestReceiver>> {
        lock(&self.guest).clone().filter(|r| !r.is_closed())
    }

    /// The link now and the batches waiting for an answer.
    pub(crate) async fn guest_status(&self) -> Result<GuestStatusView, SynkError> {
        self.check()?;
        let Some(r) = self.guest_running() else {
            return Ok(GuestStatusView {
                link: None,
                waiting: Vec::new(),
            });
        };
        Ok(GuestStatusView {
            link: Some(guest_link_view(&r)),
            waiting: r.waiting().await.iter().map(guest::offer_view).collect(),
        })
    }

    fn guest_batch(id: &str) -> Result<synk_proto::guest::GuestBatchId, SynkError> {
        synk_proto::guest::GuestBatchId::from_base64(id.trim())
            .map_err(|_| SynkError::new(C::UnknownTransfer, "unknown batch"))
    }

    pub(crate) async fn guest_allow(&self, batch: String) -> Result<(), SynkError> {
        let batch = Self::guest_batch(&batch)?;
        let r = self
            .guest_running()
            .ok_or_else(|| SynkError::new(C::NotAllowed, "the link has ended"))?;
        r.allow(batch).await.map_err(|e| guest_err(&e))
    }

    pub(crate) async fn guest_decline(&self, batch: String) -> Result<(), SynkError> {
        let batch = Self::guest_batch(&batch)?;
        let r = self
            .guest_running()
            .ok_or_else(|| SynkError::new(C::NotAllowed, "the link has ended"))?;
        r.decline(batch).await.map_err(|e| guest_err(&e))
    }

    /// Ends the link at once (no-op when there is none).
    pub(crate) async fn guest_stop(&self) {
        let r = lock(&self.guest).take();
        if let Some(r) = r {
            r.stop().await;
        }
    }

    // ---- event pump ----

    fn handle(self: &Arc<Self>, input: Input) {
        match input {
            Input::Transfer(ev) => {
                let persist = self.model().apply(ev, Instant::now(), now_ms());
                self.history.put(persist);
                self.queue_reports();
            }
            Input::Albums => self.refresh_albums(),
            Input::Link(ev) => match ev {
                LinkEvent::State(s) => {
                    if s == LinkState::Online {
                        self.reports.retry_now();
                    }
                    self.model().set_link_state(s);
                    self.refresh_identity();
                }
                LinkEvent::Relay(r) => self.model().set_relay(&r),
                LinkEvent::ContactsChanged => self.refresh_contacts_model(),
                LinkEvent::ContactOnline { username, .. } => {
                    self.refresh_contacts_model();
                    self.model()
                        .notice(Notice::ContactOnline(username.to_string()));
                }
                LinkEvent::ContactOffline { username, .. } => {
                    self.refresh_contacts_model();
                    self.model()
                        .notice(Notice::ContactOffline(username.to_string()));
                }
                LinkEvent::KeyChanged { username, .. } => {
                    self.refresh_contacts_model();
                    self.model()
                        .notice(Notice::KeyChanged(username.to_string()));
                }
                LinkEvent::RecoveryChanged => self.refresh_identity(),
                LinkEvent::AccountStatus(_) => {
                    self.refresh_identity();
                    let app = self.clone();
                    tokio::spawn(async move { app.apply_account_status().await });
                }
                LinkEvent::KeysRotated { .. } => {
                    // The endpoint's identity is the transport key: restart.
                    let app = self.clone();
                    tokio::spawn(async move { app.restart_engine().await });
                }
            },
        }
    }

    /// Hands the reports of files that just finished to the outbox (never waits).
    fn queue_reports(&self) {
        let reports = self.model().take_reports();
        self.reports.enqueue(reports);
    }

    /// Sends what may leave now; returns when the next held-back event may.
    fn flush(&self) -> Option<Instant> {
        let mut sink = lock(&self.sink);
        let Some(s) = sink.as_ref() else {
            self.model().discard_events();
            return None;
        };
        let (events, next) = self.model().take_events(Instant::now());
        for ev in events {
            if s.add(ev).is_err() {
                // The isolate is gone; a new one re-attaches and takes a snapshot.
                *sink = None;
                self.model().discard_events();
                return None;
            }
        }
        next
    }

    // ---- bridge operations ----

    pub(crate) fn info(&self, reattached: bool) -> EngineInfo {
        EngineInfo {
            reattached,
            insecure_software_keys: self.backend.is_software(),
            engine_version: synk_core::engine_version(),
            app_version: self.cfg.app_version.clone(),
        }
    }

    pub(crate) fn attach_events(&self, sink: StreamSink<AppEvent>) -> Result<(), SynkError> {
        self.check()?;
        *lock(&self.sink) = Some(sink);
        self.model().discard_events();
        self.changed();
        Ok(())
    }

    pub(crate) fn snapshot(&self) -> Result<AppSnapshot, SynkError> {
        self.check()?;
        Ok(self.model().snapshot())
    }

    pub(crate) fn identity(&self) -> Result<IdentityStatus, SynkError> {
        self.check()?;
        Ok(self.model().identity().clone())
    }

    pub(crate) async fn register(
        &self,
        username: String,
        device: DeviceDescriptor,
    ) -> Result<IdentityStatus, SynkError> {
        self.check()?;
        synk_proto::username::Username::parse(&username)
            .map_err(|e| SynkError::new(C::InvalidUsername, e.to_string()))?;
        let _l = self.lifecycle.lock().await;
        let link = self.link_for_registration().await?;
        match link.register(&username, &device.into()).await {
            Ok(_) => {}
            Err(LinkError::Signer(SignError::KeyInvalidated)) => {
                self.reset_identity(true).await;
                return Err(SynkError::new(
                    C::KeyInvalidated,
                    "the device key is permanently invalidated; register again",
                ));
            }
            Err(e) => return Err(link_err(&e)),
        }
        self.registered(&link).await;
        Ok(self.model().identity().clone())
    }

    /// The link of an unregistered device, creating the device key (one native prompt
    /// on platform keys) and opening the link when there is none yet.
    async fn link_for_registration(&self) -> Result<ServerLink, SynkError> {
        Ok(match self.link() {
            Some(l) => l,
            None => {
                let ks = match self.open_keystore(true).await {
                    Ok(Some(ks)) => ks,
                    Ok(None) => {
                        return Err(SynkError::new(
                            C::KeyStore,
                            "the device key could not be created",
                        ));
                    }
                    Err(e) => {
                        if e.code == C::KeyInvalidated {
                            self.reset_identity(true).await;
                        }
                        return Err(e);
                    }
                };
                self.invalidated.store(false, Ordering::SeqCst);
                self.open_link(ks)?
            }
        })
    }

    /// After a registration or an approved recovery: the account is active.
    async fn registered(&self, link: &ServerLink) {
        self.invalidated.store(false, Ordering::SeqCst);
        self.refresh_identity();
        // A push token set before registering goes to the server now (task 18); a
        // pending account cannot store one yet (sent again at the next start).
        self.send_push_token(link).await;
        // Registered even if the engine cannot start yet (it retries); a pending
        // account starts it once approved.
        if self.account_allows_engine() {
            let _ = self.start_engine().await;
        }
    }

    /// Asks the administrator to give the taken `username` to this device (new device
    /// key, native unlock like a registration). The request is kept on disk and shows
    /// as `IdentityStatus::pending_recovery`.
    pub(crate) async fn recover_username(
        &self,
        username: String,
        device: DeviceDescriptor,
    ) -> Result<IdentityStatus, SynkError> {
        self.check()?;
        synk_proto::username::Username::parse(&username)
            .map_err(|e| SynkError::new(C::InvalidUsername, e.to_string()))?;
        let _l = self.lifecycle.lock().await;
        let link = self.link_for_registration().await?;
        match link.recover_start(&username, &device.into()).await {
            Ok(_) => {}
            Err(LinkError::Signer(SignError::KeyInvalidated)) => {
                self.reset_identity(true).await;
                return Err(SynkError::new(
                    C::KeyInvalidated,
                    "the device key is permanently invalidated; try again",
                ));
            }
            Err(e) => return Err(link_err(&e)),
        }
        self.refresh_identity();
        Ok(self.model().identity().clone())
    }

    /// Polls the open recovery request; an approval completes the registration.
    pub(crate) async fn recovery_status(&self) -> Result<RecoveryProgress, SynkError> {
        self.check()?;
        let _l = self.lifecycle.lock().await;
        let (link, name) = self.recovering()?;
        let outcome = link.recover_status().await.map_err(|e| link_err(&e))?;
        self.recovery_ended(&link, name, outcome).await
    }

    /// Withdraws the open recovery request (completes it if it was approved already).
    pub(crate) async fn cancel_recovery(&self) -> Result<RecoveryProgress, SynkError> {
        self.check()?;
        let _l = self.lifecycle.lock().await;
        let (link, name) = self.recovering()?;
        let outcome = link.recover_cancel().await.map_err(|e| link_err(&e))?;
        self.recovery_ended(&link, name, outcome).await
    }

    fn recovering(&self) -> Result<(ServerLink, String), SynkError> {
        let link = self
            .link()
            .ok_or_else(|| SynkError::new(C::NoRecovery, "there is no open recovery request"))?;
        let name = link
            .pending_recovery()
            .ok_or_else(|| SynkError::new(C::NoRecovery, "there is no open recovery request"))?
            .username
            .to_string();
        Ok((link, name))
    }

    async fn recovery_ended(
        &self,
        link: &ServerLink,
        username: String,
        outcome: RecoveryOutcome,
    ) -> Result<RecoveryProgress, SynkError> {
        let state = match outcome {
            RecoveryOutcome::Pending => RecoveryState::Pending,
            RecoveryOutcome::Approved(_) => {
                self.registered(link).await;
                RecoveryState::Approved
            }
            RecoveryOutcome::Rejected => RecoveryState::Rejected,
            RecoveryOutcome::Closed => RecoveryState::Closed,
        };
        self.refresh_identity();
        Ok(RecoveryProgress { state, username })
    }

    /// Reads the account status from the server now ("Check again").
    pub(crate) async fn check_account_status(&self) -> Result<IdentityStatus, SynkError> {
        let link = self.need_link()?;
        link.refresh_account_status()
            .await
            .map_err(|e| link_err(&e))?;
        self.refresh_identity();
        Ok(self.model().identity().clone())
    }

    /// Sends the stored push token, if any (best effort; logged without the token).
    async fn send_push_token(&self, link: &ServerLink) {
        let token = lock(&self.push_token).clone();
        if let Some((platform, token)) = token
            && let Err(e) = link.set_push_token(platform, &token).await
        {
            tracing::warn!(error = %e, "push token not registered");
        }
    }

    /// Task 18: the platform's push token. Stored, and registered with the server now
    /// if this device is registered (otherwise right after it registers). The app calls
    /// this at every start and whenever the platform rotates the token.
    pub(crate) async fn set_push_token(
        &self,
        platform: String,
        token: String,
    ) -> Result<(), SynkError> {
        self.check()?;
        let platform = match platform.as_str() {
            "android_fcm" => PushPlatform::AndroidFcm,
            _ => {
                return Err(SynkError::new(C::InvalidArgument, "unknown push platform"));
            }
        };
        if token.is_empty() || token.len() > 4096 || !token.chars().all(|c| c.is_ascii_graphic()) {
            return Err(SynkError::new(C::InvalidArgument, "not a push token"));
        }
        *lock(&self.push_token) = Some((platform, token.clone()));
        let Some(link) = self.link().filter(|l| l.keys().is_registered()) else {
            return Ok(());
        };
        link.set_push_token(platform, &token)
            .await
            .map_err(|e| link_err(&e))
    }

    /// Task 18: forget the push token here and on the server (push turned off, or the
    /// platform deleted the token).
    pub(crate) async fn clear_push_token(&self) -> Result<(), SynkError> {
        self.check()?;
        *lock(&self.push_token) = None;
        let Some(link) = self.link().filter(|l| l.keys().is_registered()) else {
            return Ok(());
        };
        link.clear_push_token().await.map_err(|e| link_err(&e))
    }

    pub(crate) async fn login(&self) -> Result<(), SynkError> {
        let link = self.need_link()?;
        link.login().await.map_err(|e| link_err(&e))?;
        self.refresh_identity();
        Ok(())
    }

    pub(crate) async fn wipe_identity(&self) -> Result<IdentityStatus, SynkError> {
        self.check()?;
        let _l = self.lifecycle.lock().await;
        // The old device must not be woken for this phone any more (best effort, short:
        // the server also drops the token when the new identity registers it).
        let had_token = lock(&self.push_token).is_some();
        if had_token && let Some(link) = self.link().filter(|l| l.keys().is_registered()) {
            let _ = tokio::time::timeout(Duration::from_secs(5), link.clear_push_token()).await;
        }
        self.reset_identity(false).await;
        Ok(self.model().identity().clone())
    }

    pub(crate) fn contacts(&self) -> Result<ContactList, SynkError> {
        self.check()?;
        Ok(self.model().contacts().clone())
    }

    pub(crate) async fn refresh_contacts(&self) -> Result<ContactList, SynkError> {
        let link = self.need_link()?;
        link.refresh_contacts().await.map_err(|e| link_err(&e))?;
        self.refresh_contacts_model();
        Ok(self.model().contacts().clone())
    }

    pub(crate) async fn add_contact(
        &self,
        username: String,
    ) -> Result<AddContactResult, SynkError> {
        let link = self.need_link()?;
        let out = link
            .add_contact(&username)
            .await
            .map_err(|e| link_err(&e))?;
        self.refresh_contacts_model();
        Ok(match out {
            AddOutcome::Connected(info) => AddContactResult {
                connected: true,
                contact: Some(contact_view(&info)),
            },
            AddOutcome::Waiting => AddContactResult {
                connected: false,
                contact: None,
            },
        })
    }

    pub(crate) async fn remove_contact(&self, username: String) -> Result<(), SynkError> {
        let link = self.need_link()?;
        link.remove_contact(&username)
            .await
            .map_err(|e| link_err(&e))?;
        self.refresh_contacts_model();
        Ok(())
    }

    pub(crate) async fn set_my_device(
        &self,
        username: String,
        mine: bool,
    ) -> Result<(), SynkError> {
        let link = self.need_link()?;
        link.set_mine(&username, mine)
            .await
            .map_err(|e| link_err(&e))?;
        self.refresh_contacts_model();
        Ok(())
    }

    pub(crate) async fn create_invite(&self) -> Result<InviteView, SynkError> {
        let link = self.need_link()?;
        let r = link.create_invite().await.map_err(|e| link_err(&e))?;
        let token = r.token.to_base64();
        let domain = self
            .cfg
            .public_domain
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty());
        Ok(InviteView {
            id: r.invite_id.to_base64(),
            link: domain.map(|d| format!("https://{d}/i/{token}")).or(r.link),
            app_link: format!("synk://i/{token}"),
            expires_at: r.expires_at.saturating_mul(1000),
        })
    }

    pub(crate) async fn invites(&self) -> Result<Vec<InviteSummaryView>, SynkError> {
        let link = self.need_link()?;
        let list = link.invites().await.map_err(|e| link_err(&e))?;
        Ok(list
            .into_iter()
            .map(|i| InviteSummaryView {
                id: i.invite_id.to_base64(),
                created_at: i.created_at.saturating_mul(1000),
                expires_at: i.expires_at.saturating_mul(1000),
            })
            .collect())
    }

    pub(crate) async fn cancel_invite(&self, id: String) -> Result<(), SynkError> {
        let link = self.need_link()?;
        let id = InviteId::from_base64(id.trim())
            .map_err(|_| SynkError::new(C::InvalidArgument, "not an invite id"))?;
        link.cancel_invite(&id)
            .await
            .map_err(|e| errors::link(&e, Ctx::Invite))
    }

    pub(crate) async fn preview_invite(
        &self,
        text: String,
    ) -> Result<InvitePreviewView, SynkError> {
        let link = self.need_link()?;
        let token = parse_invite(&text).map_err(|e| link_err(&e))?;
        let p = link
            .preview_invite(&token)
            .await
            .map_err(|e| errors::link(&e, Ctx::Invite))?;
        let already = link
            .contact(p.username.as_str())
            .is_some_and(|c| c.status == ContactStatus::Connected && c.device_key == p.device_key);
        Ok(InvitePreviewView {
            username: p.username.to_string(),
            already_connected: already,
        })
    }

    pub(crate) async fn accept_invite(&self, text: String) -> Result<ContactView, SynkError> {
        let link = self.need_link()?;
        let token = parse_invite(&text).map_err(|e| link_err(&e))?;
        let c = link
            .accept_invite(&token)
            .await
            .map_err(|e| errors::link(&e, Ctx::Invite))?;
        self.refresh_contacts_model();
        Ok(contact_view(&c))
    }

    pub(crate) async fn send(
        &self,
        peer: String,
        paths: Vec<String>,
        names: Vec<Option<String>>,
        note: Option<String>,
        album_id: Option<String>,
    ) -> Result<String, SynkError> {
        let link = self.need_link()?;
        let device = match link.device_of(&peer) {
            Ok(d) => d,
            Err(LinkError::NotAContact(_)) => {
                // Maybe connected a moment ago: ask the server once.
                let _ = link.refresh_contacts().await;
                link.device_of(&peer).map_err(|e| link_err(&e))?
            }
            Err(e) => return Err(link_err(&e)),
        };
        // Into an album: both people must be members; the same send also goes to every
        // other member that is a contact here, as a separate transfer (an album-only
        // copy). Checked before anything is sent.
        let album = album_id
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(parse_album)
            .transpose()?;
        let fan_out = match album {
            Some(a) => {
                let svc = read(&self.albums)
                    .ok_or_else(|| SynkError::new(C::EngineNotRunning, "albums are not ready"))?;
                let user = Username::parse(&peer)
                    .map_err(|e| SynkError::new(C::InvalidArgument, e.to_string()))?;
                svc.plan_send(&a, &user).map_err(errors::album)?
            }
            None => Vec::new(),
        };
        let paths: Vec<PathBuf> = paths
            .iter()
            .map(|p| std::path::absolute(p).unwrap_or_else(|_| PathBuf::from(p)))
            .collect();
        let note = note.filter(|n| !n.trim().is_empty());
        let guard = self.engine.read().await;
        let engine = guard
            .as_ref()
            .ok_or_else(|| SynkError::new(C::EngineNotRunning, "the engine is not running"))?;
        let files: Vec<(PathBuf, Option<String>)> = paths
            .iter()
            .cloned()
            .zip(names.into_iter().chain(std::iter::repeat(None)))
            .collect();
        let id = engine
            .send_album(device, files.clone(), note.clone(), album)
            .await
            .map_err(|e| errors::engine(&e))?;
        let mut copies = Vec::new();
        for (_, other) in fan_out {
            match engine
                .send_album(other, files.clone(), note.clone(), album)
                .await
            {
                Ok(copy) => copies.push(copy),
                // The first send is made; a copy that cannot start is not worth failing it.
                Err(e) => tracing::warn!(error = %e, "an album copy could not be sent"),
            }
        }
        drop(guard);
        let mut persist = self.model().set_sources(id, paths.clone());
        for copy in copies {
            let mut m = self.model();
            persist.extend(m.set_sources(copy, paths.clone()));
            persist.extend(m.mark_album_only(copy));
        }
        self.history.put(persist);
        self.changed();
        Ok(id_text(&id))
    }

    // ---- albums (SPEC §7 "Albums") ----

    fn album_service(&self) -> Result<Arc<AlbumService>, SynkError> {
        self.check()?;
        read(&self.albums)
            .ok_or_else(|| SynkError::new(C::EngineNotRunning, "albums are not ready"))
    }

    /// Tells members about a change (best effort; offline ones catch up on connect).
    async fn send_album_messages(&self, out: Vec<(DeviceKey, synk_core::albums::AlbumMessage)>) {
        if let Some(engine) = self.engine.read().await.as_ref() {
            engine.send_album_messages(out);
        }
    }

    fn album_view(&self, id: &AlbumId) -> Result<AlbumView, SynkError> {
        self.refresh_albums();
        self.model()
            .album_view(id)
            .ok_or_else(|| SynkError::new(C::UnknownAlbum, "unknown album"))
    }

    fn usernames(names: &[String]) -> Result<Vec<Username>, SynkError> {
        names
            .iter()
            .map(|n| {
                Username::parse(n.trim())
                    .map_err(|e| SynkError::new(C::InvalidArgument, e.to_string()))
            })
            .collect()
    }

    pub(crate) async fn create_album(
        &self,
        name: String,
        members: Vec<String>,
    ) -> Result<AlbumView, SynkError> {
        let svc = self.album_service()?;
        let members = Self::usernames(&members)?;
        let (album, out) = svc.create(&name, &members).map_err(errors::album)?;
        self.send_album_messages(out).await;
        self.album_view(&album.id)
    }

    pub(crate) async fn rename_album(
        &self,
        id: String,
        name: String,
    ) -> Result<AlbumView, SynkError> {
        let svc = self.album_service()?;
        let id = parse_album(&id)?;
        let (album, out) = svc.rename(&id, &name).map_err(errors::album)?;
        self.send_album_messages(out).await;
        self.album_view(&album.id)
    }

    pub(crate) async fn set_album_members(
        &self,
        id: String,
        members: Vec<String>,
    ) -> Result<AlbumView, SynkError> {
        let svc = self.album_service()?;
        let id = parse_album(&id)?;
        let members = Self::usernames(&members)?;
        let (album, out) = svc.set_members(&id, &members).map_err(errors::album)?;
        self.send_album_messages(out).await;
        self.album_view(&album.id)
    }

    pub(crate) async fn leave_album(&self, id: String) -> Result<(), SynkError> {
        let svc = self.album_service()?;
        let id = parse_album(&id)?;
        let out = svc.leave(&id).map_err(errors::album)?;
        self.send_album_messages(out).await;
        self.refresh_albums();
        Ok(())
    }

    pub(crate) fn set_album_pinned(
        &self,
        id: String,
        pinned: bool,
    ) -> Result<AlbumView, SynkError> {
        let svc = self.album_service()?;
        let id = parse_album(&id)?;
        svc.set_pinned(&id, pinned).map_err(errors::album)?;
        self.album_view(&id)
    }

    async fn with_engine(
        &self,
        f: impl FnOnce(&Engine) -> Result<(), synk_core::EngineError>,
    ) -> Result<(), SynkError> {
        self.check()?;
        let guard = self.engine.read().await;
        let engine = guard
            .as_ref()
            .ok_or_else(|| SynkError::new(C::EngineNotRunning, "the engine is not running"))?;
        f(engine).map_err(|e| errors::engine(&e))
    }

    pub(crate) async fn accept(&self, id: String) -> Result<(), SynkError> {
        let id = parse_id(&id)?;
        self.with_engine(|e| e.accept(id)).await
    }

    pub(crate) async fn cancel(&self, id: String) -> Result<(), SynkError> {
        let id = parse_id(&id)?;
        self.with_engine(|e| e.cancel(id)).await
    }

    pub(crate) async fn pause(&self, id: String) -> Result<(), SynkError> {
        let id = parse_id(&id)?;
        self.with_engine(|e| e.pause(id)).await
    }

    pub(crate) async fn resume(&self, id: String) -> Result<(), SynkError> {
        let id = parse_id(&id)?;
        self.with_engine(|e| e.resume(id)).await
    }

    pub(crate) async fn retry(&self, id: String) -> Result<(), SynkError> {
        let id = parse_id(&id)?;
        let peer = self
            .model()
            .peer_of(&id)
            .ok_or_else(|| SynkError::new(C::UnknownTransfer, "unknown transfer"))?;
        self.with_engine(|e| {
            e.control().retry_peer(&peer);
            Ok(())
        })
        .await
    }

    pub(crate) async fn send_again(&self, id: String) -> Result<String, SynkError> {
        self.check()?;
        let tid = parse_id(&id)?;
        let again = self.model().send_again(&tid);
        let Some((peer, paths, names, note)) = again else {
            return Err(SynkError::new(
                if self.model().has(&tid) {
                    C::NotAllowed
                } else {
                    C::UnknownTransfer
                },
                "this send cannot be sent again",
            ));
        };
        let paths: Vec<String> = paths
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let album = self.model().album_of(&tid).map(|a| a.to_base64());
        match self
            .send(
                peer.clone(),
                paths.clone(),
                names.clone(),
                note.clone(),
                album,
            )
            .await
        {
            // The album is gone or this device left it: send it as a plain send.
            Err(e) if matches!(e.code, C::AlbumNotAllowed | C::UnknownAlbum) => {
                self.send(peer, paths, names, note, None).await
            }
            r => r,
        }
    }

    pub(crate) async fn pause_all(&self) -> Result<(), SynkError> {
        self.with_engine(|e| {
            e.pause_all();
            Ok(())
        })
        .await
    }

    pub(crate) async fn resume_all(&self) -> Result<(), SynkError> {
        self.with_engine(|e| {
            e.resume_all();
            Ok(())
        })
        .await
    }

    pub(crate) fn transfers(&self) -> Result<Vec<TransferView>, SynkError> {
        self.check()?;
        Ok(self.model().views())
    }

    pub(crate) fn transfer_details(&self, id: String) -> Result<TransferDetails, SynkError> {
        self.check()?;
        let id = parse_id(&id)?;
        self.model()
            .details(&id)
            .ok_or_else(|| SynkError::new(C::UnknownTransfer, "unknown transfer"))
    }

    pub(crate) fn delete_history(&self, ids: Vec<String>) -> Result<u32, SynkError> {
        self.check()?;
        let ids: Vec<TransferId> = ids.iter().filter_map(|i| parse_id(i).ok()).collect();
        let gone = self.model().delete(&ids);
        self.history.remove(&gone);
        self.changed();
        Ok(u32::try_from(gone.len()).unwrap_or(u32::MAX))
    }

    pub(crate) async fn network_changed(&self) -> Result<(), SynkError> {
        self.check()?;
        let control = self.engine.read().await.as_ref().map(Engine::control);
        if let Some(c) = control {
            c.network_change().await;
        }
        if let Some(link) = self.link() {
            link.reconnect_events();
        }
        Ok(())
    }

    pub(crate) async fn set_metered(&self, metered: bool) -> Result<(), SynkError> {
        self.check()?;
        self.policy.set_metered(metered);
        let waiting = {
            let mut m = self.model();
            m.set_metered(metered);
            if metered {
                Vec::new()
            } else {
                m.waiting_for_wifi()
            }
        };
        // On Wi-Fi again: sends that waited for it start by themselves.
        if let Some(engine) = self.engine.read().await.as_ref() {
            for id in waiting {
                let _ = engine.accept(id);
            }
        }
        self.changed();
        Ok(())
    }

    pub(crate) async fn shutdown(&self) -> Result<(), SynkError> {
        let _l = self.lifecycle.lock().await;
        if self.check().is_err() {
            return Ok(());
        }
        self.stop_engine().await;
        if let Some(link) = write(&self.link, None) {
            link.shutdown().await;
        }
        self.history.flush().await;
        self.reports.flush(reports::unix_now()).await;
        // A last flush for a listener, then stop the pump.
        self.flush();
        let _ = self.stop.send(true);
        *lock(&self.sink) = None;
        lock(&REGISTRY).retain(|_, a| !std::ptr::eq(Arc::as_ptr(a), self));
        Ok(())
    }
}

/// How often a running guest link checks that its network address is still there.
const GUEST_NETWORK_CHECK: Duration = Duration::from_secs(5);

fn guest_link_view(r: &synk_core::guest::GuestReceiver) -> GuestLinkView {
    GuestLinkView {
        link: r.link(),
        window_left_secs: u32::try_from(r.window_left().as_secs()).unwrap_or(u32::MAX),
    }
}

fn guest_err(e: &synk_core::guest::GuestError) -> SynkError {
    use synk_core::guest::GuestError as G;
    let code = match e {
        G::NotPrivate => C::NoLocalNetwork,
        G::Bind(_) => C::NetworkUnavailable,
        G::UnknownBatch => C::UnknownTransfer,
        G::NotWaiting | G::Ended => C::NotAllowed,
        G::StorageFull => C::StorageFull,
    };
    SynkError::new(code, e.to_string())
}

/// How often "Held · N h left" is re-checked ([`Model::refresh_held`]).
const HELD_REFRESH: Duration = Duration::from_secs(60);

async fn pump(app: Arc<App>, mut rx: mpsc::UnboundedReceiver<Input>) {
    let mut stop = app.stop.subscribe();
    let mut next: Option<Instant> = None;
    let mut held_tick = tokio::time::interval(HELD_REFRESH);
    held_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let due = async {
            match next {
                Some(t) => tokio::time::sleep_until(t.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = stop.wait_for(|s| *s) => break,
            input = rx.recv() => match input {
                None => break,
                Some(i) => {
                    app.handle(i);
                    // Apply everything already queued before building events.
                    let mut n = 0;
                    while n < 1024 {
                        let Ok(i) = rx.try_recv() else { break };
                        app.handle(i);
                        n += 1;
                    }
                }
            },
            () = app.kick.notified() => {}
            () = due => {}
            _ = held_tick.tick() => app.model().refresh_held(now_ms() / 1000),
        }
        next = app.flush();
    }
}

#[cfg(test)]
mod tests;
