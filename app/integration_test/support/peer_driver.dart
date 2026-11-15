import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// Client of `scripts/e2e/peer_driver.py`, the host-side helper that runs
/// `synk-cli` as the second device and takes screenshots (the test runs inside
/// the app and cannot start host processes itself).
class PeerDriver {
  PeerDriver(String base) : _base = Uri.parse(base);

  final Uri _base;

  Future<Map<String, Object?>> call(
    String path, [
    Map<String, Object?> body = const {},
    Duration timeout = const Duration(minutes: 3),
  ]) async {
    final client = HttpClient()..connectionTimeout = const Duration(seconds: 5);
    try {
      final req = await client.postUrl(_base.resolve(path));
      final bytes = utf8.encode(jsonEncode(body));
      req.headers.contentType = ContentType.json;
      // Not chunked: the driver reads Content-Length.
      req.contentLength = bytes.length;
      req.add(bytes);
      final res = await req.close().timeout(timeout);
      final text = await res.transform(utf8.decoder).join();
      final json = jsonDecode(text) as Map<String, Object?>;
      if (json['ok'] != true) {
        throw TestFailure('peer driver $path: ${json['error']}');
      }
      return json;
    } finally {
      client.close(force: true);
    }
  }

  Future<void> log(String msg) async {
    try {
      await call('/log', {'msg': msg});
    } on Object {
      // Logging must never fail a step.
    }
  }

  Future<void> register(String peer, String username) =>
      call('/peer/register', {'peer': peer, 'username': username});

  Future<String> createInvite(String peer) async =>
      (await call('/peer/invite/create', {'peer': peer}))['link']! as String;

  Future<void> acceptInvite(String peer, String link) =>
      call('/peer/invite/accept', {'peer': peer, 'link': link});

  Future<String> contacts(String peer) async =>
      (await call('/peer/contacts', {'peer': peer}))['output']! as String;

  Future<void> startRecv(String peer, {bool relayOnly = false}) =>
      call('/peer/recv/start', {'peer': peer, 'relay_only': relayOnly});

  Future<void> stopRecv(String peer, {bool kill = false}) =>
      call('/peer/recv/stop', {'peer': peer, 'kill': kill});

  /// SIGKILLs the peer's `recv` once it holds [bytes] of partial files.
  Future<Map<String, Object?>> killRecvAt(String peer, int bytes) => call(
    '/peer/recv/kill_at',
    {'peer': peer, 'bytes': bytes, 'timeout': 120},
  );

  /// What the peer's latest `recv` run logged about routes and bytes.
  Future<String> recvSummary(String peer) async {
    final r = await call('/peer/recv/summary', {'peer': peer});
    return (r['lines']! as List).join(' | ');
  }

  /// A random file on the host; returns its path and SHA-256.
  Future<({String path, String sha256})> makeFile(
    String peer,
    String name,
    int size,
  ) async {
    final r = await call('/peer/make_file', {
      'peer': peer,
      'name': name,
      'size': size,
    });
    return (path: r['path']! as String, sha256: r['sha256']! as String);
  }

  /// `synk-cli send @to PATHS` in the background; with [wait] it stays until
  /// the files are delivered (`--wait`). Stop the peer's `recv` first: two
  /// processes on one state directory are two engines with one identity.
  Future<void> send(
    String peer,
    String to,
    List<String> paths, {
    bool wait = false,
  }) => call('/peer/send', {
    'peer': peer,
    'to': to,
    'paths': paths,
    'wait': wait,
  });

  Future<Map<String, Object?>> waitSend(String peer) =>
      call('/peer/send/wait', {'peer': peer, 'timeout': 120});

  /// The SHA-256 of `out/<name>` once the peer saved it, or null.
  Future<String?> received(String peer, String name, {int timeout = 60}) async {
    final r = await call('/peer/received', {
      'peer': peer,
      'name': name,
      'timeout': timeout,
    });
    return r['exists'] == true ? r['sha256']! as String : null;
  }

  /// A file the app saved, looked up on the host where the person finds it
  /// (macOS `~/Downloads/Synk`, Android the public `Download/Synk`): its
  /// SHA-256 and the directory it was in, or null.
  Future<({String sha256, String dir})?> appFile(
    String platform,
    String name,
  ) async {
    final r = await call('/app/file', {
      'platform': platform,
      'name': name,
      'timeout': 30,
    });
    if (r['exists'] != true) return null;
    return (sha256: r['sha256']! as String, dir: r['dir']! as String);
  }

  Future<void> screenshot(String platform, String name) async {
    try {
      await call('/shot/host', {'platform': platform, 'name': name});
    } on Object catch (e) {
      await log('screenshot $name failed: $e');
    }
  }
}
