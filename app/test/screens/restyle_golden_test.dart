@Tags(['golden'])
library;

import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/app.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/lock/lock_screen.dart';
import 'package:synk/platform/file_picker.dart';
import 'package:synk/state/platform_info.dart';
import 'package:synk/theme/theme.dart';
import 'package:synk/l10n/app_localizations.dart';

import '../support/app_host.dart';
import '../support/conversation_fixtures.dart';
import '../support/fixtures.dart';
import '../support/screen_helpers.dart';

/// Phone goldens for the native-feel restyle: the same screens as Android,
/// the mobile-data popup on both platforms, a finished transfer with its
/// Took row, and the lock screen. Written to
/// `goldens/screens/<name>.png`.
void main() {
  Future<void> golden(WidgetTester tester, String name) async {
    await tester.pumpAndSettle();
    await expectLater(
      find.byType(SynkApp),
      matchesGoldenFile('goldens/screens/$name.png'),
    );
  }

  testWidgets('Chats, Android', (tester) async {
    await pumpApp(tester, sampleEngine(), size: phoneSize);
    await golden(tester, 'chats_phone_android');
  });

  testWidgets('Conversation online, Android', (tester) async {
    await pumpApp(tester, onlineConversation(), size: phoneSize);
    await openChatWith(tester, 'elena.lens');
    await golden(tester, 'conversation_online_phone_android');
  });

  for (final (label, platform) in [
    ('ios', TargetPlatform.iOS),
    ('android', TargetPlatform.android),
  ]) {
    testWidgets('Mobile data, receiving, $label', (tester) async {
      final engine = registeredEngine(
        contacts: [FakeEngine.contact('elena.lens')],
        transfers: [
          send16(
            'd1',
            'elena.lens',
            direction: TransferDirection.incoming,
            phase: TransferPhase.receiving,
            files: [('Wedding_Highlights.mov', 1500 * mb)],
            at: DateTime(2026, 11, 14, 14, 58),
          ),
        ],
      );
      await engine.setMetered(true);
      await pumpApp(tester, engine, size: phoneSize, platform: platform);
      engine.simulatePhase(
        'd1',
        TransferPhase.paused,
        pause: PauseKind.waitingForWifi,
      );
      await golden(tester, 'mobile_data_receive_${label}_phone');
    });

    testWidgets('Mobile data, sending, $label', (tester) async {
      final engine = onlineConversation();
      await engine.setMetered(true);
      final harness = await pumpApp(
        tester,
        engine,
        size: phoneSize,
        platform: platform,
      );
      await openChatWith(tester, 'elena.lens');
      harness.nextPick = const [
        PickedFile(
          path: '/Users/sam/Movies/Wedding_Highlights.mov',
          name: 'Wedding_Highlights.mov',
          size: 1500 * mb,
        ),
      ];
      await tester.tap(find.bySemanticsLabel('Attach files'));
      await tester.pumpAndSettle();
      await tester.tap(find.bySemanticsLabel('Send'));
      await golden(tester, 'mobile_data_send_${label}_phone');
    });
  }

  testWidgets('Transfer details, finished with Took', (tester) async {
    final engine = registeredEngine(
      contacts: [FakeEngine.contact('elena.lens')],
      transfers: [
        send16(
          't1',
          'elena.lens',
          direction: TransferDirection.outgoing,
          phase: TransferPhase.delivered,
          files: [('Iceland_RAWs.tar.gz', 420 * mb)],
          note: 'Raw frames from day 2, as promised.',
          at: DateTime(2026, 11, 14, 11, 5),
          took: const Duration(minutes: 3, seconds: 12),
        ),
      ],
    );
    await pumpApp(
      tester,
      engine,
      size: phoneSize,
      platform: TargetPlatform.iOS,
    );
    await openChatWith(tester, 'elena.lens');
    await tester.tap(find.text('Iceland_RAWs.tar.gz'));
    await golden(tester, 'details_took_phone');
  });

  for (final (label, platform) in [
    ('ios', TargetPlatform.iOS),
    ('android', TargetPlatform.android),
  ]) {
    testWidgets('Lock screen, $label', (tester) async {
      debugDefaultTargetPlatformOverride = platform;
      addTearDown(() => debugDefaultTargetPlatformOverride = null);
      tester.view.physicalSize = phoneSize;
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(
        MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: buildSynkTheme(),
          localizationsDelegates: const [AppLocalizations.delegate],
          supportedLocales: AppLocalizations.supportedLocales,
          home: LockScreen(
            onUnlock: () {},
            biometricKind: BiometricKind.unknown,
          ),
        ),
      );
      await tester.pumpAndSettle();
      await expectLater(
        find.byType(LockScreen),
        matchesGoldenFile('goldens/screens/lock_${label}_phone.png'),
      );
    });
  }
}
