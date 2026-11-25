//! The engine's link to the Synk server (task 22; `docs/PROTOCOL.md` §2, §3.3, §8).
//!
//! [`ServerLink`] does everything a device needs from the server:
//!
//! - **Identity**: [`ServerLink::register`] (one device-key unlock for the certificate
//!   and the proof), [`ServerLink::login`] (transport key, no prompt), and
//!   [`ServerLink::rotate_keys`]; keys live in the [`KeyStore`].
//! - **Session**: every call gets a valid session, logging in first when there is none
//!   or it is about to expire, and logs in again once on `401` (session expired).
//! - **Contacts and invites**: adds, removes, the contact list with pinned device keys
//!   ([`directory`]), invites (create, list, cancel, preview, accept).
//! - **Events and presence** ([`ServerLink::start`]): the `/v1/events` WebSocket with
//!   reconnect and backoff; the presence snapshot and online/offline events feed the
//!   engine's address book; contact, removal, and rotation events update the pins; hold
//!   events go to [`LinkHooks`] (task 10). After every reconnect the contact list is
//!   re-read. Removed contacts are cut off at once: the engine closes their session
//!   (close code "not a contact") and refuses to dial them, so their transfers end
//!   `Failed(NotContact)`.
//! - **Engine wiring** ([`ServerLink::engine_config`], [`ServerLink::attach`]): the
//!   engine's contact policy and address book are the link's [`ServerDirectory`]; the
//!   relay URL comes from [`LinkConfig::relay_url`]; presence is published
//!   (`PUT /v1/presence`) after every relay (re)connect and address change; a contact
//!   coming online makes the engine dial it at once instead of waiting for its backoff.
//!
//! - **Account approval** (PROTOCOL §8.2 "Account approval"): the account status
//!   (pending, approved, rejected, disabled) is read with `GET /v1/me` after
//!   registration and every event-stream connect, updated by `AccountStatus` events and
//!   by any `403 not_approved`, and kept in `account` next to the pins so it is known
//!   before the server answers. While the account is not approved the link keeps only
//!   its event stream: it does not read contacts, and callers do not start the engine
//!   ([`ServerLink::account_status`]).
//!
//! What the UI sees arrives as [`LinkEvent`]s: link state (online, offline,
//! unauthorised), relay state (including "the relay refuses this device"), contact list
//! changes, contacts online/offline, the key-change warning, and account status.
//!
//! Nothing here logs keys, tokens, signatures, nonces, or invite tokens.

pub mod client;
pub mod directory;
mod hold;
mod tasks;

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use synk_proto::FromBase64;
use synk_proto::api::{
    AccountStatus, AddContactRequest, ApiErrorCode, ContactState, CreateInviteResponse,
    InvitePreview, InviteSummary, LoginChallengeRequest, LoginRequest, PeerAddr, PushPlatform,
    PushTokenRequest, RecoverClaim, RecoverRequest, RecoveryStatus, RegisterChallengeRequest,
    RegisterRequest, RemoveContactRequest, RotateCertRequest, ServerEvent, SessionResponse,
    TransferReportRequest, WaitingAdd,
};
use synk_proto::identity::{DeviceCert, DeviceKey, registration_proof_bytes, rotation_proof_bytes};
use synk_proto::ids::{InviteId, InviteToken, SessionToken};
use synk_proto::username::{Username, UsernameError};
use tokio::sync::{Notify, mpsc, watch};

pub use client::{
    ApiCallError, EventFrame, EventStream, HoldDownload, HoldRole, RetryPolicy, ServerClient,
    TlsRoots, UrlKind, check_url, check_url_with,
};
pub use directory::ServerDirectory;

use crate::device::DeviceDescriptor;
use crate::engine::{EngineConfig, EngineControl};
use crate::identity::{SignError, SignPurpose, unsigned_cert, with_signature};
use crate::keystore::{
    KeySlot, KeyStore, KeyStoreError, PendingRecovery, Session, login_message, new_secrets,
};
use crate::net::RelayState;
use directory::{DirState, PinFile, lock};

/// File in [`LinkConfig::state_dir`] holding the last known account status.
pub const ACCOUNT_FILE: &str = "account";

/// A session this close to its expiry is renewed before use.
const SESSION_MARGIN_SECS: i64 = 60;

/// Settings of a [`ServerLink`].
#[derive(Debug, Clone)]
pub struct LinkConfig {
    /// API base URL, e.g. `https://api.example.com` (`http://` for development).
    pub server_url: String,
    /// The server's relay (`SYNK_RELAY_PUBLIC_URL`), e.g. `https://relay.example.com`.
    /// QUIC address discovery is expected on UDP 7842 of that host. `None`: direct
    /// paths only, and the device never counts as online (presence is the relay
    /// connection).
    pub relay_url: Option<String>,
    /// App-private directory for the link's files (`contacts.cbor`: pinned contacts).
    pub state_dir: PathBuf,
    /// Which CAs the API client trusts.
    pub tls_roots: TlsRoots,
    /// Retries of single API calls.
    pub http_retry: RetryPolicy,
    /// First delay before the event stream reconnects; doubles with jitter.
    pub reconnect_min: Duration,
    /// Longest delay between event-stream reconnects.
    pub reconnect_max: Duration,
    /// The event stream is considered dead after this long without any frame (the
    /// server pings every 30 s by default).
    pub events_idle_timeout: Duration,
    /// An unknown transport key at a connection re-reads the contact list at most this
    /// often (a contact that just rotated its keys; strangers cannot cause more).
    pub refresh_min_interval: Duration,
    /// Accept `http://` server and relay URLs to any host (security review L4 opt-out).
    /// Default `false`: plain http only where [`check_url`] allows it (loopback; in
    /// debug builds also private networks). For operator and test tools only
    /// (`synk-cli --allow-plain-http`); the app and the FFI never set it.
    pub allow_plain_http: bool,
}

impl LinkConfig {
    /// Defaults for `server_url` with files under `state_dir`.
    pub fn new(server_url: impl Into<String>, state_dir: impl Into<PathBuf>) -> Self {
        Self {
            server_url: server_url.into(),
            relay_url: None,
            state_dir: state_dir.into(),
            tls_roots: TlsRoots::default(),
            http_retry: RetryPolicy::default(),
            reconnect_min: Duration::from_millis(500),
            reconnect_max: Duration::from_secs(30),
            events_idle_timeout: Duration::from_secs(75),
            refresh_min_interval: Duration::from_secs(5),
            allow_plain_http: false,
        }
    }
}

/// Link failures, mapped to what a person can act on. Never carries secrets.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    /// The server could not be reached or answered with an error.
    #[error(transparent)]
    Api(#[from] ApiCallError),
    /// The username is not valid (3–24 characters of `a-z 0-9 . _`).
    #[error("invalid username: {0}")]
    InvalidUsername(#[from] UsernameError),
    /// Someone else has this username.
    #[error("the username @{0} is taken")]
    UsernameTaken(String),
    /// Register first.
    #[error("this device is not registered")]
    NotRegistered,
    /// This device already has a username.
    #[error("this device is already registered as @{0}")]
    AlreadyRegistered(String),
    /// The server refuses this device's keys (released after 90 days without a login,
    /// or the keys were replaced by another installation). Register again.
    #[error("the server no longer accepts this device")]
    Unauthorised,
    /// The device key did not sign (cancelled, unavailable, invalidated).
    #[error(transparent)]
    Signer(#[from] SignError),
    /// The key store failed.
    #[error(transparent)]
    KeyStore(#[from] KeyStoreError),
    /// Not a connected contact.
    #[error("@{0} is not a connected contact")]
    NotAContact(String),
    /// The contact presents another device key than the pinned one: blocked.
    #[error("@{0} presents a different device key; transfers are blocked")]
    KeyChanged(String),
    /// The server sent a certificate that does not verify.
    #[error("the server sent an invalid certificate")]
    BadCertificate,
    /// Not an invite token or link.
    #[error("invalid invite link or token")]
    BadInvite,
    /// The server's challenge expired before the device key signed (a slow unlock).
    #[error("the request expired before it was signed; try again")]
    ChallengeExpired,
    /// The account is not approved (pending, rejected, or disabled): only the account
    /// status can be read ([`ServerLink::account_status`]).
    #[error("this account is not approved")]
    NotApproved,
    /// The link is shut down.
    #[error("the server link has shut down")]
    ShutDown,
    /// Recovery: nobody has this username (`404`); register it instead.
    #[error("the username @{0} is not taken")]
    UsernameNotTaken(String),
    /// A recovery request for this username is already open on this device: wait for
    /// the administrator or cancel it first.
    #[error("a recovery request for @{0} is already open")]
    RecoveryPending(String),
    /// There is no open recovery request.
    #[error("there is no open recovery request")]
    NoRecovery,
}

/// Maps the answers of the recovery endpoints (`404` username not taken, `409` and
/// `429` stay `Api` errors with their codes).
fn recover_error(username: &Username) -> impl Fn(ApiCallError) -> LinkError + '_ {
    move |e| match e.code() {
        Some(ApiErrorCode::NotFound) => LinkError::UsernameNotTaken(username.to_string()),
        Some(ApiErrorCode::Expired | ApiErrorCode::Unauthorized) => LinkError::ChallengeExpired,
        _ => LinkError::Api(e),
    }
}

/// Where a username-recovery request stands, as far as this device could tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// Waiting for the administrator.
    Pending,
    /// The username now belongs to this device; the account is active.
    Approved(Username),
    /// The administrator refused it. The request is cleared.
    Rejected,
    /// Withdrawn, replaced, expired, or unknown to the server. The request is cleared.
    Closed,
}

impl From<crate::identity::IdentityError> for LinkError {
    fn from(e: crate::identity::IdentityError) -> Self {
        LinkError::KeyStore(KeyStoreError::Identity(e))
    }
}

/// Connection to the server, as the UI shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// Not started, or connecting.
    Connecting,
    /// Logged in with the event stream connected: contacts and presence are current.
    Online,
    /// The server cannot be reached; retrying with backoff.
    Offline,
    /// The server refuses this device (released or replaced): register again.
    Unauthorised,
    /// Another connection of this device took over the event stream (another process
    /// with the same identity). Not reconnected automatically; presence is read on
    /// demand instead.
    Replaced,
    /// Shut down.
    Stopped,
}

/// A contact as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactInfo {
    /// Username.
    pub username: Username,
    /// The pinned device key.
    pub device_key: DeviceKey,
    /// The newest certificate accepted under the pinned key.
    pub cert: DeviceCert,
    /// Unix seconds the connection was made.
    pub since: i64,
    /// Connected to the relay now.
    pub online: bool,
    /// Connected, blocked, or removed.
    pub status: ContactStatus,
    /// Marked as one of the person's own devices ([`ServerLink::set_mine`]).
    pub mine: bool,
}

/// Whether a contact can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactStatus {
    /// Transfers allowed.
    Connected,
    /// The username now presents another device key: blocked with a warning. Remove the
    /// contact to forget the pin.
    KeyChanged {
        /// The key the server presented.
        presented: DeviceKey,
    },
    /// The server reports the pair as no longer connected (pin kept).
    Removed,
}

/// The contact list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactsView {
    /// Connected and blocked contacts, by username.
    pub contacts: Vec<ContactInfo>,
    /// This device's adds the other side has not returned (username only).
    pub waiting: Vec<WaitingAdd>,
}

/// Result of [`ServerLink::add_contact`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddOutcome {
    /// Mutual: connected now, key pinned.
    Connected(Box<ContactInfo>),
    /// Waiting for the other side (also for a username nobody has: the server does not
    /// say).
    Waiting,
}

/// What the link reports to the UI. One ordered stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    /// Connection to the server changed.
    State(LinkState),
    /// Connection to the relay changed (needs [`ServerLink::attach`]).
    /// [`RelayState::Refused`] means the relay does not accept this device.
    Relay(RelayState),
    /// The contact list changed (added, removed, certificate rotated, waiting list):
    /// read [`ServerLink::contacts`].
    ContactsChanged,
    /// A contact came online.
    ContactOnline {
        /// Who.
        username: Username,
        /// Their device key.
        device_key: DeviceKey,
    },
    /// A contact went offline.
    ContactOffline {
        /// Who.
        username: Username,
        /// Their device key.
        device_key: DeviceKey,
    },
    /// A username presents another device key than the pinned one: transfers with it
    /// are blocked (SPEC §5 key-change warning).
    KeyChanged {
        /// Who.
        username: Username,
        /// The key pinned at connection time.
        pinned: DeviceKey,
        /// The key the server presented now.
        presented: DeviceKey,
    },
    /// This device's keys were rotated (or a rotation that was in flight completed at
    /// login). Restart the engine with [`ServerLink::engine_config`].
    KeysRotated {
        /// New certificate generation.
        generation: u32,
    },
    /// The account status changed (or became known): start the engine only while it
    /// is `Approved`.
    AccountStatus(AccountStatus),
    /// The open recovery request appeared, ended, or completed: read
    /// [`ServerLink::pending_recovery`] and [`ServerLink::keys`].
    RecoveryChanged,
}

/// Receiver of [`LinkEvent`]s.
pub type LinkEvents = mpsc::UnboundedReceiver<LinkEvent>;

/// Extension points for the held route (task 10). Called on the link's tasks; must be
/// quick (hand work off to a task).
pub trait LinkHooks: Send + Sync + fmt::Debug {
    /// `HoldReady`, `HoldDelivered`, or `HoldExpired` arrived.
    fn hold_event(&self, _event: &ServerEvent) {}
    /// The event stream (re)connected and the contact list was re-read. Events are not
    /// replayed after a reconnect, so re-read the holds here.
    fn connected(&self) {}
}

/// State shared by the link's handle, directory, and tasks.
pub(crate) struct Shared {
    pub(crate) cfg: LinkConfig,
    pub(crate) client: ServerClient,
    pub(crate) keys: KeyStore,
    pub(crate) dir: Mutex<DirState>,
    /// Last known account status (`None`: not known yet), mirrored in [`ACCOUNT_FILE`].
    account: Mutex<Option<AccountStatus>>,
    /// The pins file; every pin change goes through [`Shared::update_pins`].
    pub(crate) pins: PinFile,
    /// Serialises pin changes (copy, write, install).
    pins_lock: tokio::sync::Mutex<()>,
    events: mpsc::UnboundedSender<LinkEvent>,
    state: watch::Sender<LinkState>,
    engine: Mutex<Option<EngineControl>>,
    hooks: Mutex<Option<Arc<dyn LinkHooks>>>,
    login_lock: tokio::sync::Mutex<()>,
    /// Last contact-list refresh caused by an unknown transport key.
    refresh_lock: tokio::sync::Mutex<Option<Instant>>,
    pub(crate) stop: watch::Sender<bool>,
    /// Reconnect the event stream now.
    pub(crate) kick_events: Notify,
    /// Publish presence again (after a reconnect: the server may have restarted).
    pub(crate) republish: Notify,
    events_started: AtomicBool,
    attached: AtomicBool,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ServerLink({})", self.cfg.server_url)
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

impl Shared {
    pub(crate) fn emit(&self, event: LinkEvent) {
        let _ = self.events.send(event);
    }

    pub(crate) fn set_state(&self, state: LinkState) {
        let changed = self.state.send_if_modified(|s| {
            if *s == state {
                false
            } else {
                *s = state;
                true
            }
        });
        if changed {
            tracing::debug!(?state, "server link state");
            self.emit(LinkEvent::State(state));
        }
    }

    pub(crate) fn engine(&self) -> Option<EngineControl> {
        lock(&self.engine).clone()
    }

    pub(crate) fn hooks(&self) -> Option<Arc<dyn LinkHooks>> {
        lock(&self.hooks).clone()
    }

    pub(crate) fn stopping(&self) -> bool {
        *self.stop.borrow()
    }

    /// A valid session: the stored one, or a new login.
    pub(crate) async fn session(&self) -> Result<SessionToken, LinkError> {
        if let Some(s) = self.keys.session()
            && s.expires_at > now_secs() + SESSION_MARGIN_SECS
        {
            return Ok(s.token);
        }
        Ok(self.login().await?.token)
    }

    /// Runs `call` with a session; on `401` logs in again once and repeats it. A
    /// `403 not_approved` becomes [`LinkError::NotApproved`] and re-reads the account
    /// status.
    pub(crate) async fn authed<T, F, Fut>(&self, call: F) -> Result<T, LinkError>
    where
        F: Fn(SessionToken) -> Fut,
        Fut: std::future::Future<Output = Result<T, ApiCallError>>,
    {
        let mut token = self.session().await?;
        let mut result = call(token).await;
        if matches!(&result, Err(e) if e.is_unauthorized()) {
            self.keys.clear_session(&token)?;
            token = self.login().await?.token;
            result = call(token).await;
        }
        match result {
            Err(e) if e.is_not_approved() => {
                // The status changed since it was last read: learn the new one.
                match self.client.me(&token).await {
                    Ok(me) => self.set_account(Some(me.status)),
                    Err(e) => tracing::debug!(error = %e, "account status look-up failed"),
                }
                Err(LinkError::NotApproved)
            }
            other => other.map_err(LinkError::from),
        }
    }

    /// The last known account status.
    pub(crate) fn account(&self) -> Option<AccountStatus> {
        *lock(&self.account)
    }

    /// Records the account status (on disk too, best effort) and reports a change.
    pub(crate) fn set_account(&self, status: Option<AccountStatus>) {
        let changed = {
            let mut a = lock(&self.account);
            let changed = *a != status;
            *a = status;
            changed
        };
        if !changed {
            return;
        }
        save_account(&self.cfg.state_dir, status);
        tracing::debug!(?status, "account status");
        if let Some(status) = status {
            self.emit(LinkEvent::AccountStatus(status));
        }
    }

    /// `GET /v1/me` into [`Self::set_account`].
    pub(crate) async fn fetch_account(&self) -> Result<AccountStatus, LinkError> {
        let client = &self.client;
        let me = self.authed(|t| async move { client.me(&t).await }).await?;
        self.set_account(Some(me.status));
        Ok(me.status)
    }

    /// Logs in with the transport key (no prompt). Finishes a rotation that was in
    /// flight: if the server already holds the pending certificate, the pending keys
    /// become current.
    pub(crate) async fn login(&self) -> Result<Session, LinkError> {
        let before = self.keys.session().map(|s| s.token);
        let _guard = self.login_lock.lock().await;
        // Another task logged in while this one waited.
        if let Some(s) = self.keys.session()
            && Some(s.token) != before
            && s.expires_at > now_secs() + SESSION_MARGIN_SECS
        {
            return Ok(s);
        }
        if !self.keys.is_registered() {
            return Err(LinkError::NotRegistered);
        }
        let result = match self.login_with(KeySlot::Current).await {
            Ok(Some(resp)) => {
                // The server still holds the current certificate: a pending rotation
                // never arrived.
                if self.keys.pending_cert().is_some()
                    && Some(&resp.cert) != self.keys.pending_cert().as_ref()
                {
                    self.keys.drop_pending()?;
                }
                self.keys.adopt_server_cert(&resp.cert)?;
                Ok(resp)
            }
            Ok(None) => Err(LinkError::NotRegistered),
            Err(e) if e.is_unauthorized() && self.keys.pending_cert().is_some() => {
                match self.login_with(KeySlot::Pending).await {
                    Ok(Some(resp)) => {
                        if let Some(cert) = self.keys.promote_pending()? {
                            tracing::info!(
                                generation = cert.generation,
                                "key rotation completed at login"
                            );
                            self.emit(LinkEvent::KeysRotated {
                                generation: cert.generation,
                            });
                        }
                        Ok(resp)
                    }
                    Ok(None) => Err(LinkError::Unauthorised),
                    Err(e) if e.is_unauthorized() => Err(LinkError::Unauthorised),
                    Err(e) => Err(e.into()),
                }
            }
            Err(e) if e.is_unauthorized() => Err(LinkError::Unauthorised),
            Err(e) => Err(e.into()),
        };
        match result {
            Ok(resp) => {
                let session = Session {
                    token: resp.session,
                    expires_at: resp.expires_at,
                };
                self.keys.save_session(session.clone())?;
                tracing::debug!("logged in");
                Ok(session)
            }
            Err(LinkError::Unauthorised) => {
                self.set_state(LinkState::Unauthorised);
                Err(LinkError::Unauthorised)
            }
            Err(e) => Err(e),
        }
    }

    /// One login attempt with the keys of `slot` (`None`: no such keys). A challenge
    /// that expired between the two calls is retried once.
    async fn login_with(&self, slot: KeySlot) -> Result<Option<SessionResponse>, ApiCallError> {
        for _ in 0..2 {
            let Some(transport_key) = self
                .keys
                .sign_login(slot, |_| Vec::new())
                .map_err(|e| ApiCallError::Protocol(e.to_string()))?
                .map(|(k, _)| k)
            else {
                return Ok(None);
            };
            let ch = self
                .client
                .login_challenge(&LoginChallengeRequest { transport_key })
                .await?;
            let Some((transport_key, signature)) = self
                .keys
                .sign_login(slot, |k| login_message(&ch.nonce, k))
                .map_err(|e| ApiCallError::Protocol(e.to_string()))?
            else {
                return Ok(None);
            };
            let req = LoginRequest {
                challenge_id: ch.challenge_id,
                transport_key,
                signature,
            };
            match self.client.login(&req).await {
                Err(e) if e.code() == Some(ApiErrorCode::Expired) => continue,
                other => return other.map(Some),
            }
        }
        Err(ApiCallError::Api {
            status: 410,
            code: ApiErrorCode::Expired,
            message: "login challenge expired".into(),
            retry_after_secs: None,
        })
    }

    /// Changes the pins: `change` runs on a copy, the copy is written to disk
    /// (atomically and durably), and only then does it replace the pins in memory. So a
    /// pin is never visible to the contact policy, the address book, the contact list,
    /// or events before it would survive a crash, and a failed write changes nothing.
    pub(crate) async fn update_pins<R>(
        &self,
        change: impl FnOnce(&mut DirState) -> R,
    ) -> Result<R, LinkError> {
        let _serial = self.pins_lock.lock().await;
        let mut next = lock(&self.dir).clone();
        let before = next.version();
        let result = change(&mut next);
        if next.version() != before {
            self.pins.write(&next).await.map_err(|e| {
                tracing::warn!(error = %e, "could not save the contact pins");
                KeyStoreError::Io(format!("saving the contact pins: {e}"))
            })?;
        }
        lock(&self.dir).install_pins(next);
        Ok(result)
    }

    /// Applies a server contact (add, accept, event) and reports what changed. The pin
    /// is on disk before anything can use it.
    pub(crate) async fn take_contact(
        &self,
        c: &synk_proto::api::Contact,
    ) -> Result<ContactInfo, LinkError> {
        let (applied, info) = self
            .update_pins(|st| {
                let applied = st.apply_contact(c);
                (applied, st.contact(&c.username))
            })
            .await?;
        match applied {
            directory::Applied::Connected => self.emit(LinkEvent::ContactsChanged),
            directory::Applied::KeyChanged { pinned, presented } => {
                self.cut_off(&pinned);
                self.emit(LinkEvent::KeyChanged {
                    username: c.username.clone(),
                    pinned,
                    presented,
                });
                self.emit(LinkEvent::ContactsChanged);
                return Err(LinkError::KeyChanged(c.username.to_string()));
            }
            directory::Applied::Invalid => return Err(LinkError::BadCertificate),
            directory::Applied::Unchanged => {}
        }
        match info {
            // Already blocked (the event stream may have reported it first).
            Some(i) if matches!(i.status, ContactStatus::KeyChanged { .. }) => {
                Err(LinkError::KeyChanged(c.username.to_string()))
            }
            Some(i) => Ok(i),
            None => Err(LinkError::NotAContact(c.username.to_string())),
        }
    }

    /// The engine closes `device`'s session and fails its transfers (removed or
    /// blocked contact).
    pub(crate) fn cut_off(&self, device: &DeviceKey) {
        if let Some(engine) = self.engine() {
            engine.disconnect_peer(device);
            engine.retry_peer(device);
        }
    }

    /// Re-reads the contact list and applies it.
    pub(crate) async fn refresh_contacts(&self) -> Result<(), LinkError> {
        let client = &self.client;
        let list = self
            .authed(|t| async move { client.contacts(&t).await })
            .await?;
        let (events, cut) = self.update_pins(|st| st.reconcile(&list)).await?;
        for d in &cut {
            self.cut_off(d);
        }
        for e in events {
            self.emit(e);
        }
        Ok(())
    }

    /// For the connection hooks: an unknown transport key re-reads the contact list,
    /// at most once per `refresh_min_interval`, waiting at most 5 s.
    pub(crate) async fn refresh_on_miss(&self) {
        let mut last = self.refresh_lock.lock().await;
        if last.is_some_and(|t| t.elapsed() < self.cfg.refresh_min_interval) {
            return;
        }
        *last = Some(Instant::now());
        let _ = tokio::time::timeout(Duration::from_secs(5), self.refresh_contacts()).await;
    }

    /// `GET /v1/presence/{key}` into the cache (used while the event stream is down).
    pub(crate) async fn fetch_presence(&self, device: &DeviceKey) {
        let client = &self.client;
        let fetch = self.authed(|t| async move { client.presence(&t, device).await });
        match tokio::time::timeout(Duration::from_secs(10), fetch).await {
            Ok(Ok(p)) => {
                let came_online = lock(&self.dir).set_presence(
                    p.device_key,
                    directory::Presence {
                        online: p.online,
                        addr: p.addr,
                    },
                );
                if came_online {
                    self.contact_online(&p.device_key);
                }
            }
            Ok(Err(e)) => tracing::debug!(error = %e, "presence look-up failed"),
            Err(_) => tracing::debug!("presence look-up timed out"),
        }
    }

    /// A contact came online: tell the UI and dial it now if anything waits for it.
    pub(crate) fn contact_online(&self, device: &DeviceKey) {
        let name = lock(&self.dir).username_of(device);
        if let Some(username) = name {
            self.emit(LinkEvent::ContactOnline {
                username,
                device_key: *device,
            });
        }
        if let Some(engine) = self.engine() {
            engine.retry_peer(device);
            engine.peer_presence(device, true);
        }
    }

    /// `PUT /v1/presence` with `addr` (at most 32 direct addresses, as the server allows).
    pub(crate) async fn publish(&self, addr: &PeerAddr) -> Result<(), LinkError> {
        let mut addr = addr.clone();
        addr.direct_addrs.truncate(32);
        let client = &self.client;
        let addr = &addr;
        self.authed(|t| async move { client.publish_presence(&t, addr).await })
            .await
    }
}

/// Stops the link's tasks when the last [`ServerLink`] handle is dropped.
struct StopOnDrop(Arc<Shared>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = self.0.stop.send(true);
    }
}

/// The engine's client for the Synk server. Cheap to clone; dropping the last handle
/// stops its tasks ([`ServerLink::shutdown`] also saves the pins first).
#[derive(Clone)]
pub struct ServerLink {
    shared: Arc<Shared>,
    _guard: Arc<StopOnDrop>,
}

impl fmt::Debug for ServerLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.shared.fmt(f)
    }
}

/// The account status stored in `state_dir` ([`ACCOUNT_FILE`]), if any.
fn load_account(state_dir: &std::path::Path) -> Option<AccountStatus> {
    let text = std::fs::read_to_string(state_dir.join(ACCOUNT_FILE)).ok()?;
    match AccountStatus::from_name(text.trim()) {
        AccountStatus::Unknown => None,
        s => Some(s),
    }
}

/// Stores (or, for `None`, deletes) the account status. Best effort: it is read again
/// from the server at every event-stream connect.
fn save_account(state_dir: &std::path::Path, status: Option<AccountStatus>) {
    let path = state_dir.join(ACCOUNT_FILE);
    let r = match status {
        Some(s) => std::fs::write(&path, s.as_str()),
        None => match std::fs::remove_file(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
    };
    if let Err(e) = r {
        tracing::debug!(error = %e, "account status not saved");
    }
}

/// A bare token, `synk://i/<token>`, or `https://<domain>/i/<token>`.
pub fn parse_invite(text: &str) -> Result<InviteToken, LinkError> {
    let text = text.trim();
    let token = text.rsplit_once("/i/").map_or(text, |(_, t)| t);
    let token = token.trim_end_matches('/');
    let token = token.split(['?', '#']).next().unwrap_or(token);
    InviteToken::from_base64(token).map_err(|_| LinkError::BadInvite)
}

impl ServerLink {
    /// A link for `keys` with the settings of `cfg`. Loads the pinned contacts; does
    /// not contact the server yet.
    pub fn open(cfg: LinkConfig, keys: KeyStore) -> Result<(ServerLink, LinkEvents), LinkError> {
        let client = ServerClient::with_plain_http(
            &cfg.server_url,
            &cfg.tls_roots,
            cfg.http_retry,
            cfg.allow_plain_http,
        )?;
        if let Some(relay) = &cfg.relay_url {
            check_url_with(relay, UrlKind::Relay, cfg.allow_plain_http)?;
        }
        if cfg.allow_plain_http {
            tracing::warn!("plain http:// server and relay URLs are allowed (operator opt-in)");
        }
        std::fs::create_dir_all(&cfg.state_dir)
            .map_err(|e| KeyStoreError::Io(format!("creating the link directory: {e}")))?;
        let path = cfg.state_dir.join("contacts.cbor");
        let dir = directory::load(&path);
        let account = load_account(&cfg.state_dir);
        let (events, rx) = mpsc::unbounded_channel();
        let (state, _) = watch::channel(LinkState::Connecting);
        let (stop, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            cfg,
            client,
            keys,
            dir: Mutex::new(dir),
            account: Mutex::new(account),
            pins: PinFile::new(path),
            pins_lock: tokio::sync::Mutex::new(()),
            events,
            state,
            engine: Mutex::new(None),
            hooks: Mutex::new(None),
            login_lock: tokio::sync::Mutex::new(()),
            refresh_lock: tokio::sync::Mutex::new(None),
            stop,
            kick_events: Notify::new(),
            republish: Notify::new(),
            events_started: AtomicBool::new(false),
            attached: AtomicBool::new(false),
        });
        Ok((
            ServerLink {
                _guard: Arc::new(StopOnDrop(shared.clone())),
                shared,
            },
            rx,
        ))
    }

    /// The identity.
    pub fn keys(&self) -> &KeyStore {
        &self.shared.keys
    }

    /// The HTTP client (raw API calls, e.g. the held route's).
    pub fn client(&self) -> &ServerClient {
        &self.shared.client
    }

    /// The settings.
    pub fn config(&self) -> &LinkConfig {
        &self.shared.cfg
    }

    /// The engine's contact policy and address book.
    pub fn directory(&self) -> Arc<ServerDirectory> {
        Arc::new(ServerDirectory(self.shared.clone()))
    }

    /// Current link state.
    pub fn state(&self) -> LinkState {
        *self.shared.state.borrow()
    }

    /// The last known account status (`None`: not known yet, e.g. an installation from
    /// before account approval that has not reached the server since). Start the
    /// engine only when it is `Approved` (or not known).
    pub fn account_status(&self) -> Option<AccountStatus> {
        self.shared.account()
    }

    /// Reads the account status from the server now (`GET /v1/me`).
    pub async fn refresh_account_status(&self) -> Result<AccountStatus, LinkError> {
        self.shared.fetch_account().await
    }

    /// Engine settings for this device: its identity, this link's directory as contact
    /// policy and address book, and the relay. Set the store and anything else on the
    /// result, start the engine, then [`ServerLink::attach`] it.
    pub fn engine_config(&self, save_dir: PathBuf) -> Result<EngineConfig, LinkError> {
        let identity = self.shared.keys.identity()?;
        let mut cfg = EngineConfig::new(identity, self.directory(), save_dir);
        cfg.relay_url = self.shared.cfg.relay_url.clone();
        // The held route for offline receivers (PROTOCOL §7) goes through this link.
        cfg.hold = Some(Arc::new(hold::LinkHold(self.shared.clone())));
        Ok(cfg)
    }

    /// Hooks for the held route (task 10).
    pub fn set_hooks(&self, hooks: Arc<dyn LinkHooks>) {
        *lock(&self.shared.hooks) = Some(hooks);
    }

    /// Starts the event stream (contacts, presence, rotation, hold events) with
    /// reconnects. Idempotent. Needs a registration (it waits for one otherwise).
    pub fn start(&self) {
        if !self.shared.events_started.swap(true, Ordering::SeqCst) {
            tokio::spawn(tasks::events_loop(self.shared.clone()));
        }
    }

    /// Connects a running engine: publishes its presence after every relay connect and
    /// address change, reports the relay state, and lets contact events reach it
    /// (dial now when a contact comes online; cut off removed contacts). Call again
    /// after restarting the engine (key rotation).
    pub fn attach(&self, engine: EngineControl) {
        *lock(&self.shared.engine) = Some(engine.clone());
        if self.state() == LinkState::Online {
            // The event stream was up before the engine: its holds are read now.
            engine.link_connected();
        }
        if !self.shared.attached.swap(true, Ordering::SeqCst) {
            tokio::spawn(tasks::presence_loop(self.shared.clone()));
        } else {
            // The presence loop picks up the new engine.
            self.shared.republish.notify_one();
        }
    }

    /// Reconnects the event stream now (network change). A replaced stream
    /// ([`LinkState::Replaced`]) is reconnected too.
    pub fn reconnect_events(&self) {
        self.shared.kick_events.notify_one();
    }

    /// Stops the link's tasks. (The pins are on disk already: every change is
    /// written before it is used.)
    pub async fn shutdown(&self) {
        let _ = self.shared.stop.send(true);
        self.shared.set_state(LinkState::Stopped);
        // Wait for a pin change in progress to finish.
        let _serial = self.shared.pins_lock.lock().await;
    }

    /// A valid session token (logging in if needed), for raw API calls.
    pub async fn session(&self) -> Result<SessionToken, LinkError> {
        self.shared.session().await
    }

    /// Logs in with the transport key (no prompt).
    pub async fn login(&self) -> Result<(), LinkError> {
        self.shared.login().await.map(|_| ())
    }

    /// Registers `username` for this device: asks the server for a challenge, has the
    /// device key sign the first certificate and the proof (one unlock), and stores the
    /// result in one write. A cancelled unlock or any failure leaves the key store as
    /// it was.
    ///
    /// `device` is recorded by the server for later recovery requests; without a stable
    /// id nothing is sent ([`DeviceDescriptor::for_registration`]).
    pub async fn register(
        &self,
        username: &str,
        device: &DeviceDescriptor,
    ) -> Result<Username, LinkError> {
        let s = &self.shared;
        let username = Username::parse(username)?;
        if let Some(u) = s.keys.username() {
            return Err(LinkError::AlreadyRegistered(u.to_string()));
        }
        if let Some(r) = s.keys.pending_recovery() {
            return Err(LinkError::RecoveryPending(r.username.to_string()));
        }
        let device_key = s.keys.device_key();
        let ch = match s
            .client
            .register_challenge(&RegisterChallengeRequest {
                username: username.clone(),
                device_key,
            })
            .await
        {
            Ok(ch) => ch,
            Err(e) if e.code() == Some(ApiErrorCode::Conflict) => {
                // Maybe this device registered and lost the answer: the server knows
                // our transport key then.
                if let Some(name) = self.recover_registration().await? {
                    return Ok(name);
                }
                return Err(LinkError::UsernameTaken(username.to_string()));
            }
            Err(e) => return Err(e.into()),
        };
        let (cert, proof) = self.sign_registration(&ch.nonce, &username).await?;
        let req = RegisterRequest {
            challenge_id: ch.challenge_id,
            username: username.clone(),
            cert: cert.clone(),
            proof,
            device: device.for_registration(),
        };
        let resp = match s.client.register(&req).await {
            Ok(resp) => resp,
            Err(e) => {
                return Err(match e.code() {
                    Some(ApiErrorCode::Conflict) => LinkError::UsernameTaken(username.to_string()),
                    Some(ApiErrorCode::Expired | ApiErrorCode::Unauthorized) => {
                        LinkError::ChallengeExpired
                    }
                    Some(ApiErrorCode::BadRequest) => LinkError::Api(e),
                    _ => {
                        // The request may have been processed: ask the server.
                        if let ApiCallError::Network(_) = e
                            && let Some(name) = self.recover_registration().await?
                        {
                            return Ok(name);
                        }
                        LinkError::Api(e)
                    }
                });
            }
        };
        s.keys.finish_registration(resp.username.clone(), cert)?;
        s.keys.save_session(Session {
            token: resp.session,
            expires_at: resp.expires_at,
        })?;
        tracing::info!("device registered");
        self.after_registration().await;
        Ok(resp.username)
    }

    /// The generation 1 certificate for the current keys and the registration proof,
    /// signed with one unlock (shared by registration and recovery).
    async fn sign_registration(
        &self,
        nonce: &synk_proto::ids::Nonce,
        username: &Username,
    ) -> Result<(DeviceCert, synk_proto::identity::EcdsaSignature), LinkError> {
        let s = &self.shared;
        let (transport, hold) = s.keys.current_secrets()?;
        let unsigned = unsigned_cert(s.keys.device_key(), &transport, &hold, 1, now_secs())?;
        let proof_bytes = registration_proof_bytes(nonce, username, &unsigned);
        let mut sigs = s
            .keys
            .signer()
            .sign(
                SignPurpose::Register,
                vec![unsigned.signing_bytes(), proof_bytes],
            )
            .await?;
        if sigs.len() != 2 {
            return Err(SignError::Failed("wrong number of signatures".into()).into());
        }
        let proof = sigs.remove(1);
        let cert = with_signature(unsigned, sigs.remove(0))?;
        Ok((cert, proof))
    }

    /// Asks the administrator to give the taken `username` to this device's (new) key.
    ///
    /// Uses the keys this key store holds, exactly as a fresh registration does (so
    /// the caller has created a new device key, with its native unlock, beforehand):
    /// challenge, one unlock signs the certificate and proof, `POST /v1/recover`. The
    /// answer is stored durably at once ([`KeyStore::pending_recovery`]) and survives a
    /// restart; poll it with [`ServerLink::recover_status`].
    ///
    /// Errors: [`LinkError::UsernameNotTaken`] (register it instead),
    /// [`LinkError::RecoveryPending`] (one request at a time; cancel first),
    /// [`LinkError::AlreadyRegistered`], a rate limit as `Api`. A crash after the server
    /// accepted the request but before it was stored loses the claim token: the request
    /// then runs out on the server and can be asked for again.
    pub async fn recover_start(
        &self,
        username: &str,
        device: &DeviceDescriptor,
    ) -> Result<PendingRecovery, LinkError> {
        let s = &self.shared;
        let username = Username::parse(username)?;
        if let Some(u) = s.keys.username() {
            return Err(LinkError::AlreadyRegistered(u.to_string()));
        }
        if let Some(r) = s.keys.pending_recovery() {
            return Err(LinkError::RecoveryPending(r.username.to_string()));
        }
        let device = device.for_recovery()?;
        let ch = s
            .client
            .recover_challenge(&RegisterChallengeRequest {
                username: username.clone(),
                device_key: s.keys.device_key(),
            })
            .await
            .map_err(recover_error(&username))?;
        let (cert, proof) = self.sign_registration(&ch.nonce, &username).await?;
        let req = RecoverRequest {
            challenge_id: ch.challenge_id,
            username: username.clone(),
            cert,
            proof,
            device,
        };
        let resp = s
            .client
            .recover(&req)
            .await
            .map_err(recover_error(&username))?;
        let pending = PendingRecovery {
            recovery_id: resp.recovery_id,
            token: resp.token,
            username,
            expires_at: resp.expires_at,
        };
        s.keys.save_recovery(pending.clone())?;
        tracing::info!(recovery_id = ?pending.recovery_id, "username recovery requested");
        s.emit(LinkEvent::RecoveryChanged);
        Ok(pending)
    }

    /// The open recovery request, if any (from the key store: survives restarts).
    pub fn pending_recovery(&self) -> Option<PendingRecovery> {
        self.shared.keys.pending_recovery()
    }

    /// Asks the server where the open request stands.
    ///
    /// - `Approved`: logs in with this device's transport key (the server swapped the
    ///   keys in place), records the registration, clears the request. The account is
    ///   active as after [`ServerLink::register`].
    /// - `Rejected` / `Closed`: clears the request and replaces the unused transport
    ///   and hold keys, so the user can register another name or ask again. A request
    ///   the server no longer knows (`404`, `401`) counts as `Closed`.
    /// - `Pending`: nothing changes (an unknown status counts as pending).
    ///
    /// Network errors leave everything as it was.
    pub async fn recover_status(&self) -> Result<RecoveryOutcome, LinkError> {
        let s = &self.shared;
        let Some(pending) = s.keys.pending_recovery() else {
            return Err(LinkError::NoRecovery);
        };
        let claim = RecoverClaim {
            recovery_id: pending.recovery_id,
            token: pending.token,
        };
        let status = match s.client.recover_status(&claim).await {
            Ok(r) => r.status,
            Err(e)
                if matches!(
                    e.code(),
                    Some(ApiErrorCode::NotFound | ApiErrorCode::Unauthorized)
                ) =>
            {
                RecoveryStatus::Closed
            }
            Err(e) => return Err(e.into()),
        };
        self.apply_recovery_status(status).await
    }

    async fn apply_recovery_status(
        &self,
        status: RecoveryStatus,
    ) -> Result<RecoveryOutcome, LinkError> {
        let s = &self.shared;
        match status {
            RecoveryStatus::Pending | RecoveryStatus::Unknown => Ok(RecoveryOutcome::Pending),
            RecoveryStatus::Approved => {
                match self.recover_registration().await? {
                    Some(username) => {
                        tracing::info!("username recovered");
                        s.emit(LinkEvent::RecoveryChanged);
                        Ok(RecoveryOutcome::Approved(username))
                    }
                    // Approved but the keys are not accepted yet: try again at the
                    // next poll.
                    None => Ok(RecoveryOutcome::Pending),
                }
            }
            RecoveryStatus::Rejected | RecoveryStatus::Closed => {
                s.keys.end_recovery_unused()?;
                tracing::info!(?status, "username recovery ended without a username");
                s.emit(LinkEvent::RecoveryChanged);
                Ok(if status == RecoveryStatus::Rejected {
                    RecoveryOutcome::Rejected
                } else {
                    RecoveryOutcome::Closed
                })
            }
        }
    }

    /// Withdraws the open request (idempotent on the server) and clears it with its
    /// unused keys. If the administrator approved it first, the recovery completes
    /// instead ([`RecoveryOutcome::Approved`]). A network error keeps the request.
    pub async fn recover_cancel(&self) -> Result<RecoveryOutcome, LinkError> {
        let s = &self.shared;
        let Some(pending) = s.keys.pending_recovery() else {
            return Err(LinkError::NoRecovery);
        };
        let claim = RecoverClaim {
            recovery_id: pending.recovery_id,
            token: pending.token,
        };
        match s.client.recover_cancel(&claim).await {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.code(),
                    Some(ApiErrorCode::NotFound | ApiErrorCode::Unauthorized)
                ) => {}
            Err(e) => return Err(e.into()),
        }
        // Cancelling an approved request does nothing: ask what became of it.
        let status = match s.client.recover_status(&claim).await {
            Ok(r) => r.status,
            Err(e) if e.is_transient() => return Err(e.into()),
            Err(_) => RecoveryStatus::Closed,
        };
        match status {
            RecoveryStatus::Approved => self.apply_recovery_status(status).await,
            _ => self.apply_recovery_status(RecoveryStatus::Closed).await,
        }
    }

    /// A new registration: whatever status an earlier identity had is forgotten, and the
    /// new account's status is read (best effort; the event stream reads it again).
    async fn after_registration(&self) {
        let s = &self.shared;
        s.set_account(None);
        if let Err(e) = s.fetch_account().await {
            tracing::debug!(error = %e, "account status not read after registration");
        }
    }

    /// After an unclear registration: if the server knows this device's transport key,
    /// it was registered; record it from the login answer.
    async fn recover_registration(&self) -> Result<Option<Username>, LinkError> {
        let s = &self.shared;
        match s.login_with(KeySlot::Current).await {
            Ok(Some(resp)) => {
                if resp.cert.device_key != s.keys.device_key()
                    || resp.cert.verify_self_signature().is_err()
                {
                    return Err(LinkError::BadCertificate);
                }
                s.keys
                    .finish_registration(resp.username.clone(), resp.cert)?;
                s.keys.save_session(Session {
                    token: resp.session,
                    expires_at: resp.expires_at,
                })?;
                self.after_registration().await;
                Ok(Some(resp.username))
            }
            Ok(None) => Ok(None),
            Err(e) if e.is_unauthorized() => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Replaces the transport and hold keys (same device key, generation + 1): one
    /// unlock signs the certificate and the proof. The new keys are kept as pending
    /// before the server is asked, so a crash in between is resolved at the next login.
    /// Afterwards restart the engine with [`ServerLink::engine_config`] (the endpoint's
    /// identity is the transport key). Contacts learn the new certificate from the
    /// server's `ContactCertRotated` and from `Hello`.
    pub async fn rotate_keys(&self) -> Result<DeviceCert, LinkError> {
        let s = &self.shared;
        let current = s.keys.cert().ok_or(LinkError::NotRegistered)?;
        if s.keys.pending_cert().is_some() {
            // An earlier rotation is unresolved: a login settles it first.
            s.login().await?;
        }
        let current = s.keys.cert().unwrap_or(current);
        let (transport, hold) = new_secrets()?;
        let generation = current.generation + 1;
        let unsigned = unsigned_cert(
            s.keys.device_key(),
            &transport,
            &hold,
            generation,
            now_secs(),
        )?;
        let mut token = s.session().await?;
        let ch = match s.client.cert_challenge(&token).await {
            Err(e) if e.is_unauthorized() => {
                s.keys.clear_session(&token)?;
                token = s.login().await?.token;
                s.client.cert_challenge(&token).await?
            }
            other => other?,
        };
        let proof_bytes = rotation_proof_bytes(&ch.nonce, &unsigned);
        let mut sigs = s
            .keys
            .signer()
            .sign(
                SignPurpose::RotateKeys,
                vec![unsigned.signing_bytes(), proof_bytes],
            )
            .await?;
        if sigs.len() != 2 {
            return Err(SignError::Failed("wrong number of signatures".into()).into());
        }
        let proof = sigs.remove(1);
        let cert = with_signature(unsigned, sigs.remove(0))?;
        // No login may run between storing the pending keys and learning the server's
        // answer: it would take the pending keys for a rotation that never arrived.
        let login_guard = s.login_lock.lock().await;
        s.keys.save_pending(&transport, &hold, cert.clone())?;
        let req = RotateCertRequest {
            challenge_id: ch.challenge_id,
            cert: cert.clone(),
            proof,
        };
        let answer = s.client.rotate_cert(&token, &req).await;
        if !matches!(answer, Err(ApiCallError::Network(_))) {
            match &answer {
                Ok(()) => s.keys.promote_pending().map(|_| ())?,
                Err(_) => s.keys.drop_pending()?,
            }
        }
        drop(login_guard);
        match answer {
            Ok(()) => {}
            Err(ApiCallError::Network(m)) => {
                // Unknown outcome: the next login tells (current key refused → the
                // pending keys work → promoted).
                s.keys.clear_session(&token)?;
                match s.login().await {
                    Ok(_) if s.keys.cert().as_ref() == Some(&cert) => {}
                    Ok(_) => return Err(ApiCallError::Network(m).into()),
                    Err(e) => return Err(e),
                }
            }
            Err(e) => {
                return Err(match e.code() {
                    Some(ApiErrorCode::Expired | ApiErrorCode::Unauthorized) => {
                        LinkError::ChallengeExpired
                    }
                    _ => e.into(),
                });
            }
        }
        tracing::info!(generation, "keys rotated");
        // Security review L5 and F-3: the server ended every session of the device,
        // this one included (and closed the event stream, which logs in again); it is
        // forgotten here too, so the next call logs in with the new transport key.
        // Peer sessions end with the engine restart `KeysRotated` asks for (the
        // endpoint's identity is the transport key).
        // (A failure to forget it only means one more use of a still valid session.)
        let _ = s.keys.clear_session(&token);
        s.emit(LinkEvent::KeysRotated { generation });
        Ok(cert)
    }

    /// Adds `username`. Connected at once if they added this device too (key pinned
    /// now); otherwise waiting, which grants nothing and is invisible to them.
    pub async fn add_contact(&self, username: &str) -> Result<AddOutcome, LinkError> {
        let s = &self.shared;
        let username = Username::parse(username)?;
        let client = &s.client;
        let req = &AddContactRequest {
            username: username.clone(),
        };
        let resp = s
            .authed(|t| async move { client.add_contact(&t, req).await })
            .await?;
        match (resp.state, resp.contact) {
            (ContactState::Connected, Some(c)) => {
                Ok(AddOutcome::Connected(Box::new(s.take_contact(&c).await?)))
            }
            _ => {
                // The waiting list comes with the contact list (best effort).
                let _ = s.refresh_contacts().await;
                Ok(AddOutcome::Waiting)
            }
        }
    }

    /// Removes a connected contact (both sides lose it) or withdraws a waiting add, and
    /// forgets the pinned key. A session with the contact is closed at once.
    pub async fn remove_contact(&self, username: &str) -> Result<(), LinkError> {
        let s = &self.shared;
        let username = Username::parse(username)?;
        let client = &s.client;
        let req = &RemoveContactRequest {
            username: username.clone(),
        };
        s.authed(|t| async move { client.remove_contact(&t, req).await })
            .await?;
        let gone = s.update_pins(|st| st.forget(&username)).await?;
        if let Some(c) = gone {
            s.cut_off(&c.device_key);
        }
        s.emit(LinkEvent::ContactsChanged);
        Ok(())
    }

    /// Marks (or unmarks) the pinned contact `username` as one of the person's own
    /// devices ("my devices", SPEC §5). A local flag: stored with the pin (durably,
    /// before it is used), never sent to the server, and forgotten with the pin when the
    /// contact is removed.
    pub async fn set_mine(&self, username: &str, mine: bool) -> Result<(), LinkError> {
        let name = Username::parse(username)?;
        let changed = self
            .shared
            .update_pins(|st| st.set_mine(&name, mine))
            .await?;
        match changed {
            None => Err(LinkError::NotAContact(name.to_string())),
            Some(true) => {
                self.shared.emit(LinkEvent::ContactsChanged);
                Ok(())
            }
            Some(false) => Ok(()),
        }
    }

    /// The contact list as last known (pins plus the server's last answer).
    pub fn contacts(&self) -> ContactsView {
        lock(&self.shared.dir).view()
    }

    /// One contact by username.
    pub fn contact(&self, username: &str) -> Option<ContactInfo> {
        let name = Username::parse(username).ok()?;
        lock(&self.shared.dir).contact(&name)
    }

    /// The device key of a connected, unblocked contact.
    pub fn device_of(&self, username: &str) -> Result<DeviceKey, LinkError> {
        let name = Username::parse(username)?;
        let st = lock(&self.shared.dir);
        match st.contact(&name) {
            Some(c) => match c.status {
                ContactStatus::Connected => st
                    .device_of(&name)
                    .ok_or_else(|| LinkError::NotAContact(name.to_string())),
                ContactStatus::KeyChanged { .. } => Err(LinkError::KeyChanged(name.to_string())),
                ContactStatus::Removed => Err(LinkError::NotAContact(name.to_string())),
            },
            None => Err(LinkError::NotAContact(name.to_string())),
        }
    }

    /// Re-reads the contact list from the server.
    pub async fn refresh_contacts(&self) -> Result<ContactsView, LinkError> {
        self.shared.refresh_contacts().await?;
        Ok(self.contacts())
    }

    /// Creates an invite. The token (in `token`, `app_link`, `link`) is a bearer secret:
    /// share it, never log it.
    pub async fn create_invite(&self) -> Result<CreateInviteResponse, LinkError> {
        let client = &self.shared.client;
        self.shared
            .authed(|t| async move { client.create_invite(&t).await })
            .await
    }

    /// Registers this device's push token (task 18); replaces an earlier one. The token
    /// is a secret: never logged.
    pub async fn set_push_token(
        &self,
        platform: PushPlatform,
        token: &str,
    ) -> Result<(), LinkError> {
        let client = &self.shared.client;
        let req = PushTokenRequest {
            platform,
            token: token.to_owned(),
        };
        let req = &req;
        self.shared
            .authed(|t| async move { client.put_push_token(&t, req).await })
            .await
    }

    /// Sends one transfer report (PROTOCOL §8.2). Repeats are ignored by the server.
    pub async fn report_transfer(&self, report: &TransferReportRequest) -> Result<(), LinkError> {
        let client = &self.shared.client;
        self.shared
            .authed(|t| async move { client.post_transfer_report(&t, report).await })
            .await
    }

    /// Removes this device's push token (task 18).
    pub async fn clear_push_token(&self) -> Result<(), LinkError> {
        let client = &self.shared.client;
        self.shared
            .authed(|t| async move { client.delete_push_token(&t).await })
            .await
    }

    /// Open invites (without tokens).
    pub async fn invites(&self) -> Result<Vec<InviteSummary>, LinkError> {
        let client = &self.shared.client;
        self.shared
            .authed(|t| async move { client.invites(&t).await })
            .await
            .map(|l| l.invites)
    }

    /// Cancels an open invite.
    pub async fn cancel_invite(&self, id: &InviteId) -> Result<(), LinkError> {
        let client = &self.shared.client;
        self.shared
            .authed(|t| async move { client.cancel_invite(&t, id).await })
            .await
    }

    /// Who an invite connects to (consumes nothing). The certificate is checked
    /// against the stated device key.
    pub async fn preview_invite(&self, token: &InviteToken) -> Result<InvitePreview, LinkError> {
        let client = &self.shared.client;
        let p = self
            .shared
            .authed(|t| async move { client.preview_invite(&t, token).await })
            .await?;
        if p.cert.device_key != p.device_key || p.cert.verify_self_signature().is_err() {
            return Err(LinkError::BadCertificate);
        }
        Ok(p)
    }

    /// Accepts an invite: both sides are connected at once and the inviter's key is
    /// pinned.
    pub async fn accept_invite(&self, token: &InviteToken) -> Result<ContactInfo, LinkError> {
        let client = &self.shared.client;
        let resp = self
            .shared
            .authed(|t| async move { client.accept_invite(&t, token).await })
            .await?;
        self.shared.take_contact(&resp.contact).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_links_and_bare_tokens_parse() {
        let token = InviteToken([0x5a; 32]);
        let text = token.to_base64();
        for form in [
            text.clone(),
            format!("synk://i/{text}"),
            format!("https://synk.example/i/{text}"),
            format!("https://synk.example/i/{text}/"),
            format!("  {text}\n"),
        ] {
            assert_eq!(parse_invite(&form), Ok(token), "{form}");
        }
        assert_eq!(parse_invite("synk://i/nope"), Err(LinkError::BadInvite));
    }

    #[test]
    fn open_refuses_plain_http_urls_unless_allowed() {
        use crate::identity::SoftwareDeviceSigner;
        use crate::keystore::MemorySecretStore;
        let dir = std::env::temp_dir().join(format!(
            "synk-link-plain-http-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let keys = || {
            let secrets = Arc::new(MemorySecretStore::new());
            let signer = Arc::new(SoftwareDeviceSigner::generate().expect("signer"));
            KeyStore::open(secrets, signer).expect("keys")
        };
        // A public host over plain http: refused for the server and for the relay, in
        // every build kind, unless the operator opted in.
        let server = LinkConfig::new("http://api.example.com", dir.join("a"));
        assert!(!server.allow_plain_http);
        assert!(ServerLink::open(server.clone(), keys()).is_err());
        let mut relay = LinkConfig::new("https://api.example.com", dir.join("b"));
        relay.relay_url = Some("http://relay.example.com".into());
        assert!(ServerLink::open(relay.clone(), keys()).is_err());
        for mut cfg in [server, relay] {
            cfg.allow_plain_http = true;
            assert!(ServerLink::open(cfg, keys()).is_ok());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A link to a server that never answers, with its event receiver.
    pub(super) fn offline_link(dir: &std::path::Path) -> (ServerLink, LinkEvents) {
        use crate::identity::SoftwareDeviceSigner;
        use crate::keystore::MemorySecretStore;
        let secrets = Arc::new(MemorySecretStore::new());
        let signer = Arc::new(SoftwareDeviceSigner::generate().expect("signer"));
        let keys = KeyStore::open(secrets, signer).expect("keys");
        ServerLink::open(LinkConfig::new("http://127.0.0.1:9", dir), keys).expect("link")
    }

    pub(super) fn temp_dir(what: &str) -> PathBuf {
        let n = u64::from_be_bytes(crate::identity::random_bytes().expect("rng"));
        std::env::temp_dir().join(format!("synk-link-{what}-{n:016x}"))
    }

    #[tokio::test]
    async fn account_status_is_reported_on_change_and_kept_on_disk() {
        let dir = temp_dir("account");
        let (link, mut rx) = offline_link(&dir);
        assert_eq!(link.account_status(), None);
        let s = &link.shared;
        s.set_account(Some(AccountStatus::Pending));
        s.set_account(Some(AccountStatus::Pending));
        s.set_account(Some(AccountStatus::Approved));
        assert_eq!(
            rx.try_recv().ok(),
            Some(LinkEvent::AccountStatus(AccountStatus::Pending))
        );
        assert_eq!(
            rx.try_recv().ok(),
            Some(LinkEvent::AccountStatus(AccountStatus::Approved))
        );
        assert!(rx.try_recv().is_err(), "no event without a change");
        assert_eq!(
            std::fs::read_to_string(dir.join(ACCOUNT_FILE)).expect("file"),
            "approved"
        );
        // A new link (the next start) knows the status before the server answers.
        drop(link);
        let (again, _rx) = offline_link(&dir);
        assert_eq!(again.account_status(), Some(AccountStatus::Approved));
        // Forgetting it (a new registration) deletes the file and reports nothing.
        again.shared.set_account(None);
        assert_eq!(again.account_status(), None);
        assert!(!dir.join(ACCOUNT_FILE).exists());
        std::fs::write(dir.join(ACCOUNT_FILE), "something-new").expect("write");
        let (third, _rx) = offline_link(&dir);
        assert_eq!(third.account_status(), None, "unknown text is not a status");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn not_approved_maps_to_its_own_error() {
        let e = ApiCallError::Api {
            status: 403,
            code: ApiErrorCode::NotApproved,
            message: "this account is not approved".into(),
            retry_after_secs: None,
        };
        assert!(e.is_not_approved());
        assert!(!e.is_unauthorized());
        assert_eq!(
            LinkError::NotApproved.to_string(),
            "this account is not approved"
        );
    }

    #[test]
    fn link_errors_never_show_secrets() {
        let e = LinkError::Api(ApiCallError::Network("refused".into()));
        assert_eq!(e.to_string(), "cannot reach the server: refused");
        assert_eq!(
            LinkError::Signer(SignError::Cancelled).to_string(),
            "the unlock was cancelled"
        );
    }

    mod pin_order {
        use std::path::Path;
        use std::sync::mpsc;

        use synk_proto::api::Contact;

        use super::*;
        use crate::contacts::{ContactPolicy, PeerStatus};
        use crate::identity::{
            DeviceSigner as _, HoldSecret, LocalIdentity, SoftwareDeviceSigner, TransportSecret,
        };
        use crate::keystore::MemorySecretStore;

        fn temp_dir() -> PathBuf {
            let n = u64::from_be_bytes(crate::identity::random_bytes().expect("rng"));
            let dir = std::env::temp_dir().join(format!("synk-pin-order-{n:016x}"));
            std::fs::create_dir_all(&dir).expect("dir");
            dir
        }

        fn link(dir: &Path) -> (ServerLink, LinkEvents) {
            let secrets = Arc::new(MemorySecretStore::new());
            let signer = Arc::new(SoftwareDeviceSigner::generate().expect("signer"));
            let keys = KeyStore::open(secrets, signer).expect("keys");
            // Nothing listens there: these tests never reach a server.
            ServerLink::open(LinkConfig::new("http://127.0.0.1:9", dir), keys).expect("link")
        }

        fn contact(name: &str, signer: &SoftwareDeviceSigner, generation: u32) -> Contact {
            let id = LocalIdentity::certify(
                signer,
                TransportSecret::generate().expect("t"),
                &HoldSecret::generate().expect("h"),
                generation,
                1,
            )
            .expect("cert");
            Contact {
                username: Username::parse(name).expect("name"),
                device_key: signer.device_key(),
                cert: id.cert().clone(),
                since: 1,
            }
        }

        /// Blocks every pin write until released; reports each write that started.
        fn gate(link: &ServerLink) -> (mpsc::Receiver<()>, mpsc::SyncSender<bool>) {
            let (entered_tx, entered) = mpsc::channel();
            let (release, release_rx) = mpsc::sync_channel::<bool>(4);
            let release_rx = Mutex::new(release_rx);
            *lock(&link.shared.pins.hook) = Some(Arc::new(move || {
                let _ = entered_tx.send(());
                match lock(&release_rx).recv() {
                    Ok(true) => Ok(()),
                    _ => Err(std::io::Error::other("disk full (test)")),
                }
            }));
            (entered, release)
        }

        fn pinned_on_disk(dir: &Path, name: &str) -> Option<DeviceKey> {
            directory::load(&dir.join("contacts.cbor"))
                .contact(&Username::parse(name).expect("name"))
                .map(|c| c.device_key)
        }

        /// Waits (off the async scheduler) until a pin write has started.
        fn wait_entered(entered: &mpsc::Receiver<()>) {
            tokio::task::block_in_place(|| {
                entered
                    .recv_timeout(Duration::from_secs(10))
                    .expect("pin write started")
            });
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_pin_is_on_disk_before_anything_can_use_it() {
            let dir = temp_dir();
            let (link, mut events) = link(&dir);
            let directory = link.directory();
            let (entered, release) = gate(&link);
            let bob = SoftwareDeviceSigner::generate().expect("signer");
            let c1 = contact("bob", &bob, 1);

            // A new contact (invite accept, mutual add, ContactConnected, list).
            let (shared, c) = (link.shared.clone(), c1.clone());
            let task = tokio::spawn(async move { shared.take_contact(&c).await });
            wait_entered(&entered);
            // While the write is in progress nothing knows the contact.
            assert!(link.contact("bob").is_none());
            assert_eq!(directory.pinned_device(&c1.cert.transport_key), None);
            assert_eq!(
                directory.peer_status(&bob.device_key()),
                PeerStatus::NotContact
            );
            assert!(events.try_recv().is_err(), "no event before the write");
            assert_eq!(pinned_on_disk(&dir, "bob"), None);
            release.send(true).expect("release");
            let info = task.await.expect("task").expect("taken");
            assert_eq!(info.device_key, bob.device_key());
            assert_eq!(pinned_on_disk(&dir, "bob"), Some(bob.device_key()));
            assert_eq!(
                directory.pinned_device(&c1.cert.transport_key),
                Some(bob.device_key())
            );
            assert_eq!(events.try_recv().ok(), Some(LinkEvent::ContactsChanged));

            // A failed write changes nothing: carol is neither pinned nor usable.
            let carol = SoftwareDeviceSigner::generate().expect("signer");
            let (shared, cc) = (link.shared.clone(), contact("carol", &carol, 1));
            let task = tokio::spawn(async move { shared.take_contact(&cc).await });
            wait_entered(&entered);
            release.send(false).expect("fail it");
            let r = task.await.expect("task");
            assert!(matches!(r, Err(LinkError::KeyStore(_))), "{r:?}");
            assert!(link.contact("carol").is_none());
            assert_eq!(
                directory.peer_status(&carol.device_key()),
                PeerStatus::NotContact
            );
            assert_eq!(pinned_on_disk(&dir, "carol"), None);

            // A rotated certificate (and its transport key) is used only once on disk.
            let cert2 = contact("bob", &bob, 2).cert;
            let (shared, rotated) = (link.shared.clone(), cert2.clone());
            let task =
                tokio::spawn(
                    async move { shared.update_pins(|st| st.update_cert(&rotated)).await },
                );
            wait_entered(&entered);
            assert_eq!(directory.pinned_device(&cert2.transport_key), None);
            release.send(true).expect("release");
            assert_eq!(task.await.expect("task"), Ok(true));
            assert_eq!(
                directory.pinned_device(&cert2.transport_key),
                Some(bob.device_key())
            );
            let generation = directory::load(&dir.join("contacts.cbor"))
                .contact(&Username::parse("bob").expect("name"))
                .map(|c| c.cert.generation);
            assert_eq!(generation, Some(2));

            // Removal by the person: once gone here, the pin is gone from disk too.
            let shared = link.shared.clone();
            let name = Username::parse("bob").expect("name");
            let task = tokio::spawn(async move { shared.update_pins(|st| st.forget(&name)).await });
            wait_entered(&entered);
            release.send(true).expect("release");
            task.await.expect("task").expect("forget");
            assert!(link.contact("bob").is_none());
            assert_eq!(pinned_on_disk(&dir, "bob"), None);
            let _ = std::fs::remove_dir_all(&dir);
        }

        fn mine_on_disk(dir: &Path, name: &str) -> Option<bool> {
            directory::load(&dir.join("contacts.cbor"))
                .contact(&Username::parse(name).expect("name"))
                .map(|c| c.mine)
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn my_device_flag_is_durable_and_goes_with_the_pin() {
            let dir = temp_dir();
            let (link, mut events) = link(&dir);
            let bob = SoftwareDeviceSigner::generate().expect("signer");
            let c1 = contact("bob", &bob, 1);
            link.shared.take_contact(&c1).await.expect("taken");
            assert_eq!(events.try_recv().ok(), Some(LinkEvent::ContactsChanged));
            assert_eq!(link.contact("bob").map(|c| c.mine), Some(false));

            // Only pinned contacts can be marked.
            assert!(matches!(
                link.set_mine("carol", true).await,
                Err(LinkError::NotAContact(_))
            ));
            assert!(matches!(
                link.set_mine("x", true).await,
                Err(LinkError::InvalidUsername(_))
            ));

            link.set_mine("@Bob", true).await.expect("mark");
            assert_eq!(events.try_recv().ok(), Some(LinkEvent::ContactsChanged));
            assert_eq!(link.contact("bob").map(|c| c.mine), Some(true));
            assert_eq!(mine_on_disk(&dir, "bob"), Some(true));
            // Marking again changes nothing and says nothing.
            link.set_mine("bob", true).await.expect("mark again");
            assert!(events.try_recv().is_err());

            // A restart keeps it (the pins are loaded from disk).
            drop(link);
            let (link, _events) = self::link(&dir);
            assert_eq!(link.contact("bob").map(|c| c.mine), Some(true));
            assert!(link.contacts().contacts.iter().any(|c| c.mine));

            // A newer certificate or a reconnection under the same key keeps it.
            let c2 = contact("bob", &bob, 2);
            link.shared.take_contact(&c2).await.expect("rotated");
            assert_eq!(link.contact("bob").map(|c| c.mine), Some(true));
            link.shared
                .update_pins(|st| {
                    st.remove_device(&bob.device_key());
                })
                .await
                .expect("server removal");
            link.shared.take_contact(&c2).await.expect("back");
            assert_eq!(mine_on_disk(&dir, "bob"), Some(true));

            link.set_mine("bob", false).await.expect("unmark");
            assert_eq!(mine_on_disk(&dir, "bob"), Some(false));
            link.set_mine("bob", true).await.expect("mark");

            // Removing the contact forgets the pin and the flag; a new connection starts
            // unmarked.
            let name = Username::parse("bob").expect("name");
            link.shared
                .update_pins(|st| st.forget(&name))
                .await
                .expect("forget");
            assert_eq!(mine_on_disk(&dir, "bob"), None);
            link.shared.take_contact(&c2).await.expect("again");
            assert_eq!(link.contact("bob").map(|c| c.mine), Some(false));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
