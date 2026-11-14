import '../components/file_item.dart';
import 'models.dart';

/// Engine models → the shared UI component models (`FileItem`, `FileState`).
///
/// The component set (task 13) has no Cancelled state yet although SPEC §7
/// lists it (muted; the sender's bubble offers Send again). A cancelled file
/// therefore maps to `null` here; the screens (tasks 15/16) decide how to show
/// it once the component exists.
extension TransferFileStateUi on TransferFile {
  /// The bubble state of this file, or null for [TransferPhase.cancelled].
  FileState? get fileState => fileStateOf(phase, heldHoursLeft: heldHoursLeft);
}

/// The component state for an engine phase (null for cancelled; see above).
FileState? fileStateOf(TransferPhase phase, {int? heldHoursLeft}) =>
    switch (phase) {
      TransferPhase.sending => FileState.sending,
      TransferPhase.receiving => FileState.receiving,
      TransferPhase.paused => FileState.paused,
      TransferPhase.held => FileState.held(heldHoursLeft ?? 0),
      TransferPhase.delivered => FileState.delivered,
      TransferPhase.saved => FileState.saved,
      TransferPhase.expired => FileState.expired,
      TransferPhase.failed => FileState.failed,
      TransferPhase.cancelled => null,
    };

FileDirection fileDirectionOf(TransferDirection d) => switch (d) {
  TransferDirection.outgoing => FileDirection.outgoing,
  TransferDirection.incoming => FileDirection.incoming,
};

extension TransferUi on Transfer {
  /// One bubble per file, in send order. The note goes with the first file.
  /// [timeLeft] (from Transfer details) is shown on moving files. Files whose
  /// state has no component yet (cancelled) are left out.
  List<FileItem> toFileItems({Duration? timeLeft}) {
    final items = <FileItem>[];
    for (final f in files) {
      final state = f.fileState;
      if (state == null) continue;
      final moving =
          f.phase == TransferPhase.sending ||
          f.phase == TransferPhase.receiving;
      items.add(
        FileItem(
          name: f.name,
          direction: fileDirectionOf(direction),
          state: state,
          totalBytes: f.size,
          doneBytes: f.doneBytes,
          timeLeft: moving ? timeLeft : null,
          note: f.index == 0 ? note : null,
        ),
      );
    }
    return items;
  }
}
