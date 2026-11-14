import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../state/invites.dart';
import '../state/shell.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'app_shell.dart';
import 'navigation.dart';
import 'set_up_screen.dart';

/// The app's home: splash while the engine starts, the start error with Try
/// again, then Set up (unregistered) or the app shell (registered). Shows the
/// Invite confirmation for a link opened before the engine was up or before
/// Set up (see `openInvite`).
class SynkRoot extends ConsumerWidget {
  const SynkRoot({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final boot = ref.watch(engineBootProvider);
    return switch (boot) {
      AsyncData() => const _EngineReady(),
      AsyncError(:final error) => StartFailedScreen(
        detail: switch (error) {
          EngineStartFailure(:final detail) => detail,
          _ => error.runtimeType.toString(),
        },
        onRetry: () => ref.read(engineBootProvider.notifier).retry(),
      ),
      _ => const SplashScreen(),
    };
  }
}

class _EngineReady extends ConsumerWidget {
  const _EngineReady();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final ready = ref.watch(engineStateProvider.select((s) => s.hasValue));
    if (!ready) return const SplashScreen();
    final identity = ref.watch(identityProvider);

    // Reset (or an invalidated key): back to Set up with nothing on top.
    ref.listen(identityProvider.select((i) => i.isRegistered), (was, now) {
      if (was == true && !now) {
        Navigator.of(context).popUntil((route) => route.isFirst);
        ref.read(shellProvider.notifier).reset();
      }
    });

    final pending = ref.watch(pendingInviteProvider);
    if (identity.isRegistered && pending != null) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!context.mounted) return;
        final link = ref.read(pendingInviteProvider.notifier).take();
        if (link != null) Navigator.of(context).push(inviteRoute(link));
      });
    }

    return identity.isRegistered ? const AppShell() : const SetUpScreen();
  }
}

/// Dark canvas and the cyan wordmark, nothing else.
class SplashScreen extends StatelessWidget {
  const SplashScreen({super.key});

  @override
  Widget build(BuildContext context) => Scaffold(
    backgroundColor: SynkColors.canvas,
    body: Center(
      child: Text(
        AppLocalizations.of(context).appTitle,
        style: SynkText.wordmark,
      ),
    ),
  );
}

/// "Synk couldn't start." with the reason and Try again.
class StartFailedScreen extends StatelessWidget {
  const StartFailedScreen({
    super.key,
    required this.detail,
    required this.onRetry,
  });

  final String detail;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    return Scaffold(
      backgroundColor: SynkColors.canvas,
      body: SafeArea(
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: SynkSizes.formColumn),
            child: Padding(
              padding: const EdgeInsets.all(SynkSpace.gutter),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Text(
                    l10n.startFailed,
                    textAlign: TextAlign.center,
                    style: SynkText.titleSmall,
                  ),
                  const SizedBox(height: SynkSpace.s6),
                  Text(
                    errorSentence(detail),
                    textAlign: TextAlign.center,
                    style: SynkText.caption,
                  ),
                  const SizedBox(height: SynkSpace.s24),
                  PrimaryButton(label: l10n.tryAgain, onPressed: onRetry),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}
