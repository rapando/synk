import 'package:flutter/widgets.dart';

import 'unlocker.dart';

/// App lock (SPEC §5): native unlock when the app opens and when it returns
/// after [timeout] or more away from the foreground. Only the UI is locked;
/// the engine and its transfers keep running.
///
/// "Away" is any lifecycle state other than `resumed` (Android: in the
/// background; macOS: another app active, window hidden or minimised).
class AppLock extends ChangeNotifier {
  AppLock({
    required this.unlocker,
    this.enabled = true,
    this.timeout = const Duration(minutes: 5),
    DateTime Function()? now,
  }) : _now = now ?? DateTime.now,
       _locked = enabled;

  final Unlocker unlocker;
  final DateTime Function() _now;

  /// False: never locks (development builds with insecure software keys).
  final bool enabled;
  final Duration timeout;

  bool _locked;
  bool _busy = false;
  DateTime? _awaySince;
  AppLifecycleListener? _listener;

  /// The UI is hidden behind the lock screen.
  bool get locked => _locked;

  /// A native prompt is open.
  bool get busy => _busy;

  /// The answer of the last prompt (null before the first one).
  /// [UnlockOutcome.unavailable] means no screen lock or login password is set.
  UnlockOutcome? get lastOutcome => _lastOutcome;
  UnlockOutcome? _lastOutcome;

  /// Starts following the app lifecycle and, when locked, asks for the
  /// unlock at once (the open-time prompt).
  void start() {
    if (!enabled) return;
    _listener ??= AppLifecycleListener(onStateChange: lifecycleChanged);
    if (_locked) unlock().ignore();
  }

  /// Lifecycle input (public for tests).
  @visibleForTesting
  void lifecycleChanged(AppLifecycleState state) {
    if (!enabled) return;
    if (state != AppLifecycleState.resumed) {
      // Our own prompt takes the focus away; that is not "away".
      if (!_busy) _awaySince ??= _now();
      return;
    }
    final since = _awaySince;
    _awaySince = null;
    if (since != null && !_locked && _now().difference(since) >= timeout) {
      _locked = true;
      notifyListeners();
      unlock().ignore();
    }
  }

  /// Shows the native prompt (one at a time); unlocks on success.
  Future<UnlockOutcome?> unlock() async {
    if (!_locked || _busy) return null;
    _busy = true;
    notifyListeners();
    UnlockOutcome outcome;
    try {
      outcome = await unlocker.unlock();
    } catch (_) {
      outcome = UnlockOutcome.failed;
    }
    _busy = false;
    _lastOutcome = outcome;
    _awaySince = null;
    if (outcome == UnlockOutcome.unlocked) _locked = false;
    notifyListeners();
    return outcome;
  }

  @override
  void dispose() {
    _listener?.dispose();
    super.dispose();
  }
}
