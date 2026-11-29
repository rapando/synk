import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../platform/entry_points.dart';
import '../platform/platform_integration.dart';
import '../state/invites.dart';
import '../state/shell.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'account_status_screen.dart';
import 'app_shell.dart';
import 'recovery_status_screen.dart';
import 'navigation.dart';
import 'set_up_screen.dart';
import 'share_target_sheet.dart';

/// The app's home: splash while the engine starts, the start error with Try
/// again, then Set up (unregistered), the account status screen (registered
/// but pending, rejected, or disabled), or the app shell. Shows the Invite
/// confirmation for a link opened before the engine was up, before Set up, or
/// before the approval (see `openInvite`), and the "Send with Synk" contact
/// picker for files shared from another app.
class SynkRoot extends ConsumerWidget {
  const SynkRoot({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    // Links and shares from the OS, from the first frame on.
    ref.watch(platformEntriesProvider);
    final boot = ref.watch(engineBootProvider);
    return switch (boot) {
      AsyncData() => const _EngineReady(),
      AsyncError(:final error) => StartFailedScreen(
        detail: switch (error) {
          EngineNoServerAddress() => AppLocalizations.of(
            context,
          ).startNoServerAddress,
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
    // Connectivity, background service / menu bar, saved-file publishing.
    ref.watch(platformIntegrationProvider);
    final identity = ref.watch(identityProvider);

    // Reset (or an invalidated key): back to Set up with nothing on top.
    ref.listen(identityProvider.select((i) => i.isRegistered), (was, now) {
      if (was == true && !now) {
        Navigator.of(context).popUntil((route) => route.isFirst);
        ref.read(shellProvider.notifier).reset();
      }
    });
    // Disabled while in use: the account status screen with nothing on top.
    ref.listen(identityProvider.select((i) => i.canUseApp), (was, now) {
      if (was == true && !now) {
        Navigator.of(context).popUntil((route) => route.isFirst);
      }
    });

    final pending = ref.watch(pendingInviteProvider);
    if (identity.canUseApp && pending != null) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!context.mounted) return;
        final link = ref.read(pendingInviteProvider.notifier).take();
        if (link != null) Navigator.of(context).push(inviteRoute(link));
      });
    }

    final share = ref.watch(pendingShareProvider);
    if (identity.canUseApp && share != null) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!context.mounted) return;
        final files = ref.read(pendingShareProvider.notifier).take();
        if (files != null) unawaited(showShareTarget(context, ref, files));
      });
    }

    if (!identity.isRegistered) {
      final request = identity.pendingRecovery;
      return request == null
          ? const SetUpScreen()
          : RecoveryStatusScreen(request: request);
    }
    if (!identity.canUseApp) {
      return AccountStatusScreen(
        status: identity.account,
        username: identity.username ?? '',
      );
    }
    return const AppShell();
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
