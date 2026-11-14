import '../components/file_item.dart';
import 'models.dart';

/// Engine models → the shared UI component models (`FileItem`, `FileState`).
extension TransferFileStateUi on TransferFile {
  /// The bubble state of this file.
  FileState get fileState => fileStateOf(phase, heldHoursLeft: heldHoursLeft);
}

/// The component state for an engine phase.
FileState fileStateOf(TransferPhase phase, {int? heldHoursLeft}) =>
    switch (phase) {
      TransferPhase.sending => FileState.sending,
      TransferPhase.receiving => FileState.receiving,
      TransferPhase.paused => FileState.paused,
      TransferPhase.held => FileState.held(heldHoursLeft ?? 0),
      TransferPhase.delivered => FileState.delivered,
      TransferPhase.saved => FileState.saved,
      TransferPhase.expired => FileState.expired,
      TransferPhase.failed => FileState.failed,
      TransferPhase.cancelled => FileState.cancelled,
    };

FileDirection fileDirectionOf(TransferDirection d) => switch (d) {
  TransferDirection.outgoing => FileDirection.outgoing,
  TransferDirection.incoming => FileDirection.incoming,
};

extension TransferUi on Transfer {
  /// An incoming send the engine holds back until Wi-Fi (or until the person
  /// answers the mobile-data question): "Waiting for Wi-Fi", "Download now".
  bool get waitsForWifi =>
      !isOutgoing &&
      !status.isFinished &&
      (status.needsDecision || status.pause == PauseKind.waitingForWifi);

  /// Moving now (Sending or Receiving).
  bool get isMoving =>
      status.phase == TransferPhase.sending ||
      status.phase == TransferPhase.receiving;

  /// An outgoing send that ended without delivery: "Send again".
  bool get offersSendAgain =>
      isOutgoing &&
      (status.phase == TransferPhase.expired ||
          status.phase == TransferPhase.failed ||
          status.phase == TransferPhase.cancelled);

  /// The bubble for file [index]. The note goes with the last file of the
  /// send; [timeLeft] (from Transfer details) is shown on moving files.
  FileItem fileItem(int index, {Duration? timeLeft}) {
    final f = files[index];
    final state = waitsForWifi && !f.phase.isFinished
        ? FileState.waitingForWifi
        : f.fileState;
    final moving =
        f.phase == TransferPhase.sending || f.phase == TransferPhase.receiving;
    return FileItem(
      name: f.name,
      direction: fileDirectionOf(direction),
      state: state,
      totalBytes: f.size,
      doneBytes: f.doneBytes,
      timeLeft: moving ? timeLeft : null,
      note: index == files.length - 1 ? note : null,
    );
  }

  /// One bubble per file, in send order.
  List<FileItem> toFileItems({Duration? timeLeft}) => [
    for (var i = 0; i < files.length; i++) fileItem(i, timeLeft: timeLeft),
  ];
}
