import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';

import '../support/app_host.dart';
import '../support/screen_helpers.dart';

/// The account status screens (PROTOCOL §8.2 "Account approval"): Waiting for
/// approval, Not approved, Account disabled.
void main() {
  const waitingBody =
      '@sam.pixel is registered. The person running this Synk server needs to '
      'approve it before you can add people or send files.';
  const refusedBody =
      'This account was not approved. Ask the person running this Synk '
      'server.';

  testWidgets('a pending account waits, and the approval opens the app', (
    tester,
  ) async {
    final engine = registeredEngine(account: AccountStatus.pending);
    await pumpApp(tester, engine);
    expect(find.text('Synk'), findsOneWidget);
    expect(find.text('Waiting for approval'), findsOneWidget);
    expect(find.text(waitingBody), findsOneWidget);
    expect(find.text('This screen updates on its own.'), findsOneWidget);
    expect(find.text('Check again'), findsOneWidget);
    expect(find.text('No one here yet'), findsNothing);

    engine.simulateAccountStatus(AccountStatus.approved);
    await tester.pumpAndSettle();
    expect(find.text('Waiting for approval'), findsNothing);
    expect(find.text('No one here yet'), findsOneWidget);
  });

  testWidgets('Check again asks the server', (tester) async {
    final engine = registeredEngine(account: AccountStatus.pending);
    await pumpApp(tester, engine);
    await tester.tap(find.text('Check again'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('checkAccountStatus'));
    expect(find.text('Waiting for approval'), findsOneWidget);

    engine.serverAccountStatus = AccountStatus.approved;
    await tester.tap(find.text('Check again'));
    await tester.pumpAndSettle();
    expect(find.text('No one here yet'), findsOneWidget);
  });

  testWidgets('Check again shows why it could not ask', (tester) async {
    final engine = registeredEngine(account: AccountStatus.pending);
    await pumpApp(tester, engine);
    engine.failNext = const EngineError(
      EngineErrorCode.serverUnreachable,
      'cannot reach the server: refused',
    );
    await tester.tap(find.text('Check again'));
    await tester.pumpAndSettle();
    expect(find.text('Cannot reach the server: refused.'), findsOneWidget);
    expect(find.text('Waiting for approval'), findsOneWidget);
  });

  testWidgets('registering on a server that needs approval waits', (
    tester,
  ) async {
    final engine = unregisteredEngine()..requireApproval = true;
    await pumpApp(tester, engine);
    await tester.enterText(find.byType(TextField), 'sam.pixel');
    await tester.pump();
    await tester.tap(find.text('Continue with fingerprint'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('register:sam.pixel'));
    expect(find.text('Waiting for approval'), findsOneWidget);
    expect(find.text(waitingBody), findsOneWidget);
  });

  testWidgets('a rejected account can reset this device', (tester) async {
    final engine = registeredEngine(account: AccountStatus.rejected);
    await pumpApp(tester, engine);
    expect(find.text('Not approved'), findsOneWidget);
    expect(find.text(refusedBody), findsOneWidget);
    expect(find.text('Check again'), findsNothing);
    await tester.tap(find.text('Reset this device'));
    await tester.pumpAndSettle();
    expect(find.text('Reset this device?'), findsOneWidget);
    await tester.tap(find.text('Reset'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('wipeIdentity'));
    expect(find.text('Pick a username'), findsOneWidget);
  });

  testWidgets('disabling closes what was open and shows Account disabled', (
    tester,
  ) async {
    final engine = registeredEngine(
      contacts: [FakeEngine.contact('bob')],
      account: AccountStatus.approved,
    );
    await pumpApp(tester, engine);
    await openChatWith(tester, 'bob');
    expect(find.bySemanticsLabel('Back'), findsOneWidget);
    engine.simulateAccountStatus(AccountStatus.disabled);
    await tester.pumpAndSettle();
    expect(find.text('Account disabled'), findsOneWidget);
    expect(find.text(refusedBody), findsOneWidget);
    expect(find.text('Reset this device'), findsOneWidget);
    expect(find.bySemanticsLabel('Back'), findsNothing);
    expect(find.text('@bob'), findsNothing);

    // Enabled again: back to the app.
    engine.simulateAccountStatus(AccountStatus.approved);
    await tester.pumpAndSettle();
    expect(find.text('Account disabled'), findsNothing);
    expect(find.text('@bob'), findsWidgets);
  });

  testWidgets('the screens fit the desktop width too', (tester) async {
    final engine = registeredEngine(account: AccountStatus.pending);
    await pumpApp(tester, engine, size: desktopSize);
    expect(find.text('Waiting for approval'), findsOneWidget);
    expect(find.text('Check again'), findsOneWidget);
  });
}
