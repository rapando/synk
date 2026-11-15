import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'format.dart';
import 'middle_ellipsis.dart';
import 'synk_icon.dart';
import 'tappable.dart';

/// One picked file in the [ComposerTray].
@immutable
class TrayFile {
  const TrayFile({required this.name, required this.size});

  final String name;
  final int size;
}

/// Above the composer once files are picked: one compact row per file (name,
/// size, remove) and a single-line "Add a note" field with a counter after
/// [counterFrom] characters.
class ComposerTray extends StatelessWidget {
  const ComposerTray({
    super.key,
    required this.files,
    required this.onRemove,
    required this.note,
    this.noteFocus,
    this.maxNote = 500,
    this.counterFrom = 400,
  });

  final List<TrayFile> files;

  /// Removes the file at this index.
  final ValueChanged<int> onRemove;
  final TextEditingController note;
  final FocusNode? noteFocus;

  /// Note limit in characters (Unicode scalar values, like the engine).
  final int maxNote;
  final int counterFrom;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        ConstrainedBox(
          constraints: const BoxConstraints(maxHeight: SynkSizes.trayList),
          child: ListView(
            shrinkWrap: true,
            padding: EdgeInsets.zero,
            children: [
              for (var i = 0; i < files.length; i++)
                _TrayRow(file: files[i], onRemove: () => onRemove(i)),
            ],
          ),
        ),
        const SizedBox(height: SynkSpace.s4),
        Container(
          padding: const EdgeInsets.symmetric(
            vertical: SynkSpace.s9,
            horizontal: SynkSpace.s14,
          ),
          decoration: BoxDecoration(
            color: SynkColors.surface1,
            borderRadius: BorderRadius.circular(SynkRadii.field),
          ),
          child: Row(
            children: [
              Expanded(
                child: Material(
                  type: MaterialType.transparency,
                  child: TextField(
                    controller: note,
                    focusNode: noteFocus,
                    maxLines: 1,
                    style: SynkText.body,
                    cursorColor: SynkColors.cyan,
                    textInputAction: TextInputAction.done,
                    inputFormatters: [RuneLimitFormatter(maxNote)],
                    decoration: InputDecoration.collapsed(
                      hintText: l10n.addNote,
                      hintStyle: SynkText.body.copyWith(
                        color: SynkColors.textMuted,
                      ),
                    ),
                  ),
                ),
              ),
              ValueListenableBuilder<TextEditingValue>(
                valueListenable: note,
                builder: (context, value, _) {
                  final n = value.text.runes.length;
                  if (n <= counterFrom) return const SizedBox.shrink();
                  return Padding(
                    padding: const EdgeInsetsDirectional.only(
                      start: SynkSpace.s8,
                    ),
                    child: Text(
                      l10n.noteCounter(n, maxNote),
                      style: SynkText.monoSmall,
                    ),
                  );
                },
              ),
            ],
          ),
        ),
      ],
    );
  }
}

class _TrayRow extends StatelessWidget {
  const _TrayRow({required this.file, required this.onRemove});

  final TrayFile file;
  final VoidCallback onRemove;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    return Row(
      children: [
        const SizedBox(width: SynkSpace.s4),
        const SynkIcon(SynkGlyph.file, color: SynkColors.textMuted),
        const SizedBox(width: SynkSpace.s10),
        Expanded(child: MiddleEllipsisText(file.name, style: SynkText.body)),
        const SizedBox(width: SynkSpace.s8),
        Text(formatBytes(l10n, file.size), style: SynkText.monoSmall),
        SynkTappable(
          onTap: onRemove,
          semanticLabel: l10n.removeFile(file.name),
          child: const SynkIcon(SynkGlyph.close, color: SynkColors.textMuted),
        ),
      ],
    );
  }
}

/// Keeps a text at most [max] Unicode scalar values (the engine's note
/// limit), cutting a longer paste.
class RuneLimitFormatter extends TextInputFormatter {
  const RuneLimitFormatter(this.max);

  final int max;

  @override
  TextEditingValue formatEditUpdate(
    TextEditingValue oldValue,
    TextEditingValue newValue,
  ) {
    final runes = newValue.text.runes;
    if (runes.length <= max) return newValue;
    final cut = String.fromCharCodes(runes.take(max));
    return TextEditingValue(
      text: cut,
      selection: TextSelection.collapsed(offset: cut.length),
    );
  }
}
