import 'dart:async';

import 'package:flutter/foundation.dart';

import '../components/format.dart';
import '../engine/models.dart';
import '../engine/ui_mapping.dart';
import '../l10n/app_localizations.dart';
import 'synk_platform.dart';

/// The Android transfer service runs, and the macOS App Nap exemption holds,
/// while this is true for any send: bytes are moving, or an incoming send
/// waits on the hold store (a held download the engine fetches as soon as it
/// can). Paused sends (by the person, offline peer) do not keep it alive, so
/// the app can be backgrounded normally when idle.
bool keepsBackgroundAlive(Transfer t) {
  if (!t.live || t.status.isFinished) return false;
  return switch (t.status.phase) {
    TransferPhase.sending || TransferPhase.receiving => true,
    TransferPhase.paused =>
      !t.isOutgoing &&
          t.route == TransferRoute.held &&
          t.status.pause != PauseKind.user &&
          !t.status.needsDecision,
    _ => false,
  };
}

/// The notification and menu-bar text for [transfers]:
/// "Sending 2 files · 41%", "Receiving 1 file · 12%", "2 active · 94 MB/s"
/// (menu bar; "1 waiting" when nothing moves).
/// [speed] is the summed speed of the moving sends (bytes per second).
BackgroundStatus backgroundStatusOf(
  AppLocalizations l10n,
  List<Transfer> transfers, {
  double? speed,
}) {
  final active = transfers.where(keepsBackgroundAlive).toList();
  if (active.isEmpty) return BackgroundStatus.idle;
  final labels = BackgroundLabels(
    channel: l10n.tabTransfers,
    pauseAll: l10n.pauseAll,
    open: l10n.openSynk,
    quit: l10n.quit,
  );
  final sep = l10n.statusSeparator;

  String? line(bool outgoing) {
    final group = [
      for (final t in active)
        if (t.isOutgoing == outgoing) t,
    ];
    if (group.isEmpty) return null;
    final files = group.fold(0, (n, t) => n + t.files.length);
    final total = group.fold(0, (n, t) => n + t.totalBytes);
    final done = group.fold(0, (n, t) => n + t.doneBytes);
    final what = l10n.fileCount(files);
    final verb = outgoing ? l10n.bgSending(what) : l10n.bgReceiving(what);
    return '$verb$sep${l10n.percent(_percent(done, total))}';
  }

  final sending = line(true);
  final receiving = line(false);
  final total = active.fold(0, (n, t) => n + t.totalBytes);
  final done = active.fold(0, (n, t) => n + t.doneBytes);
  // The menu bar counts only the sends moving now, like the desktop sidebar:
  // "2 active · 94 MB/s", or "1 waiting" while a held download keeps the
  // exemption with nothing moving.
  final counts = TransferCounts.of(transfers);
  final menu = counts.moving.isNotEmpty
      ? [
          l10n.transfersActive(counts.moving.length),
          if (speed != null && speed >= 1)
            l10n.speed(formatBytes(l10n, speed.round())),
        ].join(sep)
      : l10n.transfersWaiting(counts.waiting);
  return BackgroundStatus(
    active: true,
    title: sending ?? receiving ?? '',
    text: sending != null ? (receiving ?? '') : '',
    progress: total > 0 ? _percent(done, total) : null,
    menuTitle: menu,
    labels: labels,
  );
}

int _percent(int done, int total) =>
    total <= 0 ? 0 : (done * 100 ~/ total).clamp(0, 100);

/// Pushes [backgroundStatusOf] to the platform as sends change (at most once
/// a second), polls the moving sends' speed for the menu bar (macOS), and
/// runs "Pause all" from the notification or the menu.
class BackgroundBridge {
  BackgroundBridge({
    required this.platform,
    required this.l10n,
    required this.pauseAll,
    this.speedOf,
    this.interval = const Duration(seconds: 1),
  }) {
    _commands = platform.commands.listen((c) {
      if (c == PlatformCommand.pauseAll) unawaited(_pauseAll());
    });
  }

  final SynkPlatform platform;
  final AppLocalizations l10n;
  final Future<void> Function() pauseAll;

  /// Speed of one send (Transfer details); null skips the menu-bar speed.
  final Future<double?> Function(String id)? speedOf;
  final Duration interval;

  late final StreamSubscription<PlatformCommand> _commands;
  List<Transfer> _transfers = const [];
  BackgroundStatus? _sent;
  Timer? _timer;
  bool _disposed = false;

  /// The sends changed.
  void update(List<Transfer> transfers) {
    _transfers = transfers;
    final active = transfers.any(keepsBackgroundAlive);
    if (!active) {
      _timer?.cancel();
      _timer = null;
      unawaited(_push(BackgroundStatus.idle));
    } else {
      // The first active state goes out at once (the Android service must
      // start while the app is in front); later changes once a second.
      if (_sent == null || !_sent!.active) unawaited(_tick());
      _timer ??= Timer.periodic(interval, (_) => unawaited(_tick()));
    }
  }

  Future<void> _tick() async {
    double? speed;
    final speedOf = this.speedOf;
    if (speedOf != null) {
      var sum = 0.0;
      for (final t in _transfers) {
        if (t.status.phase != TransferPhase.sending &&
            t.status.phase != TransferPhase.receiving) {
          continue;
        }
        try {
          sum += await speedOf(t.id) ?? 0;
        } on Object {
          // A send that just ended: no speed.
        }
      }
      speed = sum;
    }
    if (_disposed) return;
    await _push(backgroundStatusOf(l10n, _transfers, speed: speed));
  }

  Future<void> _push(BackgroundStatus status) async {
    if (_disposed || status == _sent) return;
    _sent = status;
    await platform.setBackground(status);
  }

  Future<void> _pauseAll() async {
    try {
      await pauseAll();
    } on Object catch (e) {
      debugPrint('Synk: pause all failed (${e.runtimeType})');
    }
  }

  void dispose() {
    _disposed = true;
    _timer?.cancel();
    unawaited(_commands.cancel());
    unawaited(platform.setBackground(BackgroundStatus.idle));
  }
}
