import 'dart:async';

import 'engine_backend.dart';
import 'models.dart';

/// The app's one copy of engine state, derived only from the backend's
/// snapshot and event stream (no hand-kept state):
///
/// 1. subscribe to [EngineBackend.events], buffering;
/// 2. take [EngineBackend.snapshot];
/// 3. drop buffered events the snapshot already includes (`seq <= snapshot`),
///    apply the rest, then apply events as they come.
///
/// A [ResyncNeeded] event (or [resync]) repeats steps 2–3. After a re-attach a
/// new store does the same, so a new isolate catches up at once.
class EngineStore {
  EngineStore(this._backend);

  final EngineBackend _backend;
  final _states = StreamController<EngineState>.broadcast(sync: true);
  final _notices = StreamController<EngineNotice>.broadcast(sync: true);
  final _guest = StreamController<EngineEvent>.broadcast(sync: true);
  StreamSubscription<EngineEvent>? _sub;
  EngineState _state = EngineState.initial;
  int _seq = -1;
  List<EngineEvent>? _buffer;
  Future<void>? _started;
  bool _disposed = false;

  /// The current state ([EngineState.initial] until [start] completes).
  EngineState get state => _state;

  /// True once the first snapshot is applied.
  bool get ready => _seq >= 0;

  /// The state now and every change after it.
  Stream<EngineState> watch() => Stream.multi((c) {
    c.add(_state);
    final sub = _states.stream.listen(c.add, onError: c.addError);
    c.onCancel = sub.cancel;
  });

  /// One-off notices (online/offline, key change, identity invalidated).
  Stream<EngineNotice> get notices => _notices.stream;

  /// Guest-receive events ([GuestWaiting], [GuestGone], [GuestEnded]), in
  /// order. They are not part of [EngineState]: the guest link is not kept
  /// across restarts, and a re-attached isolate asks the engine for its status.
  Stream<EngineEvent> get guestEvents => _guest.stream;

  /// Subscribes and loads the first snapshot. Idempotent.
  Future<void> start() => _started ??= _start();

  Future<void> _start() async {
    _buffer = [];
    _sub = _backend.events().listen(
      _onEvent,
      onError: (Object e, StackTrace s) {
        if (!_states.isClosed) _states.addError(e, s);
      },
    );
    await _load();
  }

  /// Takes a new snapshot (after [ResyncNeeded], or when the app resumes).
  Future<void> resync() async {
    _buffer ??= [];
    await _load();
  }

  Future<void> _load() async {
    final snap = await _backend.snapshot();
    if (_disposed) return;
    _seq = snap.seq;
    _state = snap.state;
    final pending = _buffer ?? const <EngineEvent>[];
    _buffer = null;
    for (final e in pending) {
      _apply(e);
    }
    _emit();
  }

  void _onEvent(EngineEvent e) {
    final buffer = _buffer;
    if (buffer != null) {
      buffer.add(e);
      return;
    }
    if (_apply(e)) _emit();
  }

  /// Applies one event; true if the state changed.
  bool _apply(EngineEvent e) {
    if (e.seq <= _seq) return false;
    _seq = e.seq;
    final s = _state;
    switch (e) {
      case TransferUpdated(:final transfer):
        final list = [...s.transfers];
        final i = list.indexWhere((t) => t.id == transfer.id);
        if (i >= 0) {
          list[i] = transfer;
        } else {
          list.add(transfer);
          list.sort(_byCreated);
        }
        _state = s.copyWith(transfers: List.unmodifiable(list));
      case TransferRemoved(:final id):
        _state = s.copyWith(
          transfers: List.unmodifiable(s.transfers.where((t) => t.id != id)),
        );
      case ContactsChanged(:final contacts):
        _state = s.copyWith(contacts: contacts);
      case AlbumUpdated(:final album):
        final list = [...s.albums];
        final i = list.indexWhere((a) => a.id == album.id);
        if (i >= 0) {
          list[i] = album;
        } else {
          list.add(album);
        }
        _state = s.copyWith(albums: List.unmodifiable(list));
      case AlbumRemoved(:final id):
        _state = s.copyWith(
          albums: List.unmodifiable(s.albums.where((a) => a.id != id)),
        );
      case LinkChanged(:final link):
        _state = s.copyWith(link: link);
      case IdentityChanged(:final identity):
        _state = s.copyWith(identity: identity);
      case NoticeEvent(:final notice, :final identity):
        if (identity != null) _state = s.copyWith(identity: identity);
        if (!_notices.isClosed) _notices.add(notice);
      case GuestWaiting() || GuestGone() || GuestEnded():
        if (!_guest.isClosed) _guest.add(e);
      case ResyncNeeded():
        unawaited(resync());
        return false;
    }
    return !identical(s, _state);
  }

  static int _byCreated(Transfer a, Transfer b) {
    final c = a.createdAt.compareTo(b.createdAt);
    return c != 0 ? c : a.id.compareTo(b.id);
  }

  void _emit() {
    if (!_states.isClosed) _states.add(_state);
  }

  Future<void> dispose() async {
    _disposed = true;
    await _sub?.cancel();
    await _states.close();
    await _notices.close();
    await _guest.close();
  }
}
