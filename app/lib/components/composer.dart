import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'buttons.dart';
import 'tappable.dart';

/// Conversation composer: attach, "Send to @name", send. Visual only; the
/// screen wires the callbacks.
class Composer extends StatelessWidget {
  const Composer({
    super.key,
    required this.recipient,
    this.onAttach,
    this.onSend,
    this.onTapField,
  });

  /// Username without the leading `@`.
  final String recipient;
  final VoidCallback? onAttach;
  final VoidCallback? onSend;
  final VoidCallback? onTapField;

  // The 36 px circles sit inside 44 px hit areas, so the outer padding and
  // gaps are reduced by the 4 px difference to keep the mockup's spacing.
  static const double _hitInset =
      (SynkSizes.tapTarget - SynkSizes.circleButton) / 2;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    return Container(
      padding: const EdgeInsets.fromLTRB(
        SynkSpace.s16 - _hitInset,
        SynkSpace.s10 - _hitInset,
        SynkSpace.s16 - _hitInset,
        SynkSpace.s14 - _hitInset,
      ),
      decoration: const BoxDecoration(
        border: Border(
          top: BorderSide(color: SynkColors.line, width: SynkSizes.hairline),
        ),
      ),
      child: Row(
        children: [
          IconCircleButton(
            glyph: SynkGlyph.plus,
            semanticLabel: l10n.attachFiles,
            onPressed: onAttach,
          ),
          const SizedBox(width: SynkSpace.s8 - _hitInset),
          Expanded(
            child: SynkTappable(
              onTap: onTapField,
              alignment: AlignmentDirectional.centerStart,
              child: Container(
                width: double.infinity,
                padding: const EdgeInsets.symmetric(
                  vertical: SynkSpace.s9,
                  horizontal: SynkSpace.s14,
                ),
                decoration: BoxDecoration(
                  color: SynkColors.surface1,
                  borderRadius: BorderRadius.circular(SynkRadii.full),
                ),
                child: Text(
                  l10n.composerHint(recipient),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: SynkText.body.copyWith(color: SynkColors.textMuted),
                ),
              ),
            ),
          ),
          const SizedBox(width: SynkSpace.s8 - _hitInset),
          IconCircleButton(
            glyph: SynkGlyph.up,
            semanticLabel: l10n.send,
            onPressed: onSend,
            filled: true,
          ),
        ],
      ),
    );
  }
}
