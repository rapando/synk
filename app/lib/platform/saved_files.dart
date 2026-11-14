import 'dart:async';
import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../engine/models.dart';
import '../state/platform_info.dart';
import 'synk_platform.dart';

/// Received files published to the public `Download/Synk` (Android), by the
/// path the engine saved them to.
///
/// The engine writes `<name>.synkpart` and the verified file into the app's
/// own external storage (a Rust process cannot create files in the shared
/// Downloads under scoped storage, PROTOCOL §11 R3). Once a file is Saved
/// (verified against its root, renamed, durable), the native side copies it
/// into MediaStore `Download/Synk`, compares the copy with the original, and
/// only then deletes the original. A kill in between leaves the original in
/// place and the publish runs again at the next start; the half-written
/// MediaStore entry is deleted first (`SynkPlatform.kt`).
///
/// On macOS the engine saves straight into `~/Downloads/Synk` (or the chosen
/// folder), so nothing is published.
class PublishedFiles extends AsyncNotifier<Map<String, PublishedFile>> {
  static const _key = 'synk.published';

  final _inFlight = <String>{};
  final _skip = <String>{};
  bool _denied = false;

  @override
  Future<Map<String, PublishedFile>> build() async {
    final prefs = await SharedPreferences.getInstance();
    final raw = prefs.getString(_key);
    final out = <String, PublishedFile>{};
    if (raw != null) {
      try {
        final decoded = jsonDecode(raw);
        if (decoded is Map) {
          decoded.forEach((k, v) {
            if (k is String && v is Map) {
              final uri = v['u'];
              final display = v['d'];
              if (uri is String) {
                out[k] = PublishedFile(
                  uri: uri,
                  displayPath: display is String ? display : '',
                );
              }
            }
          });
        }
      } on FormatException {
        // Start over; Open falls back to the FileProvider path.
      }
    }
    return out;
  }

  /// Publishes every Saved incoming file not yet published, one at a time.
  Future<void> sync(List<Transfer> transfers) async {
    if (ref.read(isMacOSProvider) || _denied) return;
    final known = await future;
    final todo = <({String path, String name})>[];
    for (final t in transfers) {
      if (t.isOutgoing) continue;
      for (final f in t.files) {
        final path = f.savedPath;
        if (f.phase != TransferPhase.saved || path == null) continue;
        if (known.containsKey(path) ||
            _inFlight.contains(path) ||
            _skip.contains(path)) {
          continue;
        }
        todo.add((path: path, name: _baseName(path, f.name)));
      }
    }
    if (todo.isEmpty) return;
    _inFlight.addAll([for (final t in todo) t.path]);
    final platform = ref.read(synkPlatformProvider);
    try {
      for (final item in todo) {
        try {
          final published = await platform.publishDownload(
            item.path,
            item.name,
          );
          await _store(item.path, published);
        } on PublishException catch (e) {
          if (e.problem == PublishProblem.denied) {
            _denied = true;
            break;
          }
          _skip.add(item.path);
        }
      }
    } finally {
      _inFlight.removeAll([for (final t in todo) t.path]);
    }
  }

  Future<void> _store(String path, PublishedFile file) async {
    final next = {...?state.value, path: file};
    state = AsyncData(next);
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(
      _key,
      jsonEncode({
        for (final e in next.entries)
          e.key: {'u': e.value.uri, 'd': e.value.displayPath},
      }),
    );
  }

  static String _baseName(String path, String fallback) {
    final i = path.lastIndexOf('/');
    final base = i < 0 ? path : path.substring(i + 1);
    return base.isEmpty ? fallback : base;
  }
}

final publishedFilesProvider =
    AsyncNotifierProvider<PublishedFiles, Map<String, PublishedFile>>(
      PublishedFiles.new,
    );

/// Where a received file is now: its published place (Android) or null.
final publishedFileProvider = Provider.family<PublishedFile?, String>(
  (ref, savedPath) =>
      ref.watch(publishedFilesProvider.select((m) => m.value?[savedPath])),
);
