import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/state/platform_info.dart';

import '../support/app_host.dart';

/// Username recovery: Set up offers "Recover @name" for a taken name, then the
/// waiting screen until the administrator answers.
void main() {
  const info = DeviceInfo(
    name: 'Pixel 9',
    biometrics: true,
    platform: 'android',
    stableId: 'stable-1',
    model: 'Google Pixel 9',
    osVersion: 'Android 15',
  );
  const expected = DeviceDescriptor(
    platform: 'android',
    stableId: 'stable-1',
    model: 'Google Pixel 9',
    os: 'Android 15',
    name: 'Pixel 9',
  );

  void sameDevice(DeviceDescriptor a) {
    expect(a.platform, expected.platform);
    expect(a.stableId, expected.stableId);
    expect(a.model, expected.model);
    expect(a.os, expected.os);
    expect(a.name, expected.name);
  }

  Future<void> tryName(WidgetTester tester, String name) async {
    await tester.enterText(find.byType(TextField), name);
    await tester.pump();
    await tester.tap(find.text('Continue with fingerprint'));
    await tester.pumpAndSettle();
  }

  Future<FakeEngine> waiting(WidgetTester tester) async {
    final engine = unregisteredEngine()..takenUsernames.add('sam');
    await pumpApp(tester, engine, deviceInfo: info);
    await tryName(tester, 'sam');
    await tester.tap(find.text('Recover @sam'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Send request'));
    await tester.pumpAndSettle();
    return engine;
  }

  testWidgets('taken → Recover → confirm → waiting; descriptors match', (
    tester,
  ) async {
    final engine = unregisteredEngine()..takenUsernames.add('sam');
    await pumpApp(tester, engine, deviceInfo: info);
    expect(find.text('Recover @sam'), findsNothing);
    await tryName(tester, 'sam');
    sameDevice(engine.registerDevices.single);
    expect(find.text('@sam is taken.'), findsOneWidget);
    await tester.tap(find.text('Recover @sam'));
    await tester.pumpAndSettle();
    expect(
      find.text(
        'Ask the administrator to give @sam to this device? '
        'Only do this if @sam was yours.',
      ),
      findsOneWidget,
    );
    expect(engine.calls, isNot(contains('recoverUsername:sam')));
    await tester.tap(find.text('Send request'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('recoverUsername:sam'));
    sameDevice(engine.recoverDevices.single);
    expect(find.text('Waiting for approval'), findsOneWidget);
    expect(
      find.text(
        'We asked the administrator to give @sam to this device. This can '
        "take a while. You can close the app; we'll keep the request.",
      ),
      findsOneWidget,
    );
    expect(find.text('Request kept for 7 more days'), findsOneWidget);
  });

  testWidgets('Cancel in the confirmation sends nothing', (tester) async {
    final engine = unregisteredEngine()..takenUsernames.add('sam');
    await pumpApp(tester, engine);
    await tryName(tester, 'sam');
    await tester.tap(find.text('Recover @sam'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(engine.recoverDevices, isEmpty);
    expect(find.text('Pick a username'), findsOneWidget);
  });

  testWidgets('a restart with an open request shows the waiting screen', (
    tester,
  ) async {
    final engine = unregisteredEngine()..takenUsernames.add('sam');
    await engine.recoverUsername('sam');
    await pumpApp(tester, engine);
    expect(find.text('Waiting for approval'), findsOneWidget);
    expect(find.text('Pick a username'), findsNothing);
  });

  testWidgets('Check again: pending keeps waiting', (tester) async {
    final engine = await waiting(tester);
    await tester.tap(find.text('Check again'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('recoveryStatus'));
    expect(find.text('Waiting for approval'), findsOneWidget);
  });

  testWidgets('Check again: approved opens the app, no stale screen', (
    tester,
  ) async {
    final engine = await waiting(tester);
    engine.recoveryDecision = RecoveryState.approved;
    await tester.tap(find.text('Check again'));
    await tester.pumpAndSettle();
    expect(find.text('Waiting for approval'), findsNothing);
    expect(find.text('Pick a username'), findsNothing);
    expect(find.text('No one here yet'), findsOneWidget);
  });

  testWidgets('Check again: rejected returns to Set up with a notice', (
    tester,
  ) async {
    final engine = await waiting(tester);
    engine.recoveryDecision = RecoveryState.rejected;
    await tester.tap(find.text('Check again'));
    await tester.pumpAndSettle();
    expect(find.text('Waiting for approval'), findsNothing);
    expect(find.text('Pick a username'), findsOneWidget);
    expect(
      find.text('The administrator did not approve this request.'),
      findsOneWidget,
    );
    await tester.enterText(find.byType(TextField), 's');
    await tester.pump();
    expect(
      find.text('The administrator did not approve this request.'),
      findsNothing,
    );
  });

  testWidgets('Check again: closed returns to Set up with a notice', (
    tester,
  ) async {
    final engine = await waiting(tester);
    engine.recoveryDecision = RecoveryState.closed;
    await tester.tap(find.text('Check again'));
    await tester.pumpAndSettle();
    expect(find.text('Pick a username'), findsOneWidget);
    expect(
      find.text('This request ended. You can send a new one.'),
      findsOneWidget,
    );
  });

  testWidgets('Cancel request confirms, then returns to Set up', (
    tester,
  ) async {
    final engine = await waiting(tester);
    await tester.tap(find.text('Cancel request'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Keep waiting'));
    await tester.pumpAndSettle();
    expect(engine.calls, isNot(contains('cancelRecovery')));
    expect(find.text('Waiting for approval'), findsOneWidget);

    await tester.tap(find.text('Cancel request'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Cancel request').last);
    await tester.pumpAndSettle();
    expect(engine.calls, contains('cancelRecovery'));
    expect(find.text('Pick a username'), findsOneWidget);
  });

  testWidgets('a cancelled unlock keeps Set up', (tester) async {
    final engine = unregisteredEngine()..takenUsernames.add('sam');
    await pumpApp(tester, engine);
    await tryName(tester, 'sam');
    engine.failNext = const EngineError(
      EngineErrorCode.unlockCancelled,
      'the unlock was cancelled',
    );
    await tester.tap(find.text('Recover @sam'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Send request'));
    await tester.pumpAndSettle();
    expect(find.text('Pick a username'), findsOneWidget);
    expect(find.text('Waiting for approval'), findsNothing);
    expect(find.text('The unlock was cancelled.'), findsNothing);
  });

  testWidgets('a name that became free registers with Continue', (
    tester,
  ) async {
    final engine = unregisteredEngine()..takenUsernames.add('sam');
    await pumpApp(tester, engine);
    await tryName(tester, 'sam');
    engine.takenUsernames.clear();
    await tester.tap(find.text('Recover @sam'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Send request'));
    await tester.pumpAndSettle();
    expect(find.text('Recover @sam'), findsNothing);
    expect(find.text('@sam is taken.'), findsNothing);
    expect(find.text('Pick a username'), findsOneWidget);
    await tester.tap(find.text('Continue with fingerprint'));
    await tester.pumpAndSettle();
    expect(find.text('No one here yet'), findsOneWidget);
  });

  testWidgets('another error is shown as a sentence', (tester) async {
    final engine = unregisteredEngine()..takenUsernames.add('sam');
    await pumpApp(tester, engine);
    await tryName(tester, 'sam');
    engine.failNext = const EngineError(
      EngineErrorCode.recoveryPending,
      'a recovery request is already open',
    );
    await tester.tap(find.text('Recover @sam'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Send request'));
    await tester.pumpAndSettle();
    expect(find.text('A recovery request is already open.'), findsOneWidget);
  });

  testWidgets('it asks again every 30 seconds and when the app resumes', (
    tester,
  ) async {
    final engine = await waiting(tester);
    int polls() => engine.calls.where((c) => c == 'recoveryStatus').length;
    expect(polls(), 0);
    await tester.pump(const Duration(seconds: 29));
    expect(polls(), 0);
    await tester.pump(const Duration(seconds: 1));
    expect(polls(), 1);
    await tester.pump(const Duration(seconds: 30));
    expect(polls(), 2);

    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    expect(polls(), 3);

    // The answer arrives by itself, and polling stops with the screen.
    engine.recoveryDecision = RecoveryState.approved;
    await tester.pump(const Duration(seconds: 30));
    await tester.pumpAndSettle();
    expect(find.text('No one here yet'), findsOneWidget);
    await tester.pump(const Duration(minutes: 5));
    expect(polls(), 4);
  });

  testWidgets('the waiting screen fits the desktop width', (tester) async {
    final engine = unregisteredEngine()..takenUsernames.add('sam');
    await engine.recoverUsername('sam');
    await pumpApp(tester, engine, size: desktopSize);
    expect(find.text('Waiting for approval'), findsOneWidget);
    expect(find.text('Check again'), findsOneWidget);
    expect(find.text('Cancel request'), findsOneWidget);
  });
}
