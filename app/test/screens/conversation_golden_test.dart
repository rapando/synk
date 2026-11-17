@Tags(['golden'])
library;

import 'package:desktop_drop/desktop_drop.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/app.dart';

import '../support/app_host.dart';
import '../support/conversation_fixtures.dart';
import '../support/screen_helpers.dart';

/// Task 16 screen goldens at phone (390×844) and desktop (1280×800) size:
/// Conversation online and offline, Transfer details (active, finished),
/// Transfers, the desktop empty pane, the desktop details panel, and the
/// drop overlay. Written to `goldens/screens/<name>_<phone|desktop>.png`.
void main() {
  const sizes = {'phone': phoneSize, 'desktop': desktopSize};

  Future<void> golden(WidgetTester tester, String name) async {
    await tester.pumpAndSettle();
    await expectLater(
      find.byType(SynkApp),
      matchesGoldenFile('goldens/screens/$name.png'),
    );
  }

  for (final MapEntry(key: label, value: size) in sizes.entries) {
    final desktop = size == desktopSize;

    testWidgets('Conversation online, $label', (tester) async {
      await pumpApp(
        tester,
        onlineConversation(),
        size: size,
        platform: iosOnPhone(size),
      );
      await openChatWith(tester, 'elena.lens');
      await golden(tester, 'conversation_online_$label');
    });

    testWidgets('Conversation offline, $label', (tester) async {
      await pumpApp(
        tester,
        offlineConversation(),
        size: size,
        platform: iosOnPhone(size),
      );
      await openChatWith(tester, 'amina.k');
      await golden(tester, 'conversation_offline_$label');
    });

    testWidgets('Transfer details active, $label', (tester) async {
      await pumpApp(
        tester,
        onlineConversation(),
        size: size,
        platform: iosOnPhone(size),
      );
      await openChatWith(tester, 'elena.lens');
      await tester.tap(find.text('Design_System_v3.fig'));
      await golden(tester, 'details_active_$label');
    });

    testWidgets('Transfer details finished, $label', (tester) async {
      await pumpApp(
        tester,
        onlineConversation(),
        size: size,
        platform: iosOnPhone(size),
        macOS: desktop,
      );
      await openChatWith(tester, 'elena.lens');
      await tester.tap(find.text('Cinematic_Roll_04.mov'));
      await golden(tester, 'details_finished_$label');
    });

    testWidgets('Transfers, $label', (tester) async {
      await pumpApp(
        tester,
        transfersEngine(),
        size: size,
        platform: iosOnPhone(size),
      );
      await tester.tap(find.textContaining(desktop ? 'active' : 'Transfers'));
      await golden(tester, 'transfers_$label');
    });

    testWidgets('Composer tray, $label', (tester) async {
      final harness = await pumpApp(
        tester,
        onlineConversation(),
        size: size,
        platform: iosOnPhone(size),
      );
      await openChatWith(tester, 'elena.lens');
      harness.nextPick = const [
        PickedFileFixture.photo,
        PickedFileFixture.video,
      ];
      await tester.tap(find.bySemanticsLabel('Attach files'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField), 'From the trip');
      await golden(tester, 'composer_tray_$label');
    });
  }

  testWidgets('Empty pane, desktop', (tester) async {
    await pumpApp(tester, onlineConversation(), size: desktopSize);
    await golden(tester, 'empty_pane_desktop');
  });

  testWidgets('Drop overlay, desktop', (tester) async {
    await pumpApp(tester, onlineConversation(), size: desktopSize, macOS: true);
    await openChatWith(tester, 'elena.lens');
    tester.widget<DropTarget>(find.byType(DropTarget)).onDragEntered!(
      DropEventDetails(localPosition: Offset.zero, globalPosition: Offset.zero),
    );
    await golden(tester, 'drop_overlay_desktop');
  });
}
