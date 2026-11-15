import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:material_ui/material_ui.dart';

import 'app.dart';
import 'engine/engine_start.dart';
import 'engine/platform_keys.dart';
import 'engine/providers.dart';
import 'l10n/app_localizations.dart';
import 'lock/app_lock.dart';
import 'lock/unlocker.dart';
import 'platform/headless.dart';
import 'platform/synk_platform.dart';

void main() => runSynk();

/// Starts the app with the native engine. [overrides] are added to the root
/// container after the app's own; only the end-to-end tests pass any
/// (`app/integration_test`, e.g. a file picker that needs no system dialog).
/// Returns the root container.
ProviderContainer runSynk({List<Override> overrides = const []}) {
  WidgetsFlutterBinding.ensureInitialized();
  // English only; prompts are built before the widget tree exists.
  final l10n = lookupAppLocalizations(const Locale('en'));
  final keys = ChannelPlatformKeys(
    registerPrompt: PromptText(
      title: l10n.registerPromptTitle,
      reason: l10n.registerPromptReason,
    ),
    rotatePrompt: PromptText(
      title: l10n.rotatePromptTitle,
      reason: l10n.rotatePromptReason,
    ),
  );
  // One handle for the `synk/platform` channel (entries that arrive before
  // the first frame are queued natively until Dart takes them).
  final platform = ChannelSynkPlatform();
  // The lock covers the UI only; the engine keeps running behind it.
  final lock = AppLock(
    unlocker: ChannelUnlocker(
      prompt: PromptText(
        title: l10n.unlockPromptTitle,
        reason: l10n.unlockPromptReason,
      ),
    ),
    enabled: !useSoftwareKeys,
  );
  final container = ProviderContainer(
    overrides: [
      engineStarterProvider.overrideWithValue(
        () => startEngine(keys: keys, platform: platform),
      ),
      synkPlatformProvider.overrideWithValue(platform),
      ...overrides,
    ],
  );
  // The engine also starts without a window (an Android push for a held
  // file starts the process headless; see keepEngineRunning).
  keepEngineRunning(container);
  // The first frame (the splash) comes at once; the engine starts behind it
  // (engineBootProvider) and the root switches when it is up.
  runApp(
    UncontrolledProviderScope(
      container: container,
      child: SynkApp(lock: lock),
    ),
  );
  // The open-time prompt, once the first frame (the lock screen) is up.
  WidgetsBinding.instance.addPostFrameCallback((_) => lock.start());
  return container;
}
