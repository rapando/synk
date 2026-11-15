import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'you_screen.dart';

/// Shown instead of the app while the account is not approved (PROTOCOL §8.2
/// "Account approval"):
///
/// - [AccountStatus.pending]: "Waiting for approval", with Check again. The
///   approval arrives by itself as an identity change, so the screen also
///   updates on its own.
/// - [AccountStatus.rejected]: "Not approved", with Reset this device.
/// - [AccountStatus.disabled]: "Account disabled", with Reset this device.
class AccountStatusScreen extends ConsumerStatefulWidget {
  const AccountStatusScreen({
    super.key,
    required this.status,
    required this.username,
  });

  final AccountStatus status;
  final String username;

  @override
  ConsumerState<AccountStatusScreen> createState() =>
      _AccountStatusScreenState();
}

class _AccountStatusScreenState extends ConsumerState<AccountStatusScreen> {
  bool _checking = false;

  Future<void> _checkAgain() async {
    if (_checking) return;
    setState(() => _checking = true);
    try {
      await ref.read(identityRepositoryProvider).checkAccountStatus();
    } on EngineError catch (e) {
      if (mounted) showSynkToast(context, errorSentence(e.message));
    } finally {
      if (mounted) setState(() => _checking = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final pending = widget.status == AccountStatus.pending;
    final (title, body) = switch (widget.status) {
      AccountStatus.disabled => (
        l10n.accountDisabledTitle,
        l10n.notApprovedBody,
      ),
      AccountStatus.rejected => (l10n.notApprovedTitle, l10n.notApprovedBody),
      _ => (
        l10n.approvalWaitingTitle,
        l10n.approvalWaitingBody(widget.username),
      ),
    };

    final top = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(l10n.appTitle, style: SynkText.wordmark),
        const SizedBox(height: SynkSpace.s18),
        Semantics(header: true, child: Text(title, style: SynkText.display)),
        const SizedBox(height: SynkSpace.s6),
        Text(body, style: SynkText.body.copyWith(color: SynkColors.textMuted)),
      ],
    );

    final action = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: pending
          ? [
              Text(
                l10n.approvalUpdatesItself,
                textAlign: TextAlign.center,
                style: SynkText.caption,
              ),
              const SizedBox(height: SynkSpace.s18),
              SecondaryButton(
                label: l10n.checkAgain,
                onPressed: _checking ? null : _checkAgain,
              ),
            ]
          : [
              SecondaryButton(
                label: l10n.resetDevice,
                onPressed: () => confirmResetDevice(context, ref),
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
