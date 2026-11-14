import 'package:material_ui/material_ui.dart';

import '../theme/tokens.dart';
import '../theme/typography.dart';

/// A mono input on a surface with a trailing slot ("Available", "Add").
class SynkTextField extends StatelessWidget {
  const SynkTextField({
    super.key,
    this.controller,
    this.focusNode,
    this.hintText,
    this.prefix,
    this.trailing,
    this.onChanged,
    this.onSubmitted,
    this.readOnly = false,
    this.autofocus = false,
    this.semanticLabel,
    this.textInputAction,
  });

  final TextEditingController? controller;
  final FocusNode? focusNode;
  final String? hintText;

  /// Fixed text before the input ("@").
  final String? prefix;
  final Widget? trailing;
  final ValueChanged<String>? onChanged;
  final ValueChanged<String>? onSubmitted;
  final bool readOnly;
  final bool autofocus;
  final String? semanticLabel;
  final TextInputAction? textInputAction;

  @override
  Widget build(BuildContext context) {
    final trail = trailing;
    final pre = prefix;
    return Container(
      padding: const EdgeInsets.symmetric(
        vertical: SynkSpace.s12,
        horizontal: SynkSpace.s14,
      ),
      constraints: const BoxConstraints(minHeight: SynkSizes.tapTarget),
      decoration: BoxDecoration(
        color: SynkColors.surface1,
        borderRadius: BorderRadius.circular(SynkRadii.field),
        border: Border.all(color: SynkColors.line, width: SynkSizes.hairline),
      ),
      child: Row(
        children: [
          if (pre != null)
            ExcludeSemantics(
              child: Text(
                pre,
                style: SynkText.monoLarge.copyWith(color: SynkColors.textMuted),
              ),
            ),
          Expanded(
            child: Material(
              type: MaterialType.transparency,
              child: Semantics(
                label: semanticLabel,
                child: TextField(
                  controller: controller,
                  focusNode: focusNode,
                  readOnly: readOnly,
                  autofocus: autofocus,
                  onChanged: onChanged,
                  onSubmitted: onSubmitted,
                  textInputAction: textInputAction,
                  autocorrect: false,
                  enableSuggestions: false,
                  style: SynkText.monoLarge,
                  cursorColor: SynkColors.cyan,
                  decoration: InputDecoration.collapsed(
                    hintText: hintText,
                    hintStyle: SynkText.monoLarge.copyWith(
                      color: SynkColors.textMuted,
                    ),
                  ),
                ),
              ),
            ),
          ),
          if (trail != null) ...[const SizedBox(width: SynkSpace.s12), trail],
        ],
      ),
    );
  }
}
