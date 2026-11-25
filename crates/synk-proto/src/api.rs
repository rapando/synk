//! Client ↔ server API (`docs/PROTOCOL.md` §8): HTTPS, JSON bodies, binary bodies for
//! held-file objects. Times are Unix seconds (UTC). Byte values are unpadded base64url.
//!
//! Every endpoint except the challenge requests and `register`/`login` needs
//! `Authorization: Bearer <SessionToken>`. Every request carries the
//! [`PROTOCOL_HEADER`] with [`crate::PROTOCOL_VERSION`]. Secrets (invite tokens) travel
//! in bodies, never in paths or query strings, so they never reach access logs.

use serde::{Deserialize, Serialize};

use crate::bytes::ByteBuf;
use crate::chunking::IndexSet;
use crate::identity::{DeviceCert, DeviceKey, EcdsaSignature, Ed25519Signature, TransportKey};
use crate::ids::{
    ChallengeId, DeviceFingerprint, HoldId, InviteId, InviteToken, Nonce, RecoveryId,
    RecoveryToken, SessionToken, TransferId,
};
use crate::username::Username;

/// Request header carrying the client's protocol version.
pub const PROTOCOL_HEADER: &str = "synk-protocol";
/// `Content-Type` for held-file objects.
pub const OCTET_STREAM: &str = "application/octet-stream";

/// Endpoint paths. `{…}` segments are base64url ids or keys.
pub mod paths {
    /// `POST` [`super::RegisterChallengeRequest`] → [`super::ChallengeResponse`].
    pub const REGISTER_CHALLENGE: &str = "/v1/register/challenge";
    /// `POST` [`super::RegisterRequest`] → [`super::SessionResponse`].
    pub const REGISTER: &str = "/v1/register";
    /// `POST` [`super::LoginChallengeRequest`] → [`super::ChallengeResponse`].
    pub const LOGIN_CHALLENGE: &str = "/v1/login/challenge";
    /// `POST` [`super::LoginRequest`] → [`super::SessionResponse`].
    pub const LOGIN: &str = "/v1/login";
    /// `POST` (empty) → [`super::ChallengeResponse`]. Authenticated.
    pub const CERT_CHALLENGE: &str = "/v1/certs/challenge";
    /// `POST` [`super::RotateCertRequest`] → 204. Authenticated.
    pub const CERT: &str = "/v1/certs";
    /// `GET` → [`super::ContactList`]; `POST` [`super::AddContactRequest`] →
    /// [`super::AddContactResponse`].
    pub const CONTACTS: &str = "/v1/contacts";
    /// `POST` [`super::RemoveContactRequest`] → 204: removes a connected contact (both
    /// edges) or withdraws a waiting add. Username in the body, not the path.
    pub const CONTACT_REMOVE: &str = "/v1/contacts/remove";
    /// `GET` → [`super::InviteList`]; `POST` (empty) → [`super::CreateInviteResponse`].
    pub const INVITES: &str = "/v1/invites";
    /// `DELETE /v1/invites/{invite_id}` → 204.
    pub const INVITE: &str = "/v1/invites/{invite_id}";
    /// `POST` [`super::InviteTokenRequest`] → [`super::InvitePreview`].
    pub const INVITE_PREVIEW: &str = "/v1/invites/preview";
    /// `POST` [`super::InviteTokenRequest`] → [`super::AcceptInviteResponse`].
    pub const INVITE_ACCEPT: &str = "/v1/invites/accept";
    /// `PUT` [`super::PublishPresenceRequest`] → 204.
    pub const PRESENCE: &str = "/v1/presence";
    /// `GET /v1/presence/{device_key}` → [`super::PresenceResponse`] (contacts only).
    pub const CONTACT_PRESENCE: &str = "/v1/presence/{device_key}";
    /// `GET` WebSocket upgrade; server sends [`super::ServerEvent`] JSON text frames.
    /// The session goes in the upgrade request's `Authorization: Bearer` header (never in
    /// the URL); the first frame is [`super::ServerEvent::PresenceSnapshot`]. The server
    /// closes with one of [`super::event_close`] when the client must act.
    pub const EVENTS: &str = "/v1/events";
    /// `POST` [`super::CreateHoldRequest`] → [`super::HoldStatus`];
    /// `GET ?role=receiver|sender` → [`super::HoldList`].
    pub const HOLDS: &str = "/v1/holds";
    /// `GET` → [`super::HoldStatus`]; `DELETE` (sender) → 204.
    pub const HOLD: &str = "/v1/holds/{hold_id}";
    /// `PUT` / `GET` the CBOR `HeldHeaderEnvelope` (octet-stream).
    pub const HOLD_HEADER: &str = "/v1/holds/{hold_id}/header";
    /// `PUT` / `GET` one segment's ciphertext (octet-stream; `GET` honours `Range`).
    pub const HOLD_CHUNK: &str = "/v1/holds/{hold_id}/chunks/{index}";
    /// `POST` (sender, empty) → [`super::HoldStatus`]; starts the 24 h clock.
    pub const HOLD_COMPLETE: &str = "/v1/holds/{hold_id}/complete";
    /// `POST` (receiver, [`super::HoldDeliveredRequest`] with its signed receipt) → 204;
    /// deletes the stored objects at once.
    pub const HOLD_DELIVERED: &str = "/v1/holds/{hold_id}/delivered";
    /// `PUT` [`super::PushTokenRequest`] → 204; `DELETE` → 204.
    pub const PUSH_TOKEN: &str = "/v1/push-token";
    /// `GET` → [`super::MeResponse`]: the caller's username and account status.
    /// Authenticated; answers for every account status.
    pub const ME: &str = "/v1/me";
    /// `POST` [`super::TransferReportRequest`] → 204. Authenticated, approved accounts
    /// only; the admin dashboard's Transfers page reads these reports.
    pub const TRANSFER_REPORT: &str = "/v1/transfers/report";
    /// `POST` [`super::RegisterChallengeRequest`] → [`super::ChallengeResponse`]: step 1
    /// of username recovery. No session; rate-limited by IP.
    pub const RECOVER_CHALLENGE: &str = "/v1/recover/challenge";
    /// `POST` [`super::RecoverRequest`] → [`super::RecoverResponse`]: asks the
    /// administrator to give a taken username to the calling (new) device key.
    pub const RECOVER: &str = "/v1/recover";
    /// `POST` [`super::RecoverClaim`] → [`super::RecoverStatusResponse`]. The claim token
    /// is the credential.
    pub const RECOVER_STATUS: &str = "/v1/recover/status";
    /// `POST` [`super::RecoverClaim`] → 204: withdraws an open request (idempotent).
    pub const RECOVER_CANCEL: &str = "/v1/recover/cancel";
}

/// What the app tells the server about the hardware it runs on, so the administrator can
/// tell whether a recovery request comes from the same device that registered the
/// username. It is advisory: a modified client can send anything, so the administrator
/// decides. Every string is trimmed and at most [`DeviceInfo::MAX_TEXT`] characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// `SHA-256("synk-device-fingerprint-v1" ‖ 0x00 ‖ platform ‖ 0x00 ‖ stable_id)`.
    /// `stable_id` is what survives clearing the app's data on that platform (Android
    /// `ANDROID_ID`, macOS hardware UUID, iOS a Keychain-kept random id); it never
    /// leaves the device.
    pub fingerprint: DeviceFingerprint,
    /// `android`, `ios`, `macos`, or `other`.
    pub platform: String,
    /// Hardware model, for example `Pixel 8` or `Mac14,2`.
    pub model: String,
    /// OS and version, for example `Android 15`.
    pub os: String,
    /// The name the owner gave the device, for example `Sam's phone`.
    pub name: String,
}

impl DeviceInfo {
    /// Longest accepted `model`, `os`, `name`, and `platform` (characters).
    pub const MAX_TEXT: usize = 64;
}

/// Step 2 of username recovery: the registration proof for the *new* device key, plus
/// what the administrator needs to judge the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverRequest {
    /// From `POST /v1/recover/challenge`.
    pub challenge_id: ChallengeId,
    /// The taken username to recover.
    pub username: Username,
    /// Generation 1 certificate for the new device key.
    pub cert: DeviceCert,
    /// Device-key signature over `identity::registration_proof_bytes` (the same proof as
    /// registration; the challenge's purpose keeps the two apart).
    pub proof: EcdsaSignature,
    /// The new device. Required: the comparison is the point of the request.
    pub device: DeviceInfo,
}

/// An open recovery request: keep both values, they are the only way to ask about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverResponse {
    /// For the dashboard and status calls.
    pub recovery_id: RecoveryId,
    /// The claim secret.
    pub token: RecoveryToken,
    /// Unix seconds after which an unanswered request is dropped.
    pub expires_at: i64,
}

/// Status and cancel calls of a recovery request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverClaim {
    /// From [`RecoverResponse`].
    pub recovery_id: RecoveryId,
    /// From [`RecoverResponse`].
    pub token: RecoveryToken,
}

/// Where a recovery request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryStatus {
    /// Waiting for the administrator.
    Pending,
    /// Approved: the username now belongs to the requesting device key. Log in as usual.
    Approved,
    /// The administrator refused it.
    Rejected,
    /// Withdrawn by the device, replaced by an approved request for the same username,
    /// or not answered in time.
    Closed,
    /// A status this version does not know (treated like `Pending`).
    #[serde(other)]
    Unknown,
}

/// Answer of `POST /v1/recover/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverStatusResponse {
    /// Current status.
    pub status: RecoveryStatus,
}

/// Step 1 of registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterChallengeRequest {
    /// Wanted username.
    pub username: Username,
    /// The hardware key that will own it.
    pub device_key: DeviceKey,
}

/// A challenge to sign. Single use; expires after about a minute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeResponse {
    /// Echo in the follow-up request.
    pub challenge_id: ChallengeId,
    /// Bytes to include in the signed proof.
    pub nonce: Nonce,
    /// Unix seconds.
    pub expires_at: i64,
}

/// Step 2 of registration: proof of the device key plus the first certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterRequest {
    /// From the challenge.
    pub challenge_id: ChallengeId,
    /// Same as in the challenge request.
    pub username: Username,
    /// Generation 1 certificate for this device key.
    pub cert: DeviceCert,
    /// Device-key signature over `identity::registration_proof_bytes`.
    pub proof: EcdsaSignature,
    /// The hardware this runs on, kept so a later recovery request can be compared with
    /// it. Absent from older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceInfo>,
}

/// Login step 1, by transport key (background-capable; see PROTOCOL.md §3.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginChallengeRequest {
    /// Current certified transport key.
    pub transport_key: TransportKey,
}

/// Login step 2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRequest {
    /// From the challenge.
    pub challenge_id: ChallengeId,
    /// Same as in the challenge request.
    pub transport_key: TransportKey,
    /// Transport-key signature over `identity::login_proof_bytes`.
    pub signature: Ed25519Signature,
}

/// A session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionResponse {
    /// Bearer token.
    pub session: SessionToken,
    /// Unix seconds.
    pub expires_at: i64,
    /// The account's username.
    pub username: Username,
    /// The certificate the server holds for this device.
    pub cert: DeviceCert,
}

/// Whether an account may use the server (PROTOCOL §8.2 "Account approval"). Only an
/// `Approved` account can add contacts, use invites, publish presence, hold files, or
/// connect to the relay; the others get `403` [`ApiErrorCode::NotApproved`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    /// Registered; waiting for the server's administrator.
    Pending,
    /// May use the server.
    Approved,
    /// The administrator did not approve it.
    Rejected,
    /// Approved before, now switched off by the administrator.
    Disabled,
    /// A status this version does not know (treated like `Pending`).
    #[serde(other)]
    Unknown,
}

impl AccountStatus {
    /// The wire name (`pending`, `approved`, `rejected`, `disabled`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Disabled => "disabled",
            Self::Unknown => "unknown",
        }
    }

    /// Parses a wire name; anything else is `Unknown`.
    pub fn from_name(name: &str) -> Self {
        match name {
            "pending" => Self::Pending,
            "approved" => Self::Approved,
            "rejected" => Self::Rejected,
            "disabled" => Self::Disabled,
            _ => Self::Unknown,
        }
    }
}

/// `GET /v1/me`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeResponse {
    /// The account's username.
    pub username: Username,
    /// Its status.
    pub status: AccountStatus,
}

/// Replace the certificate (new transport and/or hold key). Needs the device key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotateCertRequest {
    /// From `POST /v1/certs/challenge`.
    pub challenge_id: ChallengeId,
    /// New certificate; `generation` must be higher than the stored one.
    pub cert: DeviceCert,
    /// Device-key signature over `identity::rotation_proof_bytes`.
    pub proof: EcdsaSignature,
}

/// Connection state of a contact edge, from the caller's side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactState {
    /// The caller added the other person; they have not added the caller.
    Waiting,
    /// Mutual add or accepted invite: transfers allowed.
    Connected,
}

/// Add a contact by username.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddContactRequest {
    /// Who.
    pub username: Username,
}

/// Result of an add. To resist enumeration the response is `Waiting` whether or not
/// the username exists, unless the add completes a mutual pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddContactResponse {
    /// New state of the edge.
    pub state: ContactState,
    /// Present when `state` is `Connected`.
    #[serde(default)]
    pub contact: Option<Contact>,
}

/// Remove a connected contact or withdraw a waiting add.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveContactRequest {
    /// Who.
    pub username: Username,
}

/// A connected contact (mutual add or accepted invite).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    /// Username.
    pub username: Username,
    /// Their device key; the client pins it when the contact first appears.
    pub device_key: DeviceKey,
    /// Their current certificate.
    pub cert: DeviceCert,
    /// Unix seconds the connection was made.
    pub since: i64,
}

/// An add the caller made that the other side has not returned. Carries no key, so a
/// waiting entry reveals nothing about whether the username exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingAdd {
    /// Who the caller added.
    pub username: Username,
    /// Unix seconds of the add.
    pub since: i64,
}

/// The caller's connected contacts and outgoing adds still waiting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactList {
    /// Connected contacts.
    pub contacts: Vec<Contact>,
    /// Waiting adds.
    #[serde(default)]
    pub waiting: Vec<WaitingAdd>,
}

/// A new invite. The token is shown once; the server keeps only its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateInviteResponse {
    /// For listing and cancelling.
    pub invite_id: InviteId,
    /// Bearer secret.
    pub token: InviteToken,
    /// Unix seconds (7 days after creation).
    pub expires_at: i64,
    /// `https://<domain>/i/<token>` when a public domain is configured.
    #[serde(default)]
    pub link: Option<String>,
    /// `synk://i/<token>`.
    pub app_link: String,
}

/// An open invite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteSummary {
    /// Id.
    pub invite_id: InviteId,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds.
    pub expires_at: i64,
}

/// The caller's open invites (unused, unexpired, not cancelled).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteList {
    /// Invites.
    pub invites: Vec<InviteSummary>,
}

/// An invite token in a request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteTokenRequest {
    /// The bearer secret from the link.
    pub token: InviteToken,
}

/// Who an invite connects to, for the confirmation screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitePreview {
    /// Inviter's username.
    pub username: Username,
    /// Inviter's device key; the client pins it if the invite is accepted.
    pub device_key: DeviceKey,
    /// Inviter's current certificate (verifies under `device_key`).
    pub cert: DeviceCert,
}

/// Invite accepted: both sides are connected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptInviteResponse {
    /// The inviter, now connected.
    pub contact: Contact,
}

/// How to reach a device: its iroh endpoint id plus hints. Peers dial the id; the
/// relay URL and direct addresses only speed up the first packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAddr {
    /// Iroh endpoint id.
    pub transport_key: TransportKey,
    /// Home relay URL.
    #[serde(default)]
    pub relay_url: Option<String>,
    /// Direct UDP socket addresses (`ip:port`), LAN and public.
    #[serde(default)]
    pub direct_addrs: Vec<String>,
}

/// Publish the caller's current addressing (on start and whenever it changes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishPresenceRequest {
    /// Current address.
    pub addr: PeerAddr,
}

/// A connected contact's reachability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceResponse {
    /// Whose.
    pub device_key: DeviceKey,
    /// Connected to the relay now.
    pub online: bool,
    /// When online: the last address the device published for its current transport key,
    /// or, if it published none, its transport key and the server's relay URL.
    #[serde(default)]
    pub addr: Option<PeerAddr>,
}

/// WebSocket close codes the server uses on [`paths::EVENTS`] (application range).
/// Any other close (network loss, 1001 on server shutdown): reconnect with backoff.
pub mod event_close {
    /// The session expired, was deleted, or the device was released: log in again,
    /// then reconnect.
    pub const SESSION_ENDED: u16 = 4001;
    /// The client did not read its events fast enough and some were dropped: reconnect
    /// at once (the new connection starts with a fresh snapshot).
    pub const TOO_SLOW: u16 = 4008;
    /// A newer event connection of the same device replaced this one: do not reconnect.
    pub const REPLACED: u16 = 4009;
}

/// Server → client events on the WebSocket at [`paths::EVENTS`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    /// A connected contact came online or changed address.
    ContactOnline {
        /// Whose.
        device_key: DeviceKey,
        /// Where.
        addr: PeerAddr,
    },
    /// A connected contact went offline.
    ContactOffline {
        /// Whose.
        device_key: DeviceKey,
    },
    /// A contact became connected (mutual add or invite accepted).
    ContactConnected {
        /// The contact.
        contact: Contact,
    },
    /// A contact edge was removed.
    ContactRemoved {
        /// Whose.
        device_key: DeviceKey,
    },
    /// A contact rotated its certificate.
    ContactCertRotated {
        /// The new certificate.
        cert: DeviceCert,
    },
    /// A held file for the caller finished uploading.
    HoldReady {
        /// The hold.
        hold: HoldStatus,
    },
    /// The receiver confirmed a hold the caller sent.
    HoldDelivered {
        /// The hold.
        hold_id: HoldId,
        /// The receiver's signed receipt (CBOR [`crate::hold::HoldReceipt`]), as it
        /// was uploaded. The sender marks the file delivered only if it verifies.
        #[serde(default)]
        receipt: Option<ByteBuf>,
    },
    /// A hold the caller sent expired unclaimed.
    HoldExpired {
        /// The hold.
        hold_id: HoldId,
    },
    /// First frame of every event connection: the presence of every connected contact
    /// at that moment (offline ones too). The client replaces its presence cache with
    /// it; later `ContactOnline` / `ContactOffline` events update it. Events missed while
    /// disconnected are not replayed, so a client also re-reads `GET /v1/contacts`
    /// after connecting.
    PresenceSnapshot {
        /// One entry per connected contact.
        contacts: Vec<PresenceResponse>,
    },
    /// The caller's account status changed (approved, rejected, disabled, enabled
    /// again). Event connections are open to accounts of every status, so a pending
    /// device hears its approval here.
    AccountStatus {
        /// The new status.
        status: AccountStatus,
    },
    /// An event this version does not know.
    #[serde(other)]
    Unknown,
}

/// Start a held file. Quotas are checked here, before any data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateHoldRequest {
    /// Receiver; must be a connected contact of the caller.
    pub receiver_device_key: DeviceKey,
    /// Plaintext file size in bytes.
    pub size: u64,
    /// Leaf size (`log2`); with `size` it fixes every segment's ciphertext length.
    pub leaf_log2: u8,
    /// Length of the header envelope that will be uploaded.
    pub header_len: u32,
}

/// Lifecycle of a hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldState {
    /// Upload in progress (dropped after 24 h without activity).
    Uploading,
    /// Fully uploaded; waiting for the receiver until `expires_at`.
    Ready,
    /// Receiver confirmed; objects deleted.
    Delivered,
    /// 24 h passed; objects deleted.
    Expired,
    /// Sender cancelled; objects deleted.
    Cancelled,
    /// A state this version does not know.
    #[serde(other)]
    Unknown,
}

/// Server view of a hold (no names, no content).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldStatus {
    /// Id.
    pub hold_id: HoldId,
    /// Sender.
    pub sender_device_key: DeviceKey,
    /// Receiver.
    pub receiver_device_key: DeviceKey,
    /// Plaintext size.
    pub size: u64,
    /// Leaf size (`log2`).
    pub leaf_log2: u8,
    /// Number of segments ("chunks").
    pub chunk_count: u64,
    /// Segments stored so far.
    pub uploaded: IndexSet,
    /// Header stored.
    pub header_uploaded: bool,
    /// State.
    pub state: HoldState,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds; set when the upload completed.
    #[serde(default)]
    pub completed_at: Option<i64>,
    /// Unix seconds; `completed_at + 24 h`.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// `delivered` only: the receiver's signed receipt (CBOR
    /// [`crate::hold::HoldReceipt`], opaque to the server).
    #[serde(default)]
    pub receipt: Option<ByteBuf>,
}

/// `POST /v1/holds/{id}/delivered` body (receiver).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldDeliveredRequest {
    /// CBOR [`crate::hold::HoldReceipt`], 1..=[`crate::hold::MAX_RECEIPT_LEN`] bytes.
    pub receipt: ByteBuf,
}

/// Holds visible to the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldList {
    /// Holds.
    pub holds: Vec<HoldStatus>,
}

/// Push platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushPlatform {
    /// Firebase Cloud Messaging (Android).
    AndroidFcm,
}

/// Register or replace the caller's push token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTokenRequest {
    /// Platform.
    pub platform: PushPlatform,
    /// Token from the platform SDK (a secret; never logged).
    pub token: String,
}

/// Which side of a transfer the reporting device was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportDirection {
    /// The reporter sent the file.
    Sent,
    /// The reporter received the file.
    Received,
}

/// The route a reported transfer used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportRoute {
    /// Peer to peer.
    Direct,
    /// Through the relay.
    Relayed,
    /// Through the hold store.
    Held,
}

/// How a reported transfer ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportOutcome {
    /// Sent and confirmed by the receiver.
    Delivered,
    /// Received and saved.
    Saved,
    /// Ended with an error.
    Failed,
    /// Cancelled by either side.
    Cancelled,
    /// A held file expired.
    Expired,
}

/// One finished transfer, as one side reports it to the server for the administrator
/// (file name, type, size, route, speed; never contents). Both sides may report the
/// same transfer; the server keeps one row per (`transfer_id`, reporter) and ignores a
/// repeat. `transfer_id` is per file: for a send of several files the app derives one
/// id per file so both sides compute the same ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferReportRequest {
    /// Client-chosen id of this file's transfer (16 bytes, base64url).
    pub transfer_id: TransferId,
    /// The reporter's side.
    pub direction: ReportDirection,
    /// The other side's username; stored only if an active account has it.
    #[serde(default)]
    pub peer: Option<Username>,
    /// File name, 1 to 255 characters, no control characters.
    pub file_name: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Route used.
    pub route: ReportRoute,
    /// Start, Unix seconds.
    pub started_at: i64,
    /// End, Unix seconds.
    pub finished_at: i64,
    /// Duration in milliseconds.
    pub duration_ms: u64,
    /// Average speed in bytes per second; the server computes `size / duration` when
    /// absent.
    #[serde(default)]
    pub avg_bytes_per_sec: Option<u64>,
    /// How it ended.
    pub outcome: ReportOutcome,
}

/// Error codes in [`ApiError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiErrorCode {
    /// Malformed or invalid request.
    BadRequest,
    /// Missing or expired session, or failed signature.
    Unauthorized,
    /// Authenticated but not allowed (for example not a contact).
    Forbidden,
    /// Unknown resource (also used for non-contacts, so existence is not revealed).
    NotFound,
    /// Username taken, stale certificate generation, or a state conflict.
    Conflict,
    /// Too many requests; see `retry_after_secs`.
    RateLimited,
    /// Hold quota exceeded (5 GB per file, 20 GB per sender by default).
    QuotaExceeded,
    /// Challenge or hold expired.
    Expired,
    /// Body larger than allowed.
    PayloadTooLarge,
    /// Client protocol version not supported.
    UnsupportedVersion,
    /// Server failure; retry later.
    Internal,
    /// The account is not approved (pending, rejected, or disabled); see `GET /v1/me`.
    NotApproved,
    /// A code this version does not know.
    #[serde(other)]
    Unknown,
}

/// Error body for every non-2xx response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    /// Machine-readable code.
    pub code: ApiErrorCode,
    /// Human-readable detail (no secrets).
    #[serde(default)]
    pub message: String,
    /// For `RateLimited`.
    #[serde(default)]
    pub retry_after_secs: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_snapshot_round_trips_and_is_tagged() {
        let key = DeviceKey([4; 65]);
        let snapshot = ServerEvent::PresenceSnapshot {
            contacts: vec![
                PresenceResponse {
                    device_key: key,
                    online: true,
                    addr: Some(PeerAddr {
                        transport_key: TransportKey([7; 32]),
                        relay_url: Some("https://relay.example/".into()),
                        direct_addrs: vec!["10.0.0.2:4433".into()],
                    }),
                },
                PresenceResponse {
                    device_key: key,
                    online: false,
                    addr: None,
                },
            ],
        };
        let text = serde_json::to_string(&snapshot).expect("encode");
        assert!(text.starts_with(r#"{"type":"presence_snapshot","contacts":["#));
        let back: ServerEvent = serde_json::from_str(&text).expect("decode");
        assert_eq!(back, snapshot);
        // An empty snapshot (no contacts) is valid too.
        let empty: ServerEvent =
            serde_json::from_str(r#"{"type":"presence_snapshot","contacts":[]}"#).expect("decode");
        assert_eq!(empty, ServerEvent::PresenceSnapshot { contacts: vec![] });
    }

    #[test]
    fn account_status_wire_names() {
        for s in [
            AccountStatus::Pending,
            AccountStatus::Approved,
            AccountStatus::Rejected,
            AccountStatus::Disabled,
        ] {
            let text = serde_json::to_string(&s).expect("encode");
            assert_eq!(text, format!("\"{}\"", s.as_str()));
            assert_eq!(AccountStatus::from_name(s.as_str()), s);
        }
        let later: AccountStatus = serde_json::from_str("\"suspended\"").expect("decode");
        assert_eq!(later, AccountStatus::Unknown);
        let ev = ServerEvent::AccountStatus {
            status: AccountStatus::Approved,
        };
        let text = serde_json::to_string(&ev).expect("encode");
        assert_eq!(text, r#"{"type":"account_status","status":"approved"}"#);
        let code: ApiErrorCode = serde_json::from_str("\"not_approved\"").expect("decode");
        assert_eq!(code, ApiErrorCode::NotApproved);
    }

    #[test]
    fn event_close_codes_are_in_the_application_range() {
        for code in [
            event_close::SESSION_ENDED,
            event_close::TOO_SLOW,
            event_close::REPLACED,
        ] {
            assert!((4000..5000).contains(&code));
        }
        assert_ne!(event_close::SESSION_ENDED, event_close::TOO_SLOW);
        assert_ne!(event_close::TOO_SLOW, event_close::REPLACED);
    }
}
