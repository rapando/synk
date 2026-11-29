import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../state/clock.dart';
import '../state/guest_receive.dart';
import '../state/invites.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'guest_receive_sheet.dart';
import 'invite_actions.dart';
import 'navigation.dart';

/// Add a person (mockup screen 8, left): by username, by invite link, and the
/// Waiting list of one-sided adds.
class AddPersonScreen extends ConsumerStatefulWidget {
  const AddPersonScreen({super.key, required this.onBack});

  final VoidCallback onBack;

  @override
  ConsumerState<AddPersonScreen> createState() => _AddPersonScreenState();
}

/// The answer to the last username add.
enum _AddOutcome { none, waiting, failed }

class _AddPersonScreenState extends ConsumerState<AddPersonScreen> {
  final _username = TextEditingController();
  final _paste = TextEditingController();
  _AddOutcome _outcome = _AddOutcome.none;
  String? _error;
  bool _adding = false;

  @override
  void dispose() {
    _username.dispose();
    _paste.dispose();
    super.dispose();
  }

  Future<void> _add() async {
    final l10n = AppLocalizations.of(context);
    final repo = ref.read(identityRepositoryProvider);
    final check = repo.validate(_username.text);
    final name = check.normalized;
    if (_adding || _username.text.trim().isEmpty) return;
    if (!check.valid || name == null) {
      setState(() {
        _outcome = _AddOutcome.failed;
        _error = l10n.usernameRule;
      });
      return;
    }
    setState(() => _adding = true);
    try {
      final result = await ref.read(contactsRepositoryProvider).add(name);
      if (!mounted) return;
      _username.clear();
      setState(() {
        _error = null;
        _outcome = result.connected ? _AddOutcome.none : _AddOutcome.waiting;
      });
      if (result.connected) showSynkToast(context, l10n.connectedWith(name));
    } on EngineError catch (e) {
      if (!mounted) return;
      setState(() {
        _outcome = _AddOutcome.failed;
        _error = errorSentence(e.message);
      });
    } finally {
      if (mounted) setState(() => _adding = false);
    }
  }

  void _open() {
    final link = _paste.text.trim();
    if (link.isEmpty) return;
    _paste.clear();
    openInvite(ref.read, link);
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final waiting = ref.watch(contactsProvider.select((c) => c.waiting));
    final error = _error;

    return Scaffold(
      backgroundColor: SynkColors.canvas,
      body: SafeArea(
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SynkTopBar(title: l10n.addPerson, onBack: widget.onBack),
            Expanded(
              child: ListView(
                padding: const EdgeInsets.fromLTRB(
                  SynkSpace.gutter,
                  SynkSpace.s4,
                  SynkSpace.gutter,
                  SynkSpace.gutter,
                ),
                children: _gapped([
                  SectionLabel(l10n.byUsername, first: true),
                  SynkTextField(
                    controller: _username,
                    hintText: l10n.usernameHint,
                    semanticLabel: l10n.usernameLabel,
                    textInputAction: TextInputAction.done,
                    onSubmitted: (_) => _add(),
                    onChanged: (_) {
                      if (_outcome == _AddOutcome.failed) {
                        setState(() => _outcome = _AddOutcome.none);
                      }
                    },
                    trailing: _FieldAction(
                      label: l10n.add,
                      onTap: _adding ? null : _add,
                    ),
                  ),
                  if (_outcome == _AddOutcome.waiting)
                    Text(l10n.addWaiting, style: SynkText.caption),
                  if (_outcome == _AddOutcome.failed && error != null)
                    Text(
                      error,
                      style: SynkText.caption.copyWith(
                        color: SynkTone.failed.color,
                      ),
                    ),
                  SectionLabel(l10n.inviteSection),
                  const _InviteLink(),
                  SynkTextField(
                    controller: _paste,
                    hintText: l10n.pasteInviteHint,
                    semanticLabel: l10n.pasteInviteHint,
                    textInputAction: TextInputAction.go,
                    onSubmitted: (_) => _open(),
                    trailing: _FieldAction(label: l10n.open, onTap: _open),
                  ),
                  if (ref.watch(guestReceiveEnabledProvider))
                    SynkListRow(
                      leading: const SynkAvatar.device(glyph: SynkGlyph.qr),
                      title: l10n.receiveFromAnyone,
                      subtitle: l10n.receiveFromAnyoneHint,
                      trailing: const SynkIcon(
                        SynkGlyph.chevron,
                        size: SynkSizes.chevron,
                        color: SynkColors.textMuted,
                      ),
                      onTap: () => showGuestReceiveSheet(context, ref),
                    ),
                  if (waiting.isNotEmpty) ...[
                    SectionLabel(l10n.waiting),
                    Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        for (final w in waiting)
                          SynkListRow(
                            leading: SynkAvatar(name: w.username),
                            title: '@${w.username}',
                            titleMono: true,
                            subtitle: l10n.waitingForThem,
                            trailing: SynkRowAction(
                              label: l10n.cancel,
                              onTap: () => _cancelWaiting(w.username),
                            ),
                          ),
                      ],
                    ),
                  ],
                ]),
              ),
            ),
          ],
        ),
      ),
    );
  }

  Future<void> _cancelWaiting(String username) async {
    try {
      await ref.read(contactsRepositoryProvider).remove(username);
    } on EngineError catch (e) {
      if (mounted) showSynkToast(context, errorSentence(e.message));
    }
  }

  /// Mockup `.ph-body` gap: 14 px between blocks.
  static List<Widget> _gapped(List<Widget> children) => [
    for (var i = 0; i < children.length; i++) ...[
      if (i > 0) const SizedBox(height: SynkSpace.s14),
      children[i],
    ],
  ];
}

/// The current invite link, Share, Copy, the note, and Cancel link.
class _InviteLink extends ConsumerStatefulWidget {
  const _InviteLink();

  @override
  ConsumerState<_InviteLink> createState() => _InviteLinkState();
}

class _InviteLinkState extends ConsumerState<_InviteLink> {
  final _link = TextEditingController();

  @override
  void dispose() {
    _link.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final invite = ref.watch(activeInviteProvider);
    final now = ref.watch(clockProvider)();

    switch (invite) {
      case AsyncData(:final value):
        final link = value.shareLink;
        if (_link.text != link) _link.text = link;
        final left = value.expiresAt.difference(now);
        final days = (left.inHours / Duration.hoursPerDay).ceil().clamp(1, 99);
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SynkTextField(
              controller: _link,
              readOnly: true,
              semanticLabel: l10n.inviteLinkLabel,
              trailing: _FieldAction(
                label: l10n.copy,
                muted: true,
                onTap: () => copyInviteLink(context, link),
              ),
            ),
            const SizedBox(height: SynkSpace.s14),
            PrimaryButton(
              label: l10n.shareInvite,
              onPressed: () => shareInviteLink(context, ref, link),
            ),
            const SizedBox(height: SynkSpace.s4),
            Row(
              children: [
                Expanded(
                  child: Text(l10n.inviteNote(days), style: SynkText.caption),
                ),
                SynkRowAction(
                  label: l10n.cancelLink,
                  onTap: () => ref
                      .read(activeInviteProvider.notifier)
                      .cancelLink()
                      .ignore(),
                ),
              ],
            ),
          ],
        );
      case AsyncError(:final error):
        return Row(
          children: [
            Expanded(
              child: Text(
                error is EngineError
                    ? errorSentence(error.message)
                    : l10n.startFailed,
                style: SynkText.caption.copyWith(color: SynkTone.failed.color),
              ),
            ),
            SynkRowAction(
              label: l10n.tryAgain,
              onTap: () => ref.invalidate(activeInviteProvider),
            ),
          ],
        );
      default:
        return const SizedBox(height: SynkSizes.tapTarget);
    }
  }
}

/// A text action inside a field's trailing slot ("Add", "Open", "Copy").
class _FieldAction extends StatelessWidget {
  const _FieldAction({
    required this.label,
    required this.onTap,
    this.muted = false,
  });

  final String label;
  final VoidCallback? onTap;
  final bool muted;

  @override
  Widget build(BuildContext context) => SynkTappable(
    onTap: onTap,
    alignment: AlignmentDirectional.centerEnd,
    child: Text(
      label,
      style: muted
          ? SynkText.action.copyWith(color: SynkColors.textMuted)
          : SynkText.actionStrong.copyWith(color: SynkColors.cyan),
    ),
  );
}
