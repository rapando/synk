@Tags(['golden'])
library;

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/app.dart';
import 'package:synk/platform/file_picker.dart';

import '../support/album_fixtures.dart';
import '../support/app_host.dart';
import '../support/screen_helpers.dart';

/// Phone goldens for albums, written to `goldens/screens/<name>.png`.
void main() {
  Future<void> golden(WidgetTester tester, String name) async {
    await tester.pumpAndSettle();
    await expectLater(
      find.byType(SynkApp),
      matchesGoldenFile('goldens/screens/$name.png'),
    );
  }

  testWidgets('Chats with albums', (tester) async {
    await pumpApp(
      tester,
      albumsEngine(),
      size: phoneSize,
      platform: iosOnPhone(phoneSize),
    );
    await golden(tester, 'albums_chats_phone');
  });

  testWidgets('Album screen', (tester) async {
    await pumpApp(
      tester,
      albumsEngine(transfers: familyFiles()),
      size: phoneSize,
      platform: iosOnPhone(phoneSize),
    );
    await tester.tap(find.text('Family'));
    await golden(tester, 'album_screen_phone');
  });

  testWidgets('Album screen, empty', (tester) async {
    await pumpApp(
      tester,
      albumsEngine(),
      size: phoneSize,
      platform: iosOnPhone(phoneSize),
    );
    await tester.tap(find.text('Family'));
    await golden(tester, 'album_screen_empty_phone');
  });

  testWidgets('Composer tray with album chip', (tester) async {
    final harness = await pumpApp(
      tester,
      albumsEngine(),
      size: phoneSize,
      platform: iosOnPhone(phoneSize),
    );
    await openChatWith(tester, 'dad');
    harness.nextPick = const [
      PickedFile(path: '/p/IMG_0412.jpg', name: 'IMG_0412.jpg', size: 4000000),
      PickedFile(path: '/p/Recipe.pdf', name: 'Recipe.pdf', size: 2000000),
    ];
    await tester.tap(find.bySemanticsLabel('Attach files'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Add to album'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Family'));
    await golden(tester, 'album_composer_chip_phone');
  });

  testWidgets('New album sheet', (tester) async {
    await pumpApp(
      tester,
      albumsEngine(),
      size: phoneSize,
      platform: iosOnPhone(phoneSize),
    );
    await tester.tap(find.text('New album'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(EditableText).last, 'Weekend');
    await tester.tap(find.text('@dad').last);
    await golden(tester, 'album_new_sheet_phone');
  });

  testWidgets('Pin limit message', (tester) async {
    await pumpApp(
      tester,
      albumsEngine(),
      size: phoneSize,
      platform: iosOnPhone(phoneSize),
    );
    await tester.longPress(find.text('Recipes'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Pin'));
    await golden(tester, 'album_pin_limit_phone');
  });
}
