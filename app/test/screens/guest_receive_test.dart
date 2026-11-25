import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/app.dart';
import 'package:synk/state/guest_receive.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/lock/app_lock.dart';
import 'package:synk/screens/guest_receive_sheet.dart';
import 'package:synk/lock/unlocker.dart';
import 'package:synk/components/components.dart';

import '../support/app_host.dart';
import '../support/fixtures.dart';

class _Unlocker implements Unlocker {
  @override
  Future<UnlockOutcome> unlock() async => UnlockOutcome.unlocked;
}

FakeEngine _engine() => registeredEngine(contacts: sampleContacts());

Future<void> _openReceive(WidgetTester tester) async {
  await tester.tap(find.bySemanticsLabel('Add a person'));
  await tester.pumpAndSettle();
  await tester.tap(find.text('Receive from anyone'));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('the entry is offered on the Mac app only', (tester) async {
    await pumpApp(tester, _engine());
    await tester.tap(find.bySemanticsLabel('Add a person'));
    await tester.pumpAndSettle();
    expect(find.text('Receive from anyone'), findsNothing);
  });

  testWidgets('shows the link, Copy link, the countdown and the trust line', (
    tester,
  ) async {
    final engine = _engine();
    await pumpApp(tester, engine, macOS: true);
    await _openReceive(tester);
    expect(engine.calls, contains('guestStart'));
    expect(find.text('Copy link'), findsOneWidget);
    expect(find.text('15:00 left'), findsOneWidget);
    expect(find.text('Use this only on a network you trust.'), findsOneWidget);
    expect(find.text(FakeEngine.guestLinkText), findsOneWidget);
    expect(find.text('Stop'), findsOneWidget);
    // One primary action.
    expect(
      find.descendant(
        of: find.byType(GuestReceiveSheet),
        matching: find.byType(PrimaryButton),
      ),
      findsOneWidget,
    );
  });

  testWidgets('no local network: the sentence and no link', (tester) async {
    final engine = _engine()..noLocalNetwork = true;
    await pumpApp(tester, engine, macOS: true);
    await _openReceive(tester);
    expect(
      find.text('Connect to Wi-Fi to receive from anyone'),
      findsOneWidget,
    );
    expect(find.text('Copy link'), findsNothing);
    expect(find.text(FakeEngine.guestLinkText), findsNothing);
  });

  testWidgets('Stop ends the link', (tester) async {
    final engine = _engine();
    await pumpApp(tester, engine, macOS: true);
    await _openReceive(tester);
    await tester.tap(find.text('Stop'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('guestStop'));
    expect(find.text('Copy link'), findsNothing);
  });

  testWidgets('a link that ended says it expired', (tester) async {
    final engine = _engine();
    await pumpApp(tester, engine, macOS: true);
    await _openReceive(tester);
    engine.simulateGuestEnded();
    await tester.pumpAndSettle();
    expect(find.text('This link has expired'), findsOneWidget);
    expect(find.text('Copy link'), findsNothing);
    await tester.tap(find.text('New link'));
    await tester.pumpAndSettle();
    expect(find.text('Copy link'), findsOneWidget);
  });

  testWidgets('approval names the files, the claim and the address', (
    tester,
  ) async {
    final engine = _engine();
    await pumpApp(tester, engine);
    engine.simulateGuestOffer({
      'IMG_0042.jpg': 2400000,
      'notes.txt': 3000,
    }, device: 'iPhone');
    await tester.pumpAndSettle();
    expect(find.text('Allow these files?'), findsOneWidget);
    expect(find.text('iPhone'), findsOneWidget);
    expect(find.text('192.168.1.42'), findsOneWidget);
    expect(find.text('2 files · 2.4 MB'), findsOneWidget);
    expect(find.text('IMG_0042.jpg'), findsOneWidget);
    expect(find.byType(PrimaryButton), findsOneWidget);
  });

  testWidgets('Allow starts the batch: a Guest row, one status line', (
    tester,
  ) async {
    final engine = _engine();
    await pumpApp(tester, engine);
    final batch = engine.simulateGuestOffer({'IMG_0042.jpg': 2400000});
    await tester.pumpAndSettle();
    await tester.tap(find.text('Allow'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('guestAllow:$batch'));
    expect(find.text('Allow these files?'), findsNothing);
    expect(find.text('Guest'), findsOneWidget);
    expect(find.textContaining('Not verified'), findsOneWidget);
    expect(find.textContaining('Receiving'), findsOneWidget);

    await tester.tap(find.text('Guest'));
    await tester.pumpAndSettle();
    expect(find.text('IMG_0042.jpg'), findsOneWidget);
    expect(find.textContaining('Not verified · Direct'), findsOneWidget);
    // No composer, no pause.
    expect(find.byType(Composer), findsNothing);
  });

  testWidgets('Decline writes nothing and says so', (tester) async {
    final engine = _engine();
    await pumpApp(tester, engine, macOS: true);
    await _openReceive(tester);
    final batch = engine.simulateGuestOffer({'a.zip': 5000000});
    await tester.pumpAndSettle();
    await tester.tap(find.text('Decline'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('guestDecline:$batch'));
    expect(engine.state.transfers.where((t) => t.isGuest), isEmpty);
    expect(find.text('Declined 1 file from iPhone.'), findsOneWidget);
    expect(find.text('Guest'), findsNothing);
  });

  testWidgets('not enough space keeps the question and says so', (
    tester,
  ) async {
    final engine = _engine()..guestStorageFull = true;
    await pumpApp(tester, engine);
    engine.simulateGuestOffer({'big.mov': 9000000000});
    await tester.pumpAndSettle();
    await tester.tap(find.text('Allow'));
    await tester.pumpAndSettle();
    expect(
      find.text('There is not enough space for these files.'),
      findsOneWidget,
    );
    expect(find.text('Allow these files?'), findsOneWidget);
  });

  testWidgets('a batch that the guest cancelled closes the question', (
    tester,
  ) async {
    final engine = _engine();
    await pumpApp(tester, engine);
    final batch = engine.simulateGuestOffer({'a.zip': 5000000});
    await tester.pumpAndSettle();
    expect(find.text('Allow these files?'), findsOneWidget);
    engine.simulateGuestGone(batch);
    await tester.pumpAndSettle();
    expect(find.text('Allow these files?'), findsNothing);
  });

  testWidgets('the question waits for the unlock', (tester) async {
    final lock = AppLock(unlocker: _Unlocker());
    addTearDown(lock.dispose);
    final engine = _engine();
    await pumpApp(tester, engine, lock: lock);
    expect(lock.locked, isTrue);
    engine.simulateGuestOffer({'a.zip': 5000000});
    await tester.pumpAndSettle();
    expect(find.text('Allow these files?'), findsNothing);
    await lock.unlock();
    await tester.pumpAndSettle();
    expect(find.text('Allow these files?'), findsOneWidget);
  });

  testWidgets('only the newest ten guest sends are kept', (tester) async {
    // Each send gets its own time, like the engine's.
    var tick = 0;
    final engine = FakeEngine.registered(
      'sam.pixel',
      contacts: sampleContacts(),
      clock: () => testNow.add(Duration(seconds: tick++)),
    );
    await pumpApp(tester, engine);
    for (var i = 0; i < 12; i++) {
      final batch = engine.simulateGuestOffer({'f$i.txt': 100});
      await tester.pumpAndSettle();
      await tester.tap(find.text('Allow'));
      await tester.pumpAndSettle();
      engine.simulateComplete(engine.guestTransfers[batch]!);
    }
    await tester.pumpAndSettle();
    await tester.tap(find.text('Guest'));
    await tester.pumpAndSettle();
    expect(find.text('f0.txt'), findsNothing);
    expect(find.text('f1.txt'), findsNothing);
    expect(find.text('f11.txt'), findsOneWidget);
    final kept = ProviderScope.containerOf(tester.element(find.byType(SynkApp)))
        .read(guestTransfersProvider);
    expect(
      [for (final t in kept) t.files.single.name],
      [for (var i = 2; i < 12; i++) 'f$i.txt'],
    );
  });
}
