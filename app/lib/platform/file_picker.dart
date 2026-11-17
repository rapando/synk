import 'package:desktop_drop/desktop_drop.dart';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../engine/file_names.dart';
import '../state/platform_info.dart';
import 'synk_platform.dart';

/// A file chosen to send: its path for the engine, name and size for the
/// composer tray and the mobile-data question.
@immutable
class PickedFile {
  const PickedFile({
    required this.path,
    required this.name,
    required this.size,
    this.sendAsStem,
  });

  final String path;
  final String name;
  final int size;

  /// The name the receiver sees, without the extension, when the person
  /// renamed the file for this send (null: the file's own name). The file on
  /// disk is never renamed. May be invalid while it is being typed
  /// ([problem]).
  final String? sendAsStem;

  NameParts get _parts => splitFileName(name);

  /// The file's extension with its dot (empty for none); fixed.
  String get extension => _parts.extension;

  /// The name without the extension as the receiver will see it.
  String get stem => sendAsStem ?? _parts.stem;

  /// The name the receiver sees.
  String get sendName =>
      sendAsStem == null ? name : '${sendAsStem!.trim()}$extension';

  /// Why [sendName] cannot be sent, or null.
  FileNameProblem? get problem =>
      sendAsStem == null ? null : checkFileNameStem(sendAsStem!, extension);

  /// The name to hand the engine, or null to keep the file's own.
  String? get sendNameOrNull =>
      sendAsStem == null || sendName == name ? null : sendName;

  /// The same file to be sent as [stem] (null or the original stem: unchanged).
  PickedFile renamed(String? stem) => PickedFile(
    path: path,
    name: name,
    size: size,
    sendAsStem: stem == _parts.stem ? null : stem,
  );

  @override
  bool operator ==(Object other) =>
      other is PickedFile &&
      other.path == path &&
      other.name == name &&
      other.size == size &&
      other.sendAsStem == sendAsStem;

  @override
  int get hashCode => Object.hash(path, name, size, sendAsStem);
}

/// Reads name and size of a picked or dropped file.
Future<PickedFile> pickedFileOf(XFile file) async =>
    PickedFile(path: file.path, name: file.name, size: await file.length());

/// Opens the system file picker for several files. Empty when cancelled.
///
/// - macOS: `file_selector`'s NSOpenPanel (the `files.user-selected`
///   entitlement; access lasts for this run, and `SendSources` keeps a
///   security-scoped bookmark of every file that is sent so the send resumes
///   after a restart).
/// - Android: the system document picker through `synk/platform`; each file
///   is copied into app storage that the OS does not clear (the engine reads
///   paths and re-opens them after a restart; a content URI cannot be
///   re-opened by path). The copy is deleted once the send no longer needs
///   it. See `pending.md` (task 17) for the space cost.
/// - iOS: the document picker through `synk/platform` in open mode
///   (`ios/Runner/SynkFiles.swift`), not `file_selector` (which picks a copy
///   into the app's tmp folder: twice the space for a large video, and gone
///   after a restart). The file is read where it is, through a
///   security-scoped URL whose access lasts for this run; `SendSources`
///   keeps a bookmark of every sent file, resolved before the engine starts,
///   so a send resumes after a kill.
typedef FilePicker = Future<List<PickedFile>> Function();

final filePickerProvider = Provider<FilePicker>((ref) {
  if (defaultTargetPlatform == TargetPlatform.android ||
      ref.watch(isIOSProvider)) {
    final platform = ref.watch(synkPlatformProvider);
    return platform.pickFiles;
  }
  return () async {
    final files = await openFiles();
    return [for (final f in files) await pickedFileOf(f)];
  };
});

/// Files dropped from Finder. On macOS the sandbox grants access through
/// each item's security-scoped bookmark: start it and keep it for this run,
/// since the engine reads the file while it sends. `SendSources` stores a
/// bookmark of every sent file, so a send resumes after a restart.
Future<List<PickedFile>> droppedFiles(List<DropItem> items) async {
  final out = <PickedFile>[];
  for (final item in items) {
    final bookmark = item.extraAppleBookmark;
    if (bookmark != null && bookmark.isNotEmpty) {
      await DesktopDrop.instance.startAccessingSecurityScopedResource(
        bookmark: bookmark,
      );
    }
    try {
      out.add(await pickedFileOf(item));
    } on Object {
      // A folder or an unreadable item: not a file to send.
    }
  }
  return out;
}
