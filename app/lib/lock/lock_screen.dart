import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../l10n/app_localizations.dart';
import '../state/platform_info.dart';
import '../theme/glyphs.dart';
import '../theme/platform_style.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'app_lock.dart';
import 'unlocker.dart';

/// Keeps [child] (the navigator) alive but hidden, unpainted, and out of the
/// semantics tree while [lock] is locked, and shows [LockScreen] instead.
class AppLockGate extends StatelessWidget {
  const AppLockGate({super.key, required this.lock, required this.child});

  final AppLock lock;
  final Widget child;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: lock,
    builder: (context, child) => Stack(
      fit: StackFit.expand,
      children: [
        Offstage(
          offstage: lock.locked,
          child: TickerMode(enabled: !lock.locked, child: child!),
        ),
        if (lock.locked)
          LockScreen(
            onUnlock: lock.busy ? null : () => lock.unlock().ignore(),
            noScreenLock: lock.lastOutcome == UnlockOutcome.unavailable,
          ),
      ],
    ),
    child: child,
  );
}

/// Dark canvas, the Synk wordmark, and one Unlock button. Without a screen
/// lock (the prompt answered `unavailable`) it says so and offers Try again.
class LockScreen extends StatelessWidget {
  const LockScreen({
    super.key,
    required this.onUnlock,
    this.noScreenLock = false,
    this.biometricKind = BiometricKind.unknown,
  });

  /// Null while the native prompt is open.
  final VoidCallback? onUnlock;

  /// The last prompt found no screen lock or login password.
  final bool noScreenLock;

  /// Which biometric glyph to show on iOS (Face ID unless Touch ID).
  final BiometricKind biometricKind;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final face =
        context.isIOS && biometricKind != BiometricKind.touch && !noScreenLock;
    return Material(
      color: SynkColors.canvas,
      child: SafeArea(
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: SynkSizes.formColumn),
            child: Padding(
              padding: const EdgeInsets.all(SynkSpace.gutter),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  const Spacer(),
                  const Center(child: SynkAppMark()),
                  const SizedBox(height: SynkSpace.s20),
                  Text(
                    l10n.appTitle,
                    textAlign: TextAlign.center,
                    style: SynkText.hero,
                  ),
                  const SizedBox(height: SynkSpace.s32),
                  if (!noScreenLock)
                    Center(
                      child: ExcludeSemantics(
                        child: SynkIcon(
                          face ? SynkGlyph.faceId : SynkGlyph.fingerprint,
                          size: SynkSizes.biometricGlyph,
                          color: SynkColors.cyan,
                        ),
                      ),
                    ),
                  const Spacer(),
                  if (noScreenLock) ...[
                    NoScreenLockNotice(
                      macOS: platformIsMacOS,
                      iOS: platformIsIOS,
                    ),
                    const SizedBox(height: SynkSpace.s16),
                    SecondaryButton(label: l10n.tryAgain, onPressed: onUnlock),
                  ] else
                    PrimaryButton(label: l10n.unlock, onPressed: onUnlock),
                  const SizedBox(height: SynkSpace.s16),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// "Set a screen lock to use Synk." and why (Set up and the lock screen).
class NoScreenLockNotice extends StatelessWidget {
  const NoScreenLockNotice({super.key, required this.macOS, this.iOS = false});

  /// macOS asks for a login password instead of a screen lock.
  final bool macOS;

  /// iOS: the screen-lock line without Android's "PIN, pattern or
  /// fingerprint" detail (an iPhone has a passcode).
  final bool iOS;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    return Semantics(
      liveRegion: true,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(
            macOS ? l10n.noScreenLockMac : l10n.noScreenLock,
            textAlign: TextAlign.center,
            style: SynkText.body,
          ),
          if (!macOS && !iOS) ...[
            const SizedBox(height: SynkSpace.s6),
            Text(
              l10n.noScreenLockDetail,
              textAlign: TextAlign.center,
              style: SynkText.caption,
            ),
          ],
        ],
      ),
    );
  }
}
