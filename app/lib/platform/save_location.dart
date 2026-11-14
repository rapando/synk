import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'synk_platform.dart';

/// Where received files go (SPEC §7 "Saved to Downloads/Synk by default").
///
/// - Android: fixed. The engine saves into the app's own external storage and
///   the verified file is published to the public `Download/Synk`
///   (`saved_files.dart`); You shows `Download/Synk`, not editable.
/// - macOS: `~/Downloads/Synk` (entitlement `files.downloads.read-write`), or
///   a folder the person chose on You, kept as a security-scoped bookmark and
///   resolved before the engine starts. The engine reads its save folder at
///   start, so a new choice applies from the next start.
const _key = 'synk.save_folder';

/// Shown on You on Android.
const androidSaveLocation = 'Download/Synk';

/// The folder chosen on macOS, if any.
Future<ChosenFolder?> storedSaveFolder() async {
  final prefs = await SharedPreferences.getInstance();
  final raw = prefs.getString(_key);
  if (raw == null) return null;
  try {
    final json = jsonDecode(raw);
    if (json is Map && json['p'] is String && json['b'] is String) {
      return ChosenFolder(
        path: json['p'] as String,
        bookmark: json['b'] as String,
      );
    }
  } on FormatException {
    // Fall back to the default folder.
  }
  return null;
}

/// macOS: the save folder for this start. The chosen folder when its
/// bookmark still resolves (access starts here and lasts for the run), else
/// `<real ~/Downloads>/Synk`; null when the platform has neither (the caller
/// falls back to `path_provider`).
Future<String?> resolveMacSaveDir(SynkPlatform platform) async {
  final chosen = await storedSaveFolder();
  if (chosen != null) {
    final path = await platform.resolveBookmark(chosen.bookmark);
    if (path != null && path.isNotEmpty) return path;
  }
  final downloads = await platform.downloadsDir();
  if (downloads == null || downloads.isEmpty) return null;
  return '$downloads/Synk';
}

/// The folder chosen on You in this run (applies from the next start).
class ChosenSaveFolder extends Notifier<String?> {
  @override
  String? build() => null;

  /// Opens the folder picker; keeps the choice. False when cancelled.
  Future<bool> choose() async {
    final folder = await ref.read(synkPlatformProvider).chooseFolder();
    if (folder == null) return false;
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(
      _key,
      jsonEncode({'p': folder.path, 'b': folder.bookmark}),
    );
    state = folder.path;
    return true;
  }
}

final chosenSaveFolderProvider = NotifierProvider<ChosenSaveFolder, String?>(
  ChosenSaveFolder.new,
);
