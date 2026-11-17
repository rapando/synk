import 'package:material_ui/material_ui.dart';

import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'synk_icon.dart';

/// A rounded search field with a magnifier (the iOS inline search under a
/// large title).
class SynkSearchField extends StatelessWidget {
  const SynkSearchField({
    super.key,
    required this.controller,
    required this.hintText,
    required this.semanticLabel,
    this.onChanged,
  });

  final TextEditingController controller;
  final String hintText;
  final String semanticLabel;
  final ValueChanged<String>? onChanged;

  @override
  Widget build(BuildContext context) => Container(
    height: SynkSizes.tapTarget,
    padding: const EdgeInsets.symmetric(horizontal: SynkSpace.s12),
    decoration: BoxDecoration(
      color: SynkColors.field,
      borderRadius: BorderRadius.circular(SynkRadii.field),
    ),
    child: Row(
      children: [
        const SynkIcon(SynkGlyph.search, color: SynkColors.textMuted),
        const SizedBox(width: SynkSpace.s8),
        Expanded(
          child: Material(
            type: MaterialType.transparency,
            child: Semantics(
              label: semanticLabel,
              child: TextField(
                controller: controller,
                onChanged: onChanged,
                autocorrect: false,
                enableSuggestions: false,
                style: SynkText.rowTitle.copyWith(fontWeight: FontWeight.w400),
                cursorColor: SynkColors.cyan,
                decoration: InputDecoration.collapsed(
                  hintText: hintText,
                  hintStyle: SynkText.rowTitle.copyWith(
                    fontWeight: FontWeight.w400,
                    color: SynkColors.textMuted,
                  ),
                ),
              ),
            ),
          ),
        ),
      ],
    ),
  );
}
