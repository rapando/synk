import 'dart:convert';

/// Longest file name the engine offers, in UTF-8 bytes
/// (`FILE_NAME_MAX_BYTES`).
const int fileNameMaxBytes = 255;

/// A file name split at its last dot, like the engine does: `Holiday.jpg` is
/// (`Holiday`, `.jpg`); `Makefile` is (`Makefile`, ``); `.bashrc` is
/// (``, `.bashrc`).
typedef NameParts = ({String stem, String extension});

NameParts splitFileName(String name) {
  final dot = name.lastIndexOf('.');
  if (dot < 0) return (stem: name, extension: '');
  return (stem: name.substring(0, dot), extension: name.substring(dot));
}

/// Why a name the person typed cannot be sent. The engine refuses the same
/// names (`checked_offered_name` in `synk-core`).
enum FileNameProblem { empty, invalid, tooLong }

bool _isControl(int rune) => rune < 0x20 || (rune >= 0x7f && rune <= 0x9f);

/// The problem with sending a file as `stem` + [extension], or null. The
/// extension is the file's own and never changes. Spaces around the stem are
/// ignored.
FileNameProblem? checkFileNameStem(String stem, String extension) {
  final s = stem.trim();
  if (s.isEmpty) return FileNameProblem.empty;
  if (s.contains('/') || s.contains(r'\') || s.runes.any(_isControl)) {
    return FileNameProblem.invalid;
  }
  if (extension.isEmpty && (s == '.' || s == '..')) {
    return FileNameProblem.invalid;
  }
  if (utf8.encode('$s$extension').length > fileNameMaxBytes) {
    return FileNameProblem.tooLong;
  }
  return null;
}
