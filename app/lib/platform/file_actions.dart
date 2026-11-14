import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:url_launcher/url_launcher.dart';

import '../state/platform_info.dart';
import 'saved_files.dart';
import 'synk_platform.dart';

/// What can be done with a received file: Open and Show in folder on macOS,
/// Open and Share on Android.
abstract interface class FileActions {
  bool get canOpen;
  bool get canReveal;
  bool get canShare;

  /// Opens the file in its default app. False when nothing opened it.
  Future<bool> open(String path);

  /// Selects the file in a Finder window.
  Future<void> reveal(String path);

  /// Hands the file to the system share sheet.
  Future<void> share(String path);
}

/// The platform implementation.
///
/// - macOS: Open through `url_launcher` (NSWorkspace with a file URL); Show in
///   folder through `NSWorkspace.activateFileViewerSelecting` on the Runner's
///   `synk/file_actions` channel (`macos/Runner/MainFlutterWindow.swift`).
/// - Android: Open and Share through the `synk/platform` channel: the file's
///   MediaStore entry once it is published to `Download/Synk`
///   ([publishedFileProvider]), else the app's FileProvider.
class PlatformFileActions implements FileActions {
  const PlatformFileActions({
    required this.macOS,
    required this.platform,
    required this.publishedUri,
  });

  final bool macOS;
  final SynkPlatform platform;

  /// The published content URI of a saved path (Android), if any.
  final String? Function(String path) publishedUri;

  static const _channel = MethodChannel('synk/file_actions');

  @override
  bool get canOpen => true;

  @override
  bool get canReveal => macOS;

  @override
  bool get canShare => !macOS;

  @override
  Future<bool> open(String path) => macOS
      ? launchUrl(Uri.file(path))
      : platform.openFile(path: path, uri: publishedUri(path));

  @override
  Future<void> reveal(String path) =>
      _channel.invokeMethod<void>('reveal', {'path': path});

  @override
  Future<void> share(String path) =>
      platform.shareFile(path: path, uri: publishedUri(path));
}

final fileActionsProvider = Provider<FileActions>(
  (ref) => PlatformFileActions(
    macOS: ref.watch(isMacOSProvider),
    platform: ref.watch(synkPlatformProvider),
    publishedUri: (path) => ref.read(publishedFileProvider(path))?.uri,
  ),
);
