import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../l10n/app_localizations.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'app_lock.dart';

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
          LockScreen(onUnlock: lock.busy ? null : () => lock.unlock().ignore()),
      ],
    ),
    child: child,
  );
}

/// Dark canvas, the Synk wordmark, and one Unlock button.
class LockScreen extends StatelessWidget {
  const LockScreen({super.key, required this.onUnlock});

  /// Null while the native prompt is open.
  final VoidCallback? onUnlock;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    return Material(
      color: SynkColors.canvas,
      child: SafeArea(
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(
              maxWidth: SynkSizes.galleryColumn,
            ),
            child: Padding(
              padding: const EdgeInsets.all(SynkSpace.gutter),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(l10n.appTitle, style: SynkText.display),
                  const SizedBox(height: SynkSpace.s32),
                  PrimaryButton(label: l10n.unlock, onPressed: onUnlock),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}
