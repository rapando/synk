import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/screens/add_person_screen.dart';
import 'package:synk/screens/invite_confirmation_screen.dart';

import '../support/app_host.dart';

Future<void> _openAddPerson(WidgetTester tester) async {
  await tester.tap(find.text('Add a person'));
  await tester.pumpAndSettle();
  expect(find.byType(AddPersonScreen), findsOneWidget);
}

Finder _field(String hint) =>
    find.ancestor(of: find.text(hint), matching: find.byType(TextField));

void main() {
  testWidgets('add by username: waiting, then cancel', (tester) async {
    final engine = registeredEngine();
    await pumpApp(tester, engine);
    await _openAddPerson(tester);

    await tester.enterText(_field('@username'), 'juma.w');
    await tester.pump();
    await tester.tap(find.text('Add'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('addContact:juma.w'));
    expect(
      find.text('You are connected once they add you too.'),
      findsOneWidget,
    );
    expect(find.text('WAITING'), findsOneWidget);
    expect(find.text('@juma.w'), findsOneWidget);
    expect(find.text('Waiting for them to add you'), findsOneWidget);

    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('removeContact:juma.w'));
    expect(find.text('@juma.w'), findsNothing);
  });

  testWidgets('add by username: connected at once', (tester) async {
    final engine = registeredEngine()..mutualAdds.add('bob');
    await pumpApp(tester, engine);
    await _openAddPerson(tester);
    await tester.enterText(_field('@username'), '@bob');
    await tester.pump();
    await tester.tap(find.text('Add'));
    await tester.pump();
    expect(find.text('Connected with @bob'), findsOneWidget);
    expect(engine.state.contacts.byUsername('bob'), isNotNull);
  });

  testWidgets('add by username: engine errors as sentences', (tester) async {
    final engine = registeredEngine();
    await pumpApp(tester, engine);
    await _openAddPerson(tester);
    engine.failNext = const EngineError(
      EngineErrorCode.rateLimited,
      'too many requests',
    );
    await tester.enterText(_field('@username'), 'bob');
    await tester.pump();
    await tester.tap(find.text('Add'));
    await tester.pumpAndSettle();
    expect(find.text('Too many requests.'), findsOneWidget);
  });

  testWidgets('invite link: share, note, cancel link', (tester) async {
    final engine = registeredEngine();
    final h = await pumpApp(tester, engine);
    await _openAddPerson(tester);
    expect(engine.calls, contains('createInvite'));
    expect(find.text('https://synk.example/i/token-1'), findsOneWidget);
    expect(find.text('Works once. Expires in 7 days.'), findsOneWidget);

    await tester.tap(find.text('Share invite link'));
    await tester.pumpAndSettle();
    expect(h.shared, ['https://synk.example/i/token-1']);

    await tester.tap(find.text('Cancel link'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('cancelInvite:invite-1'));
    expect(find.text('https://synk.example/i/token-2'), findsOneWidget);
  });

  testWidgets('paste a link → confirmation → connect as my device', (
    tester,
  ) async {
    final engine = registeredEngine();
    engine.invitesFromOthers['synk://i/abc'] = 'nia';
    await pumpApp(tester, engine);
    await _openAddPerson(tester);

    await tester.enterText(_field('Paste an invite link'), 'synk://i/abc');
    await tester.pump();
    await tester.tap(find.text('Open'));
    await tester.pumpAndSettle();
    expect(find.byType(InviteConfirmationScreen), findsOneWidget);
    expect(find.text('Connect with @nia?'), findsOneWidget);
    expect(
      find.text('You will be able to send each other files.'),
      findsOneWidget,
    );

    await tester.tap(find.bySemanticsLabel('This is my device'));
    await tester.pump();
    await tester.tap(find.text('Connect'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('acceptInvite'));
    expect(engine.calls, contains('setMyDevice:nia:true'));
    expect(find.byType(InviteConfirmationScreen), findsNothing);
    expect(engine.state.contacts.byUsername('nia')!.isMine, isTrue);
  });

  for (final (message, code, text) in [
    (
      'server answered 409 Conflict: invite already used',
      EngineErrorCode.inviteUnavailable,
      'This link was already used.',
    ),
    (
      'server answered 410 Expired: invite expired',
      EngineErrorCode.inviteUnavailable,
      'This link has expired. Ask for a new one.',
    ),
    (
      'server answered 400 BadRequest: you cannot accept your own invite',
      EngineErrorCode.invalidArgument,
      'This is your own link.',
    ),
    (
      'server answered 404 NotFound',
      EngineErrorCode.inviteUnavailable,
      "This link doesn't work. Ask for a new one.",
    ),
  ]) {
    testWidgets('invite error: $text', (tester) async {
      final engine = registeredEngine();
      await pumpApp(tester, engine);
      engine.failNext = EngineError(code, message);
      openInviteLink(tester, 'synk://i/xyz');
      await tester.pumpAndSettle();
      expect(find.text(text), findsOneWidget);
      expect(find.text('Connect'), findsNothing);
      await tester.tap(find.text('Not now'));
      await tester.pumpAndSettle();
      expect(find.byType(InviteConfirmationScreen), findsNothing);
    });
  }

  testWidgets('a link opened before Set up shows after registering', (
    tester,
  ) async {
    final engine = unregisteredEngine();
    engine.invitesFromOthers['synk://i/abc'] = 'nia';
    await pumpApp(tester, engine);
    openInviteLink(tester, 'synk://i/abc');
    await tester.pumpAndSettle();
    expect(find.text('Pick a username'), findsOneWidget);

    await tester.enterText(find.byType(TextField), 'sam');
    await tester.pump();
    await tester.tap(find.text('Continue with fingerprint'));
    await tester.pumpAndSettle();
    expect(find.text('Connect with @nia?'), findsOneWidget);
    await tester.tap(find.text('Connect'));
    await tester.pumpAndSettle();
    expect(find.text('@nia'), findsOneWidget);
  });
}
