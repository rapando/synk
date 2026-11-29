import 'package:flutter/foundation.dart';

import 'models.dart';

/// The engine as the repositories see it. Two implementations:
///
/// - `NativeEngine` (`native_engine.dart`): the Rust engine through the
///   generated bindings. The only code that touches the bindings.
/// - `FakeEngine` (`fake_engine.dart`): in memory, scriptable, for widget and
///   repository tests.
///
/// Widgets never use a backend directly; they use the repositories and the
/// providers in `providers.dart`.
abstract interface class EngineBackend {
  /// This handle attached to an engine that was already running (hot restart,
  /// Android activity recreation).
  bool get reattached;

  /// Development keys in plain files (never in release builds).
  bool get insecureSoftwareKeys;

  /// The one event stream. Subscribe before taking [snapshot]: events with
  /// `seq <= snapshot.seq` are already in it.
  Stream<EngineEvent> events();

  Future<EngineSnapshot> snapshot();

  /// Stops the engine (transfers continue at the next start).
  Future<void> shutdown();

  // Identity.
  UsernameCheck validateUsername(String input);
  Future<Identity> register(
    String username, {
    DeviceDescriptor device = DeviceDescriptor.unknown,
  });

  /// Username recovery (the device's data was wiped): asks the administrator
  /// to give the taken [username] to this device's new key; one unlock prompt.
  /// The returned identity carries [Identity.pendingRecovery], which survives
  /// restarts. Throws `usernameNotTaken` (register instead), `recoveryPending`,
  /// `alreadyRegistered`, `rateLimited`.
  Future<Identity> recoverUsername(
    String username, {
    DeviceDescriptor device = DeviceDescriptor.unknown,
  });

  /// Polls the open request. [RecoveryState.approved]: the account is active
  /// (identity registered). `rejected` / `closed`: the request is cleared.
  /// Throws `noRecovery` when none is open.
  Future<RecoveryProgress> recoveryStatus();

  /// Withdraws the open request (`closed`, or `approved` if it was approved in
  /// the meantime).
  Future<RecoveryProgress> cancelRecovery();
  Future<void> login();
  Future<Identity> wipeIdentity();

  /// Reads the account status from the server now ("Check again"). Changes
  /// also arrive by themselves as [IdentityChanged].
  Future<Identity> checkAccountStatus();

  // Contacts and invites.
  Future<ContactsState> refreshContacts();
  Future<AddContactResult> addContact(String username);
  Future<void> removeContact(String username);
  Future<void> setMyDevice(String username, {required bool mine});
  Future<Invite> createInvite();
  Future<List<InviteSummary>> invites();
  Future<void> cancelInvite(String id);
  Future<InvitePreview> previewInvite(String link);
  Future<Contact> acceptInvite(String link);

  // Transfers.
  /// [names] is the name the receiver sees for each path (null: the file's own);
  /// it keeps the file's extension (see `state/file_names.dart`). The file on
  /// disk is never renamed.
  Future<String> send(
    String peer,
    List<String> paths, {
    List<String?> names = const [],
    String? note,
    String? albumId,
  });

  // Albums. Throws `invalidAlbumName`, `unknownAlbum`, `albumNotAllowed`,
  // `albumPinLimit` (a third pinned album).
  Future<Album> createAlbum(String name, List<String> members);
  Future<Album> renameAlbum(String id, String name);
  Future<Album> setAlbumMembers(String id, List<String> members);

  /// A member leaves; the owner deletes the album for everyone.
  Future<void> leaveAlbum(String id);
  Future<Album> setAlbumPinned(String id, bool pinned);
  Future<void> accept(String id);
  Future<void> decline(String id);
  Future<void> pause(String id);
  Future<void> resume(String id);
  Future<void> cancel(String id);
  Future<void> retry(String id);

  /// "Send again" for an outgoing send that ended Failed, Cancelled, or
  /// Expired ([Transfer.canSendAgain]): the same files, note, and contact as a
  /// new send. Returns the new id.
  Future<String> sendAgain(String id);
  Future<void> pauseAll();
  Future<void> resumeAll();
  Future<TransferDetails> transferDetails(String id);
  Future<int> deleteHistory(List<String> ids);

  // Platform hints.
  Future<void> networkChanged();
  Future<void> setMetered(bool metered);

  // Guest receive (SPEC §4 "Guest receive"): a sender without Synk, on the
  // same local network, sends through a link opened in a browser.

  /// Starts the link (or returns the running one). Throws `noLocalNetwork`
  /// when there is no Wi-Fi or Ethernet address to use.
  Future<GuestLink> guestStart();

  /// The running link (if any) and the batches waiting for an answer.
  Future<GuestStatus> guestStatus();

  /// Allows a waiting batch. Throws `storageFull` when it no longer fits.
  Future<void> guestAllow(String batch);

  /// Declines a waiting batch; nothing was written.
  Future<void> guestDecline(String batch);

  /// Ends the link at once.
  Future<void> guestStop();

  /// Held-file wake-up (task 18): the platform push token ([platform] is
  /// `android_fcm`), registered with the server now or right after
  /// registration. A secret: never logged.
  Future<void> setPushToken(String platform, String token);

  /// Forgets the push token here and on the server.
  Future<void> clearPushToken();
}

/// A full state with the event sequence number it includes.
@immutable
class EngineSnapshot {
  const EngineSnapshot({required this.seq, required this.state});

  final int seq;
  final EngineState state;
}

/// UI-shaped engine events (already coalesced and throttled in Rust: at most
/// ten per second per transfer).
@immutable
sealed class EngineEvent {
  const EngineEvent(this.seq);

  /// Increases with every event.
  final int seq;
}

final class TransferUpdated extends EngineEvent {
  const TransferUpdated(super.seq, this.transfer);
  final Transfer transfer;
}

final class TransferRemoved extends EngineEvent {
  const TransferRemoved(super.seq, this.id);
  final String id;
}

final class ContactsChanged extends EngineEvent {
  const ContactsChanged(super.seq, this.contacts);
  final ContactsState contacts;
}

/// An album was added or changed (id already known: replaced).
final class AlbumUpdated extends EngineEvent {
  const AlbumUpdated(super.seq, this.album);
  final Album album;
}

/// An album was left, or deleted by its owner.
final class AlbumRemoved extends EngineEvent {
  const AlbumRemoved(super.seq, this.id);
  final String id;
}

final class LinkChanged extends EngineEvent {
  const LinkChanged(super.seq, this.link);
  final LinkInfo link;
}

final class IdentityChanged extends EngineEvent {
  const IdentityChanged(super.seq, this.identity);
  final Identity identity;
}

final class NoticeEvent extends EngineEvent {
  const NoticeEvent(super.seq, this.notice, {this.identity});
  final EngineNotice notice;

  /// With [IdentityInvalidatedNotice]: the identity after the reset.
  final Identity? identity;
}

/// A guest's batch waits for Allow or Decline.
final class GuestWaiting extends EngineEvent {
  const GuestWaiting(super.seq, this.offer);
  final GuestOffer offer;
}

/// A waiting batch is gone without an answer (timed out, the guest
/// cancelled, or the link stopped).
final class GuestGone extends EngineEvent {
  const GuestGone(super.seq, this.batch);
  final String batch;
}

/// The guest link ended (stopped, window over, or the network went away).
final class GuestEnded extends EngineEvent {
  const GuestEnded(super.seq);
}

/// Events were dropped (the app did not keep up): take a new snapshot.
final class ResyncNeeded extends EngineEvent {
  const ResyncNeeded(super.seq);
}

/// Settings for starting the engine.
@immutable
class EngineConfig {
  const EngineConfig({
    required this.serverUrl,
    this.relayUrl,
    this.publicDomain,
    required this.dataDir,
    required this.saveDir,
    required this.appVersion,
    this.useSystemTlsRoots = false,
    this.meteredPromptBytes,
  });

  /// API base URL, e.g. `https://api.example.com`.
  final String serverUrl;

  /// Relay URL; derived from an `https://api.<domain>` server when null.
  final String? relayUrl;

  /// Domain for `https://<domain>/i/<token>` invite links.
  final String? publicDomain;

  /// App-private directory (keys, pins, transfer state, history).
  final String dataDir;

  /// Where received files are saved (Downloads/Synk by default).
  final String saveDir;
  final String appVersion;

  /// Trust the OS's CAs (local development CA) instead of compiled-in roots.
  final bool useSystemTlsRoots;

  /// Mobile-data prompt threshold; 100 MB when null.
  final int? meteredPromptBytes;
}

// ------------------------------------------------- platform keys (task 14)

/// What a device-key signature is for (shown in the unlock prompt).
enum SignPurpose { register, rotateKeys }

/// Native hardware keys, implemented by the platform plugin (task 14). The
/// Rust engine calls these through the bridge:
///
/// - [deviceKey]: the hardware P-256 device key (65-byte uncompressed SEC1
///   public key). With `create`, make one when there is none (first
///   registration, or after an invalidation). Gated by biometrics/passcode
///   for signing only.
/// - [sign]: sign every message (ECDSA P-256 / SHA-256, ASN.1 DER) after at
///   most ONE unlock prompt; all or nothing.
/// - [wrap] / [unwrap]: encrypt / decrypt small secrets with a hardware-bound
///   key that needs no user presence (Android Keystore AES-GCM; macOS
///   Keychain `…AfterFirstUnlockThisDeviceOnly`), so background work never
///   prompts.
/// - [deleteDeviceKey]: delete the hardware device key ("Reset this device",
///   called by `NativeEngine.wipeIdentity`), so the next registration makes a
///   new one. True when deleted (or there was none).
///
/// Implementations must not throw: answer with an outcome. (A throw is
/// treated as `failed`.)
abstract interface class PlatformKeys {
  Future<DeviceKeyResult> deviceKey({required bool create});
  Future<SignResult> sign(SignPurpose purpose, List<Uint8List> messages);
  Future<SecretResult> wrap(Uint8List plaintext);
  Future<SecretResult> unwrap(Uint8List wrapped);
  Future<bool> deleteDeviceKey();
}

enum DeviceKeyStatus {
  ready,
  missing,
  invalidated,

  /// The device cannot authenticate the user at all (no screen lock or login
  /// password). Nothing else.
  unavailable,

  /// Creating, storing, or reading the key failed (Secure Enclave, Keystore,
  /// or Keychain error); `detail` says why.
  failed,
}

@immutable
class DeviceKeyResult {
  const DeviceKeyResult.ready(Uint8List this.publicKey)
    : status = DeviceKeyStatus.ready,
      detail = null;
  const DeviceKeyResult.missing()
    : status = DeviceKeyStatus.missing,
      publicKey = null,
      detail = null;
  const DeviceKeyResult.invalidated([this.detail])
    : status = DeviceKeyStatus.invalidated,
      publicKey = null;
  const DeviceKeyResult.unavailable([this.detail])
    : status = DeviceKeyStatus.unavailable,
      publicKey = null;
  const DeviceKeyResult.failed([this.detail])
    : status = DeviceKeyStatus.failed,
      publicKey = null;

  final DeviceKeyStatus status;
  final Uint8List? publicKey;
  final String? detail;
}

enum SignStatus { signed, cancelled, invalidated, unavailable, failed }

@immutable
class SignResult {
  const SignResult.signed(List<Uint8List> this.signatures)
    : status = SignStatus.signed,
      detail = null;
  const SignResult.cancelled()
    : status = SignStatus.cancelled,
      signatures = null,
      detail = null;
  const SignResult.invalidated([this.detail])
    : status = SignStatus.invalidated,
      signatures = null;
  const SignResult.unavailable([this.detail])
    : status = SignStatus.unavailable,
      signatures = null;
  const SignResult.failed([this.detail])
    : status = SignStatus.failed,
      signatures = null;

  final SignStatus status;
  final List<Uint8List>? signatures;
  final String? detail;
}

enum SecretStatus { ok, unavailable, invalidated, failed }

@immutable
class SecretResult {
  const SecretResult.ok(Uint8List this.bytes)
    : status = SecretStatus.ok,
      detail = null;
  const SecretResult.unavailable([this.detail])
    : status = SecretStatus.unavailable,
      bytes = null;
  const SecretResult.invalidated([this.detail])
    : status = SecretStatus.invalidated,
      bytes = null;
  const SecretResult.failed([this.detail])
    : status = SecretStatus.failed,
      bytes = null;

  final SecretStatus status;
  final Uint8List? bytes;
  final String? detail;

  @override
  String toString() => 'SecretResult($status)';
}
