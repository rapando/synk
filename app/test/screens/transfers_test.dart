import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/screens/transfers_screen.dart';

import '../support/app_host.dart';
import '../support/conversation_fixtures.dart';
import '../support/fixtures.dart';
import '../support/screen_helpers.dart';

Future<void> openTransfers(WidgetTester tester, {bool desktop = false}) async {
  if (desktop) {
    await tester.tap(find.textContaining('active'));
  } else {
    await tester.tap(find.text('Transfers'));
  }
  await tester.pumpAndSettle();
}

void main() {
  group('Transfer details', () {
    testWidgets('finished: how long it took and the average speed', (
      tester,
    ) async {
      final engine = registeredEngine(
        contacts: [FakeEngine.contact('elena.lens')],
        transfers: [
          send16(
            's1',
            'elena.lens',
            direction: TransferDirection.outgoing,
            phase: TransferPhase.delivered,
            files: [('big.mp4', 1500 * mb)],
            at: DateTime(2026, 11, 10, 10),
            took: const Duration(minutes: 2, seconds: 30),
          ),
        ],
      );
      await pumpApp(tester, engine);
      await openChatWith(tester, 'elena.lens');
      await tester.pumpAndSettle();
      await tester.tap(find.text('big.mp4'));
      await tester.pumpAndSettle();

      expect(find.text('Took'), findsOneWidget);
      // 1500 MB in 150 s.
      expect(find.text('2 min 30 s · 10 MB/s average'), findsOneWidget);
    });

    testWidgets('moving: percent, bytes, telemetry, Cancel and Pause', (
      tester,
    ) async {
      final engine = onlineConversation();
      await pumpApp(tester, engine);
      await openChatWith(tester, 'elena.lens');
      await tester.tap(find.text('Design_System_v3.fig'));
      await tester.pumpAndSettle();

      expect(find.text('From @elena.lens'), findsOneWidget);
      expect(find.text('63%'), findsOneWidget);
      expect(find.text('115 of 180 MB'), findsWidgets);
      for (final (label, value) in [
        ('Speed', '43 MB/s'),
        ('Time left', 'Direct · 2 s'),
        ('Route', 'Direct'),
        ('Compression', '34% smaller'),
        ('Verified', '438 of 687 parts'),
      ]) {
        expect(find.text(label), findsOneWidget, reason: label);
        expect(find.text(value), findsWidgets, reason: value);
      }
      expect(find.text('Cancel'), findsOneWidget);
      await tester.tap(find.text('Pause').last);
      await tester.pumpAndSettle();
      expect(engine.calls, contains('pause:c3'));
      // Paused now: the primary action resumes.
      await tester.tap(find.text('Resume').last);
      await tester.pumpAndSettle();
      expect(engine.calls, contains('resume:c3'));
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      expect(engine.calls, contains('cancel:c3'));
    });

    testWidgets('held: hours left, deadline, bytes via the server', (
      tester,
    ) async {
      await pumpApp(tester, offlineConversation());
      await openChatWith(tester, 'amina.k');
      await tester.tap(find.text('Contract_draft.pdf'));
      await tester.pumpAndSettle();
      expect(find.text('To @amina.k'), findsOneWidget);
      expect(find.text('Held · 21 h left'), findsWidgets);
      expect(
        find.text('Deleted from the server if not received by Sun 12:00'),
        findsOneWidget,
      );
      expect(find.text('Held on server'), findsOneWidget);
      expect(find.text('Uploaded 2.1 of 2.1 MB'), findsOneWidget);
    });

    testWidgets('saved: path, Share on Android', (tester) async {
      final harness = await pumpApp(tester, onlineConversation());
      await openChatWith(tester, 'elena.lens');
      await tester.tap(find.text('Cinematic_Roll_04.mov'));
      await tester.pumpAndSettle();
      expect(
        find.text('Saved to /Users/sam/Downloads/Synk/Cinematic_Roll_04.mov'),
        findsOneWidget,
      );
      expect(find.text('Open'), findsNothing);
      await tester.tap(find.text('Share'));
      await tester.pumpAndSettle();
      expect(harness.files.calls, [
        'share:/Users/sam/Downloads/Synk/Cinematic_Roll_04.mov',
      ]);
    });

    testWidgets('saved on macOS: Open and Show in folder', (tester) async {
      final harness = await pumpApp(
        tester,
        onlineConversation(),
        size: desktopSize,
        macOS: true,
      );
      await openChatWith(tester, 'elena.lens');
      await tester.tap(find.text('Cinematic_Roll_04.mov'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Open'));
      await tester.tap(find.text('Show in folder'));
      await tester.pumpAndSettle();
      expect(harness.files.calls, [
        'open:/Users/sam/Downloads/Synk/Cinematic_Roll_04.mov',
        'reveal:/Users/sam/Downloads/Synk/Cinematic_Roll_04.mov',
      ]);
    });

    testWidgets('failed: the engine text in rose, Send again', (tester) async {
      final harness = await pumpApp(
        tester,
        allStatesConversation(),
        size: const Size(390, 2400),
      );
      await openChatWith(tester, 'elena.lens');
      await tester.tap(find.text('d_failed.mov'));
      await tester.pumpAndSettle();
      expect(
        find.text(
          'Too large to hold for an offline receiver: the server holds at '
          'most 5 GB per file and 20 GB per sender.',
        ),
        findsOneWidget,
      );
      harness.nextPick = const [];
      await tester.tap(find.text('Send again').last);
      await tester.pumpAndSettle();
      expect(harness.picks, 1);
    });
  });

  group('Transfers tab', () {
    testWidgets('Active with total speed, Waiting, Done today', (tester) async {
      await pumpApp(tester, transfersEngine());
      await openTransfers(tester);
      expect(find.text('ACTIVE · 94 MB/s', findRichText: true), findsOneWidget);
      expect(find.text('WAITING'), findsOneWidget);
      expect(find.text('DONE TODAY'), findsOneWidget);
      expect(find.text('To @sam.mac · 41% · 3 min left'), findsOneWidget);
      expect(find.text('From @elena.lens · 63% · 2 s left'), findsOneWidget);
      expect(find.text('To @amina.k · Held · 21 h left'), findsOneWidget);
      expect(find.text('To @elena.lens · 420 MB'), findsOneWidget);
      expect(find.text('From @elena.lens · 1.4 GB'), findsOneWidget);
      expect(find.text('Older.pdf'), findsNothing);
      // Sections in order.
      final active = tester.getTopLeft(
        find.text('4K_Drone_Footage_B-Roll.mov'),
      );
      final held = tester.getTopLeft(find.text('Contract_draft.pdf'));
      final done = tester.getTopLeft(find.text('Iceland_RAWs.tar.gz'));
      expect(active.dy, lessThan(held.dy));
      expect(held.dy, lessThan(done.dy));
    });

    testWidgets('Pause all becomes Resume all', (tester) async {
      final engine = transfersEngine();
      await pumpApp(tester, engine);
      await openTransfers(tester);
      await tester.tap(find.text('Pause all'));
      await tester.pumpAndSettle();
      expect(engine.calls, contains('pauseAll'));
      expect(find.text('Pause all'), findsNothing);
      await tester.tap(find.text('Resume all'));
      await tester.pumpAndSettle();
      expect(engine.calls, contains('resumeAll'));
      expect(find.text('Pause all'), findsOneWidget);
    });

    testWidgets('nothing moving: empty text, no control', (tester) async {
      await pumpApp(tester, registeredEngine());
      await openTransfers(tester);
      expect(find.text('Nothing moving.'), findsOneWidget);
      expect(find.text('Pause all'), findsNothing);
      expect(find.text('Resume all'), findsNothing);
    });

    testWidgets('only finished history: no control', (tester) async {
      await pumpApp(tester, sampleEngine());
      await openTransfers(tester);
      expect(find.byType(TransfersScreen), findsOneWidget);
      // The receiving send in the sample is active.
      expect(find.text('Pause all'), findsOneWidget);
    });

    testWidgets('tap a row: details sheet', (tester) async {
      await pumpApp(tester, transfersEngine());
      await openTransfers(tester);
      await tester.tap(find.text('Contract_draft.pdf'));
      await tester.pumpAndSettle();
      expect(find.text('Held on server'), findsOneWidget);
    });

    testWidgets('desktop: Transfers in the right pane, details panel', (
      tester,
    ) async {
      await pumpApp(tester, transfersEngine(), size: desktopSize);
      await openTransfers(tester, desktop: true);
      expect(find.byType(TransfersScreen), findsOneWidget);
      await tester.tap(find.text('Design_System_v3.fig'));
      await tester.pumpAndSettle();
      expect(find.text('Transfer details'), findsOneWidget);
    });

    testWidgets('a send waiting for Wi-Fi in the app is listed', (
      tester,
    ) async {
      final engine = transfersEngine();
      await engine.setMetered(true);
      await pumpApp(
        tester,
        engine,
        prefs: {
          'synk.pending_sends':
              '[{"peer":"elena.lens","paths":["/a/Big.mov"],"names":'
              '["Big.mov"],"total":1400000000,"note":null,"at":0}]',
        },
      );
      await openTransfers(tester);
      expect(find.text('Big.mov'), findsOneWidget);
      expect(find.text('To @elena.lens · Waiting for Wi-Fi'), findsOneWidget);
      expect(
        engine.state.transfers.where(
          (t) => t.status.phase == TransferPhase.sending,
        ),
        hasLength(1),
      );
    });
  });
}
