import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:share_plus/share_plus.dart';
import 'package:url_launcher/url_launcher.dart';

import '../state/platform_info.dart';

/// What can be done with a received file: Open and Show in folder on macOS,
/// Share on Android.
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
/// - Android: Share through `share_plus` (its own FileProvider). Open needs a
///   FileProvider for files in Downloads/Synk and is left to task 17, which
///   owns the save locations (see `pending.md`).
class PlatformFileActions implements FileActions {
  const PlatformFileActions({required this.macOS});

  final bool macOS;

  static const _channel = MethodChannel('synk/file_actions');

  @override
  bool get canOpen => macOS;

  @override
  bool get canReveal => macOS;

  @override
  bool get canShare => !macOS;

  @override
  Future<bool> open(String path) => launchUrl(Uri.file(path));

  @override
  Future<void> reveal(String path) =>
      _channel.invokeMethod<void>('reveal', {'path': path});

  @override
  Future<void> share(String path) async {
    await SharePlus.instance.share(ShareParams(files: [XFile(path)]));
  }
}

final fileActionsProvider = Provider<FileActions>(
  (ref) => PlatformFileActions(macOS: ref.watch(isMacOSProvider)),
);
