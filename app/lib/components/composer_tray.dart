import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../engine/file_names.dart';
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
  const TrayFile({
    required this.name,
    required this.size,
    this.id,
    this.stem,
    this.extension = '',
    this.problem,
  });

  /// The name the receiver will see.
  final String name;
  final int size;

  /// Keeps a row's edit state with its file when others are removed.
  final String? id;

  /// [name] without [extension], as it is edited (may be invalid).
  final String? stem;

  /// The file's extension with its dot; fixed.
  final String extension;

  /// Why the edited name cannot be sent.
  final FileNameProblem? problem;
}

/// Above the composer once files are picked: one compact row per file (name,
/// size, remove) and a single-line "Add a note" field with a counter after
/// [counterFrom] characters.
class ComposerTray extends StatelessWidget {
  const ComposerTray({
    super.key,
    required this.files,
    required this.onRemove,
    this.onRename,
    required this.note,
    this.noteFocus,
    this.maxNote = 500,
    this.counterFrom = 400,
    this.albumName,
    this.onPickAlbum,
    this.onClearAlbum,
  });

  /// The chosen album ("Album: Family" with a clear button); null: none.
  final String? albumName;

  /// Opens the album picker. Null: no album is shared with this person, so
  /// there is no chip.
  final VoidCallback? onPickAlbum;
  final VoidCallback? onClearAlbum;

  final List<TrayFile> files;

  /// Removes the file at this index.
  final ValueChanged<int> onRemove;

  /// The person edited the name of the file at the index; [stem] is the name
  /// without the extension as typed (valid or not). Null: names are not
  /// editable.
  final void Function(int index, String stem)? onRename;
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
                _TrayRow(
                  key: ValueKey(files[i].id ?? files[i].name),
                  file: files[i],
                  onRemove: () => onRemove(i),
                  onRename: onRename == null
                      ? null
                      : (stem) => onRename!(i, stem),
                ),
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
              if (onPickAlbum != null || albumName != null) ...[
                const SizedBox(width: SynkSpace.s8),
                _AlbumChip(
                  name: albumName,
                  onTap: onPickAlbum,
                  onClear: onClearAlbum,
                ),
              ],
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

/// "Add to album", or "Album: Family" with an x once chosen.
class _AlbumChip extends StatelessWidget {
  const _AlbumChip({this.name, this.onTap, this.onClear});

  final String? name;
  final VoidCallback? onTap;
  final VoidCallback? onClear;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final chosen = name;
    final label = chosen == null ? l10n.addToAlbum : l10n.albumChip(chosen);
    return Container(
      constraints: const BoxConstraints(maxWidth: SynkSizes.chipMax),
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(SynkRadii.full),
        border: Border.all(
          color: chosen == null ? SynkColors.line : SynkColors.cyan,
          width: SynkSizes.hairline,
        ),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Flexible(
            child: SynkTappable(
              onTap: onTap,
              semanticLabel: label,
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: SynkSpace.s10),
                child: Text(
                  label,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: SynkText.pill.copyWith(
                    color: chosen == null
                        ? SynkColors.textMuted
                        : SynkColors.cyan,
                  ),
                ),
              ),
            ),
          ),
          if (chosen != null)
            SynkTappable(
              onTap: onClear,
              semanticLabel: l10n.clearAlbum,
              child: const SynkIcon(SynkGlyph.close, color: SynkColors.cyan),
            ),
        ],
      ),
    );
  }
}

class _TrayRow extends StatefulWidget {
  const _TrayRow({
    super.key,
    required this.file,
    required this.onRemove,
    this.onRename,
  });

  final TrayFile file;
  final VoidCallback onRemove;
  final ValueChanged<String>? onRename;

  @override
  State<_TrayRow> createState() => _TrayRowState();
}

class _TrayRowState extends State<_TrayRow> {
  late final TextEditingController _text = TextEditingController(
    text: widget.file.stem ?? widget.file.name,
  );
  final FocusNode _focus = FocusNode();
  bool _editing = false;

  @override
  void initState() {
    super.initState();
    _focus.addListener(_focusChanged);
  }

  @override
  void dispose() {
    _focus.removeListener(_focusChanged);
    _focus.dispose();
    _text.dispose();
    super.dispose();
  }

  /// Leaving the field ends the edit when the name is fine; a name that
  /// cannot be sent keeps the field (and its message) open.
  void _focusChanged() {
    if (!_focus.hasFocus && _editing && widget.file.problem == null) {
      setState(() => _editing = false);
    }
  }

  void _startEdit() {
    _text.value = TextEditingValue(
      text: widget.file.stem ?? widget.file.name,
      selection: TextSelection(
        baseOffset: 0,
        extentOffset: (widget.file.stem ?? widget.file.name).length,
      ),
    );
    setState(() => _editing = true);
    _focus.requestFocus();
  }

  /// Done / Enter.
  void _commit() {
    if (widget.file.problem == null) {
      setState(() => _editing = false);
      _focus.unfocus();
    }
  }

  String _message(AppLocalizations l10n, FileNameProblem p) => switch (p) {
    FileNameProblem.empty => l10n.fileNameEmpty,
    FileNameProblem.invalid => l10n.fileNameInvalid,
    FileNameProblem.tooLong => l10n.fileNameTooLong,
  };

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final file = widget.file;
    final problem = file.problem;
    final editing = widget.onRename != null && (_editing || problem != null);
    final Widget name;
    if (editing) {
      name = Row(
        children: [
          Expanded(
            child: Semantics(
              container: true,
              label: l10n.fileNameField(file.name),
              textField: true,
              child: Material(
                type: MaterialType.transparency,
                child: TextField(
                  controller: _text,
                  focusNode: _focus,
                  maxLines: 1,
                  style: SynkText.body,
                  cursorColor: SynkColors.cyan,
                  textInputAction: TextInputAction.done,
                  onChanged: widget.onRename,
                  onSubmitted: (_) => _commit(),
                  decoration: const InputDecoration.collapsed(hintText: ''),
                ),
              ),
            ),
          ),
          if (file.extension.isNotEmpty)
            Semantics(
              container: true,
              label: l10n.fileExtensionFixed(file.extension),
              excludeSemantics: true,
              child: Text(
                file.extension,
                style: SynkText.mono.copyWith(color: SynkColors.textMuted),
              ),
            ),
        ],
      );
    } else if (widget.onRename != null) {
      name = SynkTappable(
        onTap: _startEdit,
        semanticLabel: l10n.renameFile(file.name),
        alignment: AlignmentDirectional.centerStart,
        child: MiddleEllipsisText(file.name, style: SynkText.body),
      );
    } else {
      name = MiddleEllipsisText(file.name, style: SynkText.body);
    }
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        SizedBox(
          height: SynkSizes.tapTarget,
          child: Row(
            children: [
              const SizedBox(width: SynkSpace.s4),
              const SynkIcon(SynkGlyph.file, color: SynkColors.textMuted),
              const SizedBox(width: SynkSpace.s10),
              Expanded(child: name),
              const SizedBox(width: SynkSpace.s8),
              Text(formatBytes(l10n, file.size), style: SynkText.monoSmall),
              SynkTappable(
                onTap: widget.onRemove,
                semanticLabel: l10n.removeFile(file.name),
                child: const SynkIcon(
                  SynkGlyph.close,
                  color: SynkColors.textMuted,
                ),
              ),
            ],
          ),
        ),
        if (editing && problem != null)
          Padding(
            padding: const EdgeInsetsDirectional.only(
              start: SynkSpace.s4 + SynkSizes.icon + SynkSpace.s10,
              bottom: SynkSpace.s4,
            ),
            child: Semantics(
              liveRegion: true,
              child: Text(
                _message(l10n, problem),
                style: SynkText.caption.copyWith(color: SynkColors.rose),
              ),
            ),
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
