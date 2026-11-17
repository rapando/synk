import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../engine/models.dart';
import '../engine/providers.dart';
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
/// iOS: the engine saves into the hidden `Application Support/incoming`, so
/// its `.synkpart` files never show in the Files app, and resume works there
/// as everywhere (PROTOCOL §6). Once a file is Saved, the native side moves it
/// into Documents (Files → On My iPhone → Synk) with a hard link and an
/// unlink on the same volume: no copy, the bytes are untouched, and a kill at
/// any point leaves the file under one of its two names; the move repeats at
/// the next start (`ios/Runner/SynkFiles.swift`). The published URI is the
/// `file://` URL in Documents, which Open and Share use.
///
/// On macOS the engine saves straight into `~/Downloads/Synk` (or the chosen
/// folder), so nothing is published.
class PublishedFiles extends AsyncNotifier<Map<String, PublishedFile>> {
  static const _key = 'synk.published';

  /// How often an incoming send held back for space is checked again (iOS).
  static const _roomInterval = Duration(seconds: 30);

  final _inFlight = <String>{};
  final _skip = <String>{};
  bool _denied = false;

  final _roomCheckedAt = <String, DateTime>{};
  bool _roomBusy = false;
  Timer? _roomTimer;

  @override
  Future<Map<String, PublishedFile>> build() async {
    ref.onDispose(() => _roomTimer?.cancel());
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
  /// iOS: also starts incoming sends held back for space once iOS can make
  /// room for them ([_acceptWhenRoom]).
  Future<void> sync(List<Transfer> transfers) async {
    if (ref.read(isIOSProvider)) unawaited(_acceptWhenRoom(transfers));
    // macOS saves straight into a folder the person sees.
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

  /// iOS: incoming sends the engine held back because its free-space check
  /// (statvfs, the same on every platform) found too little room: shown as
  /// Paused (`PauseKind.lowStorage`). That check leaves out space iOS purges
  /// on demand (caches of other apps), so here the send is started when
  /// `volumeAvailableCapacityForImportantUsage` fits what is still missing,
  /// which is what the engine's accept policy had decided. Otherwise it stays
  /// Paused and is checked again every [_roomInterval] while the app runs. A
  /// disk that fills up anyway pauses the send with `storage_full` ("not
  /// enough storage on the receiving device") and the engine continues when
  /// there is room, as on Android.
  Future<void> _acceptWhenRoom(List<Transfer> transfers) async {
    _roomTimer?.cancel();
    _roomTimer = null;
    final waiting = [
      for (final t in transfers)
        if (!t.isOutgoing &&
            t.live &&
            t.status.phase == TransferPhase.paused &&
            t.status.pause == PauseKind.lowStorage)
          t,
    ];
    _roomCheckedAt.removeWhere((id, _) => !waiting.any((t) => t.id == id));
    if (waiting.isEmpty || _roomBusy) return;
    _roomBusy = true;
    try {
      final now = DateTime.now();
      int? free;
      for (final t in waiting) {
        final last = _roomCheckedAt[t.id];
        if (last != null && now.difference(last) < _roomInterval) continue;
        _roomCheckedAt[t.id] = now;
        free ??= await ref
            .read(synkPlatformProvider)
            .freeSpace(ref.read(saveDirProvider));
        if (free == null) return;
        final need = t.totalBytes - t.doneBytes;
        if (free < need) continue;
        try {
          await ref.read(transfersRepositoryProvider).accept(t.id);
          free -= need;
        } on Object catch (e) {
          debugPrint(
            'Synk: starting a send held for space failed '
            '(${e.runtimeType})',
          );
        }
      }
    } finally {
      _roomBusy = false;
    }
    if (!ref.mounted) return;
    _roomTimer = Timer(_roomInterval, () {
      if (ref.mounted) {
        unawaited(_acceptWhenRoom(ref.read(transfersProvider)));
      }
    });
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

/// Where a received file is now: its published place (Android, iOS) or null.
final publishedFileProvider = Provider.family<PublishedFile?, String>(
  (ref, savedPath) =>
      ref.watch(publishedFilesProvider.select((m) => m.value?[savedPath])),
);
