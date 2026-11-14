import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import 'app.dart';
import 'engine/engine_start.dart';
import 'engine/platform_keys.dart';
import 'engine/providers.dart';
import 'l10n/app_localizations.dart';
import 'lock/app_lock.dart';
import 'lock/unlocker.dart';
import 'src/rust/frb_generated.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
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
  final engine = await startEngine(keys: keys);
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
  runApp(
    ProviderScope(
      overrides: [
        if (engine != null) engineBackendProvider.overrideWithValue(engine),
      ],
      child: SynkApp(lock: lock),
    ),
  );
  // The open-time prompt, once the first frame (the lock screen) is up.
  WidgetsBinding.instance.addPostFrameCallback((_) => lock.start());
}
