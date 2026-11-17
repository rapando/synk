import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:synk/engine/fake_engine.dart';

import '../support/app_host.dart';

Future<void> _openYou(WidgetTester tester) async {
  await tester.tap(find.text('You'));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('own row, devices, settings', (tester) async {
    await pumpApp(
      tester,
      registeredEngine(contacts: [FakeEngine.contact('sam.mac', isMine: true)]),
    );
    await _openYou(tester);
    expect(find.text('@sam.pixel'), findsOneWidget);
    expect(find.text('This device · Pixel 9'), findsOneWidget);
    expect(find.text('@sam.mac'), findsOneWidget);
    expect(find.text('Save a device'), findsOneWidget);
    // Android: the fixed public folder the verified files are published to.
    expect(find.text('Download / Synk'), findsOneWidget);
    expect(find.text('Off: wait for Wi-Fi'), findsNothing);
  });

  testWidgets('Use mobile data: Android only', (tester) async {
    await pumpApp(tester, registeredEngine(), size: desktopSize, macOS: true);
    await tester.tap(find.text('@sam.pixel'));
    await tester.pumpAndSettle();
    expect(find.text('Compress when it helps'), findsOneWidget);
    expect(find.text('Use mobile data'), findsNothing);
  });

  testWidgets('iOS: Use mobile data shown, files saved to the app folder', (
    tester,
  ) async {
    await pumpApp(tester, registeredEngine(), deviceName: 'iPhone');
    await _openYou(tester);
    expect(find.text('Use mobile data'), findsOneWidget);
    // The app's Documents folder: "On My iPhone › Synk" in Files.
    expect(find.text('Download / Synk'), findsNothing);
    expect(find.text('Synk'), findsOneWidget);
  }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));

  testWidgets('toggles persist', (tester) async {
    await pumpApp(tester, registeredEngine());
    await _openYou(tester);
    await tester.tap(find.bySemanticsLabel('Use mobile data').last);
    await tester.pumpAndSettle();
    expect(find.text('Off: wait for Wi-Fi'), findsOneWidget);
    await tester.tap(find.bySemanticsLabel('Compress when it helps').last);
    await tester.pumpAndSettle();

    final prefs = await SharedPreferences.getInstance();
    expect(prefs.getBool('synk.use_mobile_data'), isFalse);
    expect(prefs.getBool('synk.compress'), isFalse);
  });

  testWidgets('stored settings are read back', (tester) async {
    await pumpApp(
      tester,
      registeredEngine(),
      prefs: {'synk.use_mobile_data': false},
    );
    await _openYou(tester);
    expect(find.text('Off: wait for Wi-Fi'), findsOneWidget);
  });

  testWidgets('Show code: QR of a fresh link', (tester) async {
    final engine = registeredEngine();
    final h = await pumpApp(tester, engine);
    await _openYou(tester);
    await tester.tap(find.text('Show code'));
    await tester.pumpAndSettle();
    expect(find.bySemanticsLabel('Invite code for @sam.pixel'), findsOneWidget);
    expect(find.text('https://synk.example/i/token-1'), findsOneWidget);
    await tester.tap(find.text('Share'));
    await tester.pumpAndSettle();
    expect(h.shared, ['https://synk.example/i/token-1']);
  });

  testWidgets('Reset this device → Set up', (tester) async {
    final engine = registeredEngine();
    await pumpApp(tester, engine);
    await _openYou(tester);
    await tester.tap(find.text('Reset this device'));
    await tester.pumpAndSettle();
    expect(find.text('Reset this device?'), findsOneWidget);
    await tester.tap(find.text('Reset'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('wipeIdentity'));
    expect(find.text('Pick a username'), findsOneWidget);
  });
}
