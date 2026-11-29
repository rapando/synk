import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../engine/models.dart';
import '../engine/providers.dart';
import '../platform/send_sources.dart';

/// Sends over 100 MB on mobile data ask first ("Send now" / "Wait for
/// Wi-Fi"); SPEC §7.
const int mobileDataPromptBytes = 100 * 1000 * 1000;

/// A send the person chose to start once on Wi-Fi ("Wait for Wi-Fi").
@immutable
class PendingSend {
  const PendingSend({
    required this.peer,
    required this.paths,
    required this.names,
    this.sendAs = const [],
    required this.totalBytes,
    this.note,
    this.albumId,
    required this.queuedAt,
  });

  final String peer;
  final List<String> paths;

  /// File names, for the Waiting list on Transfers.
  final List<String> names;

  /// The name the receiver sees for each path (null: the file's own).
  final List<String?> sendAs;
  final int totalBytes;
  final String? note;

  /// The album the files also go to (null: none).
  final String? albumId;
  final DateTime queuedAt;

  Map<String, Object?> toJson() => {
    'peer': peer,
    'paths': paths,
    'names': names,
    'sendAs': sendAs,
    'total': totalBytes,
    'note': note,
    'album': albumId,
    'at': queuedAt.millisecondsSinceEpoch,
  };

  static PendingSend? fromJson(Object? json) {
    if (json is! Map) return null;
    final peer = json['peer'];
    final paths = json['paths'];
    if (peer is! String || paths is! List || paths.isEmpty) return null;
    final names = json['names'];
    final sendAs = json['sendAs'];
    final at = json['at'];
    final total = json['total'];
    final note = json['note'];
    final album = json['album'];
    return PendingSend(
      peer: peer,
      paths: [for (final p in paths) '$p'],
      names: names is List ? [for (final n in names) '$n'] : const [],
      sendAs: sendAs is List
          ? [for (final n in sendAs) n is String ? n : null]
          : const [],
      totalBytes: total is int ? total : 0,
      note: note is String ? note : null,
      albumId: album is String ? album : null,
      queuedAt: DateTime.fromMillisecondsSinceEpoch(at is int ? at : 0),
    );
  }

  @override
  bool operator ==(Object other) =>
      other is PendingSend &&
      other.peer == peer &&
      listEquals(other.paths, paths) &&
      other.note == note &&
      other.queuedAt == queuedAt;

  @override
  int get hashCode => Object.hash(peer, Object.hashAll(paths), note, queuedAt);
}

/// Sends waiting for Wi-Fi, kept in shared preferences. They go to the engine
/// as soon as this device is no longer on a metered network
/// ([meteredProvider]). The app shell keeps this provider alive.
class PendingSendsNotifier extends AsyncNotifier<List<PendingSend>> {
  static const _key = 'synk.pending_sends';

  bool _flushing = false;

  @override
  Future<List<PendingSend>> build() async {
    ref.listen<bool>(meteredProvider, (_, metered) {
      if (!metered) unawaited(flush());
    });
    final prefs = await SharedPreferences.getInstance();
    final raw = prefs.getString(_key);
    var list = const <PendingSend>[];
    if (raw != null) {
      try {
        final decoded = jsonDecode(raw);
        if (decoded is List) {
          list = [for (final j in decoded) ?PendingSend.fromJson(j)];
        }
      } on FormatException {
        list = const [];
      }
    }
    if (list.isNotEmpty && !ref.read(meteredProvider)) {
      // Back on Wi-Fi (or never metered) since the queue was saved.
      scheduleMicrotask(() => unawaited(flush()));
    }
    return list;
  }

  /// "Wait for Wi-Fi".
  Future<void> add(PendingSend send) async {
    final current = await future;
    // Keep access to the files until the send goes out (macOS bookmarks,
    // Android copies).
    await ref
        .read(sendSourcesProvider)
        .record(SendSources.pendingKey(send.queuedAt), send.paths);
    await _save([...current, send]);
  }

  /// Hands every queued send to the engine. A send that fails because the
  /// engine is not reachable stays queued; any other error drops it (the
  /// contact is gone, a file is unreadable, …).
  Future<void> flush() async {
    if (_flushing) return;
    _flushing = true;
    try {
      final queued = await future;
      if (queued.isEmpty || ref.read(meteredProvider)) return;
      final repo = ref.read(transfersRepositoryProvider);
      final keep = <PendingSend>[];
      final sources = ref.read(sendSourcesProvider);
      for (final s in queued) {
        try {
          await repo.send(
            s.peer,
            s.paths,
            names: s.sendAs,
            note: s.note,
            albumId: s.albumId,
          );
        } on EngineError catch (e) {
          if (_retryLater(e.code)) {
            keep.add(s);
            continue;
          }
        }
        await sources.forget(SendSources.pendingKey(s.queuedAt));
      }
      // Keep anything queued while these were being sent.
      final added = [
        for (final s in state.value ?? const <PendingSend>[])
          if (!queued.contains(s)) s,
      ];
      await _save([...keep, ...added]);
    } finally {
      _flushing = false;
    }
  }

  static bool _retryLater(EngineErrorCode code) => switch (code) {
    EngineErrorCode.engineNotRunning ||
    EngineErrorCode.networkUnavailable ||
    EngineErrorCode.shutDown ||
    EngineErrorCode.serverUnreachable => true,
    _ => false,
  };

  Future<void> _save(List<PendingSend> list) async {
    state = AsyncData(List.unmodifiable(list));
    final prefs = await SharedPreferences.getInstance();
    if (list.isEmpty) {
      await prefs.remove(_key);
    } else {
      await prefs.setString(
        _key,
        jsonEncode([for (final s in list) s.toJson()]),
      );
    }
  }
}

final pendingSendsProvider =
    AsyncNotifierProvider<PendingSendsNotifier, List<PendingSend>>(
      PendingSendsNotifier.new,
    );
