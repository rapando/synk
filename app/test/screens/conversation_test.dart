import 'package:desktop_drop/desktop_drop.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/engine/providers.dart';
import 'package:synk/platform/file_picker.dart';
import 'package:synk/components/components.dart';
import 'package:synk/screens/conversation_screen.dart';
import 'package:synk/screens/transfer_details.dart';
import 'package:synk/state/pending_sends.dart';

import '../support/app_host.dart';
import '../support/conversation_fixtures.dart';
import '../support/fixtures.dart';
import '../support/screen_helpers.dart';

const PickedFile _photo = PickedFile(
  path: '/Users/sam/Pictures/Lisbon_2026_very_long_file_name_final.jpg',
  name: 'Lisbon_2026_very_long_file_name_final.jpg',
  size: 4200 * 1000,
);
const PickedFile _video = PickedFile(
  path: '/Users/sam/Movies/Day2.mov',
  name: 'Day2.mov',
  size: 1400 * mb,
);

void main() {
  const tall = Size(390, 2400);

  testWidgets('every file state, notes under the last file, day separators', (
    tester,
  ) async {
    await pumpApp(tester, allStatesConversation(), size: tall);
    await openChatWith(tester, 'elena.lens');

    for (final state in [
      'Delivered',
      'Saved',
      'Expired',
      'Failed',
      'Cancelled',
      'Held · 21 h left',
      'Paused',
      'Waiting for Wi-Fi',
      'Sending',
      'Receiving',
    ]) {
      expect(
        find.textContaining(state, findRichText: true),
        findsWidgets,
        reason: state,
      );
    }
    expect(find.text('Note on the delivered one'), findsOneWidget);
    expect(find.text('Big one, take it on Wi-Fi'), findsOneWidget);
    // The note of a two-file send sits under its second file.
    final note = tester.getTopLeft(find.text('Two photos')).dy;
    final second = tester.getTopLeft(find.text('b_saved_2.jpg')).dy;
    final first = tester.getTopLeft(find.text('b_saved.jpg')).dy;
    expect(first, lessThan(second));
    expect(second, lessThan(note));
    // Oldest first, day separators.
    expect(find.text('Tue 10 Nov'), findsOneWidget);
    expect(find.text('Yesterday'), findsOneWidget);
    expect(find.text('Today'), findsOneWidget);
    expect(
      tester.getTopLeft(find.text('a_delivered.pdf')).dy,
      lessThan(tester.getTopLeft(find.text('j_receiving.mov')).dy),
    );
    // Actions: Send again (expired, failed, cancelled), Download now.
    expect(find.text('Send again'), findsNWidgets(3));
    expect(find.text('Download now'), findsOneWidget);
    expect(find.text('Retry'), findsNothing);
  });

  testWidgets('pause, resume, download now from the bubbles', (tester) async {
    final engine = allStatesConversation();
    await pumpApp(tester, engine, size: tall);
    await openChatWith(tester, 'elena.lens');

    await tester.tap(
      find.descendant(
        of: bubbleOf('i_sending.fig'),
        matching: find.bySemanticsLabel('Pause'),
      ),
    );
    await tester.pumpAndSettle();
    expect(engine.calls, contains('pause:s9'));
    // The engine's next snapshot holds the over-limit download back and the
    // app asks about mobile data once; leave it waiting.
    await dismissMobileDataPrompt(tester);

    await tester.tap(
      find.descendant(
        of: bubbleOf('g_paused.zip'),
        matching: find.bySemanticsLabel('Resume'),
      ),
    );
    await tester.pumpAndSettle();
    expect(engine.calls, contains('resume:s7'));

    await tester.tap(find.text('Download now'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('accept:s8'));
  });

  testWidgets('the mobile-data popup warns, and Download now accepts', (
    tester,
  ) async {
    final engine = allStatesConversation();
    await pumpApp(tester, engine, size: tall);
    await openChatWith(tester, 'elena.lens');
    await tester.tap(
      find.descendant(
        of: bubbleOf('i_sending.fig'),
        matching: find.bySemanticsLabel('Pause'),
      ),
    );
    await tester.pumpAndSettle();

    expect(find.textContaining('on mobile data?'), findsOneWidget);
    expect(find.text('This will use your mobile data.'), findsOneWidget);
    await tester.tap(find.widgetWithText(FilledButton, 'Download now'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('accept:s8'));
    expect(find.textContaining('on mobile data?'), findsNothing);
  });

  testWidgets('send again: by the engine, or pick the files again', (
    tester,
  ) async {
    final engine = allStatesConversation();
    final harness = await pumpApp(tester, engine, size: tall);
    await openChatWith(tester, 'elena.lens');

    // Expired, the engine still has the files.
    await tester.tap(
      find.descendant(
        of: bubbleOf('c_expired.zip'),
        matching: find.text('Send again'),
      ),
    );
    await tester.pumpAndSettle();
    expect(engine.calls, contains('sendAgain:s3'));
    await dismissMobileDataPrompt(tester);

    // Failed and not allowed: the picker opens and a toast explains.
    harness.nextPick = const [_photo];
    final failedAgain = find.descendant(
      of: bubbleOf('d_failed.mov'),
      matching: find.text('Send again'),
    );
    await tester.tap(failedAgain);
    await tester.pump();
    expect(find.text('Pick the files again to resend.'), findsOneWidget);
    await tester.pumpAndSettle();
    expect(harness.picks, 1);
    expect(find.text('Add a note'), findsOneWidget);
  });

  testWidgets('pick, tray, note, send', (tester) async {
    final engine = onlineConversation();
    final harness = await pumpApp(tester, engine);
    await openChatWith(tester, 'elena.lens');
    expect(find.text('Send to @elena.lens'), findsOneWidget);

    // Send does nothing without files.
    await tester.tap(find.bySemanticsLabel('Send'));
    await tester.pumpAndSettle();
    expect(engine.calls.where((c) => c.startsWith('send:')), isEmpty);

    harness.nextPick = const [_photo, _video];
    await tester.tap(find.bySemanticsLabel('Attach files'));
    await tester.pumpAndSettle();
    expect(trayFile(_photo.name), findsOneWidget);
    expect(find.text('4.2 MB'), findsOneWidget);
    expect(find.text('1.4 GB'), findsWidgets);

    // Remove one, add a note; the counter shows after 400 characters.
    await tester.tap(find.bySemanticsLabel('Remove ${_video.name}'));
    await tester.pumpAndSettle();
    expect(trayFile(_video.name), findsNothing);
    await tester.enterText(find.byType(TextField), 'x' * 450);
    await tester.pump();
    expect(find.text('450/500'), findsOneWidget);
    await tester.enterText(find.byType(TextField), 'y' * 600);
    await tester.pump();
    expect(find.text('500/500'), findsOneWidget);
    await tester.enterText(find.byType(TextField), 'From the trip');
    await tester.pump();
    expect(find.text('13/500'), findsNothing);

    await tester.tap(find.bySemanticsLabel('Send'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('send:elena.lens'));
    final sent = engine.state.transfers.last;
    expect(sent.note, 'From the trip');
    expect(sent.files.single.name, _photo.name);
    // The tray is cleared and the new file shows in the conversation.
    expect(find.text('Add a note'), findsNothing);
    // A name too long for the bubble is shortened in the middle; the status
    // line stays whole.
    expect(
      find.bySemanticsLabel(RegExp(RegExp.escape(_photo.name))),
      findsOneWidget,
    );
    expect(
      find.byWidgetPredicate(
        (w) =>
            w is Text &&
            (w.data ?? '').startsWith('Lisbon_2026') &&
            (w.data ?? '').contains('…') &&
            (w.data ?? '').endsWith('.jpg'),
      ),
      findsOneWidget,
    );
  });

  testWidgets('a key-changed contact: rose banner, composer disabled', (
    tester,
  ) async {
    final harness = await pumpApp(tester, sampleEngine());
    await openChatWith(tester, 'noor');
    expect(
      find.text('Key changed. Check with @noor before sending.'),
      findsWidgets,
    );
    await tester.tap(find.text('Send to @noor'), warnIfMissed: false);
    await tester.tap(
      find.bySemanticsLabel('Attach files'),
      warnIfMissed: false,
    );
    await tester.pumpAndSettle();
    expect(harness.picks, 0);
  });

  testWidgets('offline: banner, Offline header', (tester) async {
    await pumpApp(tester, offlineConversation());
    await openChatWith(tester, 'amina.k');
    expect(
      find.text('No connection. Transfers resume on their own.'),
      findsOneWidget,
    );
    expect(find.text('Offline'), findsOneWidget);
  });

  testWidgets('header says Direct, Relayed', (tester) async {
    final engine = onlineConversation();
    await pumpApp(tester, engine);
    await openChatWith(tester, 'elena.lens');
    expect(find.text('Direct'), findsOneWidget);
    engine.simulateRoute('c3', TransferRoute.relayed);
    await tester.pumpAndSettle();
    expect(find.text('Relayed'), findsOneWidget);
  });

  group('mobile data over 100 MB', () {
    Future<(FakeEngine, AppHarness)> pickBig(WidgetTester tester) async {
      final engine = onlineConversation();
      await engine.setMetered(true);
      final harness = await pumpApp(tester, engine);
      await openChatWith(tester, 'elena.lens');
      harness.nextPick = const [_video];
      await tester.tap(find.bySemanticsLabel('Attach files'));
      await tester.pumpAndSettle();
      await tester.tap(find.bySemanticsLabel('Send'));
      await tester.pumpAndSettle();
      expect(find.text('Send 1.4 GB on mobile data?'), findsOneWidget);
      return (engine, harness);
    }

    testWidgets('Send now sends at once', (tester) async {
      final (engine, _) = await pickBig(tester);
      await tester.tap(find.text('Send now'));
      await tester.pumpAndSettle();
      expect(engine.calls, contains('send:elena.lens'));
    });

    testWidgets('Wait for Wi-Fi queues the send until Wi-Fi', (tester) async {
      final (engine, _) = await pickBig(tester);
      await tester.tap(find.text('Wait for Wi-Fi'));
      await tester.pumpAndSettle();
      expect(engine.calls.where((c) => c.startsWith('send:')), isEmpty);
      final container = containerOf(tester);
      expect(container.read(pendingSendsProvider).value, hasLength(1));

      await container.read(engineLifecycleProvider).setMetered(false);
      await tester.pumpAndSettle();
      expect(engine.calls, contains('send:elena.lens'));
      expect(container.read(pendingSendsProvider).value, isEmpty);
    });

    testWidgets('small sends just go', (tester) async {
      final engine = onlineConversation();
      await engine.setMetered(true);
      final harness = await pumpApp(tester, engine);
      await openChatWith(tester, 'elena.lens');
      harness.nextPick = const [_photo];
      await tester.tap(find.bySemanticsLabel('Attach files'));
      await tester.pumpAndSettle();
      await tester.tap(find.bySemanticsLabel('Send'));
      await tester.pumpAndSettle();
      expect(find.textContaining('mobile data'), findsNothing);
      expect(engine.calls, contains('send:elena.lens'));
    });
  });

  testWidgets('long press: delete a finished send from history', (
    tester,
  ) async {
    final engine = onlineConversation();
    await pumpApp(tester, engine);
    await openChatWith(tester, 'elena.lens');
    await tester.longPress(find.text('Iceland_RAWs.tar.gz'));
    await tester.pumpAndSettle();
    expect(find.text('Pause'), findsNothing);
    await tester.tap(find.text('Delete from history'));
    await tester.pumpAndSettle();
    expect(find.text('Delete from history?'), findsOneWidget);
    await tester.tap(find.text('Delete'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('deleteHistory'));
    expect(find.text('Iceland_RAWs.tar.gz'), findsNothing);
  });

  testWidgets('long press: Share a saved file (Android), Pause a moving one', (
    tester,
  ) async {
    final engine = onlineConversation();
    final harness = await pumpApp(tester, engine);
    await openChatWith(tester, 'elena.lens');
    await tester.longPress(find.text('Cinematic_Roll_04.mov'));
    await tester.pumpAndSettle();
    expect(find.text('Open'), findsNothing);
    await tester.tap(find.text('Share'));
    await tester.pumpAndSettle();
    expect(harness.files.calls, [
      'share:/Users/sam/Downloads/Synk/Cinematic_Roll_04.mov',
    ]);

    await tester.longPress(find.text('Design_System_v3.fig'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Pause'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('pause:c3'));
  });

  group('desktop', () {
    testWidgets('empty pane, then a chat', (tester) async {
      await pumpApp(tester, onlineConversation(), size: desktopSize);
      expect(find.text('Pick a chat to send files.'), findsOneWidget);
      await openChatWith(tester, 'elena.lens');
      expect(find.byType(ConversationScreen), findsOneWidget);
      expect(find.text('Pick a chat to send files.'), findsNothing);
    });

    testWidgets('details open as a panel and close', (tester) async {
      await pumpApp(tester, onlineConversation(), size: desktopSize);
      await openChatWith(tester, 'elena.lens');
      await tester.tap(find.text('Design_System_v3.fig'));
      await tester.pumpAndSettle();
      expect(find.text('Transfer details'), findsOneWidget);
      expect(find.text('63%'), findsOneWidget);
      await tester.tap(find.bySemanticsLabel('Close'));
      await tester.pumpAndSettle();
      expect(find.text('Transfer details'), findsNothing);
    });

    testWidgets('details beside the conversation while it keeps 480 px', (
      tester,
    ) async {
      await pumpApp(tester, onlineConversation(), size: desktopSize);
      await openChatWith(tester, 'elena.lens');
      await tester.tap(find.text('Design_System_v3.fig'));
      await tester.pumpAndSettle();
      expect(find.byType(TransferDetailsPanel), findsOneWidget);
      expect(_sheetBarrier, findsNothing);
      final conversation = tester.getSize(find.byType(ConversationScreen));
      final panel = tester.getSize(find.byType(TransferDetailsPanel));
      expect(conversation.width - panel.width, greaterThanOrEqualTo(480));
    });

    testWidgets('details cover a narrower conversation as a sheet', (
      tester,
    ) async {
      // The smallest macOS window: the pane is 750 px, 410 px beside the
      // panel.
      await pumpApp(tester, onlineConversation(), size: const Size(1000, 680));
      await openChatWith(tester, 'elena.lens');
      await tester.tap(find.text('Design_System_v3.fig'));
      await tester.pumpAndSettle();
      expect(find.text('Transfer details'), findsOneWidget);
      expect(_sheetBarrier, findsOneWidget);
      // The conversation keeps the whole pane under the sheet.
      final pane = tester.getSize(find.byType(ConversationScreen));
      final composer = find.descendant(
        of: find.byType(ConversationScreen),
        matching: find.byType(Composer),
      );
      expect(tester.getSize(composer).width, pane.width);
      // A click outside the sheet closes it.
      await tester.tapAt(
        tester.getTopLeft(find.byType(ConversationScreen)) +
            const Offset(40, 300),
      );
      await tester.pumpAndSettle();
      expect(find.text('Transfer details'), findsNothing);
      expect(_sheetBarrier, findsNothing);
    });

    testWidgets('dropped files go to the tray', (tester) async {
      await pumpApp(
        tester,
        onlineConversation(),
        size: desktopSize,
        macOS: true,
      );
      await openChatWith(tester, 'elena.lens');
      final target = tester.widget<DropTarget>(find.byType(DropTarget));
      target.onDragEntered!(
        DropEventDetails(
          localPosition: Offset.zero,
          globalPosition: Offset.zero,
        ),
      );
      await tester.pump();
      expect(find.text('Drop to send to @elena.lens'), findsOneWidget);
      target.onDragDone!(
        DropDoneDetails(
          files: [_FakeDropItem('/tmp/drop.txt', 'drop.txt', 12)],
          localPosition: Offset.zero,
          globalPosition: Offset.zero,
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Drop to send to @elena.lens'), findsNothing);
      expect(trayFile('drop.txt'), findsOneWidget);
      expect(find.text('Add a note'), findsOneWidget);
    });
  });
}

/// The scrim of Transfer details shown as a sheet over the conversation.
final _sheetBarrier = find.descendant(
  of: find.byType(ConversationScreen),
  matching: find.byType(ModalBarrier),
);

class _FakeDropItem extends DropItem {
  _FakeDropItem(super.path, this._name, this._length);

  final String _name;
  final int _length;

  @override
  String get name => _name;

  @override
  Future<int> length() async => _length;
}

/// "Wait for Wi-Fi" on the mobile-data popup, if it is up.
Future<void> dismissMobileDataPrompt(WidgetTester tester) async {
  final wait = find.widgetWithText(TextButton, 'Wait for Wi-Fi');
  if (wait.evaluate().isEmpty) return;
  await tester.tap(wait);
  await tester.pumpAndSettle();
}
