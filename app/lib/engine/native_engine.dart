import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge.dart'
    show PanicException;

import '../src/rust/api/synk.dart' as rust;
import '../src/rust/api/types.dart' as rt;
import 'engine_backend.dart';
import 'models.dart';

/// [EngineBackend] over the Rust engine (`crates/synk-ffi`). This file and
/// `engine_repository.dart` are the only users of the generated bindings.
///
/// The bridge must be initialised first (`RustLib.init()`, done in `main`).
/// Every call runs on the engine's own runtime in Rust; nothing blocks the UI
/// isolate. Errors arrive as [EngineError].
class NativeEngine implements EngineBackend {
  NativeEngine._(this._engine, [this._keys]) : _info = _engine.info();

  final rust.SynkEngine _engine;
  final rt.EngineInfo _info;

  /// The platform keys this engine was started with (null: software keys).
  final PlatformKeys? _keys;

  /// Starts the engine with the platform's hardware keys, or re-attaches to
  /// the one running for [config]'s data directory (hot restart, activity
  /// recreation): then this isolate's [keys] replace the old callbacks.
  static Future<NativeEngine> start(
    EngineConfig config, {
    required PlatformKeys keys,
  }) => _guard(() async {
    final engine = await rust.initEnginePlatformKeys(
      config: _config(config),
      deviceKey: (create) => _deviceKey(keys, create),
      sign: (req) => _sign(keys, req),
      wrap: (bytes) => _secret(() => keys.wrap(bytes)),
      unwrap: (bytes) => _secret(() => keys.unwrap(bytes)),
    );
    return NativeEngine._(engine, keys);
  });

  /// INSECURE development keys (plain files). Never in release builds: the
  /// Rust side refuses them there too.
  static Future<NativeEngine> startWithSoftwareKeys(EngineConfig config) {
    if (kReleaseMode) {
      throw const EngineError(
        EngineErrorCode.insecureKeysDisabled,
        'software keys are not available in release builds',
      );
    }
    return _guard(() async {
      final engine = await rust.initEngineSoftwareKeys(config: _config(config));
      return NativeEngine._(engine);
    });
  }

  @override
  bool get reattached => _info.reattached;

  @override
  bool get insecureSoftwareKeys => _info.insecureSoftwareKeys;

  /// The engine version string.
  String get engineVersion => _info.engineVersion;

  @override
  Stream<EngineEvent> events() =>
      _engine.events().map(_event).handleError((Object e) => throw _error(e));

  @override
  Future<EngineSnapshot> snapshot() =>
      _guard(() async => _snapshot(await _engine.snapshot()));

  @override
  Future<void> shutdown() => _guard(_engine.shutdown);

  @override
  UsernameCheck validateUsername(String input) {
    final c = rust.validateUsername(input: input);
    return UsernameCheck(
      valid: c.valid,
      normalized: c.normalized,
      problem: c.problem == null
          ? null
          : UsernameProblem.values.byName(c.problem!.name),
    );
  }

  @override
  Future<Identity> register(
    String username, {
    DeviceDescriptor device = DeviceDescriptor.unknown,
  }) => _guard(
    () async => _identity(
      await _engine.register(username: username, device: _device(device)),
    ),
  );

  @override
  Future<Identity> recoverUsername(
    String username, {
    DeviceDescriptor device = DeviceDescriptor.unknown,
  }) => _guard(
    () async => _identity(
      await _engine.recoverUsername(
        username: username,
        device: _device(device),
      ),
    ),
  );

  @override
  Future<RecoveryProgress> recoveryStatus() =>
      _guard(() async => _recovery(await _engine.recoveryStatus()));

  @override
  Future<RecoveryProgress> cancelRecovery() =>
      _guard(() async => _recovery(await _engine.cancelRecovery()));

  @override
  Future<void> login() => _guard(_engine.login);

  @override
  Future<Identity> checkAccountStatus() =>
      _guard(() async => _identity(await _engine.checkAccountStatus()));

  /// Forgets the identity in the engine, then deletes the hardware device key
  /// so the next registration creates a new one (the server still holds the
  /// old key for the old username).
  @override
  Future<Identity> wipeIdentity() => _guard(() async {
    final identity = _identity(await _engine.wipeIdentity());
    final keys = _keys;
    if (keys != null) {
      try {
        await keys.deleteDeviceKey();
      } catch (_) {
        // Implementations do not throw; a failed delete leaves the old key,
        // which the next registration then reuses.
      }
    }
    return identity;
  });

  @override
  Future<ContactsState> refreshContacts() =>
      _guard(() async => _contacts(await _engine.refreshContacts()));

  @override
  Future<AddContactResult> addContact(String username) => _guard(() async {
    final r = await _engine.addContact(username: username);
    return AddContactResult(
      connected: r.connected,
      contact: r.contact == null ? null : _contact(r.contact!),
    );
  });

  @override
  Future<void> removeContact(String username) =>
      _guard(() => _engine.removeContact(username: username));

  @override
  Future<void> setMyDevice(String username, {required bool mine}) =>
      _guard(() => _engine.setMyDevice(username: username, mine: mine));

  @override
  Future<Invite> createInvite() => _guard(() async {
    final i = await _engine.createInvite();
    return Invite(
      id: i.id,
      link: i.link,
      appLink: i.appLink,
      expiresAt: _time(i.expiresAt),
    );
  });

  @override
  Future<List<InviteSummary>> invites() => _guard(() async {
    final list = await _engine.invites();
    return [
      for (final i in list)
        InviteSummary(
          id: i.id,
          createdAt: _time(i.createdAt),
          expiresAt: _time(i.expiresAt),
        ),
    ];
  });

  @override
  Future<void> cancelInvite(String id) =>
      _guard(() => _engine.cancelInvite(id: id));

  @override
  Future<InvitePreview> previewInvite(String link) => _guard(() async {
    final p = await _engine.previewInvite(link: link);
    return InvitePreview(
      username: p.username,
      alreadyConnected: p.alreadyConnected,
    );
  });

  @override
  Future<Contact> acceptInvite(String link) =>
      _guard(() async => _contact(await _engine.acceptInvite(link: link)));

  @override
  Future<String> send(
    String peer,
    List<String> paths, {
    List<String?> names = const [],
    String? note,
    String? albumId,
  }) => _guard(
    () => _engine.send(
      peer: peer,
      paths: paths,
      names: names,
      note: note,
      albumId: albumId,
    ),
  );

  @override
  Future<Album> createAlbum(String name, List<String> members) => _guard(
    () async => _album(await _engine.createAlbum(name: name, members: members)),
  );

  @override
  Future<Album> renameAlbum(String id, String name) => _guard(
    () async => _album(await _engine.renameAlbum(id: id, name: name)),
  );

  @override
  Future<Album> setAlbumMembers(String id, List<String> members) => _guard(
    () async =>
        _album(await _engine.setAlbumMembers(id: id, members: members)),
  );

  @override
  Future<void> leaveAlbum(String id) =>
      _guard(() => _engine.leaveAlbum(id: id));

  @override
  Future<Album> setAlbumPinned(String id, bool pinned) => _guard(
    () async =>
        _album(await _engine.setAlbumPinned(id: id, pinned: pinned)),
  );

  @override
  Future<void> accept(String id) => _guard(() => _engine.accept(id: id));

  @override
  Future<void> decline(String id) => _guard(() => _engine.decline(id: id));

  @override
  Future<void> pause(String id) => _guard(() => _engine.pause(id: id));

  @override
  Future<void> resume(String id) => _guard(() => _engine.resume(id: id));

  @override
  Future<void> cancel(String id) => _guard(() => _engine.cancel(id: id));

  @override
  Future<void> retry(String id) => _guard(() => _engine.retry(id: id));

  @override
  Future<String> sendAgain(String id) =>
      _guard(() => _engine.sendAgain(id: id));

  @override
  Future<void> pauseAll() => _guard(_engine.pauseAll);

  @override
  Future<void> resumeAll() => _guard(_engine.resumeAll);

  @override
  Future<TransferDetails> transferDetails(String id) => _guard(() async {
    final d = await _engine.transferDetails(id: id);
    return TransferDetails(
      transfer: _transfer(d.transfer),
      speedBytesPerSecond: d.speedBytesPerSec,
      timeLeft: d.etaSecs == null ? null : Duration(seconds: d.etaSecs!),
      route: _route(d.route),
      routeSince: _timeOrNull(d.routeSince),
      rawBytes: d.rawBytes,
      wireBytes: d.wireBytes,
      compressionSavedBytes: d.compressionSavedBytes,
      holdDoneBytes: d.holdDoneBytes,
      holdTotalBytes: d.holdTotalBytes,
      heldExpiresAt: _timeOrNull(d.heldExpiresAt),
      verifiedBytes: d.verifiedBytes,
      verifiedParts: d.verifiedParts,
      totalParts: d.totalParts,
      preparing: _msOrNull(d.preparingMs),
      sending: _msOrNull(d.sendingMs),
      finishing: _msOrNull(d.finishingMs),
    );
  });

  @override
  Future<int> deleteHistory(List<String> ids) =>
      _guard(() => _engine.deleteHistory(ids: ids));

  @override
  Future<void> networkChanged() => _guard(_engine.networkChanged);

  @override
  Future<void> setMetered(bool metered) =>
      _guard(() => _engine.setMetered(metered: metered));

  @override
  Future<GuestLink> guestStart() =>
      _guard(() async => _guestLink(await _engine.guestStart()));

  @override
  Future<GuestStatus> guestStatus() => _guard(() async {
    final s = await _engine.guestStatus();
    final link = s.link;
    return GuestStatus(
      link: link == null ? null : _guestLink(link),
      waiting: [for (final o in s.waiting) _guestOffer(o)],
    );
  });

  @override
  Future<void> guestAllow(String batch) =>
      _guard(() => _engine.guestAllow(batch: batch));

  @override
  Future<void> guestDecline(String batch) =>
      _guard(() => _engine.guestDecline(batch: batch));

  @override
  Future<void> guestStop() => _guard(_engine.guestStop);

  @override
  Future<void> setPushToken(String platform, String token) =>
      _guard(() => _engine.setPushToken(platform: platform, token: token));

  @override
  Future<void> clearPushToken() => _guard(_engine.clearPushToken);
}

// ------------------------------------------------------------ conversions

Future<T> _guard<T>(Future<T> Function() call) async {
  try {
    return await call();
  } catch (e) {
    throw _error(e);
  }
}

Object _error(Object e) => switch (e) {
  rt.SynkError() => mapSynkError(e),
  PanicException() => EngineError(EngineErrorCode.internal, e.message),
  _ => e,
};

/// Bridge error → [EngineError].
@visibleForTesting
EngineError mapSynkError(rt.SynkError e) => EngineError(
  EngineErrorCode.values.byName(e.code.name),
  e.message,
  retryAfter: e.retryAfterSecs == null
      ? null
      : Duration(seconds: e.retryAfterSecs!),
);

rt.SynkConfig _config(EngineConfig c) => rt.SynkConfig(
  serverUrl: c.serverUrl,
  relayUrl: c.relayUrl,
  publicDomain: c.publicDomain,
  dataDir: c.dataDir,
  saveDir: c.saveDir,
  appVersion: c.appVersion,
  useSystemTlsRoots: c.useSystemTlsRoots,
  meteredPromptBytes: c.meteredPromptBytes,
);

DateTime _time(int ms) => DateTime.fromMillisecondsSinceEpoch(ms);

DateTime? _timeOrNull(int? ms) => ms == null ? null : _time(ms);

Duration? _msOrNull(int? ms) => ms == null ? null : Duration(milliseconds: ms);

Identity _identity(rt.IdentityStatus s) => Identity(
  kind: IdentityKind.values.byName(s.kind.name),
  username: s.username,
  account: AccountStatus.values.byName(s.account.name),
  pendingRecovery: s.pendingRecovery == null
      ? null
      : PendingRecovery(
          username: s.pendingRecovery!.username,
          expiresAt: DateTime.fromMillisecondsSinceEpoch(
            s.pendingRecovery!.expiresAt.toInt() * 1000,
          ),
        ),
);

rt.DeviceDescriptor _device(DeviceDescriptor d) => rt.DeviceDescriptor(
  platform: d.platform,
  stableId: d.stableId,
  model: d.model,
  os: d.os,
  name: d.name,
);

RecoveryProgress _recovery(rt.RecoveryProgress p) => RecoveryProgress(
  state: RecoveryState.values.byName(p.state.name),
  username: p.username,
);

LinkInfo _link(rt.LinkStatus l) => LinkInfo(
  connection: LinkConnection.values.byName(l.state.name),
  relay: _relay(l.relay),
  relayDetail: l.relayDetail,
  engineRunning: l.engineRunning,
  engineError: l.engineError == null ? null : mapSynkError(l.engineError!),
);

Contact _contact(rt.ContactView c) => Contact(
  username: c.username,
  online: c.online,
  isMine: c.isMine,
  status: ContactStatus.values.byName(c.status.name),
  since: _time(c.since),
);

ContactsState _contacts(rt.ContactList l) => ContactsState(
  contacts: [for (final c in l.contacts) _contact(c)],
  waiting: [
    for (final w in l.waiting)
      WaitingContact(username: w.username, since: _time(w.since)),
  ],
);

// Transfer states, routes, and the relay state are mapped case by case (no
// name lookup), so a new engine state fails analysis here instead of at run
// time.

TransferPhase _phase(rt.Phase p) => switch (p) {
  rt.Phase.sending => TransferPhase.sending,
  rt.Phase.receiving => TransferPhase.receiving,
  rt.Phase.paused => TransferPhase.paused,
  rt.Phase.held => TransferPhase.held,
  rt.Phase.delivered => TransferPhase.delivered,
  rt.Phase.saved => TransferPhase.saved,
  rt.Phase.expired => TransferPhase.expired,
  rt.Phase.failed => TransferPhase.failed,
  rt.Phase.cancelled => TransferPhase.cancelled,
};

PauseKind _pause(rt.PauseKind p) => switch (p) {
  rt.PauseKind.none => PauseKind.none,
  rt.PauseKind.offline => PauseKind.offline,
  rt.PauseKind.user => PauseKind.user,
  rt.PauseKind.peerPaused => PauseKind.peerPaused,
  rt.PauseKind.waitingForWifi => PauseKind.waitingForWifi,
  rt.PauseKind.lowStorage => PauseKind.lowStorage,
  rt.PauseKind.error => PauseKind.error,
};

TransferRoute _route(rt.RouteKind r) => switch (r) {
  rt.RouteKind.unknown => TransferRoute.unknown,
  rt.RouteKind.direct => TransferRoute.direct,
  rt.RouteKind.relayed => TransferRoute.relayed,
  rt.RouteKind.held => TransferRoute.held,
};

RelayConnection _relay(rt.RelayStateKind r) => switch (r) {
  rt.RelayStateKind.unknown => RelayConnection.unknown,
  rt.RelayStateKind.disabled => RelayConnection.disabled,
  rt.RelayStateKind.connecting => RelayConnection.connecting,
  rt.RelayStateKind.connected => RelayConnection.connected,
  rt.RelayStateKind.refused => RelayConnection.refused,
};

Transfer _transfer(rt.TransferView t) => Transfer(
  id: t.id,
  peer: t.peer,
  direction: TransferDirection.values.byName(t.direction.name),
  status: TransferStatus(
    phase: _phase(t.status.phase),
    pause: _pause(t.status.pause),
    errorCode: t.status.errorCode,
    errorMessage: t.status.errorMessage,
    byPeer: t.status.byPeer,
    heldHoursLeft: t.status.heldHoursLeft,
    needsDecision: t.status.needsDecision,
    keyWarning: t.status.keyWarning,
  ),
  files: [
    for (final f in t.files)
      TransferFile(
        index: f.index,
        name: f.name,
        size: f.size,
        phase: _phase(f.phase),
        heldHoursLeft: f.heldHoursLeft,
        errorCode: f.errorCode,
        errorMessage: f.errorMessage,
        doneBytes: f.doneBytes,
        savedPath: f.savedPath,
      ),
  ],
  note: t.note,
  route: _route(t.route),
  doneBytes: t.doneBytes,
  totalBytes: t.totalBytes,
  createdAt: _time(t.createdAt),
  updatedAt: _time(t.updatedAt),
  finishedAt: _timeOrNull(t.finishedAt),
  live: t.live,
  canSendAgain: t.canSendAgain,
  isGuest: t.isGuest,
  albumId: t.albumId,
  albumOnly: t.albumOnly,
);

Album _album(rt.AlbumView a) => Album(
  id: a.id,
  name: a.name,
  owner: a.owner,
  members: List.unmodifiable(a.members),
  pinned: a.pinned,
  createdAt: _time(a.createdAt),
);

GuestLink _guestLink(rt.GuestLinkView l) => GuestLink(
  link: l.link,
  windowLeft: Duration(seconds: l.windowLeftSecs),
);

GuestOffer _guestOffer(rt.GuestOfferView o) => GuestOffer(
  batch: o.batch,
  device: o.device,
  from: o.from,
  files: [
    for (final f in o.files) GuestFile(name: f.name, size: f.size.toInt()),
  ],
  totalBytes: o.totalBytes.toInt(),
);

EngineSnapshot _snapshot(rt.AppSnapshot s) => EngineSnapshot(
  seq: s.seq,
  state: EngineState(
    identity: _identity(s.identity),
    link: _link(s.link),
    contacts: _contacts(s.contacts),
    transfers: [for (final t in s.transfers) _transfer(t)],
    albums: [for (final a in s.albums) _album(a)],
    metered: s.metered,
  ),
);

EngineEvent _event(rt.AppEvent e) {
  final seq = e.seq;
  String user() => e.username ?? '';
  return switch (e.kind) {
    rt.AppEventKind.transferUpdated => TransferUpdated(
      seq,
      _transfer(e.transfer!),
    ),
    rt.AppEventKind.transferRemoved => TransferRemoved(seq, e.transferId!),
    rt.AppEventKind.contactsChanged => ContactsChanged(
      seq,
      _contacts(e.contacts!),
    ),
    rt.AppEventKind.contactOnline => NoticeEvent(
      seq,
      ContactOnlineNotice(user()),
    ),
    rt.AppEventKind.contactOffline => NoticeEvent(
      seq,
      ContactOfflineNotice(user()),
    ),
    rt.AppEventKind.keyChanged => NoticeEvent(seq, KeyChangedNotice(user())),
    rt.AppEventKind.linkChanged => LinkChanged(seq, _link(e.link!)),
    rt.AppEventKind.identityChanged => IdentityChanged(
      seq,
      _identity(e.identity!),
    ),
    rt.AppEventKind.identityInvalidated => NoticeEvent(
      seq,
      const IdentityInvalidatedNotice(),
      identity: e.identity == null ? null : _identity(e.identity!),
    ),
    rt.AppEventKind.resync => ResyncNeeded(seq),
    rt.AppEventKind.guestWaiting => GuestWaiting(
      seq,
      _guestOffer(e.guestOffer!),
    ),
    rt.AppEventKind.guestGone => GuestGone(seq, e.guestBatch!),
    rt.AppEventKind.guestEnded => GuestEnded(seq),
    rt.AppEventKind.albumUpdated => AlbumUpdated(seq, _album(e.album!)),
    rt.AppEventKind.albumRemoved => AlbumRemoved(seq, e.albumId!),
  };
}

// ------------------------------------------------- platform key callbacks

Future<rt.DeviceKeyAnswer> _deviceKey(PlatformKeys keys, bool create) async {
  try {
    final r = await keys.deviceKey(create: create);
    return rt.DeviceKeyAnswer(
      state: rt.DeviceKeyState.values.byName(r.status.name),
      publicKey: r.publicKey,
      detail: r.detail,
    );
  } catch (e) {
    return rt.DeviceKeyAnswer(
      state: rt.DeviceKeyState.failed,
      detail: e.runtimeType.toString(),
    );
  }
}

Future<rt.SignAnswer> _sign(PlatformKeys keys, rt.SignRequest req) async {
  try {
    final purpose = switch (req.purpose) {
      rt.SignPurposeKind.register => SignPurpose.register,
      rt.SignPurposeKind.rotateKeys => SignPurpose.rotateKeys,
    };
    final r = await keys.sign(purpose, req.messages);
    return rt.SignAnswer(
      outcome: rt.SignOutcome.values.byName(r.status.name),
      signatures: r.signatures ?? const [],
      detail: r.detail,
    );
  } catch (e) {
    return rt.SignAnswer(
      outcome: rt.SignOutcome.failed,
      signatures: const [],
      detail: e.runtimeType.toString(),
    );
  }
}

Future<rt.SecretAnswer> _secret(Future<SecretResult> Function() call) async {
  try {
    final r = await call();
    return rt.SecretAnswer(
      outcome: rt.SecretOutcome.values.byName(r.status.name),
      bytes: r.bytes,
      detail: r.detail,
    );
  } catch (e) {
    return rt.SecretAnswer(
      outcome: rt.SecretOutcome.failed,
      detail: e.runtimeType.toString(),
    );
  }
}

/// Exposed for the enum-name mapping test only.
@visibleForTesting
final nativeEnumChecks = <String, void Function()>{
  'phase': () {
    for (final p in rt.Phase.values) {
      _phase(p);
    }
  },
  'pause': () {
    for (final p in rt.PauseKind.values) {
      _pause(p);
    }
  },
  'route': () {
    for (final p in rt.RouteKind.values) {
      _route(p);
    }
  },
  'direction': () {
    for (final p in rt.TransferDirection.values) {
      TransferDirection.values.byName(p.name);
    }
  },
  'contact': () {
    for (final p in rt.ContactStatusKind.values) {
      ContactStatus.values.byName(p.name);
    }
  },
  'identity': () {
    for (final p in rt.IdentityKind.values) {
      IdentityKind.values.byName(p.name);
    }
  },
  'link': () {
    for (final p in rt.LinkStateKind.values) {
      LinkConnection.values.byName(p.name);
    }
    for (final p in rt.RelayStateKind.values) {
      _relay(p);
    }
  },
  'error': () {
    for (final p in rt.SynkErrorCode.values) {
      EngineErrorCode.values.byName(p.name);
    }
  },
  'recovery': () {
    for (final p in rt.RecoveryState.values) {
      RecoveryState.values.byName(p.name);
    }
  },
  'username': () {
    for (final p in rt.UsernameProblem.values) {
      UsernameProblem.values.byName(p.name);
    }
  },
  'keys': () {
    for (final s in DeviceKeyStatus.values) {
      rt.DeviceKeyState.values.byName(s.name);
    }
    for (final s in SignStatus.values) {
      rt.SignOutcome.values.byName(s.name);
    }
    for (final s in SecretStatus.values) {
      rt.SecretOutcome.values.byName(s.name);
    }
  },
};
