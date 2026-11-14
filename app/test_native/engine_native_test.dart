// Host-side integration test of the real Rust engine through the generated
// bindings: two engine instances in this test process (two data directories),
// INSECURE software keys, and a real local synk-server.
//
// Run with `just test-app-engine` (starts PostgreSQL in Docker and the server,
// builds `libsynk_ffi` for the host, passes their locations as
// --dart-define). Without them every test is skipped.
//
// Why host-side and not `integration_test/`: flutter_rust_bridge 2.13 loads
// the library with `ExternalLibrary.open` in a plain `flutter test` VM, which
// needs no app build, no macOS sandbox entitlement for outgoing connections,
// and can simulate an isolate restart with `RustLib.dispose()` + `init()`.
import 'dart:async';
import 'dart:io';
import 'dart:math';

import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/engine_backend.dart';
import 'package:synk/engine/engine_store.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/engine/native_engine.dart';
import 'package:synk/engine/repositories.dart';
import 'package:synk/src/rust/frb_generated.dart';

const _lib = String.fromEnvironment('SYNK_FFI_LIB');
const _server = String.fromEnvironment('SYNK_TEST_SERVER');
const _relay = String.fromEnvironment('SYNK_TEST_RELAY');
final _skip = _lib.isEmpty || _server.isEmpty
    ? 'set by `just test-app-engine` (needs Docker)'
    : null;

const _timeout = Duration(seconds: 90);

/// One device: engine, store, repositories.
class _Device {
  _Device(this.name, this.dir, this.config);

  final String name;
  final Directory dir;
  final EngineConfig config;
  late NativeEngine engine;
  late EngineStore store;
  late IdentityRepository identity;
  late ContactsRepository contacts;
  late TransfersRepository transfers;
  late EngineLifecycle lifecycle;

  Future<void> start() async {
    engine = await NativeEngine.startWithSoftwareKeys(config);
    store = EngineStore(engine);
    identity = IdentityRepository(engine, store);
    contacts = ContactsRepository(engine, store);
    transfers = TransfersRepository(engine, store);
    lifecycle = EngineLifecycle(engine, store);
    await lifecycle.attach();
  }

  String get saveDir => config.saveDir;

  /// Waits until [test] holds for the state.
  Future<EngineState> until(
    bool Function(EngineState s) test, {
    String? what,
  }) => store
      .watch()
      .firstWhere(test)
      .timeout(
        _timeout,
        onTimeout: () => throw TimeoutException(
          '$name: ${what ?? 'condition'} not reached; '
          'last state ${store.state.transfers}',
        ),
      );

  Future<Transfer> transferUntil(
    String id,
    bool Function(Transfer t) test,
  ) async {
    final s = await until((s) {
      final t = s.transfer(id);
      return t != null && test(t);
    }, what: 'transfer $id');
    return s.transfer(id)!;
  }
}

String _username(String prefix) =>
    '$prefix${Random.secure().nextInt(1 << 31).toRadixString(36)}';

Future<File> _file(Directory dir, String name, int size) async {
  final f = File('${dir.path}/$name');
  final rnd = Random(size);
  final bytes = Uint8List(size);
  for (var i = 0; i < size; i++) {
    bytes[i] = rnd.nextInt(256);
  }
  await f.writeAsBytes(bytes, flush: true);
  return f;
}

Future<void> _sameBytes(String a, String b) async {
  final x = await File(a).readAsBytes();
  final y = await File(b).readAsBytes();
  expect(y.length, x.length, reason: 'size of $b');
  var same = true;
  for (var i = 0; i < x.length; i++) {
    if (x[i] != y[i]) {
      same = false;
      break;
    }
  }
  expect(same, isTrue, reason: '$b is byte-identical to $a');
}

_Device _device(String name, Directory root, {int? promptBytes}) {
  final dir = Directory('${root.path}/$name')..createSync(recursive: true);
  return _Device(
    name,
    dir,
    EngineConfig(
      serverUrl: _server,
      relayUrl: _relay.isEmpty ? null : _relay,
      dataDir: '${dir.path}/data',
      saveDir: '${dir.path}/save',
      appVersion: 'test',
      meteredPromptBytes: promptBytes,
    ),
  );
}

void main() {
  late Directory root;
  late _Device a;
  late _Device b;
  late String aliceName;
  late String bobName;

  setUpAll(() async {
    if (_skip != null) return;
    await RustLib.init(externalLibrary: ExternalLibrary.open(_lib));
    root = Directory.systemTemp.createTempSync('synk-native-test-');
    a = _device('a', root);
    // B asks before taking sends over 1 MB on a metered network.
    b = _device('b', root, promptBytes: 1000000);
    await a.start();
    await b.start();
  });

  tearDownAll(() async {
    if (_skip != null) return;
    for (final d in [a, b]) {
      try {
        await d.lifecycle.shutdown();
      } catch (_) {}
      await d.store.dispose();
    }
    try {
      root.deleteSync(recursive: true);
    } catch (_) {}
  });

  test('register both devices', () async {
    expect(a.identity.current.kind, IdentityKind.unregistered);
    expect(a.engine.insecureSoftwareKeys, isTrue);
    expect(a.identity.validate('@Bad Name').valid, isFalse);
    aliceName = _username('alice');
    bobName = _username('bob');
    final ia = await a.identity.register(aliceName);
    final ib = await b.identity.register(bobName);
    expect(ia.username, aliceName);
    expect(ib.username, bobName);
    await a.until((s) => s.link.engineRunning, what: 'engine running');
    await b.until((s) => s.link.engineRunning, what: 'engine running');
    // A second registration of the same name is refused by the server.
    await expectLater(
      a.identity.register(bobName),
      throwsA(isA<EngineError>()),
    );
  }, skip: _skip);

  test('connect by invite link', () async {
    final invite = await a.contacts.createInvite();
    expect(invite.appLink, startsWith('synk://i/'));
    final preview = await b.contacts.previewInvite(invite.appLink);
    expect(preview.username, aliceName);
    expect(preview.alreadyConnected, isFalse);
    final contact = await b.contacts.acceptInvite(invite.appLink);
    expect(contact.username, aliceName);
    await a.until(
      (s) => s.contacts.byUsername(bobName)?.canSend ?? false,
      what: 'bob connected',
    );
    await b.until(
      (s) => s.contacts.byUsername(aliceName)?.online ?? false,
      what: 'alice online',
    );
    // The invite is used up.
    await expectLater(
      b.contacts.acceptInvite(invite.appLink),
      throwsA(isA<EngineError>()),
    );
    // My-device flag round trip.
    await a.contacts.setMyDevice(bobName, mine: true);
    await a.until(
      (s) => s.contacts.byUsername(bobName)?.isMine ?? false,
      what: 'bob marked mine',
    );
    await a.contacts.setMyDevice(bobName, mine: false);
  }, skip: _skip);

  test('send a file A → B: Delivered and Saved, byte-identical', () async {
    final src = await _file(a.dir, 'hello.bin', 300 * 1024 + 7);
    final id = await a.transfers.send(bobName, [src.path], note: 'hi bob');
    final sent = await a.transferUntil(
      id,
      (t) => t.status.phase == TransferPhase.delivered,
    );
    expect(sent.files.single.phase, TransferPhase.delivered);
    expect(sent.doneBytes, sent.totalBytes);
    final got = await b.transferUntil(
      id,
      (t) => t.status.phase == TransferPhase.saved,
    );
    expect(got.note, 'hi bob');
    expect(got.peer, aliceName);
    expect(got.direction, TransferDirection.incoming);
    final saved = got.files.single.savedPath!;
    expect(saved, startsWith(b.saveDir));
    await _sameBytes(src.path, saved);
    final details = await b.transfers.details(id);
    expect(details.verifiedBytes, src.lengthSync());
    expect(details.verifiedParts, details.totalParts);
  }, skip: _skip);

  test('pause and resume, then cancel', () async {
    final big = await _file(a.dir, 'big.bin', 48 * 1024 * 1024);
    final id = await a.transfers.send(bobName, [big.path]);
    await a.transfers.pause(id);
    await a.transferUntil(
      id,
      (t) =>
          t.status.phase == TransferPhase.paused &&
          t.status.pause == PauseKind.user,
    );
    await a.transfers.resume(id);
    await a.transferUntil(id, (t) => t.status.phase == TransferPhase.delivered);
    final got = await b.transferUntil(
      id,
      (t) => t.status.phase == TransferPhase.saved,
    );
    await _sameBytes(big.path, got.files.single.savedPath!);

    final other = await _file(a.dir, 'other.bin', 40 * 1024 * 1024);
    final cid = await a.transfers.send(bobName, [other.path]);
    await a.transfers.cancel(cid);
    final cancelled = await a.transferUntil(
      cid,
      (t) => t.status.phase == TransferPhase.cancelled,
    );
    expect(cancelled.canSendAgain, isTrue);
    expect(cancelled.status.byPeer, isFalse);
    // If B saw it at all, it ends cancelled by the peer, with no partial file.
    final onB = b.store.state.transfer(cid);
    if (onB != null) {
      final t = await b.transferUntil(
        cid,
        (t) => t.status.phase == TransferPhase.cancelled,
      );
      expect(t.status.byPeer, isTrue);
    }
    // History: finished sends can be deleted, and they stay deleted.
    expect(await a.transfers.deleteHistory([cid]), 1);
    await a.until((s) => s.transfer(cid) == null, what: 'deleted');
  }, skip: _skip);

  test('mobile data: a large incoming send waits for an answer', () async {
    await b.lifecycle.setMetered(true);
    final src = await _file(a.dir, 'film.bin', 2 * 1000 * 1000);
    final id = await a.transfers.send(bobName, [src.path]);
    final waiting = await b.transferUntil(id, (t) => t.status.needsDecision);
    expect(waiting.status.pause, PauseKind.waitingForWifi);
    await b.transfers.accept(id);
    final got = await b.transferUntil(
      id,
      (t) => t.status.phase == TransferPhase.saved,
    );
    await _sameBytes(src.path, got.files.single.savedPath!);
    await b.lifecycle.setMetered(false);
  }, skip: _skip);

  test('re-attach after an isolate restart', () async {
    final before = a.store.state;
    await a.store.dispose();
    await b.store.dispose();
    // Simulated hot restart: the bridge goes away and comes back; the engines
    // keep running in Rust.
    RustLib.dispose();
    await RustLib.init(externalLibrary: ExternalLibrary.open(_lib));
    await a.start();
    await b.start();
    expect(a.engine.reattached, isTrue);
    expect(a.identity.current.username, aliceName);
    expect(a.store.state.transfers.length, before.transfers.length);
    expect(a.store.state.contacts.byUsername(bobName), isNotNull);
    // The event stream works again after re-attach.
    final src = await _file(a.dir, 'after.bin', 64 * 1024);
    final id = await a.transfers.send(bobName, [src.path]);
    await a.transferUntil(id, (t) => t.status.phase == TransferPhase.delivered);
    final got = await b.transferUntil(
      id,
      (t) => t.status.phase == TransferPhase.saved,
    );
    await _sameBytes(src.path, got.files.single.savedPath!);
  }, skip: _skip);
}
