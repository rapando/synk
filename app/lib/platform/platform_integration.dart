import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart' show Locale;

import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../state/pending_sends.dart';
import '../state/platform_info.dart';
import 'background.dart';
import 'connectivity.dart';
import 'ios_app.dart';
import 'saved_files.dart';
import 'send_sources.dart';
import 'synk_platform.dart';

/// Everything the platform does around the running engine. Watched by the
/// root once the engine is up and its first snapshot is in:
///
/// - connectivity → `EngineLifecycle.setMetered` (cellular = metered) on
///   every change and `networkChanged` on every change after the first;
/// - the Android transfer service / macOS menu bar and App Nap
///   ([BackgroundBridge]) and their "Pause all";
/// - publishing Saved files to `Download/Synk` (Android, [PublishedFiles]);
/// - dropping source records and copies no send needs ([SendSources]);
/// - held-file wake-up (task 18): the Android push token →
///   `EngineLifecycle.setPushToken` (at start and on rotation), and
///   [PlatformCommand.wake] (macOS wake from sleep, an Android push while the
///   app runs) → `networkChanged`, whose reconnect lists held files again;
/// - iOS ([IosTransferGuard]): the screen stays on while a transfer is
///   active; moving transfers pause cleanly before iOS suspends the app and
///   resume when it returns (also after iOS ended it), and the return to the
///   foreground reconnects (`networkChanged`, which lists held files).
final platformIntegrationProvider = Provider<void>((ref) {
  final platform = ref.watch(synkPlatformProvider);
  final macOS = ref.watch(isMacOSProvider);
  final lifecycle = ref.watch(engineLifecycleProvider);
  final transfers = ref.watch(transfersRepositoryProvider);
  final sources = ref.watch(sendSourcesProvider);
  final l10n = lookupAppLocalizations(const Locale('en'));

  ref.listen<AsyncValue<NetworkKind>>(networkKindProvider, (previous, next) {
    final kind = next.value;
    if (kind == null || kind == NetworkKind.unknown) return;
    unawaited(_hint(() => lifecycle.setMetered(kind.metered)));
    if (previous?.value != null) unawaited(_hint(lifecycle.networkChanged));
  }, fireImmediately: true);

  Future<void> sendToken(String? token) async {
    if (token == null || token.isEmpty) return;
    await _hint(() => lifecycle.setPushToken(_fcm, token));
  }

  unawaited(() async {
    await sendToken(await platform.pushToken());
  }());
  final tokens = platform.pushTokens.listen((t) => unawaited(sendToken(t)));
  ref.onDispose(() => unawaited(tokens.cancel()));
  final wakes = platform.commands
      .where((c) => c == PlatformCommand.wake)
      .listen((_) => unawaited(_hint(lifecycle.networkChanged)));
  ref.onDispose(() => unawaited(wakes.cancel()));

  final bridge = BackgroundBridge(
    platform: platform,
    l10n: l10n,
    pauseAll: transfers.pauseAll,
    speedOf: macOS
        ? (id) async => (await transfers.details(id)).speedBytesPerSecond
        : null,
  );
  ref.onDispose(bridge.dispose);

  final ios = ref.watch(iosAppProvider);
  final guard = ios == null
      ? null
      : IosTransferGuard(
          app: ios,
          pause: transfers.pause,
          resume: transfers.resume,
          reconnect: lifecycle.networkChanged,
        );
  if (guard != null) ref.onDispose(guard.dispose);

  String? lastShape;
  void onTransfers(List<Transfer> list) {
    bridge.update(list);
    guard?.update(list);
    unawaited(ref.read(publishedFilesProvider.notifier).sync(list));
    // Prune only when a send started, ended, or left the history.
    final shape = [
      for (final t in list) '${t.id}:${t.status.isFinished}:${t.canSendAgain}',
    ].join(',');
    if (shape == lastShape) return;
    lastShape = shape;
    unawaited(() async {
      try {
        final queued = await ref.read(pendingSendsProvider.future);
        final pending = {
          for (final s in queued) SendSources.pendingKey(s.queuedAt),
        };
        await sources.prune(list, pending);
      } on Object catch (e) {
        debugPrint('Synk: pruning send sources failed (${e.runtimeType})');
      }
    }());
  }

  ref.listen<List<Transfer>>(
    transfersProvider,
    (_, list) => onTransfers(list),
    fireImmediately: true,
  );
});

/// `synk_proto::api::PushPlatform::AndroidFcm` as the bridge takes it.
const _fcm = 'android_fcm';

Future<void> _hint(Future<void> Function() call) async {
  try {
    await call();
  } on Object catch (e) {
    // A platform hint is best effort (engine not running yet, …).
    debugPrint('Synk: platform hint failed (${e.runtimeType})');
  }
}
