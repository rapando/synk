import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../engine/models.dart';
import '../state/platform_info.dart';
import 'background.dart';
import 'synk_platform.dart';

/// The iOS app's own native services (`synk/ios_app` channel,
/// `ios/Runner/SynkAppPlugin.swift`). See that file for why the app does not
/// try to detect a denied Local Network permission.
abstract interface class IosApp {
  /// Invite links that arrived before Dart listened (cold start from a
  /// `synk://` link). Call once; later links come through [entries].
  Future<List<PlatformEntry>> takeEntries();

  Stream<PlatformEntry> get entries;

  /// iOS is about to end the background time: pause now.
  Stream<void> get backgroundExpiring;

  /// Keeps the screen on (`isIdleTimerDisabled`).
  Future<void> setKeepAwake(bool on);

  /// Starts the background task (once) and answers the time iOS still gives
  /// the app; null when there is none.
  Future<Duration?> beginBackgroundTask();

  Future<void> endBackgroundTask();
}

/// [IosApp] over the `synk/ios_app` method channel.
class ChannelIosApp implements IosApp {
  ChannelIosApp({MethodChannel? channel})
    : _channel = channel ?? const MethodChannel('synk/ios_app') {
    _channel.setMethodCallHandler(_onCall);
  }

  final MethodChannel _channel;
  final _entries = StreamController<PlatformEntry>.broadcast();
  final _expiring = StreamController<void>.broadcast();

  Future<Object?> _onCall(MethodCall call) async {
    switch (call.method) {
      case 'entry':
        final entry = PlatformEntry.fromMap(call.arguments);
        if (entry != null) _entries.add(entry);
      case 'backgroundExpiring':
        _expiring.add(null);
    }
    return null;
  }

  Future<T?> _call<T>(String method, [Object? args]) async {
    try {
      return await _channel.invokeMethod<T>(method, args);
    } on MissingPluginException {
      return null;
    } on PlatformException catch (e) {
      debugPrint('Synk: $method failed (${e.code})');
      return null;
    }
  }

  @override
  Future<List<PlatformEntry>> takeEntries() async {
    final raw = await _call<List<Object?>>('takeEntries');
    return [for (final r in raw ?? const []) ?PlatformEntry.fromMap(r)];
  }

  @override
  Stream<PlatformEntry> get entries => _entries.stream;

  @override
  Stream<void> get backgroundExpiring => _expiring.stream;

  @override
  Future<void> setKeepAwake(bool on) => _call<void>('setKeepAwake', on);

  @override
  Future<Duration?> beginBackgroundTask() async {
    final seconds = await _call<double>('beginBackgroundTask');
    if (seconds == null) return null;
    return Duration(milliseconds: (seconds * 1000).round());
  }

  @override
  Future<void> endBackgroundTask() => _call<void>('endBackgroundTask');
}

/// The iOS services, or null on every other platform. Tests override it.
final iosAppProvider = Provider<IosApp?>(
  (ref) => ref.watch(isIOSProvider) ? ChannelIosApp() : null,
);

/// Ids of the sends [IosTransferGuard] paused when iOS suspended the app,
/// kept in shared_preferences so they are resumed even when iOS ended the
/// app while it was suspended.
class SuspendedSends {
  const SuspendedSends();

  static const _key = 'ios_suspended_sends';

  Future<Set<String>> read() async {
    final prefs = await SharedPreferences.getInstance();
    return {...?prefs.getStringList(_key)};
  }

  Future<void> write(Set<String> ids) async {
    final prefs = await SharedPreferences.getInstance();
    if (ids.isEmpty) {
      await prefs.remove(_key);
    } else {
      await prefs.setStringList(_key, ids.toList());
    }
  }
}

/// iOS only: the screen stays on while a transfer is active, and the moving
/// transfers pause cleanly before iOS suspends the app (platform-release
/// skill: "when the OS stops us, the transfer becomes Paused with durable
/// resume state").
///
/// Fed by [update] with the engine's transfers, like the Android service
/// ([keepsBackgroundAlive] is the same "active" rule); it holds no transfer
/// logic of its own and only calls the engine's normal `pause` / `resume`.
///
/// Leaving the screen (`hidden`/`paused`; not `inactive`, which is Control
/// Center, a call banner, or the Face ID prompt with the app still on screen):
///
/// 1. Nothing moving: no background task, nothing paused.
/// 2. Otherwise a background task gives the transfers a grace period (iOS
///    grants about 30 s): they keep moving, and small ones finish. [lead]
///    before the time runs out (at most [maxGrace]), or at once when iOS says
///    it expires, the ids of the moving transfers are stored in
///    [SuspendedSends] **first**, then each is paused with the engine's
///    normal pause. That pause writes the checkpoint (PROTOCOL §6: sync of
///    the partial files, then `state.cbor` with `paused`) and tells the peer,
///    so both sides show Paused. The task ends once they no longer move (at
///    most [settle]).
///
/// Back on screen: the stored ids still Paused by that pause are resumed
/// (the engine resumes from the last verified chunk: verified leaves are
/// never requested again, unverified bytes are checked from disk or fetched
/// again), the store is cleared, and the link is told to reconnect now
/// (`networkChanged`), which also lists held files.
///
/// If iOS ends the app while it is suspended: the pause is durable in the
/// engine's store, so at the next launch those transfers load as Paused,
/// and this guard (built again once the engine is up) resumes them from the
/// stored ids and the persisted checkpoint. If iOS ends the app before the
/// pause ran, nothing is lost either: every checkpoint is durable before it
/// is reported, the engine's recovery at start re-verifies what is on disk,
/// and the transfers continue on their own (a resume of a transfer that is
/// not paused does nothing). Ids of transfers that ended are dropped.
class IosTransferGuard {
  IosTransferGuard({
    required this.app,
    required this.pause,
    required this.resume,
    required this.reconnect,
    this.store = const SuspendedSends(),
    this.lead = const Duration(seconds: 10),
    this.maxGrace = const Duration(seconds: 20),
    this.settle = const Duration(seconds: 5),
    bool listen = true,
  }) {
    _expiring = app.backgroundExpiring.listen((_) => _suspendNow());
    if (listen) {
      _listener = AppLifecycleListener(onStateChange: lifecycleChanged);
      final state = WidgetsBinding.instance.lifecycleState;
      _inFront = state == null || state == AppLifecycleState.resumed;
    }
    // Sends paused when iOS suspended (or ended) the previous run: resumed
    // once the transfers are known.
    _resumeOnFirstUpdate = _inFront;
  }

  final IosApp app;
  final Future<void> Function(String id) pause;
  final Future<void> Function(String id) resume;
  final Future<void> Function() reconnect;
  final SuspendedSends store;
  final Duration lead;
  final Duration maxGrace;
  final Duration settle;

  late final StreamSubscription<void> _expiring;
  AppLifecycleListener? _listener;
  List<Transfer> _transfers = const [];
  bool _inFront = true;
  bool _keepAwake = false;
  bool _taskHeld = false;
  Timer? _grace;
  Future<void>? _suspending;
  Completer<void>? _settled;
  Set<String> _pausing = const {};
  bool _disposed = false;
  bool _resumeOnFirstUpdate = false;

  static bool _moving(Transfer t) =>
      t.live &&
      (t.status.phase == TransferPhase.sending ||
          t.status.phase == TransferPhase.receiving);

  /// The transfers changed.
  void update(List<Transfer> transfers) {
    _transfers = transfers;
    if (_resumeOnFirstUpdate) {
      _resumeOnFirstUpdate = false;
      unawaited(_resumeSuspended());
    }
    _applyKeepAwake();
    if (_grace != null && !transfers.any(_moving)) {
      // Everything finished within the grace period.
      _grace?.cancel();
      _grace = null;
      unawaited(_endTask());
    }
    final settled = _settled;
    if (settled != null &&
        !settled.isCompleted &&
        !transfers.any((t) => _pausing.contains(t.id) && _moving(t))) {
      settled.complete();
    }
  }

  /// Lifecycle input (public for tests).
  @visibleForTesting
  void lifecycleChanged(AppLifecycleState state) {
    if (_disposed) return;
    switch (state) {
      case AppLifecycleState.resumed:
        final wasAway = !_inFront;
        _inFront = true;
        _grace?.cancel();
        _grace = null;
        _applyKeepAwake();
        if (wasAway) {
          unawaited(_endTask());
          unawaited(_resumeSuspended());
          unawaited(_quiet(reconnect));
        }
      case AppLifecycleState.hidden || AppLifecycleState.paused:
        if (!_inFront) return;
        _inFront = false;
        _applyKeepAwake();
        unawaited(_startGrace());
      case AppLifecycleState.inactive || AppLifecycleState.detached:
        break;
    }
  }

  void _applyKeepAwake() {
    final on = _inFront && _transfers.any(keepsBackgroundAlive);
    if (on == _keepAwake) return;
    _keepAwake = on;
    unawaited(app.setKeepAwake(on));
  }

  Future<void> _startGrace() async {
    if (!_transfers.any(_moving)) return;
    _taskHeld = true;
    final left = await app.beginBackgroundTask();
    if (_disposed || _inFront) return;
    if (left == null) {
      // No background time: pause while the process still runs.
      _suspendNow();
      return;
    }
    var wait = left - lead;
    if (wait > maxGrace) wait = maxGrace;
    if (wait.isNegative) wait = Duration.zero;
    _grace?.cancel();
    _grace = Timer(wait, () {
      _grace = null;
      _suspendNow();
    });
  }

  void _suspendNow() {
    if (_disposed || _inFront || _suspending != null) return;
    _grace?.cancel();
    _grace = null;
    _suspending = _suspend().whenComplete(() => _suspending = null);
  }

  Future<void> _suspend() async {
    final ids = {
      for (final t in _transfers)
        if (_moving(t)) t.id,
    };
    if (ids.isNotEmpty) {
      try {
        // Recorded before the pause: a pause that happened is never missed
        // at the next start.
        await store.write({...await store.read(), ...ids});
        _pausing = ids;
        _settled = Completer<void>();
        for (final id in ids) {
          await _quiet(() => pause(id));
        }
        update(_transfers);
        await _settled!.future.timeout(settle, onTimeout: () {});
      } on Object catch (e) {
        debugPrint('Synk: suspend failed (${e.runtimeType})');
      } finally {
        _settled = null;
        _pausing = const {};
      }
    }
    await _endTask();
  }

  Future<void> _resumeSuspended() async {
    await _suspending;
    try {
      final ids = await store.read();
      if (ids.isEmpty || _disposed) return;
      // Every stored transfer that has not ended: one paused for the suspend
      // (its Paused state may not have arrived yet; the engine handles the
      // pause and this resume in order), or one the pause never reached
      // (resume is then a no-op in the engine). The person could not pause
      // anything themselves while the app was away.
      for (final t in _transfers) {
        if (ids.contains(t.id) && !t.status.isFinished) {
          await _quiet(() => resume(t.id));
        }
      }
      // Cleared only after resuming: ended before this, the next start
      // resumes them again.
      await store.write(const {});
    } on Object catch (e) {
      debugPrint('Synk: resume after suspend failed (${e.runtimeType})');
    }
  }

  Future<void> _endTask() async {
    if (!_taskHeld) return;
    _taskHeld = false;
    await app.endBackgroundTask();
  }

  void dispose() {
    _disposed = true;
    _grace?.cancel();
    _listener?.dispose();
    unawaited(_expiring.cancel());
    if (_keepAwake) unawaited(app.setKeepAwake(false));
    unawaited(_endTask());
  }
}

Future<void> _quiet(Future<void> Function() call) async {
  try {
    await call();
  } on Object catch (e) {
    debugPrint('Synk: transfer call failed (${e.runtimeType})');
  }
}
