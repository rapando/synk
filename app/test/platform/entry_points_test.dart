import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/platform/entry_points.dart';
import 'package:synk/platform/file_picker.dart';
import 'package:synk/platform/ios_app.dart';
import 'package:synk/platform/synk_platform.dart';
import 'package:synk/screens/conversation_screen.dart';
import 'package:synk/screens/invite_confirmation_screen.dart';
import 'package:synk/screens/share_target_sheet.dart';
import 'package:synk/state/drafts.dart';
import 'package:synk/state/invites.dart';

import '../support/app_host.dart';
import '../support/screen_helpers.dart';

void main() {
  group('isInviteLink', () {
    test('accepts both link forms', () {
      expect(isInviteLink('synk://i/abc123'), isTrue);
      expect(isInviteLink(' synk://i/abc123 '), isTrue);
      expect(isInviteLink('https://synk.example/i/abc123'), isTrue);
    });

    test('rejects anything else', () {
      expect(isInviteLink('synk://i/'), isFalse);
      expect(isInviteLink('synk://x/abc'), isFalse);
      expect(isInviteLink('synk://i/a/b'), isFalse);
      expect(isInviteLink('http://synk.example/i/abc'), isFalse);
      expect(isInviteLink('https://synk.example/x/abc'), isFalse);
      expect(isInviteLink('file:///etc/passwd'), isFalse);
      expect(isInviteLink(''), isFalse);
    });
  });

  test('entries decode from the native maps', () {
    expect(
      PlatformEntry.fromMap({'type': 'invite', 'link': 'synk://i/t'}),
      const InviteLinkEntry('synk://i/t'),
    );
    expect(
      PlatformEntry.fromMap({
        'type': 'files',
        'files': [
          {'path': '/data/out/1/a.pdf', 'name': 'a.pdf', 'size': 12},
          {'name': 'no path'},
        ],
      }),
      const SharedFilesEntry([
        PickedFile(path: '/data/out/1/a.pdf', name: 'a.pdf', size: 12),
      ]),
    );
    expect(PlatformEntry.fromMap({'type': 'files', 'files': []}), isNull);
    expect(PlatformEntry.fromMap({'type': 'other'}), isNull);
    expect(PlatformEntry.fromMap('nonsense'), isNull);
  });

  group('deep links', () {
    testWidgets('a cold start from synk://i/<token> shows the confirmation', (
      tester,
    ) async {
      await pumpApp(
        tester,
        registeredEngine(),
        initialEntries: const [InviteLinkEntry('synk://i/tok1')],
      );
      expect(find.byType(InviteConfirmationScreen), findsOneWidget);
    });

    testWidgets('a link while running opens the confirmation on top', (
      tester,
    ) async {
      final harness = await pumpApp(tester, registeredEngine());
      expect(find.byType(InviteConfirmationScreen), findsNothing);
      harness.platform.emit(const InviteLinkEntry('synk://i/tok2'));
      await tester.pumpAndSettle();
      final screen = tester.widget<InviteConfirmationScreen>(
        find.byType(InviteConfirmationScreen),
      );
      expect(screen.link, 'synk://i/tok2');
    });

    testWidgets('before Set up the link waits', (tester) async {
      final harness = await pumpApp(tester, unregisteredEngine());
      harness.platform.emit(const InviteLinkEntry('synk://i/tok3'));
      await tester.pumpAndSettle();
      expect(find.byType(InviteConfirmationScreen), findsNothing);
      expect(containerOf(tester).read(pendingInviteProvider), 'synk://i/tok3');
    });

    testWidgets('other links are ignored', (tester) async {
      final harness = await pumpApp(tester, registeredEngine());
      harness.platform.emit(const InviteLinkEntry('https://evil.example/x'));
      await tester.pumpAndSettle();
      expect(find.byType(InviteConfirmationScreen), findsNothing);
    });
  });

  group('Send with Synk', () {
    const shared = [
      PickedFile(path: '/data/out/7/Scan.pdf', name: 'Scan.pdf', size: 2000),
    ];

    testWidgets('pick a contact: the tray is filled and the chat opens', (
      tester,
    ) async {
      final harness = await pumpApp(
        tester,
        registeredEngine(
          contacts: [
            FakeEngine.contact('elena.lens'),
            FakeEngine.contact('amina.k', online: false),
          ],
        ),
      );
      harness.platform.emit(const SharedFilesEntry(shared));
      await tester.pumpAndSettle();
      expect(find.text('Send to'), findsOneWidget);
      expect(find.text('Scan.pdf'), findsOneWidget);

      await tester.tap(
        find.descendant(
          of: find.byType(ShareTargetSheet),
          matching: find.text('@elena.lens'),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Send to'), findsNothing);
      expect(find.byType(ConversationScreen), findsOneWidget);
      expect(
        containerOf(tester).read(draftProvider('elena.lens')).files,
        shared,
      );
      expect(containerOf(tester).read(draftProvider('amina.k')).files, isEmpty);
      // Nothing is sent until Send is tapped in the conversation.
      expect(harness.engine.calls.where((c) => c.startsWith('send')), isEmpty);
    });

    testWidgets('a cold-start share waits for the engine', (tester) async {
      await pumpApp(
        tester,
        registeredEngine(contacts: [FakeEngine.contact('elena.lens')]),
        initialEntries: const [SharedFilesEntry(shared)],
      );
      expect(find.text('Send to'), findsOneWidget);
    });

    testWidgets('a contact with a changed key is not offered', (tester) async {
      final harness = await pumpApp(
        tester,
        registeredEngine(
          contacts: [
            FakeEngine.contact('elena.lens'),
            FakeEngine.contact('mallory', status: ContactStatus.keyChanged),
          ],
        ),
      );
      harness.platform.emit(const SharedFilesEntry(shared));
      await tester.pumpAndSettle();
      expect(find.text('@elena.lens'), findsWidgets);
      expect(find.text('@mallory'), findsWidgets); // the Chats list behind
      expect(
        find.descendant(
          of: find.byType(ShareTargetSheet),
          matching: find.text('@mallory'),
        ),
        findsNothing,
      );
    });
  });

  group('iOS Copy to Synk', () {
    const opened = [
      PickedFile(
        path: '/private/var/outgoing/u1/Tax.pdf',
        name: 'Tax.pdf',
        size: 90,
      ),
    ];

    testWidgets('a cold-start open waits, then asks who to send to', (
      tester,
    ) async {
      final ios = FakeIosApp(initial: const [SharedFilesEntry(opened)]);
      await pumpApp(
        tester,
        registeredEngine(contacts: [FakeEngine.contact('elena.lens')]),
        overrides: [iosAppProvider.overrideWithValue(ios)],
      );
      expect(find.text('Send to'), findsOneWidget);
      expect(find.text('Tax.pdf'), findsOneWidget);
      await tester.tap(
        find.descendant(
          of: find.byType(ShareTargetSheet),
          matching: find.text('@elena.lens'),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.byType(ConversationScreen), findsOneWidget);
      expect(
        containerOf(tester).read(draftProvider('elena.lens')).files,
        opened,
      );
    });

    testWidgets('a file opened while running joins that chat tray', (
      tester,
    ) async {
      final ios = FakeIosApp();
      final harness = await pumpApp(
        tester,
        registeredEngine(contacts: [FakeEngine.contact('elena.lens')]),
        overrides: [iosAppProvider.overrideWithValue(ios)],
      );
      expect(find.text('Send to'), findsNothing);
      ios.emit(const SharedFilesEntry(opened));
      await tester.pumpAndSettle();
      expect(find.text('Send to'), findsOneWidget);
      await tester.tap(
        find.descendant(
          of: find.byType(ShareTargetSheet),
          matching: find.text('@elena.lens'),
        ),
      );
      await tester.pumpAndSettle();
      expect(
        containerOf(tester).read(draftProvider('elena.lens')).files,
        opened,
      );
      expect(harness.engine.calls.where((c) => c.startsWith('send')), isEmpty);
    });

    testWidgets('links still go to invites, not the chooser', (tester) async {
      final ios = FakeIosApp(initial: const [InviteLinkEntry('synk://i/tok9')]);
      await pumpApp(
        tester,
        registeredEngine(contacts: [FakeEngine.contact('elena.lens')]),
        overrides: [iosAppProvider.overrideWithValue(ios)],
      );
      expect(find.byType(InviteConfirmationScreen), findsOneWidget);
      expect(find.text('Send to'), findsNothing);
    });
  });
}

class FakeIosApp implements IosApp {
  FakeIosApp({this.initial = const []});

  final List<PlatformEntry> initial;
  final _entries = StreamController<PlatformEntry>.broadcast();

  void emit(PlatformEntry e) => _entries.add(e);

  @override
  Future<List<PlatformEntry>> takeEntries() async => initial;

  @override
  Stream<PlatformEntry> get entries => _entries.stream;

  @override
  Stream<void> get backgroundExpiring => const Stream.empty();

  @override
  Future<void> setKeepAwake(bool on) async {}

  @override
  Future<Duration?> beginBackgroundTask() async => null;

  @override
  Future<void> endBackgroundTask() async {}
}
