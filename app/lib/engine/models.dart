import 'package:flutter/foundation.dart';

/// Immutable engine models the UI uses. They are built only from the engine's
/// snapshot and event stream (see `EngineStore`); the UI never computes
/// transfer state itself. Times are local [DateTime]s, sizes are bytes.

// ---------------------------------------------------------------- identity

enum IdentityKind { unregistered, registered, keyInvalidated }

/// Whether the server lets this account work (PROTOCOL §8.2 "Account
/// approval"). Only an approved account can add people or send files.
enum AccountStatus {
  /// Not registered, or not known yet: treated like [approved] until the
  /// server says otherwise.
  unknown,

  /// Waiting for the person running the server to approve it.
  pending,
  approved,

  /// Not approved by the person running the server.
  rejected,

  /// Switched off by the person running the server.
  disabled,
}

/// What the app tells the server about the hardware, so the administrator can
/// compare a recovery request with the registration. Filled from the platform
/// plugin; every field may be empty. The engine hashes [stableId]; it is never
/// sent raw, logged, or shown. An empty [stableId] means unknown: registration
/// then sends no device record and recovery carries a random fingerprint.
@immutable
class DeviceDescriptor {
  const DeviceDescriptor({
    this.platform = '',
    this.stableId = '',
    this.model = '',
    this.os = '',
    this.name = '',
  });

  /// Nothing known (tests, the fake engine's default).
  static const unknown = DeviceDescriptor();

  /// `android`, `ios`, `macos` or `other`.
  final String platform;
  final String stableId;
  final String model;
  final String os;
  final String name;
}

/// An open username-recovery request: "a recovery request for @name is waiting".
@immutable
class PendingRecovery {
  const PendingRecovery({required this.username, required this.expiresAt});

  /// Without `@`.
  final String username;

  /// The server drops an unanswered request after this.
  final DateTime expiresAt;

  @override
  bool operator ==(Object other) =>
      other is PendingRecovery &&
      other.username == username &&
      other.expiresAt == expiresAt;

  @override
  int get hashCode => Object.hash(username, expiresAt);

  @override
  String toString() => 'PendingRecovery($username, $expiresAt)';
}

/// Where a recovery request stands.
enum RecoveryState {
  /// Waiting for the administrator.
  pending,

  /// The username is this device's now and the account is active.
  approved,

  /// Refused; the request is cleared.
  rejected,

  /// Withdrawn, replaced, or expired; the request is cleared.
  closed,
}

@immutable
class RecoveryProgress {
  const RecoveryProgress({required this.state, required this.username});

  final RecoveryState state;

  /// The username the request was for, without `@`.
  final String username;

  @override
  bool operator ==(Object other) =>
      other is RecoveryProgress &&
      other.state == state &&
      other.username == username;

  @override
  int get hashCode => Object.hash(state, username);

  @override
  String toString() => 'RecoveryProgress($state, $username)';
}

@immutable
class Identity {
  const Identity({
    required this.kind,
    this.username,
    this.account = AccountStatus.unknown,
    this.pendingRecovery,
  });

  static const unregistered = Identity(kind: IdentityKind.unregistered);

  final IdentityKind kind;

  /// Without `@`; set when [kind] is [IdentityKind.registered].
  final String? username;

  /// The account's status on the server.
  final AccountStatus account;

  /// An open recovery request; only while [kind] is
  /// [IdentityKind.unregistered]. Survives app restarts.
  final PendingRecovery? pendingRecovery;

  bool get isRegistered => kind == IdentityKind.registered;

  /// Registered and allowed to work: approved, or not known yet. Otherwise the
  /// root shows the account status screen instead of the app.
  bool get canUseApp =>
      isRegistered &&
      (account == AccountStatus.approved || account == AccountStatus.unknown);

  @override
  bool operator ==(Object other) =>
      other is Identity &&
      other.kind == kind &&
      other.username == username &&
      other.account == account &&
      other.pendingRecovery == pendingRecovery;

  @override
  int get hashCode => Object.hash(kind, username, account, pendingRecovery);

  @override
  String toString() =>
      'Identity($kind, $username, $account${pendingRecovery == null ? '' : ', recovering @${pendingRecovery!.username}'})';
}

enum UsernameProblem { length, character }

/// Instant local check of a username (SPEC §5). Whether it is free is only
/// known when registering.
@immutable
class UsernameCheck {
  const UsernameCheck({required this.valid, this.normalized, this.problem});

  final bool valid;

  /// Lowercase, without `@`, when valid.
  final String? normalized;
  final UsernameProblem? problem;

  @override
  bool operator ==(Object other) =>
      other is UsernameCheck &&
      other.valid == valid &&
      other.normalized == normalized &&
      other.problem == problem;

  @override
  int get hashCode => Object.hash(valid, normalized, problem);
}

// ---------------------------------------------------------------- link

enum LinkConnection {
  notStarted,
  connecting,
  online,
  offline,
  unauthorised,
  replaced,
  stopped,
}

enum RelayConnection {
  unknown,
  disabled,
  connecting,
  connected,

  /// The relay does not accept this device ([LinkInfo.relayDetail] says why):
  /// only direct paths and the hold store are used until it does.
  refused,
}

/// Server, relay, and engine state (connection banner).
@immutable
class LinkInfo {
  const LinkInfo({
    required this.connection,
    required this.relay,
    this.relayDetail,
    required this.engineRunning,
    this.engineError,
  });

  static const initial = LinkInfo(
    connection: LinkConnection.notStarted,
    relay: RelayConnection.unknown,
    engineRunning: false,
  );

  final LinkConnection connection;
  final RelayConnection relay;

  /// The relay's refusal reason.
  final String? relayDetail;
  final bool engineRunning;

  /// Why the engine could not start (it retries by itself).
  final EngineError? engineError;

  @override
  bool operator ==(Object other) =>
      other is LinkInfo &&
      other.connection == connection &&
      other.relay == relay &&
      other.relayDetail == relayDetail &&
      other.engineRunning == engineRunning &&
      other.engineError == engineError;

  @override
  int get hashCode =>
      Object.hash(connection, relay, relayDetail, engineRunning, engineError);
}

// ---------------------------------------------------------------- contacts

enum ContactStatus {
  connected,

  /// The username presents another device key: blocked with the key-change
  /// warning until the contact is removed.
  keyChanged,
  removed,
}

@immutable
class Contact {
  const Contact({
    required this.username,
    required this.online,
    required this.isMine,
    required this.status,
    required this.since,
  });

  final String username;
  final bool online;

  /// Marked as one of the person's own devices ("My devices").
  final bool isMine;
  final ContactStatus status;
  final DateTime since;

  bool get canSend => status == ContactStatus.connected;

  @override
  bool operator ==(Object other) =>
      other is Contact &&
      other.username == username &&
      other.online == online &&
      other.isMine == isMine &&
      other.status == status &&
      other.since == since;

  @override
  int get hashCode => Object.hash(username, online, isMine, status, since);

  @override
  String toString() => 'Contact(@$username, $status, online: $online)';
}

/// An add the other person has not returned yet ("Waiting").
@immutable
class WaitingContact {
  const WaitingContact({required this.username, required this.since});

  final String username;
  final DateTime since;

  @override
  bool operator ==(Object other) =>
      other is WaitingContact &&
      other.username == username &&
      other.since == since;

  @override
  int get hashCode => Object.hash(username, since);
}

@immutable
class ContactsState {
  const ContactsState({this.contacts = const [], this.waiting = const []});

  static const empty = ContactsState();

  /// Connected and blocked contacts, by username.
  final List<Contact> contacts;
  final List<WaitingContact> waiting;

  /// Saved devices, pinned in Chats.
  List<Contact> get myDevices => [
    for (final c in contacts)
      if (c.isMine) c,
  ];

  /// Everyone else.
  List<Contact> get people => [
    for (final c in contacts)
      if (!c.isMine) c,
  ];

  Contact? byUsername(String username) {
    for (final c in contacts) {
      if (c.username == username) return c;
    }
    return null;
  }

  @override
  bool operator ==(Object other) =>
      other is ContactsState &&
      listEquals(other.contacts, contacts) &&
      listEquals(other.waiting, waiting);

  @override
  int get hashCode =>
      Object.hash(Object.hashAll(contacts), Object.hashAll(waiting));
}

@immutable
class AddContactResult {
  const AddContactResult({required this.connected, this.contact});

  /// Mutual: connected now. Otherwise the add waits for the other side.
  final bool connected;
  final Contact? contact;
}

/// A new invite. The links carry the bearer token: share them, never log them.
@immutable
class Invite {
  const Invite({
    required this.id,
    this.link,
    required this.appLink,
    required this.expiresAt,
  });

  final String id;

  /// `https://<domain>/i/<token>` when a public domain is configured.
  final String? link;

  /// `synk://i/<token>`.
  final String appLink;
  final DateTime expiresAt;

  /// The link to share: the web form when there is one.
  String get shareLink => link ?? appLink;
}

@immutable
class InviteSummary {
  const InviteSummary({
    required this.id,
    required this.createdAt,
    required this.expiresAt,
  });

  final String id;
  final DateTime createdAt;
  final DateTime expiresAt;

  @override
  bool operator ==(Object other) =>
      other is InviteSummary &&
      other.id == id &&
      other.createdAt == createdAt &&
      other.expiresAt == expiresAt;

  @override
  int get hashCode => Object.hash(id, createdAt, expiresAt);
}

@immutable
class InvitePreview {
  const InvitePreview({required this.username, required this.alreadyConnected});

  final String username;
  final bool alreadyConnected;
}

// ---------------------------------------------------------------- transfers

enum TransferDirection { outgoing, incoming }

/// SPEC §7 state words, per send and per file.
enum TransferPhase {
  sending,
  receiving,
  paused,

  /// Outgoing: waiting, encrypted, on the server for the offline receiver
  /// ("Held · N h left": [TransferStatus.heldHoursLeft]).
  held,
  delivered,
  saved,

  /// The held copy expired on the server. Terminal. Outgoing: "Send again"
  /// ([Transfer.canSendAgain]) issues a new send. Incoming: partial data was
  /// removed.
  expired,
  failed,
  cancelled,
}

extension TransferPhaseTerminal on TransferPhase {
  /// No further change follows (Delivered, Saved, Expired, Failed, Cancelled).
  bool get isFinished => switch (this) {
    TransferPhase.sending ||
    TransferPhase.receiving ||
    TransferPhase.paused ||
    TransferPhase.held => false,
    TransferPhase.delivered ||
    TransferPhase.saved ||
    TransferPhase.expired ||
    TransferPhase.failed ||
    TransferPhase.cancelled => true,
  };
}

enum PauseKind {
  none,
  offline,
  user,
  peerPaused,
  waitingForWifi,
  lowStorage,
  error,
}

/// How the bytes travel: Direct, Relayed, or Held (through the server's hold
/// store, end-to-end encrypted).
enum TransferRoute { unknown, direct, relayed, held }

@immutable
class TransferStatus {
  const TransferStatus({
    required this.phase,
    this.pause = PauseKind.none,
    this.errorCode,
    this.errorMessage,
    this.byPeer = false,
    this.heldHoursLeft,
    this.needsDecision = false,
    this.keyWarning = false,
  });

  final TransferPhase phase;
  final PauseKind pause;

  /// Stable snake_case code (`not_contact`, `storage_full`, `quota_exceeded`,
  /// `interrupted`, …).
  final String? errorCode;

  /// User-safe text for [errorCode] from the engine (`quota_exceeded` names
  /// the server's 5 GB per file and 20 GB per sender hold limits).
  final String? errorMessage;
  final bool byPeer;

  /// [TransferPhase.held]: whole hours until the server deletes the copy.
  final int? heldHoursLeft;

  /// Incoming send waiting for the mobile-data answer ("Send now" / "Wait for
  /// Wi-Fi"): answer with `accept` or `decline`.
  final bool needsDecision;

  /// Failed because of a key change or a removed contact.
  final bool keyWarning;

  bool get isFinished => phase.isFinished;

  @override
  bool operator ==(Object other) =>
      other is TransferStatus &&
      other.phase == phase &&
      other.pause == pause &&
      other.errorCode == errorCode &&
      other.errorMessage == errorMessage &&
      other.byPeer == byPeer &&
      other.heldHoursLeft == heldHoursLeft &&
      other.needsDecision == needsDecision &&
      other.keyWarning == keyWarning;

  @override
  int get hashCode => Object.hash(
    phase,
    pause,
    errorCode,
    errorMessage,
    byPeer,
    heldHoursLeft,
    needsDecision,
    keyWarning,
  );

  @override
  String toString() => 'TransferStatus($phase, $pause, $errorCode)';
}

@immutable
class TransferFile {
  const TransferFile({
    required this.index,
    required this.name,
    required this.size,
    required this.phase,
    this.heldHoursLeft,
    this.errorCode,
    this.errorMessage,
    required this.doneBytes,
    this.savedPath,
  });

  final int index;
  final String name;
  final int size;
  final TransferPhase phase;
  final int? heldHoursLeft;
  final String? errorCode;

  /// User-safe text for [errorCode].
  final String? errorMessage;

  /// Verified bytes; an estimate until the file is done (the engine reports
  /// progress per send).
  final int doneBytes;

  /// Incoming: where the file was saved.
  final String? savedPath;

  @override
  bool operator ==(Object other) =>
      other is TransferFile &&
      other.index == index &&
      other.name == name &&
      other.size == size &&
      other.phase == phase &&
      other.heldHoursLeft == heldHoursLeft &&
      other.errorCode == errorCode &&
      other.errorMessage == errorMessage &&
      other.doneBytes == doneBytes &&
      other.savedPath == savedPath;

  @override
  int get hashCode => Object.hash(
    index,
    name,
    size,
    phase,
    heldHoursLeft,
    errorCode,
    errorMessage,
    doneBytes,
    savedPath,
  );
}

/// One send: one or more files plus an optional note.
@immutable
class Transfer {
  const Transfer({
    required this.id,
    this.peer,
    required this.direction,
    required this.status,
    required this.files,
    this.note,
    this.route = TransferRoute.unknown,
    required this.doneBytes,
    required this.totalBytes,
    required this.createdAt,
    required this.updatedAt,
    this.finishedAt,
    required this.live,
    this.canSendAgain = false,
    this.isGuest = false,
    this.albumId,
    this.albumOnly = false,
  });

  final String id;

  /// The other device's username (null if unknown).
  final String? peer;
  final TransferDirection direction;
  final TransferStatus status;
  final List<TransferFile> files;
  final String? note;
  final TransferRoute route;
  final int doneBytes;
  final int totalBytes;
  final DateTime createdAt;
  final DateTime updatedAt;
  final DateTime? finishedAt;

  /// The engine works on it in this run (false for history).
  final bool live;

  /// "Send again" is possible.
  final bool canSendAgain;

  /// Received from a guest (a sender without Synk, SPEC §4 "Guest receive"):
  /// [peer] is null, the label is "Guest · Not verified", the route is
  /// Direct, and pause, cancel, retry and send again do not apply.
  final bool isGuest;

  /// The album this send belongs to (null: a plain chat send).
  final String? albumId;

  /// A fan-out copy for another member of [albumId]: hidden from chats,
  /// shown only in the album.
  final bool albumOnly;

  bool get isOutgoing => direction == TransferDirection.outgoing;

  @override
  bool operator ==(Object other) =>
      other is Transfer &&
      other.id == id &&
      other.peer == peer &&
      other.direction == direction &&
      other.status == status &&
      listEquals(other.files, files) &&
      other.note == note &&
      other.route == route &&
      other.doneBytes == doneBytes &&
      other.totalBytes == totalBytes &&
      other.createdAt == createdAt &&
      other.updatedAt == updatedAt &&
      other.finishedAt == finishedAt &&
      other.live == live &&
      other.canSendAgain == canSendAgain &&
      other.isGuest == isGuest &&
      other.albumId == albumId &&
      other.albumOnly == albumOnly;

  @override
  int get hashCode => Object.hash(
    id,
    peer,
    direction,
    status,
    Object.hashAll(files),
    note,
    route,
    doneBytes,
    totalBytes,
    createdAt,
    updatedAt,
    finishedAt,
    live,
    canSendAgain,
    isGuest,
    albumId,
    albumOnly,
  );

  @override
  String toString() =>
      'Transfer($id, $direction, $status, $doneBytes/$totalBytes)';
}

/// Telemetry for the Transfer details sheet.
@immutable
class TransferDetails {
  const TransferDetails({
    required this.transfer,
    this.speedBytesPerSecond,
    this.timeLeft,
    required this.route,
    this.routeSince,
    this.rawBytes,
    this.wireBytes,
    this.compressionSavedBytes,
    this.holdDoneBytes,
    this.holdTotalBytes,
    this.heldExpiresAt,
    required this.verifiedBytes,
    required this.verifiedParts,
    required this.totalParts,
    this.preparing,
    this.sending,
    this.finishing,
  });

  final Transfer transfer;
  final double? speedBytesPerSecond;
  final Duration? timeLeft;
  final TransferRoute route;
  final DateTime? routeSince;

  /// Leaf bytes moved in this run, uncompressed (compression telemetry).
  final int? rawBytes;

  /// The same bytes as they went over the network.
  final int? wireBytes;

  /// Bytes compression saved in this run.
  final int? compressionSavedBytes;

  /// Held route: bytes uploaded to (outgoing) or downloaded from (incoming)
  /// the server's hold store.
  final int? holdDoneBytes;

  /// Held route: bytes to move through the hold store.
  final int? holdTotalBytes;

  /// [TransferPhase.held]: when the server deletes the held copy.
  final DateTime? heldExpiresAt;
  final int verifiedBytes;
  final int verifiedParts;
  final int totalParts;

  /// Stage timings seen in this run (null until both ends were seen): start to
  /// the first verified bytes (hashing, offer, connecting).
  final Duration? preparing;

  /// First to last verified byte.
  final Duration? sending;

  /// Last verified byte to Delivered/Saved (final checks, save, confirmation).
  final Duration? finishing;
}

// ---------------------------------------------------------------- notices, state

/// One-off things to tell the person.
@immutable
sealed class EngineNotice {
  const EngineNotice();
}

final class ContactOnlineNotice extends EngineNotice {
  const ContactOnlineNotice(this.username);
  final String username;
}

final class ContactOfflineNotice extends EngineNotice {
  const ContactOfflineNotice(this.username);
  final String username;
}

/// SPEC §5 key-change warning: transfers with [username] are blocked.
final class KeyChangedNotice extends EngineNotice {
  const KeyChangedNotice(this.username);
  final String username;
}

/// The device key was invalidated; the identity was reset (register again).
final class IdentityInvalidatedNotice extends EngineNotice {
  const IdentityInvalidatedNotice();
}

/// Everything the UI shows.
@immutable
class EngineState {
  const EngineState({
    this.identity = Identity.unregistered,
    this.link = LinkInfo.initial,
    this.contacts = ContactsState.empty,
    this.transfers = const [],
    this.albums = const [],
    this.metered = false,
  });

  static const initial = EngineState();

  final Identity identity;
  final LinkInfo link;
  final ContactsState contacts;

  /// Running sends and history, oldest first.
  final List<Transfer> transfers;

  /// Albums this device belongs to.
  final List<Album> albums;
  final bool metered;

  Album? album(String id) {
    for (final a in albums) {
      if (a.id == id) return a;
    }
    return null;
  }

  Transfer? transfer(String id) {
    for (final t in transfers) {
      if (t.id == id) return t;
    }
    return null;
  }

  /// The sends with one contact, oldest first (a conversation).
  List<Transfer> withPeer(String username) => [
    for (final t in transfers)
      if (t.peer == username && !t.albumOnly) t,
  ];

  /// Every file in album [id], sent by anyone (mine included), once each and
  /// always sorted by file name (see [compareFileNames]). A file sent to
  /// several members is one row. Display derivation only.
  List<AlbumFile> albumFiles(String id) {
    final rows = <String, AlbumFile>{};
    for (final t in transfers) {
      if (t.albumId != id) continue;
      final sender = t.isOutgoing ? null : t.peer;
      for (final f in t.files) {
        final key = '${sender ?? ''}\u0000${f.name}\u0000${f.size}';
        final row = AlbumFile(sender: sender, file: f, transfer: t);
        final old = rows[key];
        // Of several copies, show the one least finished.
        if (old == null || (old.file.phase.isFinished && !f.phase.isFinished)) {
          rows[key] = row;
        }
      }
    }
    return rows.values.toList()
      ..sort((a, b) => compareFileNames(a.file.name, b.file.name));
  }

  EngineState copyWith({
    Identity? identity,
    LinkInfo? link,
    ContactsState? contacts,
    List<Transfer>? transfers,
    List<Album>? albums,
    bool? metered,
  }) => EngineState(
    identity: identity ?? this.identity,
    link: link ?? this.link,
    contacts: contacts ?? this.contacts,
    transfers: transfers ?? this.transfers,
    albums: albums ?? this.albums,
    metered: metered ?? this.metered,
  );

  @override
  bool operator ==(Object other) =>
      other is EngineState &&
      other.identity == identity &&
      other.link == link &&
      other.contacts == contacts &&
      listEquals(other.transfers, transfers) &&
      listEquals(other.albums, albums) &&
      other.metered == metered;

  @override
  int get hashCode => Object.hash(
    identity,
    link,
    contacts,
    Object.hashAll(transfers),
    Object.hashAll(albums),
    metered,
  );
}

/// A shared album: a named group of contacts and the files sent into it.
@immutable
class Album {
  const Album({
    required this.id,
    required this.name,
    required this.owner,
    required this.members,
    this.pinned = false,
    required this.createdAt,
  });

  final String id;
  final String name;

  /// The owner's username.
  final String owner;

  /// Usernames, the owner included.
  final List<String> members;
  final bool pinned;
  final DateTime createdAt;

  Album copyWith({String? name, List<String>? members, bool? pinned}) => Album(
    id: id,
    name: name ?? this.name,
    owner: owner,
    members: members ?? this.members,
    pinned: pinned ?? this.pinned,
    createdAt: createdAt,
  );

  @override
  bool operator ==(Object other) =>
      other is Album &&
      other.id == id &&
      other.name == name &&
      other.owner == owner &&
      listEquals(other.members, members) &&
      other.pinned == pinned &&
      other.createdAt == createdAt;

  @override
  int get hashCode =>
      Object.hash(id, name, owner, Object.hashAll(members), pinned, createdAt);

  @override
  String toString() => 'Album($id, $name, $members)';
}

/// One row of an album's file list: a file, who sent it ([sender] null: me)
/// and the send it belongs to.
@immutable
class AlbumFile {
  const AlbumFile({
    required this.sender,
    required this.file,
    required this.transfer,
  });

  final String? sender;
  final TransferFile file;
  final Transfer transfer;
}

/// Case-insensitive natural order: `file2` before `file10`.
int compareFileNames(String a, String b) {
  final ta = _nameTokens(a.toLowerCase());
  final tb = _nameTokens(b.toLowerCase());
  for (var i = 0; i < ta.length && i < tb.length; i++) {
    final x = ta[i];
    final y = tb[i];
    final nx = int.tryParse(x);
    final ny = int.tryParse(y);
    final c = nx != null && ny != null ? nx.compareTo(ny) : x.compareTo(y);
    if (c != 0) return c;
  }
  final c = ta.length.compareTo(tb.length);
  return c != 0 ? c : a.compareTo(b);
}

final _digitRuns = RegExp(r'\d+|\D+');

List<String> _nameTokens(String s) => [
  for (final m in _digitRuns.allMatches(s)) m[0]!,
];

// ---------------------------------------------------------------- errors

/// Mirrors the engine's stable error codes.
enum EngineErrorCode {
  /// Guest receive: no Wi-Fi or Ethernet address to make a link on.
  noLocalNetwork,

  /// Guest receive: the batch no longer fits in the free space.
  storageFull,
  invalidUsername,
  usernameTaken,

  /// Recovery: nobody has this username; register it instead.
  usernameNotTaken,

  /// A recovery request is already open: wait or cancel it first.
  recoveryPending,

  /// No recovery request is open.
  noRecovery,
  notRegistered,
  alreadyRegistered,
  unauthorised,

  /// The account is pending, rejected, or disabled ([Identity.account]).
  notApproved,
  unlockCancelled,
  keyInvalidated,
  keyUnavailable,
  signerFailed,
  keyStore,
  notAContact,
  keyChanged,
  badCertificate,
  badInvite,
  inviteUnavailable,
  challengeExpired,
  serverUnreachable,
  rateLimited,
  serverError,
  noFiles,
  tooManyFiles,
  noteTooLong,

  /// A name chosen for a file to send is not allowed.
  invalidFileName,

  /// A third album cannot be pinned (at most 2).
  albumPinLimit,

  /// Only the owner can do this to the album, or the person is not a member.
  albumNotAllowed,
  invalidAlbumName,
  unknownAlbum,
  fileUnreadable,
  unknownTransfer,
  notAllowed,
  engineNotRunning,
  networkUnavailable,
  storage,
  invalidArgument,
  configMismatch,
  insecureKeysDisabled,
  shutDown,
  internal,
}

/// What every engine call throws: a stable [code] for the UI's wording and a
/// [message] that is safe to show or log (no keys, tokens, signatures).
@immutable
class EngineError implements Exception {
  const EngineError(this.code, this.message, {this.retryAfter});

  final EngineErrorCode code;
  final String message;

  /// [EngineErrorCode.rateLimited]: how long to wait.
  final Duration? retryAfter;

  @override
  bool operator ==(Object other) =>
      other is EngineError &&
      other.code == code &&
      other.message == message &&
      other.retryAfter == retryAfter;

  @override
  int get hashCode => Object.hash(code, message, retryAfter);

  @override
  String toString() => 'EngineError($code: $message)';
}

// ------------------------------------------------- guest receive (SPEC §4)

/// One file of a guest's batch waiting for Allow: the cleaned name and the
/// size the guest declared.
@immutable
class GuestFile {
  const GuestFile({required this.name, required this.size});

  final String name;
  final int size;

  @override
  bool operator ==(Object other) =>
      other is GuestFile && other.name == name && other.size == size;

  @override
  int get hashCode => Object.hash(name, size);
}

/// What the owner is asked to allow. [device] is the guest's own claim, never
/// a verified name; [from] is the sender's network address.
@immutable
class GuestOffer {
  const GuestOffer({
    required this.batch,
    required this.device,
    required this.from,
    required this.files,
    required this.totalBytes,
  });

  final String batch;
  final String device;
  final String from;
  final List<GuestFile> files;
  final int totalBytes;

  @override
  bool operator ==(Object other) =>
      other is GuestOffer &&
      other.batch == batch &&
      other.device == device &&
      other.from == from &&
      listEquals(other.files, files) &&
      other.totalBytes == totalBytes;

  @override
  int get hashCode =>
      Object.hash(batch, device, from, Object.hashAll(files), totalBytes);
}

/// A running guest link. [link] is a secret: shown to the owner only, never
/// logged. [windowLeft] is how long new batches may still start, when the
/// engine was asked.
@immutable
class GuestLink {
  const GuestLink({required this.link, required this.windowLeft});

  final String link;
  final Duration windowLeft;

  @override
  bool operator ==(Object other) =>
      other is GuestLink &&
      other.link == link &&
      other.windowLeft == windowLeft;

  @override
  int get hashCode => Object.hash(link, windowLeft);

  @override
  String toString() => 'GuestLink(<hidden>, $windowLeft)';
}

/// The guest link now (null: none) and the batches waiting for an answer.
@immutable
class GuestStatus {
  const GuestStatus({this.link, this.waiting = const []});

  final GuestLink? link;
  final List<GuestOffer> waiting;
}
