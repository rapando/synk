import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../platform/file_picker.dart';

/// What the person is about to send to one contact: picked or dropped files
/// and the note. Kept while switching chats; cleared after sending.
@immutable
class Draft {
  const Draft({this.files = const [], this.note = '', this.albumId});

  static const empty = Draft();

  final List<PickedFile> files;
  final String note;

  /// The album chosen with "Add to album" (null: none).
  final String? albumId;

  int get totalBytes => files.fold(0, (sum, f) => sum + f.size);

  /// Some file has a name that cannot be sent: Send stays off.
  bool get hasInvalidName => files.any((f) => f.problem != null);

  @override
  bool operator ==(Object other) =>
      other is Draft &&
      listEquals(other.files, files) &&
      other.note == note &&
      other.albumId == albumId;

  @override
  int get hashCode => Object.hash(Object.hashAll(files), note, albumId);
}

class DraftNotifier extends Notifier<Draft> {
  DraftNotifier(this.username);

  final String username;

  @override
  Draft build() => Draft.empty;

  /// Adds files, skipping paths already in the draft.
  void addFiles(List<PickedFile> files) {
    final known = {for (final f in state.files) f.path};
    final added = [
      for (final f in files)
        if (known.add(f.path)) f,
    ];
    if (added.isEmpty) return;
    state = Draft(
      files: [...state.files, ...added],
      note: state.note,
      albumId: state.albumId,
    );
  }

  void removeAt(int index) {
    final files = [...state.files]..removeAt(index);
    state = files.isEmpty
        ? Draft.empty
        : Draft(files: files, note: state.note, albumId: state.albumId);
  }

  /// Sends the file at [index] under [stem] plus its own extension (null
  /// restores the file's own name). Any text is kept so it can be corrected;
  /// [Draft.hasInvalidName] says whether it can be sent.
  void rename(int index, String? stem) {
    if (index < 0 || index >= state.files.length) return;
    final files = [...state.files];
    files[index] = files[index].renamed(stem);
    state = Draft(files: files, note: state.note, albumId: state.albumId);
  }

  void setNote(String note) =>
      state = Draft(files: state.files, note: note, albumId: state.albumId);

  /// Chooses (or with null clears) the album the files also go to.
  void setAlbum(String? albumId) =>
      state = Draft(files: state.files, note: state.note, albumId: albumId);

  void clear() => state = Draft.empty;
}

/// The draft for one contact (username without `@`).
final draftProvider = NotifierProvider.family<DraftNotifier, Draft, String>(
  DraftNotifier.new,
);
