import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/engine/providers.dart';

/// A container with [engine] as the backend, its store started.
Future<ProviderContainer> _container(FakeEngine engine) async {
  final c = ProviderContainer(
    overrides: [engineBackendProvider.overrideWithValue(engine)],
  );
  addTearDown(c.dispose);
  await c.read(engineLifecycleProvider).attach();
  // Keep the state stream active, as a mounted widget would.
  c.listen(engineStateProvider, (_, _) {});
  await pumpEventQueue();
  return c;
}

void main() {
  group('IdentityRepository', () {
    test('validates locally and registers', () async {
      final engine = FakeEngine();
      engine.takenUsernames.add('taken');
      final c = await _container(engine);
      final identity = c.read(identityRepositoryProvider);
      expect(identity.validate('@Sam.R').normalized, 'sam.r');
      expect(identity.validate('ab').problem, UsernameProblem.length);
      expect(identity.validate('a b c').problem, UsernameProblem.character);
      await expectLater(
        identity.register('taken'),
        throwsA(
          isA<EngineError>().having(
            (e) => e.code,
            'code',
            EngineErrorCode.usernameTaken,
          ),
        ),
      );
      expect(identity.current.kind, IdentityKind.unregistered);
      await identity.register('Sam');
      await pumpEventQueue();
      expect(
        identity.current,
        const Identity(
          kind: IdentityKind.registered,
          username: 'sam',
          account: AccountStatus.approved,
        ),
      );
      expect(c.read(identityProvider).username, 'sam');
      expect(c.read(linkInfoProvider).connection, LinkConnection.online);
      await identity.reset();
      await pumpEventQueue();
      expect(c.read(identityProvider).kind, IdentityKind.unregistered);
    });
  });

  group('ContactsRepository', () {
    test('adds, marks my devices, invites, removes', () async {
      final engine = FakeEngine.registered('sam');
      engine.mutualAdds.add('bob');
      engine.invitesFromOthers['synk://i/abc'] = 'carol';
      final c = await _container(engine);
      final contacts = c.read(contactsRepositoryProvider);

      final waiting = await contacts.add('dave');
      expect(waiting.connected, isFalse);
      final connected = await contacts.add('@Bob');
      expect(connected.connected, isTrue);
      await pumpEventQueue();
      expect(contacts.current.waiting.single.username, 'dave');
      expect(contacts.current.contacts.single.username, 'bob');

      await contacts.setMyDevice('bob', mine: true);
      await pumpEventQueue();
      expect(c.read(contactsProvider).myDevices.single.username, 'bob');
      expect(c.read(contactsProvider).people, isEmpty);

      final invite = await contacts.createInvite();
      expect(invite.appLink, startsWith('synk://i/'));
      expect(invite.shareLink, startsWith('https://'));
      expect(await contacts.invites(), hasLength(1));
      await contacts.cancelInvite(invite.id);
      expect(await contacts.invites(), isEmpty);

      final preview = await contacts.previewInvite('synk://i/abc');
      expect(preview.username, 'carol');
      expect(preview.alreadyConnected, isFalse);
      await contacts.acceptInvite('synk://i/abc');
      await pumpEventQueue();
      expect(contacts.current.byUsername('carol')?.canSend, isTrue);
      await expectLater(
        contacts.acceptInvite('synk://i/abc'),
        throwsA(
          isA<EngineError>().having(
            (e) => e.code,
            'code',
            EngineErrorCode.inviteUnavailable,
          ),
        ),
      );

      await contacts.remove('bob');
      await pumpEventQueue();
      expect(contacts.current.byUsername('bob'), isNull);
    });

    test('key changes block the contact and raise a notice', () async {
      final engine = FakeEngine.registered(
        'sam',
        contacts: [FakeEngine.contact('bob')],
      );
      final c = await _container(engine);
      final notices = <EngineNotice>[];
      final sub = c.read(engineLifecycleProvider).notices.listen(notices.add);
      engine.simulateKeyChange('bob');
      await pumpEventQueue();
      expect(
        c.read(contactsProvider).byUsername('bob')?.status,
        ContactStatus.keyChanged,
      );
      expect(notices.single, isA<KeyChangedNotice>());
      await expectLater(
        c.read(transfersRepositoryProvider).send('bob', ['/a']),
        throwsA(isA<EngineError>()),
      );
      await sub.cancel();
    });
  });

  group('TransfersRepository', () {
    test('send, pause, resume, cancel, send again, delete', () async {
      final engine = FakeEngine.registered(
        'sam',
        contacts: [FakeEngine.contact('bob')],
      );
      engine.fileSizes['/tmp/photo.jpg'] = 2000;
      final c = await _container(engine);
      final transfers = c.read(transfersRepositoryProvider);

      final id = await transfers.send('bob', [
        '/tmp/photo.jpg',
      ], note: 'for you');
      await pumpEventQueue();
      var t = c.read(transferProvider(id))!;
      expect(t.status.phase, TransferPhase.sending);
      expect(t.files.single.name, 'photo.jpg');
      expect(t.note, 'for you');
      expect(c.read(conversationProvider('bob')), hasLength(1));

      await transfers.pause(id);
      await pumpEventQueue();
      t = c.read(transferProvider(id))!;
      expect(t.status.phase, TransferPhase.paused);
      expect(t.status.pause, PauseKind.user);

      await transfers.resume(id);
      engine.simulateProgress(id, 500);
      await pumpEventQueue();
      t = c.read(transferProvider(id))!;
      expect(t.status.phase, TransferPhase.sending);
      expect(t.files.single.doneBytes, 500);

      final details = await transfers.details(id);
      expect(details.totalParts, 1);

      await transfers.cancel(id);
      await pumpEventQueue();
      t = c.read(transferProvider(id))!;
      expect(t.status.phase, TransferPhase.cancelled);
      expect(t.canSendAgain, isTrue);

      final again = await transfers.sendAgain(id);
      await pumpEventQueue();
      expect(
        c.read(transferProvider(again))?.status.phase,
        TransferPhase.sending,
      );

      // Only finished sends are deleted.
      expect(await transfers.deleteHistory([id, again]), 1);
      await pumpEventQueue();
      expect(c.read(transferProvider(id)), isNull);
      expect(c.read(transfersProvider).map((t) => t.id), [again]);
      expect(engine.calls, containsAll(['pause:$id', 'resume:$id']));
    });

    test(
      'incoming send over the mobile-data limit waits for an answer',
      () async {
        final engine = FakeEngine.registered(
          'sam',
          contacts: [FakeEngine.contact('bob')],
        );
        final c = await _container(engine);
        final lifecycle = c.read(engineLifecycleProvider);
        await lifecycle.setMetered(true);
        final id = engine.simulateIncoming('bob', {
          'film.mov': 300000000,
        }, waitForWifi: true);
        await pumpEventQueue();
        var t = c.read(transferProvider(id))!;
        expect(t.status.pause, PauseKind.waitingForWifi);
        expect(t.status.needsDecision, isTrue);
        expect(c.read(engineStateProvider).value?.metered, isTrue);

        await c.read(transfersRepositoryProvider).accept(id);
        await pumpEventQueue();
        t = c.read(transferProvider(id))!;
        expect(t.status.phase, TransferPhase.receiving);
        engine.simulateComplete(id);
        await pumpEventQueue();
        t = c.read(transferProvider(id))!;
        expect(t.status.phase, TransferPhase.saved);
        expect(t.files.single.savedPath, isNotNull);
      },
    );

    test('held route: held, hold progress, expired, send again', () async {
      final engine = FakeEngine.registered(
        'sam',
        contacts: [FakeEngine.contact('bob', online: false)],
      );
      engine.fileSizes['/tmp/a.zip'] = 4000;
      final c = await _container(engine);
      final transfers = c.read(transfersRepositoryProvider);
      final id = await transfers.send('bob', ['/tmp/a.zip']);

      engine.simulateRoute(id, TransferRoute.held);
      engine.simulateHoldProgress(id, 1000, 4000);
      engine.simulateCompression(id, 0, 0);
      var d = await transfers.details(id);
      expect(d.route, TransferRoute.held);
      expect((d.holdDoneBytes, d.holdTotalBytes), (1000, 4000));
      expect(d.compressionSavedBytes, 0);

      engine.simulateHeld(id, hoursLeft: 23);
      await pumpEventQueue();
      var t = c.read(transferProvider(id))!;
      expect(t.status.phase, TransferPhase.held);
      expect(t.status.heldHoursLeft, 23);
      expect(t.files.single.heldHoursLeft, 23);
      expect(t.status.isFinished, isFalse);
      d = await transfers.details(id);
      expect(d.heldExpiresAt, isNotNull);

      engine.simulateExpired(id);
      await pumpEventQueue();
      t = c.read(transferProvider(id))!;
      expect(t.status.phase, TransferPhase.expired);
      expect(t.status.isFinished, isTrue);
      expect(t.canSendAgain, isTrue);
      expect((await transfers.details(id)).heldExpiresAt, isNull);
      final again = await transfers.sendAgain(id);
      await pumpEventQueue();
      expect(c.read(transferProvider(again))?.files.single.name, 'a.zip');

      // The hold store's quota refusal: Failed with the engine's text.
      engine.simulateQuotaExceeded(again);
      await pumpEventQueue();
      t = c.read(transferProvider(again))!;
      expect(t.status.phase, TransferPhase.failed);
      expect(t.status.errorCode, 'quota_exceeded');
      expect(t.status.errorMessage, contains('5 GB per file'));
    });

    test('a refused relay shows in the link state', () async {
      final engine = FakeEngine.registered('sam');
      final c = await _container(engine);
      engine.simulateRelay(RelayConnection.refused, detail: 'not allowed');
      await pumpEventQueue();
      final link = c.read(linkInfoProvider);
      expect(link.relay, RelayConnection.refused);
      expect(link.relayDetail, 'not allowed');
    });

    test('errors keep their codes', () async {
      final engine = FakeEngine.registered('sam');
      final c = await _container(engine);
      final transfers = c.read(transfersRepositoryProvider);
      await expectLater(
        transfers.send('nobody', ['/a']),
        throwsA(
          isA<EngineError>().having(
            (e) => e.code,
            'code',
            EngineErrorCode.notAContact,
          ),
        ),
      );
      engine.failNext = const EngineError(
        EngineErrorCode.serverUnreachable,
        'cannot reach the server',
      );
      await expectLater(
        c.read(contactsRepositoryProvider).refresh(),
        throwsA(
          isA<EngineError>().having(
            (e) => e.code,
            'code',
            EngineErrorCode.serverUnreachable,
          ),
        ),
      );
    });
  });

  test('a lifecycle reports re-attach and shuts down', () async {
    final engine = FakeEngine(reattached: true);
    final c = await _container(engine);
    final lifecycle = c.read(engineLifecycleProvider);
    expect(lifecycle.reattached, isTrue);
    expect(lifecycle.ready, isTrue);
    await lifecycle.networkChanged();
    await lifecycle.shutdown();
    expect(engine.calls, containsAll(['networkChanged', 'shutdown']));
  });
}
