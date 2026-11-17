import 'package:flutter/foundation.dart';

import '../theme/tone.dart';

/// The state of one file as the user sees it. Closed set; `held` carries the
/// hours left before the server deletes it.
@immutable
sealed class FileState {
  const FileState();

  static const FileState sending = FileSending();
  static const FileState receiving = FileReceiving();
  static const FileState paused = FilePaused();
  static const FileState delivered = FileDelivered();
  static const FileState saved = FileSaved();
  static const FileState expired = FileExpired();
  static const FileState failed = FileFailed();
  static const FileState cancelled = FileCancelled();

  /// Incoming, deferred by the engine until Wi-Fi ("Download now" starts it
  /// on mobile data).
  static const FileState waitingForWifi = FileWaitingForWifi();
  const factory FileState.held(int hoursLeft) = FileHeld;

  /// A progress bar shows only while a file is moving or paused.
  bool get showsProgress => switch (this) {
    FileSending() || FileReceiving() || FilePaused() => true,
    _ => false,
  };

  /// Colour of the state word in the status line.
  SynkTone get tone => switch (this) {
    FileSending() || FileReceiving() => SynkTone.motion,
    FileDelivered() => SynkTone.done,
    FileHeld() || FilePaused() || FileWaitingForWifi() => SynkTone.waiting,
    FileFailed() => SynkTone.failed,
    FileSaved() || FileExpired() || FileCancelled() => SynkTone.muted,
  };
}

final class FileSending extends FileState {
  const FileSending();
}

final class FileReceiving extends FileState {
  const FileReceiving();
}

final class FilePaused extends FileState {
  const FilePaused();
}

final class FileHeld extends FileState {
  const FileHeld(this.hoursLeft);

  final int hoursLeft;

  @override
  bool operator ==(Object other) =>
      other is FileHeld && other.hoursLeft == hoursLeft;

  @override
  int get hashCode => hoursLeft.hashCode;
}

final class FileDelivered extends FileState {
  const FileDelivered();
}

final class FileSaved extends FileState {
  const FileSaved();
}

final class FileExpired extends FileState {
  const FileExpired();
}

final class FileFailed extends FileState {
  const FileFailed();
}

final class FileCancelled extends FileState {
  const FileCancelled();
}

final class FileWaitingForWifi extends FileState {
  const FileWaitingForWifi();
}

enum FileDirection { incoming, outgoing }

/// Everything a [FileBubble] renders. Built from engine events by the
/// screen's state layer; the bubble never computes transfer state itself.
@immutable
class FileItem {
  const FileItem({
    required this.name,
    required this.direction,
    required this.state,
    required this.totalBytes,
    this.doneBytes = 0,
    this.timeLeft,
    this.note,
    this.at,
  });

  final String name;
  final FileDirection direction;
  final FileState state;
  final int totalBytes;
  final int doneBytes;

  /// Estimated time left while moving; shown after the state word.
  final Duration? timeLeft;

  /// The optional short note sent with the file.
  final String? note;

  /// When the file was sent (shown small in the bubble).
  final DateTime? at;

  double get progress =>
      totalBytes <= 0 ? 0 : (doneBytes / totalBytes).clamp(0, 1).toDouble();

  @override
  bool operator ==(Object other) =>
      other is FileItem &&
      other.name == name &&
      other.direction == direction &&
      other.state == state &&
      other.totalBytes == totalBytes &&
      other.doneBytes == doneBytes &&
      other.timeLeft == timeLeft &&
      other.note == note &&
      other.at == at;

  @override
  int get hashCode => Object.hash(
    name,
    direction,
    state,
    totalBytes,
    doneBytes,
    timeLeft,
    note,
    at,
  );
}
