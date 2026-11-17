import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/state/platform_info.dart';

import '../support/app_host.dart';

void main() {
  const rule = '3–24 characters: a–z, 0–9, dot and underscore.';

  testWidgets('splash → Set up → register → Chats', (tester) async {
    final engine = unregisteredEngine();
    final h = await pumpApp(tester, engine, startNow: false);
    expect(find.text('Synk'), findsOneWidget);

    h.start.complete(h.started);
    await tester.pumpAndSettle();
    expect(find.text('Pick a username'), findsOneWidget);
    expect(find.text('This is how people find this device.'), findsOneWidget);
    expect(
      find.text('No password. Your key never leaves this device.'),
      findsOneWidget,
    );

    // Said once, before the account exists.
    const notice =
        'The server operator can see the name, type, size and speed of files '
        'you send or receive. File contents are never sent.';
    expect(find.text(notice), findsOneWidget);

    await tester.enterText(find.byType(TextField), 'S!');
    await tester.pump();
    expect(find.text(rule), findsOneWidget);

    await tester.enterText(find.byType(TextField), 'Sam.Pixel');
    await tester.pump();
    expect(find.text(rule), findsNothing);

    await tester.tap(find.text('Continue with fingerprint'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('register:sam.pixel'));
    expect(find.text('Pick a username'), findsNothing);
    expect(find.text('No one here yet'), findsOneWidget);
    // Never shown again once set up.
    expect(find.text(notice), findsNothing);
    await tester.tap(find.text('You'));
    await tester.pumpAndSettle();
    expect(find.text(notice), findsNothing);
  });

  testWidgets('a taken username is named under the field', (tester) async {
    final engine = unregisteredEngine()..takenUsernames.add('sam');
    await pumpApp(tester, engine);
    await tester.enterText(find.byType(TextField), 'sam');
    await tester.pump();
    await tester.tap(find.text('Continue with fingerprint'));
    await tester.pumpAndSettle();
    expect(find.text('@sam is taken.'), findsOneWidget);
    expect(find.text('Pick a username'), findsOneWidget);
  });

  testWidgets('a cancelled unlock changes nothing', (tester) async {
    final engine = unregisteredEngine();
    await pumpApp(tester, engine);
    engine.failNext = const EngineError(
      EngineErrorCode.unlockCancelled,
      'the unlock was cancelled',
    );
    await tester.enterText(find.byType(TextField), 'sam');
    await tester.pump();
    await tester.tap(find.text('Continue with fingerprint'));
    await tester.pumpAndSettle();
    expect(find.text('The unlock was cancelled.'), findsNothing);
    expect(find.text('Continue with fingerprint'), findsOneWidget);
  });

  testWidgets('no screen lock replaces the button with the notice', (
    tester,
  ) async {
    final engine = unregisteredEngine();
    await pumpApp(tester, engine);
    engine.failNext = const EngineError(
      EngineErrorCode.keyUnavailable,
      'no screen lock is set',
    );
    await tester.enterText(find.byType(TextField), 'sam');
    await tester.pump();
    await tester.tap(find.text('Continue with fingerprint'));
    await tester.pumpAndSettle();
    expect(find.text('Set a screen lock to use Synk.'), findsOneWidget);
    expect(
      find.text(
        'Synk uses your PIN, pattern or fingerprint to protect your key.',
      ),
      findsOneWidget,
    );
    expect(find.text('Continue with fingerprint'), findsNothing);

    await tester.tap(find.text('Try again'));
    await tester.pumpAndSettle();
    expect(engine.state.identity.isRegistered, isTrue);
  });

  testWidgets('macOS wording', (tester) async {
    final engine = unregisteredEngine();
    await pumpApp(tester, engine, macOS: true);
    engine.failNext = const EngineError(
      EngineErrorCode.keyUnavailable,
      'no login password',
    );
    expect(find.text('Continue with Touch ID'), findsOneWidget);
    await tester.enterText(find.byType(TextField), 'sam');
    await tester.pump();
    await tester.tap(find.text('Continue with Touch ID'));
    await tester.pumpAndSettle();
    expect(
      find.text('Set a login password in System Settings to use Synk.'),
      findsOneWidget,
    );
  });

  testWidgets('macOS: a key failure says so, with the detail, not the '
      'login-password notice', (tester) async {
    final engine = unregisteredEngine();
    await pumpApp(tester, engine, macOS: true);
    engine.failNext = const EngineError(
      EngineErrorCode.keyStore,
      'the device key could not be created: could not store the device key: '
      'Keychain error -34018',
    );
    await tester.enterText(find.byType(TextField), 'sam');
    await tester.pump();
    await tester.tap(find.text('Continue with Touch ID'));
    await tester.pumpAndSettle();
    expect(
      find.text("Synk couldn't create its key on this Mac."),
      findsOneWidget,
    );
    expect(
      find.text(
        'The device key could not be created: could not store the device '
        'key: Keychain error -34018.',
      ),
      findsOneWidget,
    );
    expect(
      find.text('Set a login password in System Settings to use Synk.'),
      findsNothing,
    );
    expect(find.text('Continue with Touch ID'), findsNothing);

    await tester.tap(find.text('Try again'));
    await tester.pumpAndSettle();
    expect(engine.state.identity.isRegistered, isTrue);
  });

  testWidgets('Android: a key-store error is the engine text', (tester) async {
    final engine = unregisteredEngine();
    await pumpApp(tester, engine);
    engine.failNext = const EngineError(
      EngineErrorCode.keyStore,
      'the device key could not be created: KeyStoreException',
    );
    await tester.enterText(find.byType(TextField), 'sam');
    await tester.pump();
    await tester.tap(find.text('Continue with fingerprint'));
    await tester.pumpAndSettle();
    expect(
      find.text('The device key could not be created: KeyStoreException.'),
      findsOneWidget,
    );
    expect(find.text('Set a screen lock to use Synk.'), findsNothing);
  });

  testWidgets('no biometrics: just Continue', (tester) async {
    await pumpApp(tester, unregisteredEngine(), biometrics: false);
    expect(find.text('Continue'), findsOneWidget);
  });

  final iOS = TargetPlatformVariant.only(TargetPlatform.iOS);

  testWidgets('iOS with Face ID: plain Continue', (tester) async {
    await pumpApp(
      tester,
      unregisteredEngine(),
      biometricKind: BiometricKind.face,
    );
    expect(find.text('Continue'), findsOneWidget);
    expect(find.text('Continue with fingerprint'), findsNothing);
  }, variant: iOS);

  testWidgets('iOS with Touch ID: Continue with Touch ID', (tester) async {
    await pumpApp(
      tester,
      unregisteredEngine(),
      biometricKind: BiometricKind.touch,
    );
    expect(find.text('Continue with Touch ID'), findsOneWidget);
  }, variant: iOS);

  testWidgets('iOS no screen lock: no Android detail', (tester) async {
    final engine = unregisteredEngine();
    await pumpApp(tester, engine, biometricKind: BiometricKind.face);
    engine.failNext = const EngineError(
      EngineErrorCode.keyUnavailable,
      'no screen lock is set',
    );
    await tester.enterText(find.byType(TextField), 'sam');
    await tester.pump();
    await tester.tap(find.text('Continue'));
    await tester.pumpAndSettle();
    expect(find.text('Set a screen lock to use Synk.'), findsOneWidget);
    expect(
      find.text(
        'Synk uses your PIN, pattern or fingerprint to protect your key.',
      ),
      findsNothing,
    );
  }, variant: iOS);

  testWidgets('other errors show the engine text as a sentence', (
    tester,
  ) async {
    final engine = unregisteredEngine();
    await pumpApp(tester, engine);
    engine.failNext = const EngineError(
      EngineErrorCode.serverUnreachable,
      'cannot reach the server: timed out',
    );
    await tester.enterText(find.byType(TextField), 'sam');
    await tester.pump();
    await tester.tap(find.text('Continue with fingerprint'));
    await tester.pumpAndSettle();
    expect(find.text('Cannot reach the server: timed out.'), findsOneWidget);
  });
}
