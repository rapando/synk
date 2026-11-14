import 'package:desktop_drop/desktop_drop.dart';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

/// A file chosen to send: its path for the engine, name and size for the
/// composer tray and the mobile-data question.
@immutable
class PickedFile {
  const PickedFile({
    required this.path,
    required this.name,
    required this.size,
  });

  final String path;
  final String name;
  final int size;

  @override
  bool operator ==(Object other) =>
      other is PickedFile &&
      other.path == path &&
      other.name == name &&
      other.size == size;

  @override
  int get hashCode => Object.hash(path, name, size);
}

/// Reads name and size of a picked or dropped file.
Future<PickedFile> pickedFileOf(XFile file) async =>
    PickedFile(path: file.path, name: file.name, size: await file.length());

/// Opens the system file picker for several files. Empty when cancelled.
///
/// `file_selector` (flutter.dev): an NSOpenPanel on macOS (needs the
/// `files.user-selected` entitlement; access lasts for this run), the Storage
/// Access Framework on Android (it copies each file into the app cache; see
/// `pending.md`, task 17).
typedef FilePicker = Future<List<PickedFile>> Function();

final filePickerProvider = Provider<FilePicker>(
  (ref) => () async {
    final files = await openFiles();
    return [for (final f in files) await pickedFileOf(f)];
  },
);

/// Files dropped from Finder. On macOS the sandbox grants access through
/// each item's security-scoped bookmark: start it and keep it for this run,
/// since the engine reads the file while it sends.
///
/// TODO(task 17): persist the bookmarks so a send resumes after a restart.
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
