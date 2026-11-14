import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../platform/file_picker.dart';

/// What the person is about to send to one contact: picked or dropped files
/// and the note. Kept while switching chats; cleared after sending.
@immutable
class Draft {
  const Draft({this.files = const [], this.note = ''});

  static const empty = Draft();

  final List<PickedFile> files;
  final String note;

  int get totalBytes => files.fold(0, (sum, f) => sum + f.size);

  @override
  bool operator ==(Object other) =>
      other is Draft && listEquals(other.files, files) && other.note == note;

  @override
  int get hashCode => Object.hash(Object.hashAll(files), note);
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
    state = Draft(files: [...state.files, ...added], note: state.note);
  }

  void removeAt(int index) {
    final files = [...state.files]..removeAt(index);
    state = Draft(files: files, note: files.isEmpty ? '' : state.note);
  }

  void setNote(String note) => state = Draft(files: state.files, note: note);

  void clear() => state = Draft.empty;
}

/// The draft for one contact (username without `@`).
final draftProvider = NotifierProvider.family<DraftNotifier, Draft, String>(
  DraftNotifier.new,
);
