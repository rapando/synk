import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'file_picker.dart';

/// Something the operating system handed to the app: an invite link
/// (`synk://i/<token>`, later `https://<domain>/i/<token>`) or files shared
/// to "Send with Synk".
@immutable
sealed class PlatformEntry {
  const PlatformEntry();

  /// Decodes the native side's map; null for anything unknown.
  static PlatformEntry? fromMap(Object? raw) {
    if (raw is! Map) return null;
    switch (raw['type']) {
      case 'invite':
        final link = raw['link'];
        return link is String && link.isNotEmpty ? InviteLinkEntry(link) : null;
      case 'files':
        final files = raw['files'];
        if (files is! List) return null;
        final out = <PickedFile>[for (final f in files) ?pickedFileFromMap(f)];
        return out.isEmpty ? null : SharedFilesEntry(out);
    }
    return null;
  }
}

final class InviteLinkEntry extends PlatformEntry {
  const InviteLinkEntry(this.link);

  /// Carries the bearer token: never log it.
  final String link;

  @override
  bool operator ==(Object other) =>
      other is InviteLinkEntry && other.link == link;

  @override
  int get hashCode => link.hashCode;
}

final class SharedFilesEntry extends PlatformEntry {
  const SharedFilesEntry(this.files);

  /// Already copied into app storage by the native side (Android).
  final List<PickedFile> files;

  @override
  bool operator ==(Object other) =>
      other is SharedFilesEntry && listEquals(other.files, files);

  @override
  int get hashCode => Object.hashAll(files);
}

/// `{path, name, size}` from the native side.
PickedFile? pickedFileFromMap(Object? raw) {
  if (raw is! Map) return null;
  final path = raw['path'];
  final name = raw['name'];
  final size = raw['size'];
  if (path is! String || path.isEmpty) return null;
  return PickedFile(
    path: path,
    name: name is String && name.isNotEmpty ? name : path.split('/').last,
    size: size is int ? size : 0,
  );
}

/// Why a gallery pick brought nothing.
enum MediaProblem {
  /// Not enough free space to copy the picked items into app storage.
  lowSpace,
}

/// What the gallery picker came back with: the staged originals (names and
/// extensions untouched), and why some or all are missing.
@immutable
class MediaPick {
  const MediaPick({this.files = const [], this.problem});

  static const cancelled = MediaPick();

  final List<PickedFile> files;
  final MediaProblem? problem;

  static MediaPick fromMap(Object? raw) {
    if (raw is! Map) return cancelled;
    final files = raw['files'];
    return MediaPick(
      files: [
        if (files is List)
          for (final f in files) ?pickedFileFromMap(f),
      ],
      problem: raw['problem'] == 'lowSpace' ? MediaProblem.lowSpace : null,
    );
  }
}

/// A command from outside the Flutter UI: the notification's or the menu-bar
/// item's "Pause all"; [wake]: the Mac woke from sleep, or an Android push
/// said a held file is waiting (task 18), so reconnect now and look for held
/// files.
enum PlatformCommand { pauseAll, wake }

/// What the platform shows while sends run: the Android foreground-service
/// notification, the macOS menu-bar item. [active] false stops the Android
/// service and ends the macOS App Nap exemption.
@immutable
class BackgroundStatus {
  const BackgroundStatus({
    required this.active,
    this.title = '',
    this.text = '',
    this.progress,
    this.menuTitle = '',
    required this.labels,
  });

  static const idle = BackgroundStatus(
    active: false,
    labels: BackgroundLabels.empty,
  );

  /// A send is moving, or an incoming held download is waiting.
  final bool active;

  /// Notification title and text ("Sending 2 files · 41%").
  final String title;
  final String text;

  /// 0–100, or null for an indeterminate bar.
  final int? progress;

  /// macOS menu-bar title ("2 active · 94 MB/s"); empty shows the icon only.
  final String menuTitle;
  final BackgroundLabels labels;

  Map<String, Object?> toMap() => {
    'active': active,
    'title': title,
    'text': text,
    'progress': progress,
    'menuTitle': menuTitle,
    ...labels.toMap(),
  };

  @override
  bool operator ==(Object other) =>
      other is BackgroundStatus &&
      other.active == active &&
      other.title == title &&
      other.text == text &&
      other.progress == progress &&
      other.menuTitle == menuTitle &&
      other.labels == labels;

  @override
  int get hashCode =>
      Object.hash(active, title, text, progress, menuTitle, labels);

  @override
  String toString() => 'BackgroundStatus($active, $title, $text, $menuTitle)';
}

/// Words the native side shows (the app's localisations live in Dart).
@immutable
class BackgroundLabels {
  const BackgroundLabels({
    required this.channel,
    required this.pauseAll,
    required this.open,
    required this.quit,
  });

  static const empty = BackgroundLabels(
    channel: '',
    pauseAll: '',
    open: '',
    quit: '',
  );

  /// Android notification channel name ("Transfers").
  final String channel;
  final String pauseAll;

  /// macOS menu: "Open Synk".
  final String open;

  /// macOS menu: "Quit".
  final String quit;

  Map<String, Object?> toMap() => {
    'channelName': channel,
    'pauseAllLabel': pauseAll,
    'openLabel': open,
    'quitLabel': quit,
  };

  @override
  bool operator ==(Object other) =>
      other is BackgroundLabels &&
      other.channel == channel &&
      other.pauseAll == pauseAll &&
      other.open == open &&
      other.quit == quit;

  @override
  int get hashCode => Object.hash(channel, pauseAll, open, quit);
}

/// A received file published to the public Downloads collection (Android).
@immutable
class PublishedFile {
  const PublishedFile({required this.uri, required this.displayPath});

  /// `content://media/…` (Android 10+) or `file://…` (Android 7–9).
  final String uri;

  /// "Download/Synk/report.pdf".
  final String displayPath;
}

/// Why a publish did not happen.
enum PublishProblem {
  /// Android 7–9: storage permission refused. Not retried in this run.
  denied,

  /// The copy did not match the verified file, or I/O failed. Retried later.
  failed,
}

class PublishException implements Exception {
  const PublishException(this.problem);
  final PublishProblem problem;

  @override
  String toString() => 'PublishException($problem)';
}

/// A folder the person chose (macOS "Save files to").
@immutable
class ChosenFolder {
  const ChosenFolder({required this.path, required this.bookmark});

  final String path;

  /// Security-scoped bookmark (base64).
  final String bookmark;
}

/// The native side of the app (`synk/platform` channel): Android
/// `MainActivity`/`SynkPlatform.kt`, macOS `MainFlutterWindow.swift`, iOS
/// `SynkFiles.swift` (files only).
/// Every call is safe on every platform: a method the platform lacks answers
/// with a neutral value.
abstract interface class SynkPlatform {
  /// Entries that arrived before Dart listened (cold start from a link or a
  /// share). Call once; later entries come through [entries].
  Future<List<PlatformEntry>> takeEntries();

  Stream<PlatformEntry> get entries;

  Stream<PlatformCommand> get commands;

  /// Android: start, update, or stop the transfer service. macOS: the
  /// menu-bar title and the App Nap exemption.
  Future<void> setBackground(BackgroundStatus status);

  /// Android: the system document picker; the chosen files are copied into
  /// app storage (the engine reads paths). iOS: the document picker in open
  /// mode; the files are read in place (security-scoped, see [bookmark]).
  /// Empty when cancelled.
  Future<List<PickedFile>> pickFiles();

  /// Android and iOS: the system photo picker (no photo-library permission),
  /// several photos and videos. The originals are never re-encoded; each is
  /// staged as a plain file under its own name (iOS: the picker's temporary
  /// file is renamed into place; Android: copied, after a free-space check).
  /// [mediaPreparing] is true while the staging runs; [cancelPick] stops it
  /// (the call then answers [MediaPick.cancelled]).
  Future<MediaPick> pickMedia();

  /// True while [pickMedia] is staging picked items (after the picker closed),
  /// false when that ends.
  Stream<bool> get mediaPreparing;

  /// Stops the staging of [pickMedia] and removes what was staged so far.
  Future<void> cancelPick();

  /// Android: copies the verified file at [path] to `Download/Synk`, checks
  /// the copy, and deletes [path]. iOS: moves it (hard link, same volume)
  /// from the hidden save folder into Documents. Throws [PublishException].
  Future<PublishedFile> publishDownload(String path, String name);

  /// Android: opens a received file (its published [uri], else [path]
  /// through the FileProvider). iOS: Quick Look. False when nothing opened.
  Future<bool> openFile({required String path, String? uri});

  /// Android and iOS: the share sheet for a received file.
  Future<void> shareFile({required String path, String? uri});

  /// Android: deletes the copies of picked or shared files in [release] at
  /// once, and any other copy older than a day that is not in [keep]. iOS:
  /// stops the security-scoped access to the files in [release] and deletes
  /// staged gallery files the same way (released, or older than a day and not
  /// in [keep]); called at every launch, which clears stale staging.
  Future<void> pruneCopies(Set<String> keep, {Set<String> release});

  /// macOS: the real `~/Downloads` (not the sandbox container's link).
  Future<String?> downloadsDir();

  /// macOS and iOS: a security-scoped bookmark (base64) for a file this run
  /// may read.
  Future<String?> bookmark(String path);

  /// macOS and iOS: resolves [bookmark] and starts accessing it for this run.
  /// Returns the file's current path, or null when it is gone.
  Future<String?> resolveBookmark(String bookmark);

  /// macOS: a folder picker. Null when cancelled.
  Future<ChosenFolder?> chooseFolder();

  /// iOS: bytes the volume holding [path] can make available for important
  /// data (`volumeAvailableCapacityForImportantUsage`, which counts space iOS
  /// can purge). Android: `StatFs` free bytes of the volume holding [path]
  /// (null path: app storage). Null on macOS or when unknown.
  Future<int?> freeSpace(String? path);

  /// Android: the FCM token for held-file wake-ups (task 18); null when push
  /// is not set up in this build (no `google-services.json`) or unavailable.
  /// A secret: never logged.
  Future<String?> pushToken();

  /// Android: a new FCM token after the platform rotated it.
  Stream<String> get pushTokens;
}

/// [SynkPlatform] over the `synk/platform` method channel.
class ChannelSynkPlatform implements SynkPlatform {
  ChannelSynkPlatform({MethodChannel? channel})
    : _channel = channel ?? const MethodChannel('synk/platform') {
    _channel.setMethodCallHandler(_onCall);
  }

  final MethodChannel _channel;
  final _entries = StreamController<PlatformEntry>.broadcast();
  final _commands = StreamController<PlatformCommand>.broadcast();
  final _pushTokens = StreamController<String>.broadcast();
  final _preparing = StreamController<bool>.broadcast();

  Future<Object?> _onCall(MethodCall call) async {
    switch (call.method) {
      case 'entry':
        final entry = PlatformEntry.fromMap(call.arguments);
        if (entry != null) _entries.add(entry);
      case 'command':
        switch (call.arguments) {
          case 'pauseAll':
            _commands.add(PlatformCommand.pauseAll);
          case 'wake':
            _commands.add(PlatformCommand.wake);
        }
      case 'preparing':
        _preparing.add(call.arguments == true);
      case 'pushToken':
        final token = call.arguments;
        if (token is String && token.isNotEmpty) _pushTokens.add(token);
    }
    return null;
  }

  Future<T?> _call<T>(String method, [Object? args]) async {
    try {
      return await _channel.invokeMethod<T>(method, args);
    } on MissingPluginException {
      return null;
    } on PlatformException catch (e) {
      debugPrint('Synk: $method failed (${e.code})');
      return null;
    }
  }

  @override
  Future<List<PlatformEntry>> takeEntries() async {
    final raw = await _call<List<Object?>>('takeEntries');
    return [for (final r in raw ?? const []) ?PlatformEntry.fromMap(r)];
  }

  @override
  Stream<PlatformEntry> get entries => _entries.stream;

  @override
  Stream<PlatformCommand> get commands => _commands.stream;

  @override
  Future<void> setBackground(BackgroundStatus status) =>
      _call<void>('setBackground', status.toMap());

  @override
  Future<List<PickedFile>> pickFiles() async {
    final raw = await _call<List<Object?>>('pickFiles');
    return [for (final r in raw ?? const []) ?pickedFileFromMap(r)];
  }

  @override
  Future<MediaPick> pickMedia() async =>
      MediaPick.fromMap(await _call<Map<Object?, Object?>>('pickMedia'));

  @override
  Stream<bool> get mediaPreparing => _preparing.stream;

  @override
  Future<void> cancelPick() => _call<void>('cancelPick');

  @override
  Future<PublishedFile> publishDownload(String path, String name) async {
    try {
      final raw = await _channel.invokeMapMethod<String, Object?>(
        'publishDownload',
        {'path': path, 'name': name},
      );
      final uri = raw?['uri'];
      final display = raw?['displayPath'];
      if (uri is! String || uri.isEmpty) {
        throw const PublishException(PublishProblem.failed);
      }
      return PublishedFile(
        uri: uri,
        displayPath: display is String ? display : 'Download/Synk/$name',
      );
    } on PlatformException catch (e) {
      throw PublishException(
        e.code == 'denied' ? PublishProblem.denied : PublishProblem.failed,
      );
    } on MissingPluginException {
      throw const PublishException(PublishProblem.failed);
    }
  }

  @override
  Future<bool> openFile({required String path, String? uri}) async =>
      await _call<bool>('openFile', {'path': path, 'uri': uri}) ?? false;

  @override
  Future<void> shareFile({required String path, String? uri}) =>
      _call<void>('shareFile', {'path': path, 'uri': uri});

  @override
  Future<void> pruneCopies(
    Set<String> keep, {
    Set<String> release = const {},
  }) => _call<void>('pruneCopies', {
    'keep': keep.toList(),
    'release': release.toList(),
  });

  @override
  Future<String?> downloadsDir() => _call<String>('downloadsDir');

  @override
  Future<String?> bookmark(String path) =>
      _call<String>('bookmark', {'path': path});

  @override
  Future<String?> resolveBookmark(String bookmark) =>
      _call<String>('resolveBookmark', {'bookmark': bookmark});

  @override
  Future<ChosenFolder?> chooseFolder() async {
    final raw = await _call<Map<Object?, Object?>>('chooseFolder');
    final path = raw?['path'];
    final bookmark = raw?['bookmark'];
    if (path is! String || bookmark is! String) return null;
    return ChosenFolder(path: path, bookmark: bookmark);
  }

  @override
  Future<int?> freeSpace(String? path) =>
      _call<int>('freeSpace', {'path': path});

  @override
  Future<String?> pushToken() async {
    final token = await _call<String>('pushToken');
    return token == null || token.isEmpty ? null : token;
  }

  @override
  Stream<String> get pushTokens => _pushTokens.stream;
}

/// The app's one platform handle. Tests override it with a fake.
final synkPlatformProvider = Provider<SynkPlatform>(
  (ref) => ChannelSynkPlatform(),
);
