import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/platform/file_picker.dart';
import 'package:synk/platform/send_sources.dart';
import 'package:synk/platform/synk_platform.dart';

import '../support/app_host.dart';
import '../support/conversation_fixtures.dart';
import '../support/fake_platform.dart';
import '../support/screen_helpers.dart';

const PickedFile _heic = PickedFile(
  path: '/var/app/outgoing/u1/IMG_0042.HEIC',
  name: 'IMG_0042.HEIC',
  size: 3 * 1000 * 1000,
);
const PickedFile _mov = PickedFile(
  path: '/var/app/outgoing/u2/IMG_0043.MOV',
  name: 'IMG_0043.MOV',
  size: 1500 * 1000 * 1000,
);

/// The picker's answer arrives after a few event-loop turns.
Future<void> pickDone(WidgetTester tester) async {
  await tester.pumpAndSettle();
  await tester.runAsync(() => Future<void>.delayed(Duration.zero));
  await tester.pumpAndSettle();
}

void main() {
  Future<AppHarness> open(WidgetTester tester, {bool photos = true}) async {
    final harness = await pumpApp(
      tester,
      onlineConversation(),
      photoPicker: photos,
    );
    await openChatWith(tester, 'elena.lens');
    return harness;
  }

  testWidgets('phones: attach offers Photos and videos and Files', (
    tester,
  ) async {
    final harness = await open(tester);
    harness.nextPick = const [_heic];
    await tester.tap(find.bySemanticsLabel('Attach files'));
    await tester.pumpAndSettle();
    expect(find.text('Photos and videos'), findsOneWidget);
    expect(find.text('Files'), findsOneWidget);
    expect(harness.picks, 0);

    await tester.tap(find.text('Files'));
    await tester.pumpAndSettle();
    expect(harness.picks, 1);
    expect(harness.platform.mediaPicks, 0);
    expect(trayFile('IMG_0042.HEIC'), findsOneWidget);
  });

  testWidgets('desktop: attach opens the file picker only', (tester) async {
    final harness = await open(tester, photos: false);
    await tester.tap(find.bySemanticsLabel('Attach files'));
    await tester.pumpAndSettle();
    expect(find.text('Photos and videos'), findsNothing);
    expect(harness.picks, 1);
  });

  testWidgets('picked media land in the tray with their original names', (
    tester,
  ) async {
    final harness = await open(tester);
    harness.platform.nextMedia = const MediaPick(files: [_heic, _mov]);
    await tester.tap(find.bySemanticsLabel('Attach files'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Photos and videos'));
    await pickDone(tester);
    expect(harness.platform.mediaPicks, 1);
    expect(trayFile('IMG_0042.HEIC'), findsOneWidget);
    expect(trayFile('IMG_0043.MOV'), findsOneWidget);
    // The extension stays locked for the rename field.
    await tester.tap(find.bySemanticsLabel('Rename IMG_0042.HEIC'));
    await tester.pumpAndSettle();
    expect(find.text('.HEIC'), findsOneWidget);
  });

  testWidgets('a big video shows Preparing, and Cancel stops it', (
    tester,
  ) async {
    final harness = await open(tester);
    harness.platform.mediaGate = Completer<void>();
    harness.platform.nextMedia = const MediaPick(files: [_mov]);
    await tester.tap(find.bySemanticsLabel('Attach files'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Photos and videos'));
    await pickDone(tester);
    expect(find.text('Preparing'), findsOneWidget);

    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(harness.platform.cancelledPicks, 1);
    expect(find.text('Preparing'), findsNothing);
    expect(trayFile('IMG_0043.MOV'), findsNothing);
  });

  testWidgets('not enough space: a clear sentence and nothing picked', (
    tester,
  ) async {
    final harness = await open(tester);
    harness.platform.nextMedia = const MediaPick(
      problem: MediaProblem.lowSpace,
    );
    await tester.tap(find.bySemanticsLabel('Attach files'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Photos and videos'));
    await pickDone(tester);
    expect(
      find.text(
        'Not enough free space to prepare these files. '
        'Free up some space and try again.',
      ),
      findsOneWidget,
    );
    expect(find.bySemanticsLabel('Remove IMG_0042.HEIC'), findsNothing);
  });

  test('staged media stay until their send ends, then are released', () async {
    SharedPreferences.setMockInitialValues({});
    final platform = FakeSynkPlatform();
    var now = testNow;
    final sources = SendSources(
      platform: platform,
      macOS: false,
      iOS: true,
      clock: () => now,
    );
    await sources.sent('t1', [_mov.path]);
    now = testNow.add(const Duration(hours: 1));

    final live = send16(
      't1',
      'elena.lens',
      direction: TransferDirection.outgoing,
      phase: TransferPhase.paused,
      files: const [('IMG_0043.MOV', 10)],
      at: testNow,
    );
    await sources.prune([live], {});
    expect(platform.prunes.last.keep, {_mov.path});
    expect(platform.prunes.last.release, isEmpty);

    final done = send16(
      't1',
      'elena.lens',
      direction: TransferDirection.outgoing,
      phase: TransferPhase.delivered,
      files: const [('IMG_0043.MOV', 10)],
      at: testNow,
    );
    await sources.prune([done], {});
    expect(platform.prunes.last.keep, isEmpty);
    expect(platform.prunes.last.release, {_mov.path});
  });
}
