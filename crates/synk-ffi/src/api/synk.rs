//! The engine handle and every call the app makes. Coarse calls, plain data, one event
//! stream (flutter-rust-bridge skill). Every call returns [`SynkError`] on failure and
//! runs its body on the engine runtime, where a panic becomes `Internal`.
//!
//! Start: `init_engine_platform_keys` (release; device key and key wrapping in native
//! code through Dart callbacks) or `init_engine_software_keys` (development and tests;
//! INSECURE, compiled out of release builds). Then `events()` first, `snapshot()`
//! second: events with `seq <= snapshot.seq` are already in the snapshot.

use std::sync::Arc;

use flutter_rust_bridge::{DartFnFuture, frb};
use synk_proto::username::{Username, UsernameError};

use crate::api::types::{
    AddContactResult, AlbumView, AppEvent, AppSnapshot, ContactList, ContactView, DeviceDescriptor,
    DeviceKeyAnswer, EngineInfo, GuestLinkView, GuestStatusView, IdentityStatus, InvitePreviewView,
    InviteSummaryView, InviteView, RecoveryProgress, SecretAnswer, SignAnswer, SignRequest,
    SynkConfig, SynkError, TransferDetails, TransferView, UsernameCheck, UsernameProblem,
};
use crate::app::keys::DartKeys;
use crate::app::runtime::run;
use crate::app::{App, KeyMode, init};
use crate::frb_generated::StreamSink;

/// A running engine. Cheap to keep; dropping it does not stop the engine (call
/// [`SynkEngine::shutdown`]), so a new isolate can attach to the same one.
#[frb(opaque)]
pub struct SynkEngine {
    pub(crate) app: Arc<App>,
    pub(crate) reattached: bool,
}

/// Checks a username locally (SPEC §5): instant feedback while typing. Whether it is
/// free is known only when registering (`UsernameTaken`).
#[frb(sync)]
pub fn validate_username(input: String) -> UsernameCheck {
    match Username::parse(input.trim()) {
        Ok(u) => UsernameCheck {
            valid: true,
            normalized: Some(u.to_string()),
            problem: None,
        },
        Err(e) => UsernameCheck {
            valid: false,
            normalized: None,
            problem: Some(match e {
                UsernameError::Length => UsernameProblem::Length,
                UsernameError::Character => UsernameProblem::Character,
            }),
        },
    }
}

/// Starts the engine with the platform's hardware keys, or re-attaches to the running
/// one for `config.data_dir` (replacing the callbacks with this isolate's).
///
/// The callbacks (task 14 implements them natively):
/// - `device_key(create)`: the hardware P-256 device key's public key; with `create`
///   make one if there is none.
/// - `sign(request)`: sign every message after at most one unlock (DER ECDSA-SHA256).
/// - `wrap(bytes)` / `unwrap(bytes)`: encrypt / decrypt with a hardware-bound key that
///   needs no user presence (Android Keystore AES-GCM; macOS Keychain
///   `…AfterFirstUnlockThisDeviceOnly`).
///
/// Callbacks must not throw; they answer with an outcome instead.
pub async fn init_engine_platform_keys(
    config: SynkConfig,
    device_key: impl Fn(bool) -> DartFnFuture<DeviceKeyAnswer> + Send + Sync + 'static,
    sign: impl Fn(SignRequest) -> DartFnFuture<SignAnswer> + Send + Sync + 'static,
    wrap: impl Fn(Vec<u8>) -> DartFnFuture<SecretAnswer> + Send + Sync + 'static,
    unwrap: impl Fn(Vec<u8>) -> DartFnFuture<SecretAnswer> + Send + Sync + 'static,
) -> Result<SynkEngine, SynkError> {
    let keys = DartKeys {
        device_key: Box::new(device_key),
        sign: Box::new(sign),
        wrap: Box::new(wrap),
        unwrap: Box::new(unwrap),
    };
    let (app, reattached) = run(async move { init(config, KeyMode::Platform(keys)).await }).await?;
    Ok(SynkEngine { app, reattached })
}

/// Starts the engine with INSECURE software keys (a P-256 key and the other secrets
/// in plain 0600 files under the data directory), or re-attaches. For development and
/// tests only: release builds refuse it (`InsecureKeysDisabled`) unless built with the
/// `insecure-dev-keys` feature.
pub async fn init_engine_software_keys(config: SynkConfig) -> Result<SynkEngine, SynkError> {
    let (app, reattached) = run(async move { init(config, KeyMode::Software).await }).await?;
    Ok(SynkEngine { app, reattached })
}

impl SynkEngine {
    /// About this handle.
    #[frb(sync)]
    pub fn info(&self) -> EngineInfo {
        self.app.info(self.reattached)
    }

    /// The one event stream. A new call replaces the previous listener (re-attach).
    pub fn events(&self, sink: StreamSink<AppEvent>) -> Result<(), SynkError> {
        self.app.attach_events(sink)
    }

    /// Everything at once; take it after subscribing to `events`.
    pub async fn snapshot(&self) -> Result<AppSnapshot, SynkError> {
        let app = self.app.clone();
        run(async move { app.snapshot() }).await
    }

    /// Stops the engine and the link (checkpointing every transfer) and releases the
    /// data directory. Running sends continue at the next `init`.
    pub async fn shutdown(&self) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.shutdown().await }).await
    }

    // ---- identity ----

    /// Unregistered, registered, or key invalidated.
    pub async fn identity_status(&self) -> Result<IdentityStatus, SynkError> {
        let app = self.app.clone();
        run(async move { app.identity() }).await
    }

    /// Registers `username` (one unlock prompt signs the certificate and the proof).
    /// `UsernameTaken` if someone has it. Starts the engine afterwards. `device` is
    /// recorded by the server for later recovery requests.
    pub async fn register(
        &self,
        username: String,
        device: DeviceDescriptor,
    ) -> Result<IdentityStatus, SynkError> {
        let app = self.app.clone();
        run(async move { app.register(username, device).await }).await
    }

    /// Username recovery (the device's data was wiped, its old key is gone): asks the
    /// administrator to give the taken `username` to this device's new key (one unlock
    /// prompt, like `register`). The returned identity carries `pending_recovery`; the
    /// request survives restarts. Errors: `UsernameNotTaken` (register it instead),
    /// `RecoveryPending`, `AlreadyRegistered`, `RateLimited`.
    pub async fn recover_username(
        &self,
        username: String,
        device: DeviceDescriptor,
    ) -> Result<IdentityStatus, SynkError> {
        let app = self.app.clone();
        run(async move { app.recover_username(username, device).await }).await
    }

    /// Polls the open recovery request. `Approved`: the username is this device's and
    /// the account is active (identity `Registered`, engine started). `Rejected` and
    /// `Closed`: the request is cleared and the unused keys replaced. `NoRecovery` if
    /// none is open.
    pub async fn recovery_status(&self) -> Result<RecoveryProgress, SynkError> {
        let app = self.app.clone();
        run(async move { app.recovery_status().await }).await
    }

    /// Withdraws the open recovery request (`Closed`; `Approved` if it was approved in
    /// the meantime). A network error keeps the request.
    pub async fn cancel_recovery(&self) -> Result<RecoveryProgress, SynkError> {
        let app = self.app.clone();
        run(async move { app.cancel_recovery().await }).await
    }

    /// Reads the account status from the server now and returns the identity with it
    /// (the "Check again" button). `IdentityChanged` follows when it changed.
    pub async fn check_account_status(&self) -> Result<IdentityStatus, SynkError> {
        let app = self.app.clone();
        run(async move { app.check_account_status().await }).await
    }

    /// Logs in now (no prompt; also done automatically when needed).
    pub async fn login(&self) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.login().await }).await
    }

    /// Resets this device: deletes the keys and contact pins (history stays). With
    /// platform keys, delete the hardware device key natively too.
    pub async fn wipe_identity(&self) -> Result<IdentityStatus, SynkError> {
        let app = self.app.clone();
        run(async move { app.wipe_identity().await }).await
    }

    // ---- contacts and invites ----

    /// The contact list as last known.
    pub async fn contacts(&self) -> Result<ContactList, SynkError> {
        let app = self.app.clone();
        run(async move { app.contacts() }).await
    }

    /// Re-reads the contact list from the server.
    pub async fn refresh_contacts(&self) -> Result<ContactList, SynkError> {
        let app = self.app.clone();
        run(async move { app.refresh_contacts().await }).await
    }

    /// Adds by username: connected at once if they added this device too, else waiting.
    pub async fn add_contact(&self, username: String) -> Result<AddContactResult, SynkError> {
        let app = self.app.clone();
        run(async move { app.add_contact(username).await }).await
    }

    /// Removes a contact (both sides) or withdraws a waiting add.
    pub async fn remove_contact(&self, username: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.remove_contact(username).await }).await
    }

    /// Marks or unmarks a contact as one of the person's own devices (local flag).
    pub async fn set_my_device(&self, username: String, mine: bool) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.set_my_device(username, mine).await }).await
    }

    /// Creates an invite link (single use, 7 days).
    pub async fn create_invite(&self) -> Result<InviteView, SynkError> {
        let app = self.app.clone();
        run(async move { app.create_invite().await }).await
    }

    /// Open invites.
    pub async fn invites(&self) -> Result<Vec<InviteSummaryView>, SynkError> {
        let app = self.app.clone();
        run(async move { app.invites().await }).await
    }

    /// Cancels an open invite.
    pub async fn cancel_invite(&self, id: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.cancel_invite(id).await }).await
    }

    /// Who an invite (link or token) connects to; uses nothing up.
    pub async fn preview_invite(&self, link: String) -> Result<InvitePreviewView, SynkError> {
        let app = self.app.clone();
        run(async move { app.preview_invite(link).await }).await
    }

    /// Accepts an invite: both sides are connected at once.
    pub async fn accept_invite(&self, link: String) -> Result<ContactView, SynkError> {
        let app = self.app.clone();
        run(async move { app.accept_invite(link).await }).await
    }

    // ---- transfers ----

    /// Sends files (paths) and an optional note (≤ 500 characters) to a contact.
    /// `names` is the name the receiver sees for each path, in order: `None` (or a
    /// list shorter than `paths`) keeps the file's own name. A name must keep the
    /// file's extension and have no `/`, `\\` or control characters, at most 255
    /// bytes, else `InvalidFileName`. The file on disk is never renamed.
    /// Returns the transfer id at once; the rest arrives as events.
    pub async fn send(
        &self,
        peer: String,
        paths: Vec<String>,
        names: Vec<Option<String>>,
        note: Option<String>,
        album_id: Option<String>,
    ) -> Result<String, SynkError> {
        let app = self.app.clone();
        run(async move { app.send(peer, paths, names, note, album_id).await }).await
    }

    /// Creates an album owned by this account with `members` (connected contacts; the
    /// owner is added). Errors: `InvalidAlbumName`, `AlbumNotAllowed`.
    pub async fn create_album(
        &self,
        name: String,
        members: Vec<String>,
    ) -> Result<AlbumView, SynkError> {
        let app = self.app.clone();
        run(async move { app.create_album(name, members).await }).await
    }

    /// Owner: renames an album. `UnknownAlbum`, `AlbumNotAllowed`, `InvalidAlbumName`.
    pub async fn rename_album(&self, id: String, name: String) -> Result<AlbumView, SynkError> {
        let app = self.app.clone();
        run(async move { app.rename_album(id, name).await }).await
    }

    /// Owner: replaces the members (the owner stays). Removed members lose the album.
    pub async fn set_album_members(
        &self,
        id: String,
        members: Vec<String>,
    ) -> Result<AlbumView, SynkError> {
        let app = self.app.clone();
        run(async move { app.set_album_members(id, members).await }).await
    }

    /// A member leaves (the album goes from this device, the owner is told); the owner
    /// deletes it for everyone.
    pub async fn leave_album(&self, id: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.leave_album(id).await }).await
    }

    /// Pins or unpins an album on this device (at most 2; `AlbumPinLimit`).
    pub async fn set_album_pinned(&self, id: String, pinned: bool) -> Result<AlbumView, SynkError> {
        let app = self.app.clone();
        run(async move { app.set_album_pinned(id, pinned) }).await
    }

    /// Starts an incoming send that waits for the mobile-data answer ("Send now").
    pub async fn accept(&self, id: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.accept(id).await }).await
    }

    /// Refuses an incoming send (it is cancelled on both sides).
    pub async fn decline(&self, id: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.cancel(id).await }).await
    }

    /// Pauses a send (durable until resumed).
    pub async fn pause(&self, id: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.pause(id).await }).await
    }

    /// Resumes a paused send from the last verified part.
    pub async fn resume(&self, id: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.resume(id).await }).await
    }

    /// Cancels a send in either direction.
    pub async fn cancel(&self, id: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.cancel(id).await }).await
    }

    /// Tries to reach the other device now instead of waiting for the next attempt.
    pub async fn retry(&self, id: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.retry(id).await }).await
    }

    /// "Send again" (the resend): a new send with the same files, note, and contact,
    /// read again from the paths recorded when the send was issued. Allowed for an
    /// outgoing send that ended Failed, Cancelled, or Expired (the engine itself keeps
    /// nothing to resend from an expired hold, PROTOCOL §4.4) whose source paths are
    /// known: `TransferView::can_send_again`. Returns the new send's id; otherwise
    /// `NotAllowed` (or `UnknownTransfer`), and the UI offers a fresh send instead.
    pub async fn send_again(&self, id: String) -> Result<String, SynkError> {
        let app = self.app.clone();
        run(async move { app.send_again(id).await }).await
    }

    /// Pauses every running send.
    pub async fn pause_all(&self) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.pause_all().await }).await
    }

    /// Resumes every paused send.
    pub async fn resume_all(&self) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.resume_all().await }).await
    }

    /// Every send (running and history), oldest first.
    pub async fn transfers(&self) -> Result<Vec<TransferView>, SynkError> {
        let app = self.app.clone();
        run(async move { app.transfers() }).await
    }

    /// Telemetry for Transfer details.
    pub async fn transfer_details(&self, id: String) -> Result<TransferDetails, SynkError> {
        let app = self.app.clone();
        run(async move { app.transfer_details(id) }).await
    }

    /// Deletes finished sends from the history; running ones are left alone. Returns
    /// how many were deleted.
    pub async fn delete_history(&self, ids: Vec<String>) -> Result<u32, SynkError> {
        let app = self.app.clone();
        run(async move { app.delete_history(ids) }).await
    }

    // ---- guest receive (SPEC §4 "Guest receive") ----

    /// Starts a guest-receive link: a sender without Synk, on the same local network,
    /// opens it in a browser and sends files after the owner allows each batch. The link
    /// is a secret: show it to the owner, never log it. Returns the running link if one
    /// exists. `NoLocalNetwork` when the device has no Wi-Fi or Ethernet address (VPN,
    /// tunnel, bridge, virtual and sharing interfaces are never used). Batches waiting
    /// for an answer arrive as `GuestWaiting` events; allowed ones are ordinary incoming
    /// transfers with `is_guest`.
    pub async fn guest_start(&self) -> Result<GuestLinkView, SynkError> {
        let app = self.app.clone();
        run(async move { app.guest_start().await }).await
    }

    /// The running link (if any) and the batches waiting for an answer; take it after
    /// subscribing to `events` (a re-attached isolate asks again).
    pub async fn guest_status(&self) -> Result<GuestStatusView, SynkError> {
        let app = self.app.clone();
        run(async move { app.guest_status().await }).await
    }

    /// Allows a waiting batch (`GuestOfferView::batch`): the guest's page may send.
    /// `StorageFull` when the files no longer fit.
    pub async fn guest_allow(&self, batch: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.guest_allow(batch).await }).await
    }

    /// Declines a waiting batch; nothing was written.
    pub async fn guest_decline(&self, batch: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.guest_decline(batch).await }).await
    }

    /// Ends the link at once; batches in flight are cancelled and partial data removed.
    pub async fn guest_stop(&self) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move {
            app.guest_stop().await;
            Ok(())
        })
        .await
    }

    // ---- platform hints ----

    /// The platform saw a network change: re-check paths and reconnect now.
    pub async fn network_changed(&self) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.network_changed().await }).await
    }

    /// Task 18: the platform push token (`platform` is `"android_fcm"`). Kept, and
    /// registered with the server now or right after registration. Call at every start
    /// and when the platform rotates the token. The token is a secret: never logged.
    pub async fn set_push_token(&self, platform: String, token: String) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.set_push_token(platform, token).await }).await
    }

    /// Task 18: forgets the push token here and on the server.
    pub async fn clear_push_token(&self) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.clear_push_token().await }).await
    }

    /// The network is metered (mobile data) or not. Back on Wi-Fi, incoming sends that
    /// waited for it start.
    pub async fn set_metered(&self, metered: bool) -> Result<(), SynkError> {
        let app = self.app.clone();
        run(async move { app.set_metered(metered).await }).await
    }
}
