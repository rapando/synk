import 'package:material_ui/material_ui.dart';

import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import 'synk_icon.dart';

/// The Synk mark: the transfer arrows on a rounded surface. Decorative.
class SynkAppMark extends StatelessWidget {
  const SynkAppMark({super.key});

  @override
  Widget build(BuildContext context) => ExcludeSemantics(
    child: Container(
      width: SynkSizes.appMark,
      height: SynkSizes.appMark,
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: SynkColors.surface1,
        borderRadius: BorderRadius.circular(SynkRadii.mark),
        border: Border.all(color: SynkColors.line, width: SynkSizes.hairline),
      ),
      child: const SynkIcon(
        SynkGlyph.swap,
        size: SynkSizes.appMarkGlyph,
        color: SynkColors.cyan,
      ),
    ),
  );
}
