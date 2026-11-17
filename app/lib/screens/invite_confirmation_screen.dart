import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../state/invites.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';

/// Invite confirmation (mockup screen 8, right), opened from an invite link:
/// "Connect with @name?", a "This is my device" switch, Connect / Not now.
class InviteConfirmationScreen extends ConsumerStatefulWidget {
  const InviteConfirmationScreen({
    super.key,
    required this.link,
    this.initialMine = false,
  });

  /// `synk://i/<token>` or `https://<domain>/i/<token>`. Never logged.
  final String link;

  /// "This is my device" starts on (a code scanned on Scan a code).
  final bool initialMine;

  @override
  ConsumerState<InviteConfirmationScreen> createState() =>
      _InviteConfirmationScreenState();
}

class _InviteConfirmationScreenState
    extends ConsumerState<InviteConfirmationScreen> {
  late bool _mine = widget.initialMine;
  bool _busy = false;
  String? _error;

  void _close() => Navigator.of(context).maybePop();

  Future<void> _connect(String username) async {
    final l10n = AppLocalizations.of(context);
    setState(() {
      _busy = true;
      _error = null;
    });
    final contacts = ref.read(contactsRepositoryProvider);
    try {
      final contact = await contacts.acceptInvite(widget.link);
      if (_mine) await contacts.setMyDevice(contact.username, mine: true);
      if (!mounted) return;
      showSynkToast(context, l10n.connectedWith(contact.username));
      _close();
    } on EngineError catch (e) {
      if (!mounted) return;
      setState(() => _error = inviteErrorText(l10n, e));
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final preview = ref.watch(invitePreviewProvider(widget.link));

    final List<Widget> top;
    Widget? primary;
    switch (preview) {
      case AsyncData(:final value):
        final name = value.username;
        top = [
          SynkAvatar(name: name, size: SynkAvatarSize.large),
          const SizedBox(height: SynkSpace.s16),
          Semantics(
            header: true,
            child: Text(
              l10n.connectTitle(name),
              textAlign: TextAlign.center,
              style: SynkText.heading,
            ),
          ),
          const SizedBox(height: SynkSpace.s6),
          Text(
            value.alreadyConnected ? l10n.alreadyConnected : l10n.connectBody,
            textAlign: TextAlign.center,
            style: SynkText.body.copyWith(color: SynkColors.textMuted),
          ),
          const SizedBox(height: SynkSpace.s16),
          Row(
            children: [
              // The switch carries the same words for screen readers.
              Expanded(
                child: ExcludeSemantics(
                  child: Text(l10n.thisIsMyDevice, style: SynkText.rowTitle),
                ),
              ),
              SynkToggle(
                value: _mine,
                semanticLabel: l10n.thisIsMyDevice,
                onChanged: _busy ? null : (v) => setState(() => _mine = v),
              ),
            ],
          ),
          if (_error case final error?) ...[
            const SizedBox(height: SynkSpace.s8),
            _ErrorLine(error),
          ],
        ];
        primary = PrimaryButton(
          label: l10n.connect,
          onPressed: _busy ? null : () => _connect(name),
        );
      case AsyncError(:final error):
        top = [
          _ErrorLine(
            error is EngineError
                ? inviteErrorText(l10n, error)
                : l10n.inviteNotFound,
          ),
        ];
      default:
        top = const [];
    }

    final notNow = SynkTappable(
      onTap: _close,
      child: Text(
        l10n.notNow,
        style: SynkText.body.copyWith(color: SynkColors.textMuted),
      ),
    );

    return Scaffold(
      backgroundColor: SynkColors.canvas,
      body: SafeArea(
        child: LayoutBuilder(
          builder: (context, constraints) {
            final wide = constraints.maxWidth >= SynkSizes.desktopBreakpoint;
            final actions = [
              ?primary,
              const SizedBox(height: SynkSpace.s6),
              notNow,
            ];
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
                            ...top.map(_centred),
                            const SizedBox(height: SynkSpace.s32),
                            ...actions,
                          ],
                        ),
                      )
                    : Padding(
                        padding: const EdgeInsets.fromLTRB(
                          SynkSpace.gutter,
                          SynkSpace.s120,
                          SynkSpace.gutter,
                          SynkSpace.s10,
                        ),
                        child: CustomScrollView(
                          slivers: [
                            SliverFillRemaining(
                              hasScrollBody: false,
                              child: Column(
                                crossAxisAlignment: CrossAxisAlignment.stretch,
                                children: [
                                  ...top.map(_centred),
                                  const Spacer(),
                                  const SizedBox(height: SynkSpace.s16),
                                  ...actions,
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

  static Widget _centred(Widget w) => w is SynkAvatar ? Center(child: w) : w;
}

class _ErrorLine extends StatelessWidget {
  const _ErrorLine(this.text);

  final String text;

  @override
  Widget build(BuildContext context) => Semantics(
    liveRegion: true,
    child: Text(
      text,
      textAlign: TextAlign.center,
      style: SynkText.body.copyWith(color: SynkTone.failed.color),
    ),
  );
}

/// The wording for an invite that cannot be used, or the engine's sentence
/// for any other error.
String inviteErrorText(AppLocalizations l10n, EngineError error) =>
    switch (inviteProblemOf(error)) {
      InviteProblem.used => l10n.inviteUsed,
      InviteProblem.expired => l10n.inviteExpired,
      InviteProblem.own => l10n.inviteOwn,
      InviteProblem.notFound => l10n.inviteNotFound,
      null => errorSentence(error.message),
    };
