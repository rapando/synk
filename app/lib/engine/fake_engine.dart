import 'dart:async';

import 'package:flutter/foundation.dart';

import 'engine_backend.dart';
import 'file_names.dart';
import 'models.dart';

/// An in-memory [EngineBackend] for widget and repository tests (tasks 15/16).
///
/// It behaves like the engine where the UI can tell: state changes arrive as
/// numbered events, a snapshot carries the latest number, errors are
/// [EngineError]s with the real codes. Tests script the other side with the
/// `simulate…`/`set…` methods and read [calls] to check what the UI asked for.
///
/// ```dart
/// final engine = FakeEngine.registered('sam', contacts: [FakeEngine.contact('bob')]);
/// await tester.pumpWidget(ProviderScope(
///   overrides: [engineBackendProvider.overrideWithValue(engine)],
///   child: const SynkApp(),
/// ));
/// final id = engine.simulateIncoming('bob', {'photo.jpg': 2000000});
/// engine.simulateProgress(id, 1000000);
/// ```
class FakeEngine implements EngineBackend {
  FakeEngine({
    EngineState initial = EngineState.initial,
    this.reattached = false,
    DateTime Function()? clock,
  }) : _state = initial,
       _clock = clock ?? DateTime.now;

  /// A registered device with [contacts] and an online link.
  factory FakeEngine.registered(
    String username, {
    List<Contact> contacts = const [],
    List<Transfer> transfers = const [],
    List<Album> albums = const [],
    DateTime Function()? clock,
    AccountStatus account = AccountStatus.unknown,
  }) => FakeEngine(
    clock: clock,
    initial: EngineState(
      identity: Identity(
        kind: IdentityKind.registered,
        username: username,
        account: account,
      ),
      link: const LinkInfo(
        connection: LinkConnection.online,
        relay: RelayConnection.connected,
        engineRunning: true,
      ),
      contacts: ContactsState(contacts: contacts),
      transfers: transfers,
      albums: albums,
    ),
  );

  /// A connected contact for test set-up.
  static Contact contact(
    String username, {
    bool online = true,
    bool isMine = false,
    ContactStatus status = ContactStatus.connected,
  }) => Contact(
    username: username,
    online: online,
    isMine: isMine,
    status: status,
    since: DateTime.fromMillisecondsSinceEpoch(0),
  );

  @override
  final bool reattached;

  @override
  bool get insecureSoftwareKeys => true;

  final DateTime Function() _clock;
  final _events = StreamController<EngineEvent>.broadcast();
  EngineState _state;
  int _seq = 0;
  int _ids = 0;

  /// Every call the app made, e.g. `pause:<id>`, `send:bob`.
  final List<String> calls = [];

  /// The `names` of every `send`, in order (null: the file's own name).
  final List<List<String?>> sendNames = [];

  /// Usernames someone else has (register fails with `usernameTaken`;
  /// [recoverUsername] needs the name to be in here, else `usernameNotTaken`).
  final Set<String> takenUsernames = {};

  /// What the next [recoveryStatus] poll finds (then cleared; null or
  /// [RecoveryState.pending] keeps the request waiting). `approved` makes the
  /// device registered under the requested name, `rejected` and `closed` clear
  /// the request. [cancelRecovery] closes it unless this is `approved`.
  RecoveryState? recoveryDecision;

  /// The descriptors passed to [register] and [recoverUsername], in order.
  final List<DeviceDescriptor> registerDevices = [];
  final List<DeviceDescriptor> recoverDevices = [];

  /// New registrations start [AccountStatus.pending] (the server requires
  /// approval); otherwise they start [AccountStatus.approved].
  bool requireApproval = false;

  /// What [checkAccountStatus] finds on the server next (then cleared); null
  /// keeps the current status.
  AccountStatus? serverAccountStatus;

  /// Usernames that already added this device (an add connects at once).
  final Set<String> mutualAdds = {};

  /// Invite links → inviter username, for preview/accept.
  final Map<String, String> invitesFromOthers = {};

  /// File sizes for [send] by path (default 1000 bytes).
  final Map<String, int> fileSizes = {};

  /// The next call throws this (then it is cleared).
  EngineError? failNext;

  bool _shutDown = false;

  /// Transfer-details telemetry set by the `simulate…` calls, by transfer id.
  final Map<String, _Telemetry> _telemetry = {};

  /// The engine's text for `quota_exceeded` (the server's hold limits).
  static const quotaExceededMessage =
      'too large to hold for an offline receiver: the server holds at most '
      '5 GB per file and 20 GB per sender';

  /// Current state (what a snapshot would return).
  EngineState get state => _state;

  // ---------------------------------------------------------------- plumbing

  void _check(String call) {
    calls.add(call);
    if (_shutDown) {
      throw const EngineError(EngineErrorCode.shutDown, 'shut down');
    }
    final f = failNext;
    if (f != null) {
      failNext = null;
      throw f;
    }
  }

  void _emit(EngineEvent Function(int seq) make) {
    _seq += 1;
    _events.add(make(_seq));
  }

  void _putTransfer(Transfer t) {
    final list = [..._state.transfers];
    final i = list.indexWhere((x) => x.id == t.id);
    if (i >= 0) {
      list[i] = t;
    } else {
      list.add(t);
    }
    _state = _state.copyWith(transfers: List.unmodifiable(list));
    _emit((seq) => TransferUpdated(seq, t));
  }

  Transfer _need(String id) {
    final t = _state.transfer(id);
    if (t == null) {
      throw const EngineError(
        EngineErrorCode.unknownTransfer,
        'unknown transfer',
      );
    }
    return t;
  }

  static TransferPhase _moving(Transfer t) =>
      t.isOutgoing ? TransferPhase.sending : TransferPhase.receiving;

  Transfer _withPhase(
    Transfer t,
    TransferPhase phase, {
    PauseKind pause = PauseKind.none,
    String? errorCode,
    String? errorMessage,
    bool byPeer = false,
    int? heldHoursLeft,
    bool keepDoneFiles = true,
  }) {
    final now = _clock();
    final finished = phase.isFinished;
    final message =
        errorMessage ??
        (errorCode == 'quota_exceeded' ? quotaExceededMessage : null);
    final done =
        phase == TransferPhase.delivered || phase == TransferPhase.saved;
    return Transfer(
      id: t.id,
      peer: t.peer,
      direction: t.direction,
      status: TransferStatus(
        phase: phase,
        pause: pause,
        errorCode: errorCode,
        errorMessage: message,
        byPeer: byPeer,
        heldHoursLeft: heldHoursLeft,
        needsDecision:
            pause == PauseKind.waitingForWifi &&
            !t.isOutgoing &&
            _state.metered,
        keyWarning:
            errorCode == 'not_contact' || errorCode == 'bad_certificate',
      ),
      files: [
        for (final f in t.files)
          _file(
            f,
            keepDoneFiles &&
                    (f.phase == TransferPhase.delivered ||
                        f.phase == TransferPhase.saved)
                ? f.phase
                : phase,
            phase,
            heldHoursLeft,
            errorCode,
            message,
            done,
            t.isOutgoing,
          ),
      ],
      note: t.note,
      route: t.route,
      doneBytes: done ? t.totalBytes : t.doneBytes,
      totalBytes: t.totalBytes,
      createdAt: t.createdAt,
      updatedAt: now,
      finishedAt: finished ? now : null,
      live: !finished || t.live,
      canSendAgain:
          t.isOutgoing &&
          (phase == TransferPhase.failed ||
              phase == TransferPhase.cancelled ||
              phase == TransferPhase.expired),
      isGuest: t.isGuest,
    );
  }

  /// One file after the send moved to [phase] (the file is in [filePhase]).
  static TransferFile _file(
    TransferFile f,
    TransferPhase filePhase,
    TransferPhase phase,
    int? heldHoursLeft,
    String? errorCode,
    String? errorMessage,
    bool done,
    bool outgoing,
  ) {
    final same = filePhase == phase;
    return TransferFile(
      index: f.index,
      name: f.name,
      size: f.size,
      phase: filePhase,
      heldHoursLeft: filePhase == TransferPhase.held ? heldHoursLeft : null,
      errorCode: same ? errorCode : null,
      errorMessage: same ? errorMessage : null,
      doneBytes: done ? f.size : f.doneBytes,
      savedPath: done && !outgoing
          ? (f.savedPath ?? '/Downloads/Synk/${f.name}')
          : f.savedPath,
    );
  }

  Transfer _newTransfer({
    String? peer,
    required TransferDirection direction,
    required Map<String, int> files,
    List<String>? names,
    String? note,
    bool isGuest = false,
    String? albumId,
    bool albumOnly = false,
  }) {
    _ids += 1;
    final now = _clock();
    final entries = files.entries.toList();
    final list = [
      for (var i = 0; i < entries.length; i++)
        TransferFile(
          index: i,
          name: names != null ? names[i] : entries[i].key.split('/').last,
          size: entries[i].value,
          phase: direction == TransferDirection.outgoing
              ? TransferPhase.sending
              : TransferPhase.receiving,
          doneBytes: 0,
        ),
    ];
    return Transfer(
      id: 'fake-$_ids',
      peer: peer,
      direction: direction,
      status: TransferStatus(
        phase: direction == TransferDirection.outgoing
            ? TransferPhase.sending
            : TransferPhase.receiving,
      ),
      files: List.unmodifiable(list),
      note: note,
      route: TransferRoute.direct,
      doneBytes: 0,
      totalBytes: files.values.fold(0, (a, b) => a + b),
      createdAt: now,
      updatedAt: now,
      live: true,
      isGuest: isGuest,
      albumId: albumId,
      albumOnly: albumOnly,
    );
  }

  // ------------------------------------------------------- scripting (tests)

  void setIdentity(Identity identity) {
    _state = _state.copyWith(identity: identity);
    _emit((seq) => IdentityChanged(seq, identity));
  }

  void setLink(LinkInfo link) {
    _state = _state.copyWith(link: link);
    _emit((seq) => LinkChanged(seq, link));
  }

  void setContacts(ContactsState contacts) {
    _state = _state.copyWith(contacts: contacts);
    _emit((seq) => ContactsChanged(seq, contacts));
  }

  /// A contact comes online or goes offline (list update plus notice).
  void simulatePresence(String username, {required bool online}) {
    setContacts(
      ContactsState(
        contacts: [
          for (final c in _state.contacts.contacts)
            c.username == username
                ? Contact(
                    username: c.username,
                    online: online,
                    isMine: c.isMine,
                    status: c.status,
                    since: c.since,
                  )
                : c,
        ],
        waiting: _state.contacts.waiting,
      ),
    );
    _emit(
      (seq) => NoticeEvent(
        seq,
        online ? ContactOnlineNotice(username) : ContactOfflineNotice(username),
      ),
    );
  }

  /// [username] presents another device key: blocked with the warning.
  void simulateKeyChange(String username) {
    setContacts(
      ContactsState(
        contacts: [
          for (final c in _state.contacts.contacts)
            c.username == username
                ? Contact(
                    username: c.username,
                    online: false,
                    isMine: c.isMine,
                    status: ContactStatus.keyChanged,
                    since: c.since,
                  )
                : c,
        ],
        waiting: _state.contacts.waiting,
      ),
    );
    _emit((seq) => NoticeEvent(seq, KeyChangedNotice(username)));
  }

  /// The person running the server changed this account's status (approval,
  /// rejection, disable, enable). The engine runs only while approved.
  void simulateAccountStatus(AccountStatus status) {
    final current = _state.identity;
    setIdentity(
      Identity(kind: current.kind, username: current.username, account: status),
    );
    final running = status == AccountStatus.approved;
    if (_state.link.engineRunning != running) {
      setLink(
        LinkInfo(
          connection: _state.link.connection,
          relay: running ? RelayConnection.connected : RelayConnection.unknown,
          engineRunning: running,
        ),
      );
    }
  }

  /// The device key was invalidated: identity reset.
  void simulateKeyInvalidated() {
    const identity = Identity(kind: IdentityKind.keyInvalidated);
    _state = _state.copyWith(identity: identity, contacts: ContactsState.empty);
    _emit(
      (seq) => NoticeEvent(
        seq,
        const IdentityInvalidatedNotice(),
        identity: identity,
      ),
    );
  }

  /// A send from [peer] arrives. Returns its id.
  String simulateIncoming(
    String peer,
    Map<String, int> files, {
    String? note,
    bool waitForWifi = false,
  }) {
    var t = _newTransfer(
      peer: peer,
      direction: TransferDirection.incoming,
      files: files,
      note: note,
    );
    if (waitForWifi) {
      t = _withPhase(t, TransferPhase.paused, pause: PauseKind.waitingForWifi);
    }
    _putTransfer(t);
    return t.id;
  }

  // ---------------------------------------------------- guest receive

  /// The link [guestStart] makes (a fixed fake: nothing listens).
  static const guestLinkText =
      'http://192.168.1.20:49152/g/fakeToken#k=fakeKey';

  /// [guestStart] throws `noLocalNetwork` (no Wi-Fi or Ethernet).
  bool noLocalNetwork = false;

  /// [guestAllow] throws `storageFull`.
  bool guestStorageFull = false;

  GuestLink? _guestLink;
  final List<GuestOffer> _guestWaiting = [];
  final Map<String, GuestOffer> _guestAllowed = {};

  /// The batches waiting for Allow or Decline.
  List<GuestOffer> get guestWaiting => List.unmodifiable(_guestWaiting);

  /// A guest's page offers a batch (waits for Allow). Returns its id.
  String simulateGuestOffer(
    Map<String, int> files, {
    String device = 'iPhone',
    String from = '192.168.1.42',
  }) {
    _ids += 1;
    final offer = GuestOffer(
      batch: 'batch-$_ids',
      device: device,
      from: from,
      files: [
        for (final e in files.entries) GuestFile(name: e.key, size: e.value),
      ],
      totalBytes: files.values.fold(0, (a, b) => a + b),
    );
    _guestWaiting.add(offer);
    _emit((seq) => GuestWaiting(seq, offer));
    return offer.batch;
  }

  /// The id of the guest transfer [guestAllow] made for [batch].
  final Map<String, String> guestTransfers = {};

  /// A waiting batch is gone without an answer (the guest cancelled).
  void simulateGuestGone(String batch) {
    _guestWaiting.removeWhere((o) => o.batch == batch);
    _emit((seq) => GuestGone(seq, batch));
  }

  /// The link ended by itself (window over, network lost).
  void simulateGuestEnded() {
    _guestLink = null;
    _guestWaiting.clear();
    _emit(GuestEnded.new);
  }

  /// Verified bytes so far; attributed to files in order, like the engine.
  void simulateProgress(String id, int doneBytes) {
    final t = _need(id);
    var left = doneBytes;
    final files = [
      for (final f in t.files)
        () {
          final d = left < f.size ? left : f.size;
          left -= d;
          return TransferFile(
            index: f.index,
            name: f.name,
            size: f.size,
            phase: f.phase,
            heldHoursLeft: f.heldHoursLeft,
            errorCode: f.errorCode,
            errorMessage: f.errorMessage,
            doneBytes: d,
            savedPath: f.savedPath,
          );
        }(),
    ];
    _putTransfer(
      Transfer(
        id: t.id,
        peer: t.peer,
        direction: t.direction,
        status: t.status,
        files: files,
        note: t.note,
        route: t.route,
        doneBytes: doneBytes,
        totalBytes: t.totalBytes,
        createdAt: t.createdAt,
        updatedAt: _clock(),
        finishedAt: t.finishedAt,
        live: t.live,
        canSendAgain: t.canSendAgain,
        isGuest: t.isGuest,
      ),
    );
  }

  /// The send moves to [phase] (e.g. `paused` with `PauseKind.offline`,
  /// `held` with hours left, `failed` with a code).
  void simulatePhase(
    String id,
    TransferPhase phase, {
    PauseKind pause = PauseKind.none,
    String? errorCode,
    String? errorMessage,
    bool byPeer = false,
    int? heldHoursLeft,
  }) => _putTransfer(
    _withPhase(
      _need(id),
      phase,
      pause: pause,
      errorCode: errorCode,
      errorMessage: errorMessage,
      byPeer: byPeer,
      heldHoursLeft: heldHoursLeft,
    ),
  );

  /// Outgoing to an offline receiver: the files went to the server's hold
  /// store (route Held) and wait there "Held · [hoursLeft] h left".
  void simulateHeld(String id, {int hoursLeft = 24}) {
    simulateRoute(id, TransferRoute.held);
    final t = _need(id);
    final tel = _telemetry.putIfAbsent(id, _Telemetry.new);
    tel.heldExpiresAt = _clock().add(Duration(hours: hoursLeft));
    tel.holdDone ??= t.totalBytes;
    tel.holdTotal ??= t.totalBytes;
    _putTransfer(_withPhase(t, TransferPhase.held, heldHoursLeft: hoursLeft));
  }

  /// The held copy expired on the server (terminal). Outgoing sends with known
  /// files offer Send again; incoming ones lose their partial data.
  void simulateExpired(String id) {
    _telemetry[id]?.heldExpiresAt = null;
    _putTransfer(_withPhase(_need(id), TransferPhase.expired));
  }

  /// The hold store refused the send (over 5 GB per file or 20 GB per sender):
  /// Failed with `quota_exceeded` and the engine's text.
  void simulateQuotaExceeded(String id) =>
      simulatePhase(id, TransferPhase.failed, errorCode: 'quota_exceeded');

  /// Bytes through the hold store (Transfer details), like the engine's
  /// `HoldProgress` event.
  void simulateHoldProgress(String id, int doneBytes, int totalBytes) {
    final tel = _telemetry.putIfAbsent(id, _Telemetry.new);
    tel.holdDone = doneBytes;
    tel.holdTotal = totalBytes;
    _touch(id);
  }

  /// Compression savings (Transfer details), like the engine's `Compression`
  /// event: [rawBytes] leaf bytes went over the network as [wireBytes].
  void simulateCompression(String id, int rawBytes, int wireBytes) {
    final tel = _telemetry.putIfAbsent(id, _Telemetry.new);
    tel.rawBytes = rawBytes;
    tel.wireBytes = wireBytes;
    _touch(id);
  }

  /// Speed and time left (Transfer details), like the engine's progress
  /// telemetry.
  void simulateSpeed(String id, double bytesPerSecond, {Duration? timeLeft}) {
    final tel = _telemetry.putIfAbsent(id, _Telemetry.new);
    tel.speed = bytesPerSecond;
    tel.timeLeft = timeLeft;
    _touch(id);
  }

  /// The relay connection changed ([RelayConnection.refused] with the
  /// relay's reason in [detail]).
  void simulateRelay(RelayConnection relay, {String? detail}) => setLink(
    LinkInfo(
      connection: _state.link.connection,
      relay: relay,
      relayDetail: relay == RelayConnection.refused ? detail : null,
      engineRunning: _state.link.engineRunning,
      engineError: _state.link.engineError,
    ),
  );

  /// The engine re-sends a transfer whose details changed.
  void _touch(String id) {
    final t = _need(id);
    _putTransfer(
      Transfer(
        id: t.id,
        peer: t.peer,
        direction: t.direction,
        status: t.status,
        files: t.files,
        note: t.note,
        route: t.route,
        doneBytes: t.doneBytes,
        totalBytes: t.totalBytes,
        createdAt: t.createdAt,
        updatedAt: _clock(),
        finishedAt: t.finishedAt,
        live: t.live,
        canSendAgain: t.canSendAgain,
        isGuest: t.isGuest,
      ),
    );
  }

  /// Delivered (outgoing) or Saved (incoming).
  void simulateComplete(String id) {
    final t = _need(id);
    _putTransfer(
      _withPhase(
        t,
        t.isOutgoing ? TransferPhase.delivered : TransferPhase.saved,
      ),
    );
  }

  void simulateRoute(String id, TransferRoute route) {
    final t = _need(id);
    _putTransfer(
      Transfer(
        id: t.id,
        peer: t.peer,
        direction: t.direction,
        status: t.status,
        files: t.files,
        note: t.note,
        route: route,
        doneBytes: t.doneBytes,
        totalBytes: t.totalBytes,
        createdAt: t.createdAt,
        updatedAt: _clock(),
        finishedAt: t.finishedAt,
        live: t.live,
        canSendAgain: t.canSendAgain,
        isGuest: t.isGuest,
      ),
    );
  }

  /// Events were lost: the app should take a new snapshot.
  void simulateResync() => _emit(ResyncNeeded.new);

  // ------------------------------------------------------- EngineBackend

  @override
  Stream<EngineEvent> events() => _events.stream;

  @override
  Future<EngineSnapshot> snapshot() async {
    _check('snapshot');
    return EngineSnapshot(seq: _seq, state: _state);
  }

  @override
  Future<void> shutdown() async {
    calls.add('shutdown');
    _shutDown = true;
  }

  @override
  UsernameCheck validateUsername(String input) {
    var s = input.trim();
    if (s.startsWith('@')) s = s.substring(1);
    s = s.toLowerCase();
    if (s.length < 3 || s.length > 24) {
      return const UsernameCheck(valid: false, problem: UsernameProblem.length);
    }
    if (!RegExp(r'^[a-z0-9._]+$').hasMatch(s)) {
      return const UsernameCheck(
        valid: false,
        problem: UsernameProblem.character,
      );
    }
    return UsernameCheck(valid: true, normalized: s);
  }

  @override
  Future<Identity> register(
    String username, {
    DeviceDescriptor device = DeviceDescriptor.unknown,
  }) async {
    _check('register:$username');
    registerDevices.add(device);
    if (_state.identity.pendingRecovery != null) {
      throw EngineError(
        EngineErrorCode.recoveryPending,
        'a recovery request for @${_state.identity.pendingRecovery!.username} '
        'is already open',
      );
    }
    final check = validateUsername(username);
    if (!check.valid) {
      throw const EngineError(
        EngineErrorCode.invalidUsername,
        'invalid username',
      );
    }
    if (_state.identity.isRegistered) {
      throw const EngineError(
        EngineErrorCode.alreadyRegistered,
        'already registered',
      );
    }
    if (takenUsernames.contains(check.normalized)) {
      throw EngineError(
        EngineErrorCode.usernameTaken,
        'the username @${check.normalized} is taken',
      );
    }
    final identity = Identity(
      kind: IdentityKind.registered,
      username: check.normalized,
      account: requireApproval ? AccountStatus.pending : AccountStatus.approved,
    );
    setIdentity(identity);
    setLink(
      LinkInfo(
        connection: LinkConnection.online,
        relay: requireApproval
            ? RelayConnection.unknown
            : RelayConnection.connected,
        engineRunning: !requireApproval,
      ),
    );
    return identity;
  }

  @override
  Future<Identity> recoverUsername(
    String username, {
    DeviceDescriptor device = DeviceDescriptor.unknown,
  }) async {
    _check('recoverUsername:$username');
    recoverDevices.add(device);
    final check = validateUsername(username);
    if (!check.valid) {
      throw const EngineError(
        EngineErrorCode.invalidUsername,
        'invalid username',
      );
    }
    if (_state.identity.isRegistered) {
      throw const EngineError(
        EngineErrorCode.alreadyRegistered,
        'already registered',
      );
    }
    if (_state.identity.pendingRecovery != null) {
      throw EngineError(
        EngineErrorCode.recoveryPending,
        'a recovery request for @${_state.identity.pendingRecovery!.username} '
        'is already open',
      );
    }
    if (!takenUsernames.contains(check.normalized)) {
      throw EngineError(
        EngineErrorCode.usernameNotTaken,
        'the username @${check.normalized} is not taken',
      );
    }
    final identity = Identity(
      kind: IdentityKind.unregistered,
      pendingRecovery: PendingRecovery(
        username: check.normalized!,
        expiresAt: _clock().add(const Duration(days: 7)),
      ),
    );
    setIdentity(identity);
    return identity;
  }

  @override
  Future<RecoveryProgress> recoveryStatus() async {
    _check('recoveryStatus');
    final pending = _needRecovery();
    final decision = recoveryDecision;
    if (decision == null || decision == RecoveryState.pending) {
      return RecoveryProgress(
        state: RecoveryState.pending,
        username: pending.username,
      );
    }
    recoveryDecision = null;
    return _endRecovery(pending, decision);
  }

  @override
  Future<RecoveryProgress> cancelRecovery() async {
    _check('cancelRecovery');
    final pending = _needRecovery();
    final decision = recoveryDecision;
    recoveryDecision = null;
    return _endRecovery(
      pending,
      decision == RecoveryState.approved
          ? RecoveryState.approved
          : RecoveryState.closed,
    );
  }

  PendingRecovery _needRecovery() {
    final pending = _state.identity.pendingRecovery;
    if (pending == null) {
      throw const EngineError(
        EngineErrorCode.noRecovery,
        'there is no open recovery request',
      );
    }
    return pending;
  }

  RecoveryProgress _endRecovery(PendingRecovery pending, RecoveryState state) {
    if (state == RecoveryState.approved) {
      takenUsernames.remove(pending.username);
      setIdentity(
        Identity(
          kind: IdentityKind.registered,
          username: pending.username,
          account: AccountStatus.approved,
        ),
      );
      setLink(
        const LinkInfo(
          connection: LinkConnection.online,
          relay: RelayConnection.connected,
          engineRunning: true,
        ),
      );
    } else {
      setIdentity(Identity.unregistered);
    }
    return RecoveryProgress(state: state, username: pending.username);
  }

  @override
  Future<void> login() async => _check('login');

  @override
  Future<Identity> checkAccountStatus() async {
    _check('checkAccountStatus');
    _needRegistered();
    final next = serverAccountStatus;
    serverAccountStatus = null;
    if (next != null && next != _state.identity.account) {
      simulateAccountStatus(next);
    }
    return _state.identity;
  }

  @override
  Future<Identity> wipeIdentity() async {
    _check('wipeIdentity');
    setIdentity(Identity.unregistered);
    setContacts(ContactsState.empty);
    setLink(LinkInfo.initial);
    return Identity.unregistered;
  }

  void _needRegistered() {
    if (!_state.identity.isRegistered) {
      throw const EngineError(
        EngineErrorCode.notRegistered,
        'this device is not registered',
      );
    }
  }

  @override
  Future<ContactsState> refreshContacts() async {
    _check('refreshContacts');
    _needRegistered();
    return _state.contacts;
  }

  @override
  Future<AddContactResult> addContact(String username) async {
    _check('addContact:$username');
    _needRegistered();
    final name = validateUsername(username).normalized;
    if (name == null) {
      throw const EngineError(
        EngineErrorCode.invalidUsername,
        'invalid username',
      );
    }
    if (mutualAdds.contains(name)) {
      final c = contact(name);
      setContacts(
        ContactsState(
          contacts: [..._state.contacts.contacts, c]
            ..sort((a, b) => a.username.compareTo(b.username)),
          waiting: [
            for (final w in _state.contacts.waiting)
              if (w.username != name) w,
          ],
        ),
      );
      return AddContactResult(connected: true, contact: c);
    }
    setContacts(
      ContactsState(
        contacts: _state.contacts.contacts,
        waiting: [
          ..._state.contacts.waiting,
          WaitingContact(username: name, since: _clock()),
        ],
      ),
    );
    return const AddContactResult(connected: false);
  }

  @override
  Future<void> removeContact(String username) async {
    _check('removeContact:$username');
    _needRegistered();
    setContacts(
      ContactsState(
        contacts: [
          for (final c in _state.contacts.contacts)
            if (c.username != username) c,
        ],
        waiting: [
          for (final w in _state.contacts.waiting)
            if (w.username != username) w,
        ],
      ),
    );
  }

  @override
  Future<void> setMyDevice(String username, {required bool mine}) async {
    _check('setMyDevice:$username:$mine');
    _needRegistered();
    final c = _state.contacts.byUsername(username);
    if (c == null) {
      throw EngineError(
        EngineErrorCode.notAContact,
        '@$username is not a connected contact',
      );
    }
    setContacts(
      ContactsState(
        contacts: [
          for (final x in _state.contacts.contacts)
            x.username == username
                ? Contact(
                    username: x.username,
                    online: x.online,
                    isMine: mine,
                    status: x.status,
                    since: x.since,
                  )
                : x,
        ],
        waiting: _state.contacts.waiting,
      ),
    );
  }

  final List<InviteSummary> _invites = [];

  @override
  Future<Invite> createInvite() async {
    _check('createInvite');
    _needRegistered();
    _ids += 1;
    final now = _clock();
    final invite = Invite(
      id: 'invite-$_ids',
      link: 'https://synk.example/i/token-$_ids',
      appLink: 'synk://i/token-$_ids',
      expiresAt: now.add(const Duration(days: 7)),
    );
    _invites.add(
      InviteSummary(id: invite.id, createdAt: now, expiresAt: invite.expiresAt),
    );
    return invite;
  }

  @override
  Future<List<InviteSummary>> invites() async {
    _check('invites');
    _needRegistered();
    return List.unmodifiable(_invites);
  }

  @override
  Future<void> cancelInvite(String id) async {
    _check('cancelInvite:$id');
    _invites.removeWhere((i) => i.id == id);
  }

  String _inviter(String link) {
    final who = invitesFromOthers[link.trim()];
    if (who == null) {
      throw const EngineError(
        EngineErrorCode.inviteUnavailable,
        'the invite was used, cancelled, or expired',
      );
    }
    return who;
  }

  @override
  Future<InvitePreview> previewInvite(String link) async {
    _check('previewInvite');
    _needRegistered();
    final who = _inviter(link);
    return InvitePreview(
      username: who,
      alreadyConnected: _state.contacts.byUsername(who) != null,
    );
  }

  @override
  Future<Contact> acceptInvite(String link) async {
    _check('acceptInvite');
    _needRegistered();
    final who = _inviter(link);
    invitesFromOthers.remove(link.trim());
    final c = contact(who);
    setContacts(
      ContactsState(
        contacts: [
          for (final x in _state.contacts.contacts)
            if (x.username != who) x,
          c,
        ]..sort((a, b) => a.username.compareTo(b.username)),
        waiting: _state.contacts.waiting,
      ),
    );
    return c;
  }

  @override
  Future<String> send(
    String peer,
    List<String> paths, {
    List<String?> names = const [],
    String? note,
    String? albumId,
  }) async {
    _check('send:$peer');
    sendNames.add(names);
    _needRegistered();
    if (paths.isEmpty) {
      throw const EngineError(
        EngineErrorCode.noFiles,
        'a send needs at least one file',
      );
    }
    if (note != null && note.runes.length > 500) {
      throw const EngineError(
        EngineErrorCode.noteTooLong,
        'the note is over 500 characters',
      );
    }
    final c = _state.contacts.byUsername(peer);
    if (c == null || !c.canSend) {
      throw EngineError(
        c == null ? EngineErrorCode.notAContact : EngineErrorCode.keyChanged,
        '@$peer cannot receive files',
      );
    }
    // The same rules as the engine's `checked_offered_name`.
    final offered = <String>[];
    for (var i = 0; i < paths.length; i++) {
      final own = paths[i].split('/').last;
      final custom = i < names.length ? names[i] : null;
      if (custom == null) {
        offered.add(own);
        continue;
      }
      final ownParts = splitFileName(own);
      final parts = splitFileName(custom.trim());
      if (parts.extension != ownParts.extension ||
          checkFileNameStem(parts.stem, parts.extension) != null) {
        throw const EngineError(
          EngineErrorCode.invalidFileName,
          'the file name is not allowed',
        );
      }
      offered.add(custom.trim());
    }
    final album = albumId == null ? null : _album(albumId);
    if (album != null && !album.members.contains(peer)) {
      throw EngineError(
        EngineErrorCode.albumNotAllowed,
        '@$peer is not in this album',
      );
    }
    final files = {for (final p in paths) p: fileSizes[p] ?? 1000};
    final t = _newTransfer(
      peer: peer,
      direction: TransferDirection.outgoing,
      files: files,
      names: offered,
      note: note,
      albumId: albumId,
    );
    _putTransfer(t);
    // Fan-out: a copy for every other member, shown only in the album.
    if (album != null) {
      for (final member in album.members) {
        if (member == peer || member == _state.identity.username) continue;
        _putTransfer(
          _newTransfer(
            peer: member,
            direction: TransferDirection.outgoing,
            files: files,
            names: offered,
            albumId: albumId,
            albumOnly: true,
          ),
        );
      }
    }
    return t.id;
  }

  // ---------------------------------------------------------------- albums

  Album _album(String id) {
    final a = _state.album(id);
    if (a == null) {
      throw const EngineError(EngineErrorCode.unknownAlbum, 'unknown album');
    }
    return a;
  }

  Album _needOwned(String id) {
    final a = _album(id);
    if (a.owner != _state.identity.username) {
      throw const EngineError(
        EngineErrorCode.albumNotAllowed,
        'only the owner can change this album',
      );
    }
    return a;
  }

  String _albumName(String name) {
    final n = name.trim();
    if (n.isEmpty || n.runes.length > 40) {
      throw const EngineError(
        EngineErrorCode.invalidAlbumName,
        'an album name is 1 to 40 characters',
      );
    }
    return n;
  }

  void _putAlbum(Album a) {
    final list = [..._state.albums];
    final i = list.indexWhere((x) => x.id == a.id);
    if (i >= 0) {
      list[i] = a;
    } else {
      list.add(a);
    }
    _state = _state.copyWith(albums: List.unmodifiable(list));
    _emit((seq) => AlbumUpdated(seq, a));
  }

  @override
  Future<Album> createAlbum(String name, List<String> members) async {
    _check('createAlbum:$name');
    _needRegistered();
    final me = _state.identity.username!;
    final n = _albumName(name);
    for (final m in members) {
      if (_state.contacts.byUsername(m) == null) {
        throw EngineError(EngineErrorCode.notAContact, '@$m is not a contact');
      }
    }
    _ids += 1;
    final a = Album(
      id: 'album-$_ids',
      name: n,
      owner: me,
      members: List.unmodifiable([
        me,
        for (final m in members.toSet())
          if (m != me) m,
      ]),
      createdAt: _clock(),
    );
    _putAlbum(a);
    return a;
  }

  @override
  Future<Album> renameAlbum(String id, String name) async {
    _check('renameAlbum:$id');
    final a = _needOwned(id).copyWith(name: _albumName(name));
    _putAlbum(a);
    return a;
  }

  @override
  Future<Album> setAlbumMembers(String id, List<String> members) async {
    _check('setAlbumMembers:$id');
    final old = _needOwned(id);
    final a = old.copyWith(
      members: List.unmodifiable([
        old.owner,
        for (final m in members.toSet())
          if (m != old.owner) m,
      ]),
    );
    _putAlbum(a);
    return a;
  }

  @override
  Future<void> leaveAlbum(String id) async {
    _check('leaveAlbum:$id');
    _album(id);
    _state = _state.copyWith(
      albums: List.unmodifiable(_state.albums.where((a) => a.id != id)),
    );
    _emit((seq) => AlbumRemoved(seq, id));
  }

  /// At most two albums are pinned.
  @override
  Future<Album> setAlbumPinned(String id, bool pinned) async {
    _check('setAlbumPinned:$id:$pinned');
    final old = _album(id);
    if (pinned &&
        !old.pinned &&
        _state.albums.where((a) => a.pinned).length >= 2) {
      throw const EngineError(
        EngineErrorCode.albumPinLimit,
        'you can pin up to 2 albums',
      );
    }
    final a = old.copyWith(pinned: pinned);
    _putAlbum(a);
    return a;
  }

  @override
  Future<void> accept(String id) async {
    _check('accept:$id');
    final t = _need(id);
    _putTransfer(_withPhase(t, _moving(t)));
  }

  @override
  Future<void> decline(String id) async {
    _check('decline:$id');
    _putTransfer(_withPhase(_need(id), TransferPhase.cancelled));
  }

  @override
  Future<void> pause(String id) async {
    _check('pause:$id');
    _putTransfer(
      _withPhase(_need(id), TransferPhase.paused, pause: PauseKind.user),
    );
  }

  @override
  Future<void> resume(String id) async {
    _check('resume:$id');
    final t = _need(id);
    _putTransfer(_withPhase(t, _moving(t)));
  }

  @override
  Future<void> cancel(String id) async {
    _check('cancel:$id');
    _putTransfer(_withPhase(_need(id), TransferPhase.cancelled));
  }

  @override
  Future<void> retry(String id) async {
    _check('retry:$id');
    _need(id);
  }

  @override
  Future<String> sendAgain(String id) async {
    _check('sendAgain:$id');
    final t = _need(id);
    if (!t.canSendAgain || t.peer == null) {
      throw const EngineError(
        EngineErrorCode.notAllowed,
        'this send cannot be sent again',
      );
    }
    final again = _newTransfer(
      peer: t.peer!,
      direction: TransferDirection.outgoing,
      files: {for (final f in t.files) f.name: f.size},
      note: t.note,
    );
    _putTransfer(again);
    return again.id;
  }

  @override
  Future<void> pauseAll() async {
    _check('pauseAll');
    for (final t in _state.transfers.where((t) => !t.status.isFinished)) {
      _putTransfer(_withPhase(t, TransferPhase.paused, pause: PauseKind.user));
    }
  }

  @override
  Future<void> resumeAll() async {
    _check('resumeAll');
    for (final t in _state.transfers.where(
      (t) => t.status.pause == PauseKind.user,
    )) {
      _putTransfer(_withPhase(t, _moving(t)));
    }
  }

  @override
  Future<TransferDetails> transferDetails(String id) async {
    _check('transferDetails:$id');
    final t = _need(id);
    const leaf = 256 * 1024;
    final tel = _telemetry[id];
    final raw = tel?.rawBytes;
    final wire = tel?.wireBytes;
    final moving =
        t.status.phase == TransferPhase.sending ||
        t.status.phase == TransferPhase.receiving;
    return TransferDetails(
      transfer: t,
      speedBytesPerSecond: moving ? tel?.speed : null,
      timeLeft: moving ? tel?.timeLeft : null,
      route: t.route,
      rawBytes: raw,
      wireBytes: wire,
      compressionSavedBytes: raw == null || wire == null ? null : raw - wire,
      holdDoneBytes: tel?.holdDone,
      holdTotalBytes: tel?.holdTotal,
      heldExpiresAt: t.status.phase == TransferPhase.held
          ? tel?.heldExpiresAt
          : null,
      verifiedBytes: t.doneBytes,
      verifiedParts: t.doneBytes >= t.totalBytes
          ? (t.totalBytes + leaf - 1) ~/ leaf
          : t.doneBytes ~/ leaf,
      totalParts: (t.totalBytes + leaf - 1) ~/ leaf,
    );
  }

  @override
  Future<int> deleteHistory(List<String> ids) async {
    _check('deleteHistory');
    var n = 0;
    for (final id in ids) {
      final t = _state.transfer(id);
      if (t == null || !t.status.isFinished) continue;
      _state = _state.copyWith(
        transfers: List.unmodifiable(_state.transfers.where((x) => x.id != id)),
      );
      _telemetry.remove(id);
      _emit((seq) => TransferRemoved(seq, id));
      n++;
    }
    return n;
  }

  @override
  Future<void> networkChanged() async => _check('networkChanged');

  /// The last push token set (null after [clearPushToken]).
  String? pushToken;

  @override
  Future<void> setPushToken(String platform, String token) async {
    _check('setPushToken:$platform');
    pushToken = token;
  }

  @override
  Future<void> clearPushToken() async {
    _check('clearPushToken');
    pushToken = null;
  }

  @override
  Future<void> setMetered(bool metered) async {
    _check('setMetered:$metered');
    _state = _state.copyWith(metered: metered);
    // Like the engine: sends waiting for Wi-Fi start on Wi-Fi.
    for (final t in _state.transfers) {
      if (t.status.pause == PauseKind.waitingForWifi) {
        _putTransfer(
          metered
              ? _withPhase(
                  t,
                  TransferPhase.paused,
                  pause: PauseKind.waitingForWifi,
                )
              : _withPhase(t, _moving(t)),
        );
      }
    }
  }

  @override
  Future<GuestLink> guestStart() async {
    _check('guestStart');
    if (noLocalNetwork) {
      throw const EngineError(
        EngineErrorCode.noLocalNetwork,
        'no local network',
      );
    }
    return _guestLink ??= const GuestLink(
      link: guestLinkText,
      windowLeft: Duration(minutes: 15),
    );
  }

  @override
  Future<GuestStatus> guestStatus() async {
    _check('guestStatus');
    return GuestStatus(link: _guestLink, waiting: List.of(_guestWaiting));
  }

  @override
  Future<void> guestAllow(String batch) async {
    _check('guestAllow:$batch');
    final i = _guestWaiting.indexWhere((o) => o.batch == batch);
    if (i < 0) {
      throw const EngineError(EngineErrorCode.notAllowed, 'not waiting');
    }
    if (guestStorageFull) {
      throw const EngineError(EngineErrorCode.storageFull, 'storage full');
    }
    final offer = _guestWaiting.removeAt(i);
    _guestAllowed[batch] = offer;
    final t = _newTransfer(
      direction: TransferDirection.incoming,
      files: {for (final f in offer.files) f.name: f.size},
      isGuest: true,
    );
    guestTransfers[batch] = t.id;
    _putTransfer(t);
  }

  @override
  Future<void> guestDecline(String batch) async {
    _check('guestDecline:$batch');
    final i = _guestWaiting.indexWhere((o) => o.batch == batch);
    if (i < 0) {
      throw const EngineError(EngineErrorCode.notAllowed, 'not waiting');
    }
    _guestWaiting.removeAt(i);
  }

  @override
  Future<void> guestStop() async {
    _check('guestStop');
    if (_guestLink == null) return;
    simulateGuestEnded();
  }

  /// Closes the event stream (end of a test).
  @visibleForTesting
  Future<void> close() => _events.close();
}

/// Transfer-details numbers the fake engine was told about.
class _Telemetry {
  double? speed;
  Duration? timeLeft;
  int? rawBytes;
  int? wireBytes;
  int? holdDone;
  int? holdTotal;
  DateTime? heldExpiresAt;
}
