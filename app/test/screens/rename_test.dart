import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/platform/file_picker.dart';

import '../support/app_host.dart';
import '../support/conversation_fixtures.dart';
import '../support/screen_helpers.dart';

const PickedFile _photo = PickedFile(
  path: '/Users/sam/Pictures/IMG_4021.jpg',
  name: 'IMG_4021.jpg',
  size: 4200 * 1000,
);

Finder get _nameField => find.byType(TextField).first;

void main() {
  Future<dynamic> openTray(WidgetTester tester) async {
    final engine = onlineConversation();
    final harness = await pumpApp(tester, engine);
    await openChatWith(tester, 'elena.lens');
    harness.nextPick = const [_photo];
    await tester.tap(find.bySemanticsLabel('Attach files'));
    await tester.pumpAndSettle();
    return engine;
  }

  Future<void> edit(WidgetTester tester, String text) async {
    await tester.tap(find.bySemanticsLabel('Rename IMG_4021.jpg'));
    await tester.pumpAndSettle();
    await tester.enterText(_nameField, text);
    await tester.pump();
  }

  testWidgets('the name is edited without its extension, which stays fixed', (
    tester,
  ) async {
    final engine = await openTray(tester);
    expect(find.byType(TextField), findsOneWidget, reason: 'only the note');
    await tester.tap(find.bySemanticsLabel('Rename IMG_4021.jpg'));
    await tester.pumpAndSettle();

    // The field holds the stem; the extension is plain text beside it.
    expect(tester.widget<TextField>(_nameField).controller!.text, 'IMG_4021');
    expect(find.text('.jpg'), findsOneWidget);
    expect(
      find.bySemanticsLabel('New name for IMG_4021.jpg, without the extension'),
      findsOneWidget,
    );
    expect(
      find.bySemanticsLabel('Extension .jpg, cannot be changed'),
      findsOneWidget,
    );
    expect(
      tester.getSize(find.bySemanticsLabel('Remove IMG_4021.jpg')).height,
      greaterThanOrEqualTo(44),
    );

    // Typing a dot does not touch the locked extension.
    await tester.enterText(_nameField, 'Holiday.png');
    await tester.pump();
    await tester.testTextInput.receiveAction(TextInputAction.done);
    await tester.pumpAndSettle();
    expect(find.byType(TextField), findsOneWidget, reason: 'edit closed');
    expect(trayFile('Holiday.png.jpg'), findsOneWidget);

    await tester.tap(find.bySemanticsLabel('Rename Holiday.png.jpg'));
    await tester.pumpAndSettle();
    await tester.enterText(_nameField, 'Holiday');
    await tester.testTextInput.receiveAction(TextInputAction.done);
    await tester.pumpAndSettle();

    await tester.tap(find.bySemanticsLabel('Send'));
    await tester.pumpAndSettle();
    expect(engine.sendNames.single, ['Holiday.jpg']);
    // The conversation shows the name the receiver sees.
    expect(find.text('Holiday.jpg'), findsWidgets);
    expect(engine.state.transfers.last.files.single.name, 'Holiday.jpg');
    expect(find.text('IMG_4021.jpg'), findsNothing);
  });

  testWidgets('an unedited file is sent under its own name', (tester) async {
    final engine = await openTray(tester);
    await tester.tap(find.bySemanticsLabel('Send'));
    await tester.pumpAndSettle();
    expect(engine.sendNames.single, [null]);
    expect(engine.state.transfers.last.files.single.name, 'IMG_4021.jpg');
  });

  testWidgets('invalid names show a sentence and cannot be sent', (
    tester,
  ) async {
    final engine = await openTray(tester);
    final cases = {
      '': 'Give the file a name.',
      '   ': 'Give the file a name.',
      'a/b':
          "That name can't be used. Leave out slashes and control characters.",
      r'a\b':
          "That name can't be used. Leave out slashes and control characters.",
      'a\u0007b':
          "That name can't be used. Leave out slashes and control characters.",
      'x' * 300: 'That name is too long.',
    };
    await tester.tap(find.bySemanticsLabel('Rename IMG_4021.jpg'));
    await tester.pumpAndSettle();
    for (final c in cases.entries) {
      await tester.enterText(_nameField, c.key);
      await tester.pump();
      expect(find.text(c.value), findsOneWidget, reason: c.key);
      // Done does not close the field, and Send does nothing.
      await tester.testTextInput.receiveAction(TextInputAction.done);
      await tester.pump();
      expect(find.text(c.value), findsOneWidget);
      await tester.tap(find.bySemanticsLabel('Send'));
      await tester.pumpAndSettle();
      expect(engine.sendNames, isEmpty, reason: c.key);
    }
    // Correcting the name clears the message and allows the send.
    await tester.enterText(_nameField, 'Fixed');
    await tester.pump();
    expect(find.textContaining("can't be used"), findsNothing);
    await tester.tap(find.bySemanticsLabel('Send'));
    await tester.pumpAndSettle();
    expect(engine.sendNames.single, ['Fixed.jpg']);
  });

  testWidgets('a name left invalid stays open with its message', (
    tester,
  ) async {
    await openTray(tester);
    await edit(tester, '');
    await tester.tap(find.byType(TextField).last);
    await tester.pumpAndSettle();
    expect(find.text('Give the file a name.'), findsOneWidget);
  });
}
