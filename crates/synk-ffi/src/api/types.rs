//! Plain data that crosses the bridge. Only structs and field-less enums (enums with
//! data would need `freezed` on the Dart side), strings, integers, byte lists.
//!
//! Times are Unix milliseconds (`i64`), sizes are bytes (`i64`). Transfer and invite ids
//! are base64url strings. Nothing here carries a private key, a session token, or an
//! invite token except [`InviteView`]'s links, which the person shares on purpose.

/// Settings for [`crate::api::synk::init_engine_platform_keys`] and
/// [`crate::api::synk::init_engine_software_keys`]. A second `init` with an equal
/// config re-attaches to the running engine (hot restart, Android activity
/// recreation); a different config for the same `data_dir` is refused
/// ([`SynkErrorCode::ConfigMismatch`]) until that engine is shut down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SynkConfig {
    /// API base URL, e.g. `https://api.example.com` (`http://` for development).
    pub server_url: String,
    /// The server's relay, e.g. `https://relay.example.com`. `None`: derived from an
    /// `https://api.<domain>` server URL as `https://relay.<domain>`, else direct only.
    pub relay_url: Option<String>,
    /// Public domain for `https://<domain>/i/<token>` invite links (`SYNK_PUBLIC_DOMAIN`);
    /// `None` until the domain exists (the server's link is used if it sends one).
    pub public_domain: Option<String>,
    /// App-private directory: key store, contact pins, transfer state, history.
    pub data_dir: String,
    /// Where received files are saved (Downloads/Synk by default, SPEC §7).
    pub save_dir: String,
    /// The app's version, for diagnostics.
    pub app_version: String,
    /// Trust the operating system's CAs for the API (a local development CA) instead of
    /// the compiled-in roots.
    pub use_system_tls_roots: bool,
    /// Incoming sends larger than this wait for an answer while on mobile data
    /// (SPEC §7: 100 MB). `None` = 100,000,000.
    pub metered_prompt_bytes: Option<i64>,
}

/// Which identity the device has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityKind {
    /// No username yet (first launch, or after a reset).
    Unregistered,
    /// Registered; `username` is set.
    Registered,
    /// The device key was reported permanently invalidated. The keys that depended on
    /// it were deleted; register again (no recovery).
    KeyInvalidated,
}

/// Whether the server lets this account work (PROTOCOL §8.2 "Account approval").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountStatusKind {
    /// Not registered, or not known yet (the server has not answered since an update).
    /// Treated like `Approved` until the server says otherwise.
    Unknown,
    /// Registered; waiting for the person running the server to approve it. Nothing
    /// but the status works; the engine is not running.
    Pending,
    /// Works normally.
    Approved,
    /// Not approved by the person running the server. Reset to start over.
    Rejected,
    /// Switched off by the person running the server.
    Disabled,
}

/// This device's identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityStatus {
    /// Which state.
    pub kind: IdentityKind,
    /// The username, without `@`, when registered.
    pub username: Option<String>,
    /// The account's status on the server (`Unknown` when not registered).
    pub account: AccountStatusKind,
    /// An open username-recovery request ("a recovery request for @name is waiting").
    /// Only while `kind` is `Unregistered`; survives app restarts. Cleared when the
    /// request is approved (the identity becomes `Registered`), rejected, closed, or
    /// cancelled.
    pub pending_recovery: Option<PendingRecoveryView>,
}

/// What the device tells the server about itself, so the administrator can tell whether
/// a recovery request comes from the same device that registered the username. Filled
/// by the platform layer. Text is trimmed and cut to 64 characters by the engine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeviceDescriptor {
    /// `android`, `ios`, `macos`, or `other`.
    pub platform: String,
    /// An id that survives clearing the app's data (Android `ANDROID_ID`, macOS hardware
    /// UUID, iOS a Keychain-kept random id). Never sent: only a hash of it. Empty when
    /// unknown: registration then sends no device record and a recovery request carries
    /// a random fingerprint (so it never falsely matches).
    pub stable_id: String,
    /// Hardware model, e.g. `Pixel 8`.
    pub model: String,
    /// OS and version, e.g. `Android 15`.
    pub os: String,
    /// The name the owner gave the device, e.g. `Sam's phone`.
    pub name: String,
}

impl From<DeviceDescriptor> for synk_core::DeviceDescriptor {
    fn from(d: DeviceDescriptor) -> Self {
        Self {
            platform: d.platform,
            stable_id: d.stable_id,
            model: d.model,
            os: d.os,
            name: d.name,
        }
    }
}

/// An open username-recovery request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRecoveryView {
    /// The username being recovered, without `@`.
    pub username: String,
    /// Unix seconds after which the server drops an unanswered request.
    pub expires_at: i64,
}

/// Where a recovery request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryState {
    /// Waiting for the administrator.
    Pending,
    /// Approved: the username belongs to this device and the account is active
    /// (`IdentityStatus` is `Registered`).
    Approved,
    /// The administrator refused it. The request is cleared; register another name or
    /// ask again.
    Rejected,
    /// Withdrawn, replaced, expired, or unknown to the server. The request is cleared.
    Closed,
}

/// Answer of `recovery_status` and `cancel_recovery`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryProgress {
    /// Where the request stands.
    pub state: RecoveryState,
    /// The username the request was for, without `@`.
    pub username: String,
}

/// Result of [`crate::api::synk::validate_username`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsernameCheck {
    /// The input is a valid username.
    pub valid: bool,
    /// The normalised form (lowercase, no `@`) when valid.
    pub normalized: Option<String>,
    /// Why not, when invalid.
    pub problem: Option<UsernameProblem>,
}

/// Why a username is not valid (SPEC §5: 3–24 characters of `a-z 0-9 . _`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsernameProblem {
    /// Fewer than 3 or more than 24 characters.
    Length,
    /// A character outside `a-z 0-9 . _`.
    Character,
}

/// Connection to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkStateKind {
    /// No server link yet (not registered, or no device key).
    NotStarted,
    /// Connecting.
    Connecting,
    /// Logged in, events connected: contacts and presence are current.
    Online,
    /// The server cannot be reached; retrying.
    Offline,
    /// The server no longer accepts this device (released or replaced): reset and
    /// register again.
    Unauthorised,
    /// Another process with this identity took over the event stream.
    Replaced,
    /// Shut down.
    Stopped,
}

/// Connection to the relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayStateKind {
    /// Not known yet (engine not running).
    Unknown,
    /// No relay configured.
    Disabled,
    /// Connecting.
    Connecting,
    /// Connected: reachable for contacts.
    Connected,
    /// The relay refuses this device (`relay_detail` has the reason).
    Refused,
}

/// Server, relay, and engine state for a connection banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkStatus {
    /// Server link.
    pub state: LinkStateKind,
    /// Relay.
    pub relay: RelayStateKind,
    /// The relay's refusal reason.
    pub relay_detail: Option<String>,
    /// The transfer engine runs (registered and started).
    pub engine_running: bool,
    /// Why the engine could not start (it retries by itself).
    pub engine_error: Option<SynkError>,
}

/// Whether a contact can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactStatusKind {
    /// Transfers allowed.
    Connected,
    /// The username now presents another device key: blocked (key-change warning).
    /// Removing the contact forgets the old key.
    KeyChanged,
    /// No longer connected on the server.
    Removed,
}

/// A connected (or blocked) contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactView {
    /// Username without `@`.
    pub username: String,
    /// Reachable now.
    pub online: bool,
    /// Marked as one of the person's own devices.
    pub is_mine: bool,
    /// Usable or blocked.
    pub status: ContactStatusKind,
    /// Unix milliseconds the connection was made.
    pub since: i64,
}

/// An add the other person has not returned yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingView {
    /// Username without `@`.
    pub username: String,
    /// Unix milliseconds of the add.
    pub since: i64,
}

/// The contact list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactList {
    /// Connected and blocked contacts, by username.
    pub contacts: Vec<ContactView>,
    /// Adds waiting for the other side.
    pub waiting: Vec<WaitingView>,
}

/// Result of adding a contact by username.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddContactResult {
    /// Mutual: connected now.
    pub connected: bool,
    /// The contact when connected.
    pub contact: Option<ContactView>,
}

/// A new invite. The links contain the bearer token: share them, never log them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteView {
    /// For listing and cancelling.
    pub id: String,
    /// `https://<domain>/i/<token>` when a public domain is known.
    pub link: Option<String>,
    /// `synk://i/<token>`.
    pub app_link: String,
    /// Unix milliseconds (7 days after creation).
    pub expires_at: i64,
}

/// An open invite (no token).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteSummaryView {
    /// Id.
    pub id: String,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Unix milliseconds.
    pub expires_at: i64,
}

/// Who an invite connects to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitePreviewView {
    /// The inviter's username.
    pub username: String,
    /// The inviter is already a connected contact.
    pub already_connected: bool,
}

/// Which way the files move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    /// This device sends.
    Outgoing,
    /// This device receives.
    Incoming,
}

/// A send's state in the UI vocabulary (SPEC §7). The same words apply per file
/// ([`FileView::phase`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Outgoing, moving (also hashing and waiting for the receiver to start).
    Sending,
    /// Incoming, moving.
    Receiving,
    /// Not moving; `pause` says why. Resumes from the last verified part.
    Paused,
    /// Outgoing: waiting, encrypted, on the server for the offline receiver
    /// ("Held · N h left": `held_hours_left`).
    Held,
    /// Outgoing, verified and saved by the receiver.
    Delivered,
    /// Incoming, verified and saved here.
    Saved,
    /// The held copy expired on the server. Terminal. Outgoing: unclaimed for 24 h;
    /// "Send again" ([`crate::api::synk::SynkEngine::send_again`]) issues a new send.
    /// Incoming: the copy expired while it was being fetched; partial data removed.
    Expired,
    /// Stopped by an error; `error_code` says which.
    Failed,
    /// Cancelled by a person (`by_peer` says who).
    Cancelled,
}

/// Why a send is paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseKind {
    /// Not paused.
    None,
    /// No connection to the other device; reconnects by itself.
    Offline,
    /// Paused on this device.
    User,
    /// Paused on the other device.
    PeerPaused,
    /// Incoming over the mobile-data limit: waiting for Wi-Fi or for the person to
    /// accept (`needs_decision`).
    WaitingForWifi,
    /// The receiver is low on storage.
    LowStorage,
    /// A retryable error (`error_code`); retried by itself.
    Error,
}

/// How the bytes travel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    /// Not known yet.
    Unknown,
    /// A direct path.
    Direct,
    /// Through the Synk relay.
    Relayed,
    /// Through the server's hold store, end-to-end encrypted (the receiver is
    /// offline, or fetches what was held for it).
    Held,
}

/// A send's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferStatus {
    /// The state word.
    pub phase: Phase,
    /// Why it is paused (`None` unless `phase` is `Paused`).
    pub pause: PauseKind,
    /// Stable snake_case error code (`not_contact`, `source_changed`, `storage_full`,
    /// `interrupted`, …) for `Failed` and `Paused`/`Error`.
    pub error_code: Option<String>,
    /// User-safe text for `error_code` (e.g. `quota_exceeded` names the server's 5 GB
    /// per file and 20 GB per sender hold limits). Never keys, tokens, or paths.
    pub error_message: Option<String>,
    /// `Cancelled` (or paused) on the other device.
    pub by_peer: bool,
    /// `Held`: hours until the server deletes the copy.
    pub held_hours_left: Option<u32>,
    /// Incoming send waiting for the mobile-data answer: `accept` or `decline`.
    pub needs_decision: bool,
    /// Failed because of a key change or a removed contact (show the warning).
    pub key_warning: bool,
}

/// One file of a send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileView {
    /// Position in the send.
    pub index: u32,
    /// Display name (sanitised on the receiver).
    pub name: String,
    /// Bytes.
    pub size: i64,
    /// State word for this file.
    pub phase: Phase,
    /// `Held`: hours left.
    pub held_hours_left: Option<u32>,
    /// Error code when this file failed on its own.
    pub error_code: Option<String>,
    /// User-safe text for `error_code`.
    pub error_message: Option<String>,
    /// Verified bytes of this file. The engine reports progress per send; while the
    /// send moves, its verified bytes are attributed to unfinished files in order, so
    /// this is an estimate until the file is done.
    pub done_bytes: i64,
    /// Incoming: where it was saved.
    pub saved_path: Option<String>,
}

/// One send (one or more files plus an optional note).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferView {
    /// Transfer id (base64url).
    pub id: String,
    /// The other device's username (`None` if unknown, e.g. a removed contact).
    pub peer: Option<String>,
    /// Outgoing or incoming.
    pub direction: TransferDirection,
    /// State.
    pub status: TransferStatus,
    /// Files in send order.
    pub files: Vec<FileView>,
    /// The note sent with the files.
    pub note: Option<String>,
    /// Current (or last) route.
    pub route: RouteKind,
    /// Verified bytes.
    pub done_bytes: i64,
    /// Total bytes.
    pub total_bytes: i64,
    /// Unix milliseconds the send first appeared on this device.
    pub created_at: i64,
    /// Unix milliseconds of the last change.
    pub updated_at: i64,
    /// Unix milliseconds it ended.
    pub finished_at: Option<i64>,
    /// The engine is working on it in this run (false for history).
    pub live: bool,
    /// Outgoing, ended without delivery, source files known: "Send again" works.
    pub can_send_again: bool,
    /// Received from a guest (a sender without Synk, SPEC §4 "Guest receive"): `peer`
    /// is `None`, the label is "Guest · Not verified", the route is Direct, and
    /// pause, cancel and send again do not apply.
    pub is_guest: bool,
    /// The album the send is filed in (base64url), if any.
    pub album_id: Option<String>,
    /// Outgoing: a copy sent to another member of `album_id` because the person sent
    /// into the album; chats do not show it.
    pub album_only: bool,
}

/// A shared album (SPEC §7 "Albums").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumView {
    /// Album id (base64url).
    pub id: String,
    /// 1 to 40 characters.
    pub name: String,
    /// The owner's username.
    pub owner: String,
    /// Usernames, the owner included. May name people who are not contacts here.
    pub members: Vec<String>,
    /// Pinned on this device (a local preference, at most 2).
    pub pinned: bool,
    /// Unix milliseconds.
    pub created_at: i64,
}

/// Telemetry for Transfer details.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferDetails {
    /// The send.
    pub transfer: TransferView,
    /// Smoothed verified bytes per second while moving.
    pub speed_bytes_per_sec: Option<f64>,
    /// Seconds left: hidden for the first seconds of a moving stretch, then the
    /// smoothed recent speed blended with the average since start (or since the last
    /// route change). Shown beside `route`.
    pub eta_secs: Option<i64>,
    /// Current route.
    pub route: RouteKind,
    /// Unix milliseconds the route last changed.
    pub route_since: Option<i64>,
    /// Leaf bytes moved in this run, uncompressed.
    pub raw_bytes: Option<i64>,
    /// The same bytes as they went over the network.
    pub wire_bytes: Option<i64>,
    /// Bytes compression saved in this run.
    pub compression_saved_bytes: Option<i64>,
    /// Held route: bytes uploaded to (outgoing) or downloaded from (incoming) the
    /// server's hold store.
    pub hold_done_bytes: Option<i64>,
    /// Held route: bytes to move through the hold store.
    pub hold_total_bytes: Option<i64>,
    /// Held: Unix milliseconds the server deletes the held copy.
    pub held_expires_at: Option<i64>,
    /// Verified bytes.
    pub verified_bytes: i64,
    /// Verified 256 KiB parts (resume never re-sends these).
    pub verified_parts: i64,
    /// Parts in total.
    pub total_parts: i64,
    /// Milliseconds from the start of this run to the first verified bytes (hashing,
    /// offer, connecting). Seen in this run only; the engine reports no stage timings.
    pub preparing_ms: Option<i64>,
    /// Milliseconds from the first to the last verified byte (this run).
    pub sending_ms: Option<i64>,
    /// Milliseconds from the last verified byte to Delivered/Saved: final checks, save
    /// and the receiver's confirmation (this run). Verification itself happens per
    /// part while sending.
    pub finishing_ms: Option<i64>,
}

/// What an [`AppEvent`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEventKind {
    /// `transfer` was added or changed.
    TransferUpdated,
    /// `transfer_id` was removed (history deleted).
    TransferRemoved,
    /// `contacts` is the new contact list.
    ContactsChanged,
    /// `username` came online.
    ContactOnline,
    /// `username` went offline.
    ContactOffline,
    /// `username` presents another device key: blocked (SPEC §5 warning).
    KeyChanged,
    /// `link` is the new server/relay/engine state.
    LinkChanged,
    /// `identity` changed (registered, reset, account status).
    IdentityChanged,
    /// The device key was invalidated; the identity was reset (`identity`).
    IdentityInvalidated,
    /// Events were dropped (the app did not keep up): take a new snapshot.
    Resync,
    /// `guest_offer`: a guest's batch waits for Allow or Decline.
    GuestWaiting,
    /// `guest_batch`: a waiting batch is gone without an answer (timed out, the guest
    /// cancelled, or the link stopped).
    GuestGone,
    /// The guest link ended (stopped, window over with nothing active, or the network
    /// went away).
    GuestEnded,
    /// `album` was added or changed.
    AlbumUpdated,
    /// `album_id` is gone from this device (left, or deleted by its owner).
    AlbumRemoved,
}

/// One UI event. Fields other than `kind` and `seq` are set as `kind` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEvent {
    /// What happened.
    pub kind: AppEventKind,
    /// Increases with every event; a snapshot carries the `seq` it includes, so events
    /// with `seq <= snapshot.seq` are already in it.
    pub seq: i64,
    /// `TransferUpdated`.
    pub transfer: Option<TransferView>,
    /// `TransferRemoved`.
    pub transfer_id: Option<String>,
    /// `ContactsChanged`.
    pub contacts: Option<ContactList>,
    /// `ContactOnline`, `ContactOffline`, `KeyChanged`.
    pub username: Option<String>,
    /// `LinkChanged`.
    pub link: Option<LinkStatus>,
    /// `IdentityChanged`, `IdentityInvalidated`.
    pub identity: Option<IdentityStatus>,
    /// `GuestWaiting`.
    pub guest_offer: Option<GuestOfferView>,
    /// `GuestGone`: the batch id.
    pub guest_batch: Option<String>,
    /// `AlbumUpdated`.
    pub album: Option<AlbumView>,
    /// `AlbumRemoved`.
    pub album_id: Option<String>,
}

/// A running guest-receive link (SPEC §4 "Guest receive"). The link is a secret (its
/// token and key give anyone who holds it the right to send): show it to the owner
/// only, never log it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestLinkView {
    /// `http://<local address>:<port>/g/<token>#k=<key>`.
    pub link: String,
    /// Seconds left in which new batches may start, when this was read.
    pub window_left_secs: u32,
}

/// One file of a waiting batch: the cleaned name and the declared size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFileView {
    /// Cleaned name (no control or bidirectional characters).
    pub name: String,
    /// Declared bytes.
    pub size: i64,
}

/// What the owner is asked to allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestOfferView {
    /// To pass to `guest_allow` / `guest_decline`.
    pub batch: String,
    /// The guest's own claim of its device, cleaned. Show it as a claim.
    pub device: String,
    /// The sender's network address.
    pub from: String,
    /// Files in order.
    pub files: Vec<GuestFileView>,
    /// Total declared bytes.
    pub total_bytes: i64,
}

/// The guest link now: nothing (`link` is `None`) or a running link, and the batches
/// waiting for an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestStatusView {
    /// The running link.
    pub link: Option<GuestLinkView>,
    /// Batches waiting for Allow or Decline.
    pub waiting: Vec<GuestOfferView>,
}

/// Everything the UI shows, at once (on start and after a re-attach).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSnapshot {
    /// Events up to this `seq` are included.
    pub seq: i64,
    /// Identity.
    pub identity: IdentityStatus,
    /// Server, relay, engine.
    pub link: LinkStatus,
    /// Contacts.
    pub contacts: ContactList,
    /// Every send: running ones and history, oldest first.
    pub transfers: Vec<TransferView>,
    /// Albums this device is in.
    pub albums: Vec<AlbumView>,
    /// The platform reported a metered network.
    pub metered: bool,
}

/// About a handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineInfo {
    /// This `init` found the engine already running and attached to it.
    pub reattached: bool,
    /// Software device key and unencrypted key files (development only).
    pub insecure_software_keys: bool,
    /// `synk-core` version string.
    pub engine_version: String,
    /// From the config.
    pub app_version: String,
}

/// Stable error codes. Dart maps these to user-facing text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SynkErrorCode {
    /// A third album cannot be pinned (at most 2).
    AlbumPinLimit,
    /// Not allowed in this album: not its owner, not a member, or a person who is not a
    /// contact.
    AlbumNotAllowed,
    /// An album name has 1 to 40 characters.
    InvalidAlbumName,
    /// No such album.
    UnknownAlbum,
    /// Guest receive: this device is not on a local network (no Wi-Fi or Ethernet with
    /// a private address).
    NoLocalNetwork,
    /// Guest receive: not enough free space for the batch.
    StorageFull,
    /// Not a valid username.
    InvalidUsername,
    /// Someone else has this username.
    UsernameTaken,
    /// Recovery: nobody has this username; register it instead.
    UsernameNotTaken,
    /// A recovery request is already open on this device: wait for the administrator or
    /// cancel it first.
    RecoveryPending,
    /// There is no open recovery request.
    NoRecovery,
    /// Register first.
    NotRegistered,
    /// Already registered (reset first).
    AlreadyRegistered,
    /// The server no longer accepts this device.
    Unauthorised,
    /// The account is not approved (pending, rejected, or disabled): see
    /// `IdentityStatus::account`.
    NotApproved,
    /// The person cancelled the unlock prompt.
    UnlockCancelled,
    /// The device key is gone for good; the identity was reset.
    KeyInvalidated,
    /// The device key (or the key-wrapping key) cannot be used right now.
    KeyUnavailable,
    /// Signing failed.
    SignerFailed,
    /// The key store failed (including the platform failing to create, store, or read
    /// the device key).
    KeyStore,
    /// Not a connected contact.
    NotAContact,
    /// The contact presents another device key: blocked.
    KeyChanged,
    /// The server sent a certificate that does not verify.
    BadCertificate,
    /// Not an invite link.
    BadInvite,
    /// The invite was used, cancelled, or expired.
    InviteUnavailable,
    /// The request expired before it was signed (slow unlock); try again.
    ChallengeExpired,
    /// The server cannot be reached.
    ServerUnreachable,
    /// Too many requests; `retry_after_secs`.
    RateLimited,
    /// The server answered with an error.
    ServerError,
    /// A send needs at least one file.
    NoFiles,
    /// Too many files in one send.
    TooManyFiles,
    /// The note is over 500 characters.
    NoteTooLong,
    /// A name chosen for a file to send is not allowed (empty, a path separator or
    /// control character, too long, or a changed extension).
    InvalidFileName,
    /// A file to send cannot be read.
    FileUnreadable,
    /// No such transfer.
    UnknownTransfer,
    /// Not possible in the transfer's state (e.g. deleting a running send).
    NotAllowed,
    /// The engine is not running (not registered yet, or it could not start).
    EngineNotRunning,
    /// The network endpoint could not start.
    NetworkUnavailable,
    /// Local storage failed.
    Storage,
    /// A bad argument.
    InvalidArgument,
    /// An engine for this data directory runs with another config.
    ConfigMismatch,
    /// Software keys are compiled out of this build.
    InsecureKeysDisabled,
    /// Shut down.
    ShutDown,
    /// Unexpected failure (including a caught panic).
    Internal,
}

/// The error of every bridge call: a stable code and a message safe to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SynkError {
    /// Stable code.
    pub code: SynkErrorCode,
    /// User-safe text (never keys, tokens, or signatures).
    pub message: String,
    /// `RateLimited`: seconds to wait.
    pub retry_after_secs: Option<u32>,
}

// ---- Platform keys: Rust calls these Dart callbacks (task 14 implements them). ----

/// State of the hardware device key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKeyState {
    /// The key exists; `public_key` is its 65-byte uncompressed SEC1 P-256 point.
    Ready,
    /// No key yet (asked with `create = false`).
    Missing,
    /// The key is permanently invalidated (e.g. passcode removed).
    Invalidated,
    /// The device cannot authenticate the user at all (no screen lock or login
    /// password), so no key can be used.
    Unavailable,
    /// Creating, storing, or reading the key failed (platform or keychain error);
    /// `detail` says why.
    Failed,
}

/// Answer of the `device_key(create)` callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceKeyAnswer {
    /// State.
    pub state: DeviceKeyState,
    /// `Ready`: the public key (65 bytes, uncompressed SEC1).
    pub public_key: Option<Vec<u8>>,
    /// Diagnostic text (no key material).
    pub detail: Option<String>,
}

/// What a signature is for (shown in the unlock prompt).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignPurposeKind {
    /// Registering a username.
    Register,
    /// Replacing the transport and hold keys.
    RotateKeys,
}

/// Argument of the `sign` callback: sign every message after at most one unlock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignRequest {
    /// Why.
    pub purpose: SignPurposeKind,
    /// Messages to sign (ECDSA P-256 / SHA-256), in order.
    pub messages: Vec<Vec<u8>>,
}

/// How a `sign` callback ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignOutcome {
    /// `signatures` holds one ASN.1 DER signature per message.
    Signed,
    /// The person cancelled the unlock.
    Cancelled,
    /// The key is permanently invalidated.
    Invalidated,
    /// Not possible right now.
    Unavailable,
    /// Other failure.
    Failed,
}

/// Answer of the `sign` callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignAnswer {
    /// Outcome.
    pub outcome: SignOutcome,
    /// `Signed`: one DER signature per message, in order.
    pub signatures: Vec<Vec<u8>>,
    /// Diagnostic text (no key material).
    pub detail: Option<String>,
}

/// How a `wrap` / `unwrap` callback ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretOutcome {
    /// `bytes` holds the result.
    Ok,
    /// The wrapping key cannot be used right now (e.g. before first unlock).
    Unavailable,
    /// The wrapping key is gone for good: the wrapped item is unreadable.
    Invalidated,
    /// Other failure.
    Failed,
}

/// Answer of the `wrap` / `unwrap` callbacks. `Debug` never shows the bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretAnswer {
    /// Outcome.
    pub outcome: SecretOutcome,
    /// `Ok`: the wrapped (or unwrapped) bytes.
    pub bytes: Option<Vec<u8>>,
    /// Diagnostic text (never the bytes).
    pub detail: Option<String>,
}
