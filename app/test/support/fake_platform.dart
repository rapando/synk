import 'dart:async';

import 'package:synk/platform/connectivity.dart';
import 'package:synk/platform/file_picker.dart';
import 'package:synk/platform/synk_platform.dart';

/// In-memory [SynkPlatform]: records calls, emits entries and commands on
/// demand.
class FakeSynkPlatform implements SynkPlatform {
  /// What [takeEntries] returns once (a cold start from a link or a share).
  List<PlatformEntry> initial = const [];

  final _entries = StreamController<PlatformEntry>.broadcast();
  final _commands = StreamController<PlatformCommand>.broadcast();

  final List<BackgroundStatus> background = [];
  final List<String> published = [];
  final List<({Set<String> keep, Set<String> release})> prunes = [];
  final Map<String, String> bookmarks = {};
  final List<String> resolved = [];
  ChosenFolder? nextFolder;

  /// Off by default: received files keep their engine path (most tests);
  /// on, [publishDownload] succeeds like Android's MediaStore copy.
  bool publishing = false;

  void emit(PlatformEntry entry) => _entries.add(entry);
  void command(PlatformCommand c) => _commands.add(c);

  @override
  Future<List<PlatformEntry>> takeEntries() async {
    final list = initial;
    initial = const [];
    return list;
  }

  @override
  Stream<PlatformEntry> get entries => _entries.stream;

  @override
  Stream<PlatformCommand> get commands => _commands.stream;

  @override
  Future<void> setBackground(BackgroundStatus status) async =>
      background.add(status);

  @override
  Future<List<PickedFile>> pickFiles() async => const [];

  /// What [pickMedia] answers, and how often it ran / was cancelled.
  MediaPick nextMedia = MediaPick.cancelled;
  int mediaPicks = 0;
  int cancelledPicks = 0;

  /// When set, [pickMedia] stays "preparing" until this completes.
  Completer<void>? mediaGate;
  final _preparing = StreamController<bool>.broadcast();

  @override
  Future<MediaPick> pickMedia() async {
    mediaPicks += 1;
    final gate = mediaGate;
    if (gate != null) {
      _preparing.add(true);
      await gate.future;
      _preparing.add(false);
      if (cancelledPicks > 0) return MediaPick.cancelled;
    }
    return nextMedia;
  }

  @override
  Stream<bool> get mediaPreparing => _preparing.stream;

  @override
  Future<void> cancelPick() async {
    cancelledPicks += 1;
    final gate = mediaGate;
    if (gate != null && !gate.isCompleted) gate.complete();
  }

  @override
  Future<PublishedFile> publishDownload(String path, String name) async {
    if (!publishing) throw const PublishException(PublishProblem.failed);
    published.add(path);
    return PublishedFile(
      uri: 'content://media/external/downloads/${published.length}',
      displayPath: 'Download/Synk/$name',
    );
  }

  @override
  Future<bool> openFile({required String path, String? uri}) async => true;

  @override
  Future<void> shareFile({required String path, String? uri}) async {}

  @override
  Future<void> pruneCopies(
    Set<String> keep, {
    Set<String> release = const {},
  }) async => prunes.add((keep: keep, release: release));

  @override
  Future<String?> downloadsDir() async => '/Users/sam/Downloads';

  @override
  Future<String?> bookmark(String path) async => bookmarks[path] = 'bm:$path';

  @override
  Future<String?> resolveBookmark(String bookmark) async {
    resolved.add(bookmark);
    return bookmark.startsWith('bm:') ? bookmark.substring(3) : null;
  }

  @override
  Future<ChosenFolder?> chooseFolder() async => nextFolder;

  /// What [freeSpace] answers (null: unknown, as on Android and macOS).
  int? free;

  @override
  Future<int?> freeSpace(String? path) async => free;

  /// What [pushToken] answers (null: push not set up, like a build without
  /// `google-services.json`).
  String? token;
  final _pushTokens = StreamController<String>.broadcast();

  void rotateToken(String next) {
    token = next;
    _pushTokens.add(next);
  }

  @override
  Future<String?> pushToken() async => token;

  @override
  Stream<String> get pushTokens => _pushTokens.stream;
}

/// A [NetworkSource] the test drives.
class FakeNetworkSource implements NetworkSource {
  /// Unknown by default: the app then leaves the engine's metered flag
  /// alone (tests that care set a kind).
  FakeNetworkSource([this.kind = NetworkKind.unknown]);

  NetworkKind kind;
  final _changes = StreamController<NetworkKind>.broadcast();

  void change(NetworkKind next) {
    kind = next;
    _changes.add(next);
  }

  @override
  Future<NetworkKind> current() async => kind;

  @override
  Stream<NetworkKind> changes() => _changes.stream;
}
