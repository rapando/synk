import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../state/clock.dart';
import '../state/recovery.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';

/// Shown while a username-recovery request is open: "Waiting for approval"
/// with Check again and Cancel request. Asks again about every 30 seconds
/// and when the app comes back to the front. The outcome arrives as an
/// identity change (approved: the app; rejected or ended: Set up with a
/// notice), so the root swaps this screen away by itself.
class RecoveryStatusScreen extends ConsumerStatefulWidget {
  const RecoveryStatusScreen({super.key, required this.request});

  final PendingRecovery request;

  @override
  ConsumerState<RecoveryStatusScreen> createState() =>
      _RecoveryStatusScreenState();
}

class _RecoveryStatusScreenState extends ConsumerState<RecoveryStatusScreen>
    with WidgetsBindingObserver {
  Timer? _timer;
  bool _busy = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _timer = Timer.periodic(
      ref.read(recoveryPollIntervalProvider),
      (_) => unawaited(_check(quiet: true)),
    );
  }

  @override
  void dispose() {
    _timer?.cancel();
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) unawaited(_check(quiet: true));
  }

  void _outcome(RecoveryProgress p) {
    switch (p.state) {
      case RecoveryState.rejected || RecoveryState.closed:
        ref.read(recoveryNoticeProvider.notifier).show(p.state);
      case RecoveryState.pending || RecoveryState.approved:
        break;
    }
  }

  Future<void> _check({bool quiet = false}) async {
    if (_busy) return;
    setState(() => _busy = true);
    try {
      _outcome(await ref.read(identityRepositoryProvider).recoveryStatus());
    } on EngineError catch (e) {
      if (mounted && !quiet && e.code != EngineErrorCode.noRecovery) {
        showSynkToast(context, errorSentence(e.message));
      }
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _cancel() async {
    final l10n = AppLocalizations.of(context);
    final name = widget.request.username;
    final yes = await showSynkDialog<bool>(
      context,
      title: l10n.recoveryCancelTitle,
      body: l10n.recoveryCancelBody(name),
      actions: [
        SynkDialogAction(label: l10n.recoveryKeep, value: false),
        SynkDialogAction(label: l10n.recoveryCancel, value: true),
      ],
    );
    if (yes != true || !mounted || _busy) return;
    setState(() => _busy = true);
    try {
      await ref.read(identityRepositoryProvider).cancelRecovery();
    } on EngineError catch (e) {
      if (mounted && e.code != EngineErrorCode.noRecovery) {
        showSynkToast(context, errorSentence(e.message));
      }
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final name = widget.request.username;
    final days = widget.request.expiresAt
        .difference(ref.watch(clockProvider)())
        .inDays;

    final top = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(l10n.appTitle, style: SynkText.wordmark),
        const SizedBox(height: SynkSpace.s18),
        Semantics(
          header: true,
          child: Text(l10n.recoveryWaitingTitle, style: SynkText.display),
        ),
        const SizedBox(height: SynkSpace.s6),
        Text(
          l10n.recoveryWaitingBody(name),
          style: SynkText.body.copyWith(color: SynkColors.textMuted),
        ),
        if (days >= 1) ...[
          const SizedBox(height: SynkSpace.s12),
          Text(l10n.recoveryDaysLeft(days), style: SynkText.caption),
        ],
      ],
    );

    final action = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        PrimaryButton(
          label: l10n.checkAgain,
          onPressed: _busy ? null : () => unawaited(_check()),
        ),
        const SizedBox(height: SynkSpace.s12),
        SecondaryButton(
          label: l10n.recoveryCancel,
          onPressed: _busy ? null : () => unawaited(_cancel()),
        ),
      ],
    );

    return Scaffold(
      backgroundColor: SynkColors.canvas,
      body: SafeArea(
        child: LayoutBuilder(
          builder: (context, constraints) {
            final wide = constraints.maxWidth >= SynkSizes.desktopBreakpoint;
            return Center(
              child: ConstrainedBox(
                constraints: const BoxConstraints(
                  maxWidth: SynkSizes.formColumn,
                ),
                child: wide
                    ? SingleChildScrollView(
                        padding: const EdgeInsets.all(SynkSpace.gutter),
                        child: Column(
                          mainAxisSize: MainAxisSize.min,
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            top,
                            const SizedBox(height: SynkSpace.s32),
                            action,
                          ],
                        ),
                      )
                    : Padding(
                        padding: const EdgeInsets.fromLTRB(
                          SynkSpace.gutter,
                          SynkSpace.s72,
                          SynkSpace.gutter,
                          SynkSpace.gutter,
                        ),
                        child: CustomScrollView(
                          slivers: [
                            SliverFillRemaining(
                              hasScrollBody: false,
                              child: Column(
                                crossAxisAlignment: CrossAxisAlignment.stretch,
                                children: [
                                  top,
                                  const Spacer(),
                                  const SizedBox(height: SynkSpace.s18),
                                  action,
                                ],
                              ),
                            ),
                          ],
                        ),
                      ),
              ),
            );
          },
        ),
      ),
    );
  }
}
