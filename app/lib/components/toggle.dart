import 'package:material_ui/material_ui.dart';

import '../theme/tokens.dart';
import 'tappable.dart';

/// On/off switch: cyan track when on, surface track when off.
class SynkToggle extends StatelessWidget {
  const SynkToggle({
    super.key,
    required this.value,
    required this.onChanged,
    required this.semanticLabel,
  });

  final bool value;
  final ValueChanged<bool>? onChanged;
  final String semanticLabel;

  @override
  Widget build(BuildContext context) {
    final change = onChanged;
    final reduceMotion = MediaQuery.maybeDisableAnimationsOf(context) ?? false;
    return SynkTappable(
      onTap: change == null ? null : () => change(!value),
      semanticLabel: semanticLabel,
      toggled: value,
      child: Container(
        width: SynkSizes.toggleWidth,
        height: SynkSizes.toggleHeight,
        padding: const EdgeInsets.all(SynkSizes.toggleInset),
        decoration: BoxDecoration(
          color: value ? SynkColors.cyanSolid : SynkColors.surface2,
          borderRadius: BorderRadius.circular(SynkRadii.full),
        ),
        child: AnimatedAlign(
          duration: reduceMotion ? Duration.zero : SynkDurations.toggle,
          alignment: value
              ? AlignmentDirectional.centerEnd
              : AlignmentDirectional.centerStart,
          child: Container(
            width: SynkSizes.toggleKnob,
            height: SynkSizes.toggleKnob,
            decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: value ? SynkColors.onCyan : SynkColors.textMuted,
            ),
          ),
        ),
      ),
    );
  }
}
