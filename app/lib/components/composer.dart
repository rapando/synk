import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'buttons.dart';
import 'tappable.dart';

/// Conversation composer: attach, "Send to @name", send, with an optional
/// [tray] (picked files and the note) above. Visual only; the screen wires
/// the callbacks. A null [onSend] dims the send button; `enabled: false` dims
/// and blocks the whole composer (key-changed contact).
class Composer extends StatelessWidget {
  const Composer({
    super.key,
    required this.recipient,
    this.onAttach,
    this.onSend,
    this.onTapField,
    this.tray,
    this.enabled = true,
  });

  /// Username without the leading `@`.
  final String recipient;
  final VoidCallback? onAttach;
  final VoidCallback? onSend;
  final VoidCallback? onTapField;

  /// Shown above the input row ([ComposerTray]).
  final Widget? tray;
  final bool enabled;

  // The 36 px circles sit inside 44 px hit areas, so the outer padding and
  // gaps are reduced by the 4 px difference to keep the mockup's spacing.
  static const double _hitInset =
      (SynkSizes.tapTarget - SynkSizes.circleButton) / 2;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final on = enabled;
    final trayWidget = tray;
    final row = Row(
      children: [
        IconCircleButton(
          glyph: SynkGlyph.plus,
          semanticLabel: l10n.attachFiles,
          onPressed: onAttach,
          ghost: SynkColors.surface2,
        ),
        const SizedBox(width: SynkSpace.s8 - _hitInset),
        Expanded(
          // The send arrow sits inside the pill, on its right.
          child: Container(
            height: SynkSizes.composerField,
            decoration: BoxDecoration(
              color: SynkColors.surface1,
              borderRadius: BorderRadius.circular(SynkRadii.full),
              border: Border.all(
                color: SynkColors.line,
                width: SynkSizes.hairline,
              ),
            ),
            child: Row(
              children: [
                Expanded(
                  child: SynkTappable(
                    onTap: onTapField,
                    alignment: AlignmentDirectional.centerStart,
                    child: Padding(
                      padding: const EdgeInsetsDirectional.only(
                        start: SynkSpace.s16,
                      ),
                      child: Text(
                        l10n.composerHint(recipient),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: SynkText.body.copyWith(
                          color: SynkColors.textMuted,
                        ),
                      ),
                    ),
                  ),
                ),
                IconCircleButton(
                  glyph: SynkGlyph.up,
                  semanticLabel: l10n.send,
                  onPressed: onSend,
                  filled: true,
                  diameter: SynkSizes.sendButton,
                ),
              ],
            ),
          ),
        ),
      ],
    );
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
      child: _Blocked(
        blocked: !on,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (trayWidget != null && on)
              Padding(
                padding: const EdgeInsets.fromLTRB(
                  _hitInset,
                  _hitInset,
                  _hitInset,
                  SynkSpace.s4,
                ),
                child: trayWidget,
              ),
            row,
          ],
        ),
      ),
    );
  }
}

/// Dimmed and closed to pointer, keyboard, and assistive input.
class _Blocked extends StatelessWidget {
  const _Blocked({required this.blocked, required this.child});

  final bool blocked;
  final Widget child;

  @override
  Widget build(BuildContext context) => blocked
      ? Opacity(
          opacity: SynkOpacity.disabled,
          child: IgnorePointer(child: ExcludeFocus(child: child)),
        )
      : child;
}
