import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/tokens.dart';

/// A 4 px progress bar: cyan while moving, amber while paused.
class SynkProgressBar extends StatelessWidget {
  const SynkProgressBar({
    super.key,
    required this.value,
    this.paused = false,
    this.semanticLabel,
  });

  /// 0 to 1.
  final double value;
  final bool paused;
  final String? semanticLabel;

  @override
  Widget build(BuildContext context) {
    final v = value.clamp(0.0, 1.0);
    final percent = AppLocalizations.of(context).percent((v * 100).round());
    final radius = BorderRadius.circular(SynkRadii.small);
    return Semantics(
      label: semanticLabel,
      value: percent,
      child: ClipRRect(
        borderRadius: radius,
        child: Container(
          height: SynkSizes.progressBar,
          color: SynkColors.track,
          alignment: AlignmentDirectional.centerStart,
          child: FractionallySizedBox(
            widthFactor: v,
            heightFactor: 1,
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: paused ? SynkColors.amber : SynkColors.cyanSolid,
                borderRadius: radius,
              ),
            ),
          ),
        ),
      ),
    );
  }
}
