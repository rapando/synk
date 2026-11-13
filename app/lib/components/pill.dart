import 'package:material_ui/material_ui.dart';

import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';

/// A small outlined label ("Direct", "Relayed", "Held · 23 h left").
class SynkPill extends StatelessWidget {
  const SynkPill(this.label, {super.key, this.tone = SynkTone.muted});

  final String label;
  final SynkTone tone;

  @override
  Widget build(BuildContext context) => Container(
    padding: const EdgeInsets.symmetric(
      vertical: SynkSpace.s2,
      horizontal: SynkSpace.s9,
    ),
    decoration: BoxDecoration(
      borderRadius: BorderRadius.circular(SynkRadii.full),
      border: Border.all(color: SynkColors.line, width: SynkSizes.hairline),
    ),
    child: Text(
      label,
      maxLines: 1,
      style: SynkText.pill.copyWith(color: tone.color),
    ),
  );
}
