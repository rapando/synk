import 'package:connectivity_plus/connectivity_plus.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/providers.dart';
import 'package:synk/platform/connectivity.dart';
import 'package:synk/platform/synk_platform.dart';

import '../support/app_host.dart';
import '../support/conversation_fixtures.dart';
import '../support/screen_helpers.dart';

void main() {
  test('network kinds', () {
    expect(networkKindOf([ConnectivityResult.wifi]), NetworkKind.wifi);
    expect(
      networkKindOf([ConnectivityResult.mobile, ConnectivityResult.wifi]),
      NetworkKind.wifi,
    );
    expect(
      networkKindOf([ConnectivityResult.mobile, ConnectivityResult.vpn]),
      NetworkKind.cellular,
    );
    expect(networkKindOf([ConnectivityResult.ethernet]), NetworkKind.ethernet);
    expect(networkKindOf([ConnectivityResult.none]), NetworkKind.none);
    expect(networkKindOf([ConnectivityResult.vpn]), NetworkKind.other);
    expect(NetworkKind.cellular.metered, isTrue);
    expect(NetworkKind.wifi.metered, isFalse);
  });

  testWidgets('connectivity drives the metered flag and network changes', (
    tester,
  ) async {
    final engine = registeredEngine();
    final harness = await pumpApp(tester, engine);
    // Unknown at first: the engine's flag is left alone.
    expect(engine.calls.where((c) => c.startsWith('setMetered')), isEmpty);

    harness.network.change(NetworkKind.cellular);
    await tester.pumpAndSettle();
    expect(engine.calls, contains('setMetered:true'));

    harness.network.change(NetworkKind.wifi);
    await tester.pumpAndSettle();
    expect(engine.calls, contains('setMetered:false'));
    expect(engine.calls, contains('networkChanged'));
  });

  testWidgets('held-file wake-up: push token sent, wake reconnects', (
    tester,
  ) async {
    final engine = registeredEngine();
    final harness = await pumpApp(
      tester,
      engine,
      setUp: (h) => h.platform.token = 'fcm-1',
    );
    await tester.pumpAndSettle();
    expect(engine.calls, contains('setPushToken:android_fcm'));
    expect(engine.pushToken, 'fcm-1');

    harness.platform.rotateToken('fcm-2');
    await tester.pumpAndSettle();
    expect(engine.pushToken, 'fcm-2');

    engine.calls.clear();
    harness.platform.command(PlatformCommand.wake);
    await tester.pumpAndSettle();
    expect(engine.calls, contains('networkChanged'));
    expect(engine.calls, isNot(contains('pauseAll')));
  });

  testWidgets('no push set up: no token is sent', (tester) async {
    final engine = registeredEngine();
    await pumpApp(tester, engine);
    await tester.pumpAndSettle();
    expect(engine.calls.where((c) => c.startsWith('setPushToken')), isEmpty);
  });

  testWidgets('Direct · Wi-Fi in Transfer details on Wi-Fi', (tester) async {
    final harness = await pumpApp(tester, onlineConversation());
    harness.network.change(NetworkKind.wifi);
    await tester.pumpAndSettle();
    await openChatWith(tester, 'elena.lens');
    await tester.tap(find.text('Design_System_v3.fig'));
    await tester.pumpAndSettle();
    expect(find.text('Direct · Wi-Fi'), findsOneWidget);
  });

  testWidgets('a moving send starts the background status; Pause all works', (
    tester,
  ) async {
    final harness = await pumpApp(tester, onlineConversation());
    final last = harness.platform.background.last;
    expect(last.active, isTrue);
    expect(last.title, 'Receiving 1 file · 63%');

    harness.platform.command(PlatformCommand.pauseAll);
    await tester.pumpAndSettle();
    expect(harness.engine.calls, contains('pauseAll'));
  });

  testWidgets('nothing moving: the background status is idle', (tester) async {
    final harness = await pumpApp(
      tester,
      registeredEngine(contacts: [FakeEngine.contact('elena.lens')]),
    );
    expect(harness.platform.background.where((s) => s.active), isEmpty);
  });

  testWidgets('Android: a Saved file is published and shown there', (
    tester,
  ) async {
    final h = await pumpApp(
      tester,
      onlineConversation(),
      setUp: (h) => h.platform.publishing = true,
    );
    expect(h.platform.published, [
      '/Users/sam/Downloads/Synk/Cinematic_Roll_04.mov',
    ]);
    await openChatWith(tester, 'elena.lens');
    await tester.tap(find.text('Cinematic_Roll_04.mov'));
    await tester.pumpAndSettle();
    expect(
      find.text('Saved to Download/Synk/Cinematic_Roll_04.mov'),
      findsOneWidget,
    );
  });

  testWidgets('macOS: nothing is published', (tester) async {
    final h = await pumpApp(
      tester,
      onlineConversation(),
      macOS: true,
      size: desktopSize,
      setUp: (h) => h.platform.publishing = true,
    );
    expect(h.platform.published, isEmpty);
  });

  testWidgets('copies of a delivered send are released (Android)', (
    tester,
  ) async {
    final engine = registeredEngine(
      contacts: [FakeEngine.contact('elena.lens')],
    );
    final h = await pumpApp(tester, engine);
    final id = await containerOf(tester)
        .read(transfersRepositoryProvider)
        .send('elena.lens', ['/data/out/1/a.pdf']);
    await tester.pumpAndSettle();
    expect(h.platform.prunes.last.keep, {'/data/out/1/a.pdf'});

    engine.simulateComplete(id);
    await tester.pumpAndSettle();
    expect(h.platform.prunes.last.keep, isEmpty);
    expect(h.platform.prunes.last.release, {'/data/out/1/a.pdf'});
  });
}
