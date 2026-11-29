import 'dart:async';

import 'engine_backend.dart';
import 'engine_store.dart';
import 'models.dart';

/// Identity: username checks, registration, login, reset.
class IdentityRepository {
  IdentityRepository(this._backend, this._store);

  final EngineBackend _backend;
  final EngineStore _store;

  Identity get current => _store.state.identity;

  Stream<Identity> watch() => _store.watch().map((s) => s.identity).distinct();

  /// Instant local check while typing (SPEC §5 rules).
  UsernameCheck validate(String input) => _backend.validateUsername(input);

  /// Registers [username]; one unlock prompt. Throws [EngineError] with
  /// `usernameTaken`, `unlockCancelled`, `keyInvalidated`, ….
  Future<Identity> register(
    String username, {
    DeviceDescriptor device = DeviceDescriptor.unknown,
  }) => _backend.register(username, device: device);

  /// Asks the administrator to give the taken [username] to this device.
  Future<Identity> recoverUsername(
    String username, {
    DeviceDescriptor device = DeviceDescriptor.unknown,
  }) => _backend.recoverUsername(username, device: device);

  Future<RecoveryProgress> recoveryStatus() => _backend.recoveryStatus();

  Future<RecoveryProgress> cancelRecovery() => _backend.cancelRecovery();

  Future<void> login() => _backend.login();

  /// "Check again" on the approval screens: reads the account status now.
  Future<Identity> checkAccountStatus() => _backend.checkAccountStatus();

  /// "Reset this device": forgets the keys and contacts (history stays).
  Future<Identity> reset() => _backend.wipeIdentity();
}

/// Contacts, saved devices, and invites.
class ContactsRepository {
  ContactsRepository(this._backend, this._store);

  final EngineBackend _backend;
  final EngineStore _store;

  ContactsState get current => _store.state.contacts;

  Stream<ContactsState> watch() =>
      _store.watch().map((s) => s.contacts).distinct();

  Future<ContactsState> refresh() => _backend.refreshContacts();

  Future<AddContactResult> add(String username) =>
      _backend.addContact(username);

  Future<void> remove(String username) => _backend.removeContact(username);

  Future<void> setMyDevice(String username, {required bool mine}) =>
      _backend.setMyDevice(username, mine: mine);

  Future<Invite> createInvite() => _backend.createInvite();

  Future<List<InviteSummary>> invites() => _backend.invites();

  Future<void> cancelInvite(String id) => _backend.cancelInvite(id);

  /// Who an invite link (or bare token) connects to; uses nothing up.
  Future<InvitePreview> previewInvite(String link) =>
      _backend.previewInvite(link);

  Future<Contact> acceptInvite(String link) => _backend.acceptInvite(link);
}

/// Told about every send the app starts, with its source paths, so the
/// platform layer can keep access to them across restarts (macOS bookmarks,
/// Android copies; `platform/send_sources.dart`). Must not throw.
abstract interface class SendObserver {
  Future<void> sent(String id, List<String> paths);
  Future<void> sentAgain(String oldId, String newId);
}

/// Sends, their state, history, and Transfer details.
class TransfersRepository {
  TransfersRepository(this._backend, this._store, {this.observer});

  final EngineBackend _backend;
  final EngineStore _store;
  final SendObserver? observer;

  /// Every send (running and history), oldest first.
  List<Transfer> get current => _store.state.transfers;

  Stream<List<Transfer>> watch() =>
      _store.watch().map((s) => s.transfers).distinct();

  /// One send as it changes (null once deleted).
  Stream<Transfer?> watchOne(String id) =>
      _store.watch().map((s) => s.transfer(id)).distinct();

  /// The conversation with [username], oldest first.
  Stream<List<Transfer>> watchConversation(String username) =>
      _store.watch().map((s) => s.withPeer(username)).distinct(_sameList);

  /// Sends [paths] (and an optional note, ≤ 500 characters) to [peer].
  /// Returns the transfer id; progress arrives through [watch].
  ///
  /// [names] is the name the receiver sees for each path, in order (null: the
  /// file's own name); it must keep the file's extension. The file on disk is
  /// never renamed, and the name survives a restart and "Send again".
  Future<String> send(
    String peer,
    List<String> paths, {
    List<String?> names = const [],
    String? note,
    String? albumId,
  }) async {
    final id = await _backend.send(
      peer,
      paths,
      names: names,
      note: note,
      albumId: albumId,
    );
    await observer?.sent(id, paths);
    return id;
  }

  /// "Send now" for an incoming send waiting on mobile data.
  Future<void> accept(String id) => _backend.accept(id);

  Future<void> decline(String id) => _backend.decline(id);
  Future<void> pause(String id) => _backend.pause(id);
  Future<void> resume(String id) => _backend.resume(id);
  Future<void> cancel(String id) => _backend.cancel(id);

  /// Try to reach the other device now.
  Future<void> retry(String id) => _backend.retry(id);

  /// "Send again"; returns the new transfer id.
  Future<String> sendAgain(String id) async {
    final again = await _backend.sendAgain(id);
    await observer?.sentAgain(id, again);
    return again;
  }

  Future<void> pauseAll() => _backend.pauseAll();
  Future<void> resumeAll() => _backend.resumeAll();

  Future<TransferDetails> details(String id) => _backend.transferDetails(id);

  /// Deletes finished sends from the history; returns how many.
  Future<int> deleteHistory(List<String> ids) => _backend.deleteHistory(ids);

  static bool _sameList(List<Transfer> a, List<Transfer> b) {
    if (a.length != b.length) return false;
    for (var i = 0; i < a.length; i++) {
      if (a[i] != b[i]) return false;
    }
    return true;
  }
}

/// Guest receive (SPEC §4): a link a sender without Synk opens in a browser on
/// the same local network. All logic is in the engine; this only forwards.
class GuestRepository {
  GuestRepository(this._backend, this._store);

  final EngineBackend _backend;
  final EngineStore _store;

  /// [GuestWaiting], [GuestGone] and [GuestEnded], in order.
  Stream<EngineEvent> get events => _store.guestEvents;

  /// Starts the link or returns the running one. Throws `noLocalNetwork`
  /// when there is no Wi-Fi or Ethernet address.
  Future<GuestLink> start() => _backend.guestStart();

  Future<GuestStatus> status() => _backend.guestStatus();

  /// Throws `storageFull` when the batch no longer fits.
  Future<void> allow(String batch) => _backend.guestAllow(batch);

  Future<void> decline(String batch) => _backend.guestDecline(batch);

  Future<void> stop() => _backend.guestStop();
}

/// Engine lifetime and platform hints: start/attach, connection state,
/// notices, network changes, shutdown.
class EngineLifecycle {
  EngineLifecycle(this._backend, this._store);

  final EngineBackend _backend;
  final EngineStore _store;

  bool get reattached => _backend.reattached;
  bool get insecureSoftwareKeys => _backend.insecureSoftwareKeys;

  /// Loads the first snapshot and follows the event stream.
  Future<void> attach() => _store.start();

  bool get ready => _store.ready;

  LinkInfo get link => _store.state.link;

  Stream<LinkInfo> watchLink() => _store.watch().map((s) => s.link).distinct();

  /// Online/offline, key change, identity invalidated.
  Stream<EngineNotice> get notices => _store.notices;

  /// After the app returns to the foreground.
  Future<void> resync() => _store.resync();

  /// Connectivity changed (platform callback), or the device woke (macOS
  /// wake from sleep, an Android push for a held file): reconnect now; the
  /// link lists held files again on reconnect.
  Future<void> networkChanged() => _backend.networkChanged();

  /// The platform push token (task 18). A secret: never logged.
  Future<void> setPushToken(String platform, String token) =>
      _backend.setPushToken(platform, token);

  /// Metered (mobile data) or not. The flag is read back from the engine.
  Future<void> setMetered(bool metered) async {
    await _backend.setMetered(metered);
    await _store.resync();
  }

  Future<void> shutdown() => _backend.shutdown();
}

/// Albums: groups of contacts with a shared, name-sorted file list. All
/// rules (owner, pin limit, fan-out) are in the engine; this only forwards.
class AlbumsRepository {
  AlbumsRepository(this._backend, this._store);

  final EngineBackend _backend;
  final EngineStore _store;

  List<Album> get current => _store.state.albums;

  Future<Album> create(String name, List<String> members) =>
      _backend.createAlbum(name, members);
  Future<Album> rename(String id, String name) =>
      _backend.renameAlbum(id, name);
  Future<Album> setMembers(String id, List<String> members) =>
      _backend.setAlbumMembers(id, members);

  /// A member leaves; the owner deletes it for everyone.
  Future<void> leave(String id) => _backend.leaveAlbum(id);

  /// Throws `albumPinLimit` when a third album would be pinned.
  Future<Album> setPinned(String id, bool pinned) =>
      _backend.setAlbumPinned(id, pinned);
}
