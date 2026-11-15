import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/components/components.dart';
import 'package:synk/screens/add_person_screen.dart';
import 'package:synk/screens/conversation_screen.dart';

import '../support/app_host.dart';
import '../support/fixtures.dart';

void main() {
  testWidgets('empty Chats offers Add a person', (tester) async {
    await pumpApp(tester, registeredEngine());
    expect(find.text('No one here yet'), findsOneWidget);
    expect(
      find.text('Add someone by username or send them an invite link.'),
      findsOneWidget,
    );
    await tester.tap(find.text('Add a person'));
    await tester.pumpAndSettle();
    expect(find.byType(AddPersonScreen), findsOneWidget);
  });

  testWidgets('devices on top, people with their last file', (tester) async {
    await pumpApp(tester, sampleEngine());
    expect(find.text('MY DEVICES'), findsOneWidget);
    expect(find.text('PEOPLE'), findsOneWidget);
    expect(find.text('@sam.mac'), findsOneWidget);
    expect(find.text('Design_System_v3.fig · Receiving · 63%'), findsOneWidget);
    expect(find.text('3 files · Held · 21 h left'), findsOneWidget);
    expect(find.text('build_v4.2.apk · Delivered'), findsOneWidget);
    expect(
      find.text('Key changed. Check with @noor before sending.'),
      findsOneWidget,
    );
    // Row times: now, today, this week.
    expect(find.text('now'), findsOneWidget);
    expect(find.text('14:02'), findsOneWidget);
    expect(find.text('Tue'), findsOneWidget);
    // Newest activity first among people.
    final elena = tester.getTopLeft(find.text('@elena.lens')).dy;
    final chen = tester.getTopLeft(find.text('@chen')).dy;
    expect(elena, lessThan(chen));
  });

  testWidgets('search filters by username', (tester) async {
    await pumpApp(tester, sampleEngine());
    await tester.tap(find.bySemanticsLabel('Search'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField), '@ch');
    await tester.pumpAndSettle();
    expect(find.text('@chen'), findsOneWidget);
    expect(find.text('@elena.lens'), findsNothing);
    expect(find.text('MY DEVICES'), findsNothing);
  });

  testWidgets('long press: mark as my device, remove', (tester) async {
    final engine = sampleEngine();
    await pumpApp(tester, engine);
    await tester.longPress(find.text('@chen'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Mark as my device'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('setMyDevice:chen:true'));
    expect(engine.state.contacts.byUsername('chen')!.isMine, isTrue);

    await tester.longPress(find.text('@sam.mac'));
    await tester.pumpAndSettle();
    expect(find.text('Unmark'), findsOneWidget);
    await tester.tap(find.text('Remove'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('removeContact:sam.mac'));
    expect(find.text('@sam.mac'), findsNothing);
  });

  testWidgets('a key-changed contact cannot be marked', (tester) async {
    await pumpApp(tester, sampleEngine());
    await tester.longPress(find.text('@noor'));
    await tester.pumpAndSettle();
    expect(find.text('Mark as my device'), findsNothing);
    expect(find.text('Remove'), findsOneWidget);
  });

  testWidgets('tapping a row opens the conversation', (tester) async {
    await pumpApp(tester, sampleEngine());
    await tester.tap(find.text('@elena.lens'));
    await tester.pumpAndSettle();
    expect(find.byType(ConversationScreen), findsOneWidget);
    expect(find.text('Direct'), findsOneWidget);
    await tester.tap(find.bySemanticsLabel('Back'));
    await tester.pumpAndSettle();
    expect(find.byType(ConversationScreen), findsNothing);
  });

  testWidgets('desktop: sidebar rows open panes', (tester) async {
    await pumpApp(tester, sampleEngine(), size: desktopSize);
    expect(find.text('Chats'), findsOneWidget);
    // The held send to amina.k waits: only the receive from elena.lens moves.
    expect(find.text('1 active'), findsOneWidget);
    await tester.tap(find.text('@elena.lens'));
    await tester.pumpAndSettle();
    expect(find.byType(ConversationScreen), findsOneWidget);
    await tester.tap(find.text('@sam.pixel'));
    await tester.pumpAndSettle();
    expect(find.text('Use mobile data'), findsOneWidget);
    await tester.tap(find.bySemanticsLabel('Add a person'));
    await tester.pumpAndSettle();
    expect(find.byType(AddPersonScreen), findsOneWidget);
  });

  testWidgets('desktop without contacts: the empty state in the right pane', (
    tester,
  ) async {
    await pumpApp(tester, registeredEngine(), size: desktopSize);
    expect(find.text('Pick a chat to send files.'), findsNothing);
    expect(find.text('No one here yet'), findsOneWidget);
    expect(
      find.text('Add someone by username or send them an invite link.'),
      findsOneWidget,
    );
    // The sidebar keeps only its header and bottom rows.
    expect(find.text('Chats'), findsOneWidget);
    expect(find.text('No transfers'), findsOneWidget);
    expect(find.text('@sam.pixel'), findsOneWidget);
    await tester.tap(find.widgetWithText(PrimaryButton, 'Add a person'));
    await tester.pumpAndSettle();
    expect(find.byType(AddPersonScreen), findsOneWidget);
    expect(find.text('No one here yet'), findsNothing);
  });

  testWidgets('desktop with contacts: Pick a chat', (tester) async {
    await pumpApp(tester, sampleEngine(), size: desktopSize);
    expect(find.text('Pick a chat to send files.'), findsOneWidget);
    expect(find.text('No one here yet'), findsNothing);
  });

  testWidgets('desktop Transfers row: waiting sends are not active', (
    tester,
  ) async {
    final engine = sampleEngine();
    await pumpApp(tester, engine, size: desktopSize);
    expect(find.text('1 active'), findsOneWidget);
    await engine.pause('t3');
    await tester.pumpAndSettle();
    expect(find.text('2 waiting'), findsOneWidget);
    expect(find.textContaining('active'), findsNothing);
  });
}
