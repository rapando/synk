import 'package:material_ui/material_ui.dart';

import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'synk_icon.dart';
import 'tappable.dart';

/// The one main action on a screen: a cyan pill that fills its width.
///
/// With `onPressed: null` it is disabled: 40% opacity, no tap, and its
/// semantics say so.
class PrimaryButton extends StatelessWidget {
  const PrimaryButton({
    super.key,
    required this.label,
    required this.onPressed,
  });

  final String label;
  final VoidCallback? onPressed;

  @override
  Widget build(BuildContext context) => _PillButton(
    label: label,
    onPressed: onPressed,
    fill: SynkColors.cyanSolid,
    foreground: SynkColors.onCyan,
  );
}

/// A secondary action beside or below the primary one.
class SecondaryButton extends StatelessWidget {
  const SecondaryButton({
    super.key,
    required this.label,
    required this.onPressed,
  });

  final String label;
  final VoidCallback? onPressed;

  @override
  Widget build(BuildContext context) => _PillButton(
    label: label,
    onPressed: onPressed,
    fill: SynkColors.surface2,
    foreground: SynkColors.textHigh,
  );
}

class _PillButton extends StatelessWidget {
  const _PillButton({
    required this.label,
    required this.onPressed,
    required this.fill,
    required this.foreground,
  });

  final String label;
  final VoidCallback? onPressed;
  final Color fill;
  final Color foreground;

  @override
  Widget build(BuildContext context) => SynkTappable(
    onTap: onPressed,
    child: _Dimmed(
      enabled: onPressed != null,
      child: Container(
        width: double.infinity,
        constraints: const BoxConstraints(minHeight: SynkSizes.tapTarget),
        alignment: Alignment.center,
        padding: const EdgeInsets.all(SynkSpace.s12),
        decoration: BoxDecoration(
          color: fill,
          borderRadius: BorderRadius.circular(SynkRadii.full),
        ),
        child: Text(
          label,
          textAlign: TextAlign.center,
          style: SynkText.button.copyWith(color: foreground),
        ),
      ),
    ),
  );
}

/// A 36 px round icon button inside a 44 px hit area. Ghost (surface) or
/// filled (cyan) for the screen's primary action.
class IconCircleButton extends StatelessWidget {
  const IconCircleButton({
    super.key,
    required this.glyph,
    required this.semanticLabel,
    required this.onPressed,
    this.filled = false,
  });

  final SynkGlyph glyph;
  final String semanticLabel;
  final VoidCallback? onPressed;
  final bool filled;

  @override
  Widget build(BuildContext context) => SynkTappable(
    onTap: onPressed,
    semanticLabel: semanticLabel,
    child: _Dimmed(
      enabled: onPressed != null,
      child: Container(
        width: SynkSizes.circleButton,
        height: SynkSizes.circleButton,
        alignment: Alignment.center,
        decoration: BoxDecoration(
          shape: BoxShape.circle,
          color: filled ? SynkColors.cyanSolid : SynkColors.surface1,
        ),
        child: SynkIcon(
          glyph,
          color: filled ? SynkColors.onCyan : SynkColors.textHigh,
        ),
      ),
    ),
  );
}

/// [SynkOpacity.disabled] when not [enabled].
class _Dimmed extends StatelessWidget {
  const _Dimmed({required this.enabled, required this.child});

  final bool enabled;
  final Widget child;

  @override
  Widget build(BuildContext context) =>
      enabled ? child : Opacity(opacity: SynkOpacity.disabled, child: child);
}
