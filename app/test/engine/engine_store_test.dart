import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/engine_backend.dart';
import 'package:synk/engine/engine_store.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';

/// A backend whose snapshot can be held back, to interleave events with it.
class _SlowSnapshot extends FakeEngine {
  _SlowSnapshot() : super();

  Completer<void>? gate;

  @override
  Future<EngineSnapshot> snapshot() async {
    final s = await super.snapshot();
    final g = gate;
    if (g != null) await g.future;
    return s;
  }
}

/// A backend where things happen right before the snapshot is taken.
class _EventsDuringSnapshot extends FakeEngine {
  void Function()? during;

  @override
  Future<EngineSnapshot> snapshot() {
    during?.call();
    during = null;
    return super.snapshot();
  }
}

Contact _bob() => FakeEngine.contact('bob');

void main() {
  test('events during a slow snapshot are applied after it', () async {
    final engine = _SlowSnapshot();
    engine.setContacts(ContactsState(contacts: [_bob()]));
    engine.gate = Completer<void>();
    final store = EngineStore(engine);
    final started = store.start();
    await pumpEventQueue();
    // While the snapshot (taken at this seq) is on its way, more happens.
    final id = engine.simulateIncoming('bob', {'a.bin': 100});
    engine.gate!.complete();
    await started;
    await pumpEventQueue();
    expect(store.ready, isTrue);
    expect(store.state.contacts.contacts.single.username, 'bob');
    expect(store.state.transfer(id)?.status.phase, TransferPhase.receiving);

    engine.simulateProgress(id, 60);
    await pumpEventQueue();
    expect(store.state.transfer(id)?.doneBytes, 60);
    await store.dispose();
  });

  test('stale events never roll the state back', () async {
    final engine = _EventsDuringSnapshot();
    engine.setIdentity(
      const Identity(kind: IdentityKind.registered, username: 'sam'),
    );
    engine.setContacts(ContactsState(contacts: [_bob()]));
    final id = engine.simulateIncoming('bob', {'a.bin': 100});
    engine.during = () {
      // Both happen before the snapshot is taken; they arrive after it.
      engine.simulateProgress(id, 50);
      engine.simulateProgress(id, 70);
    };
    final store = EngineStore(engine);
    final seen = <int?>[];
    final sub = store.watch().listen(
      (s) => seen.add(s.transfer(id)?.doneBytes),
    );
    await store.start();
    await pumpEventQueue();
    expect(store.state.transfer(id)?.doneBytes, 70);
    expect(seen, isNot(contains(50)), reason: 'the older event was dropped');
    await sub.cancel();
    await store.dispose();
  });

  test('watch starts with the current state and follows changes', () async {
    final engine = FakeEngine.registered('sam', contacts: [_bob()]);
    final store = EngineStore(engine);
    await store.start();
    final seen = <int>[];
    final sub = store.watch().listen((s) => seen.add(s.transfers.length));
    await pumpEventQueue();
    engine.simulateIncoming('bob', {'a': 1});
    engine.simulateIncoming('bob', {'b': 1});
    await pumpEventQueue();
    expect(seen.first, 0);
    expect(seen.last, 2);
    await sub.cancel();
    await store.dispose();
  });

  test('a resync request loads a fresh snapshot', () async {
    final engine = FakeEngine.registered('sam', contacts: [_bob()]);
    final store = EngineStore(engine);
    await store.start();
    engine.calls.clear();
    engine.simulateResync();
    await pumpEventQueue();
    expect(engine.calls, contains('snapshot'));
    await store.dispose();
  });

  test('notices are delivered and identity resets apply', () async {
    final engine = FakeEngine.registered('sam', contacts: [_bob()]);
    final store = EngineStore(engine);
    await store.start();
    final notices = <EngineNotice>[];
    final sub = store.notices.listen(notices.add);
    engine.simulateKeyChange('bob');
    engine.simulatePresence('bob', online: false);
    engine.simulateKeyInvalidated();
    await pumpEventQueue();
    expect(notices[0], isA<KeyChangedNotice>());
    expect(notices[1], isA<ContactOfflineNotice>());
    expect(notices[2], isA<IdentityInvalidatedNotice>());
    expect(store.state.identity.kind, IdentityKind.keyInvalidated);
    await sub.cancel();
    await store.dispose();
  });
}
