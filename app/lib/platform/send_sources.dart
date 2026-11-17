import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../engine/models.dart';
import '../engine/repositories.dart';
import '../state/platform_info.dart';
import 'synk_platform.dart';

/// One source file of a send as the app keeps it beside the engine's own
/// record (`source.cbor` stores only the path, PROTOCOL §6).
@immutable
class SourceRef {
  const SourceRef({required this.path, this.bookmark});

  final String path;

  /// macOS and iOS: security-scoped bookmark (base64), resolved before the
  /// engine starts so a send resumes after a restart (PROTOCOL §11 R4).
  final String? bookmark;

  Map<String, Object?> toJson() => {'p': path, 'b': ?bookmark};

  static SourceRef? fromJson(Object? json) {
    if (json is! Map) return null;
    final p = json['p'];
    final b = json['b'];
    if (p is! String || p.isEmpty) return null;
    return SourceRef(path: p, bookmark: b is String ? b : null);
  }
}

/// The source files of every send that may still read them, keyed by
/// transfer id (or `pending:<ms>` for a send waiting for Wi-Fi), in shared
/// preferences.
///
/// - macOS and iOS: keeps the security-scoped bookmark of each picked or
///   dropped file; [restoreAccess] resolves them all before the engine
///   starts.
/// - Android: tells the native side which copies of picked or shared files
///   are still needed ([prune]); the others are deleted. iOS: the same call
///   stops access to the files of sends that ended (no copies exist).
///
/// An entry is dropped when its send was delivered, ended without "Send
/// again", or left the history.
class SendSources implements SendObserver {
  SendSources({
    required this.platform,
    required this.macOS,
    this.iOS = false,
    DateTime Function()? clock,
  }) : _clock = clock ?? DateTime.now;

  static const _key = 'synk.send_sources';

  /// A send's id is known before its first event arrives: entries this young
  /// are never dropped for being absent.
  static const grace = Duration(minutes: 10);

  final SynkPlatform platform;
  final bool macOS;

  /// iOS: bookmarks as on macOS; [prune] reaches the native side as on
  /// Android.
  final bool iOS;
  final DateTime Function() _clock;

  bool get _bookmarks => macOS || iOS;

  Map<String, ({int at, List<SourceRef> files})>? _entries;

  Future<Map<String, ({int at, List<SourceRef> files})>> _load() async {
    final cached = _entries;
    if (cached != null) return cached;
    final out = <String, ({int at, List<SourceRef> files})>{};
    final prefs = await SharedPreferences.getInstance();
    final raw = prefs.getString(_key);
    if (raw != null) {
      try {
        final decoded = jsonDecode(raw);
        if (decoded is Map) {
          decoded.forEach((k, v) {
            if (k is! String || v is! Map) return;
            final at = v['at'];
            final files = v['f'];
            if (files is! List) return;
            out[k] = (
              at: at is int ? at : 0,
              files: [for (final f in files) ?SourceRef.fromJson(f)],
            );
          });
        }
      } on FormatException {
        // A damaged record: start empty (sends still resume while the app
        // keeps running; only a restart needs the bookmarks).
      }
    }
    return _entries = out;
  }

  Future<void> _save() async {
    final entries = _entries ?? const {};
    final prefs = await SharedPreferences.getInstance();
    if (entries.isEmpty) {
      await prefs.remove(_key);
      return;
    }
    await prefs.setString(
      _key,
      jsonEncode({
        for (final e in entries.entries)
          e.key: {
            'at': e.value.at,
            'f': [for (final f in e.value.files) f.toJson()],
          },
      }),
    );
  }

  /// Records [paths] for [owner] (a transfer id or [pendingKey]). On macOS
  /// and iOS a bookmark is made for each while this run can still read the
  /// file.
  Future<void> record(String owner, List<String> paths) async {
    final entries = await _load();
    final known = <String, String?>{
      for (final e in entries.values)
        for (final f in e.files) f.path: f.bookmark,
    };
    final files = <SourceRef>[];
    for (final p in paths) {
      String? bookmark;
      if (_bookmarks) {
        bookmark = known[p] ?? await platform.bookmark(p);
      }
      files.add(SourceRef(path: p, bookmark: bookmark));
    }
    entries[owner] = (at: _clock().millisecondsSinceEpoch, files: files);
    await _save();
  }

  @override
  Future<void> sent(String id, List<String> paths) async {
    try {
      await record(id, paths);
    } on Object catch (e) {
      debugPrint('Synk: could not record send sources (${e.runtimeType})');
    }
  }

  @override
  Future<void> sentAgain(String oldId, String newId) async {
    try {
      await recordAgain(oldId, newId);
    } on Object catch (e) {
      debugPrint('Synk: could not record send sources (${e.runtimeType})');
    }
  }

  /// "Send again": the new send reads the same files.
  Future<void> recordAgain(String oldId, String newId) async {
    final entries = await _load();
    final old = entries[oldId];
    if (old == null) return;
    entries[newId] = (at: _clock().millisecondsSinceEpoch, files: old.files);
    await _save();
  }

  /// Drops [owner] (a queued send that went out or was dropped).
  Future<void> forget(String owner) async {
    final entries = await _load();
    if (entries.remove(owner) != null) await _save();
  }

  /// The key of a send queued for Wi-Fi.
  static String pendingKey(DateTime queuedAt) =>
      'pending:${queuedAt.millisecondsSinceEpoch}';

  /// macOS and iOS: resolves every bookmark and starts accessing it, so the
  /// engine can re-open the sources at start-up. Returns how many resolved.
  Future<int> restoreAccess() async {
    if (!_bookmarks) return 0;
    var ok = 0;
    final entries = await _load();
    final done = <String>{};
    for (final e in entries.values) {
      for (final f in e.files) {
        final b = f.bookmark;
        if (b == null || !done.add(b)) continue;
        if (await platform.resolveBookmark(b) != null) ok += 1;
      }
    }
    return ok;
  }

  /// Drops entries of sends that no longer need their files, then (Android)
  /// lets the native side delete copies nothing needs (iOS: stop access to
  /// files nothing needs). [transfers] must be
  /// the engine's full list (after the first snapshot); [pending] are the
  /// `pending:` keys still queued.
  Future<void> prune(List<Transfer> transfers, Set<String> pending) async {
    final entries = await _load();
    final byId = {for (final t in transfers) t.id: t};
    final now = _clock().millisecondsSinceEpoch;
    final dropped = <String>[];
    entries.forEach((owner, e) {
      if (owner.startsWith('pending:')) {
        if (!pending.contains(owner) && now - e.at > grace.inMilliseconds) {
          dropped.add(owner);
        }
        return;
      }
      final t = byId[owner];
      if (t == null) {
        if (now - e.at > grace.inMilliseconds) dropped.add(owner);
        return;
      }
      if (t.status.isFinished && !t.canSendAgain) dropped.add(owner);
    });
    final released = <String>{
      for (final owner in dropped)
        for (final f in entries[owner]!.files) f.path,
    };
    for (final owner in dropped) {
      entries.remove(owner);
    }
    if (dropped.isNotEmpty) await _save();
    if (!macOS) {
      final keep = {
        for (final e in entries.values)
          for (final f in e.files) f.path,
      };
      await platform.pruneCopies(keep, release: released.difference(keep));
    }
  }

  /// Every path still recorded (tests).
  @visibleForTesting
  Future<Map<String, List<String>>> snapshot() async => {
    for (final e in (await _load()).entries)
      e.key: [for (final f in e.value.files) f.path],
  };
}

final sendSourcesProvider = Provider<SendSources>(
  (ref) => SendSources(
    platform: ref.watch(synkPlatformProvider),
    macOS: ref.watch(isMacOSProvider),
    iOS: ref.watch(isIOSProvider),
  ),
);
