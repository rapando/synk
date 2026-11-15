// End-to-end test of the real app (native engine, real UI) against a local
// synk-server, with `synk-cli` as the second device. Run it through
// `just e2e-macos` / `just e2e-android`, which start PostgreSQL, the server and
// the host-side peer driver (`scripts/e2e/peer_driver.py`) first.
//
// dart-defines: SYNK_SERVER_URL, SYNK_RELAY_URL, SYNK_INSECURE_KEYS=true (as for
// `flutter run`), SYNK_E2E_DRIVER (the peer driver's URL), optional
// SYNK_E2E_RUN (a run id for unique usernames) and SYNK_E2E_BIG_MB (the size
// of the file killed mid-transfer, default 50).
//
// The steps share one app and run in order; a failing step is recorded and the
// next ones still run where they can. The test fails at the end with every
// failed step listed.

import 'dart:io';
import 'dart:math';
import 'dart:typed_data';

import 'package:crypto/crypto.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:path_provider/path_provider.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:synk/components/components.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/engine/providers.dart';
import 'package:synk/l10n/app_localizations.dart';
import 'package:synk/main.dart';
import 'package:synk/platform/file_picker.dart';
import 'package:synk/screens/navigation.dart';
import 'package:synk/screens/transfer_details.dart';

import 'support/peer_driver.dart';

const _driverUrl = String.fromEnvironment('SYNK_E2E_DRIVER');
const _runDefine = String.fromEnvironment('SYNK_E2E_RUN');
const _bigMb = int.fromEnvironment('SYNK_E2E_BIG_MB', defaultValue: 50);

final l10n = lookupAppLocalizations(const Locale('en'));

/// Files the next "Attach files" tap returns (the system picker cannot be
/// driven from a test; this replaces `filePickerProvider` in the test's root
/// container only).
final _picks = <PickedFile>[];

void main() {
  final binding = IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  binding.framePolicy = LiveTestWidgetsFlutterBindingFramePolicy.fullyLive;

  final platform = Platform.isAndroid ? 'android' : 'macos';
  final run = _runDefine.isNotEmpty
      ? _runDefine
      : (DateTime.now().millisecondsSinceEpoch % 100000000).toString();
  final driver = PeerDriver(
    _driverUrl.isNotEmpty
        ? _driverUrl
        : Platform.isAndroid
        ? 'http://10.0.2.2:8099'
        : 'http://127.0.0.1:8099',
  );
  final me = '${platform == 'android' ? 'and' : 'mac'}_$run';
  final bob = 'bob_$run';
  final carol = 'carol_$run';
  final results = <String, String>{};

  testWidgets('Synk end to end against a local server and synk-cli', (
    tester,
  ) async {
    late ProviderContainer container;
    final tmp = await getTemporaryDirectory();
    final outDir = Directory('${tmp.path}/e2e-$run')
      ..createSync(recursive: true);

    Future<void> step(
      String name,
      Future<void> Function() body, {
      bool critical = false,
    }) async {
      await driver.log('step: $name');
      try {
        await body();
        results[name] = 'passed';
        await driver.log('passed: $name');
      } on Object catch (e, st) {
        results[name] = 'FAILED: $e';
        await driver.log('FAILED: $name: $e');
        debugPrint('FAILED: $name: $e\n$st');
        await driver.screenshot(platform, 'failed-${_slug(name)}');
        if (critical) rethrow;
      }
    }

    bool desktop() {
      final view = tester.view;
      return view.physicalSize.width / view.devicePixelRatio >= 720;
    }

    Future<void> settle([int ms = 400]) =>
        tester.pump(Duration(milliseconds: ms));

    Future<void> waitFor(
      Finder finder, {
      Duration timeout = const Duration(seconds: 30),
      String? what,
    }) async {
      final end = DateTime.now().add(timeout);
      while (DateTime.now().isBefore(end)) {
        await tester.pump(const Duration(milliseconds: 200));
        if (finder.evaluate().isNotEmpty) return;
      }
      throw TestFailure(
        'timed out after $timeout waiting for ${what ?? finder}',
      );
    }

    Future<T> waitUntil<T>(
      T? Function() probe, {
      Duration timeout = const Duration(seconds: 30),
      required String what,
    }) async {
      final end = DateTime.now().add(timeout);
      while (DateTime.now().isBefore(end)) {
        await tester.pump(const Duration(milliseconds: 200));
        final v = probe();
        if (v != null) return v;
      }
      throw TestFailure('timed out after $timeout waiting for $what');
    }

    Future<void> shot(String name) async {
      await settle(600);
      await driver.screenshot(platform, name);
    }

    Finder iconButton(String label) => find.byWidgetPredicate(
      (w) => w is IconCircleButton && w.semanticLabel == label,
    );

    Finder field(String label) => find.descendant(
      of: find.byWidgetPredicate(
        (w) => w is SynkTextField && w.semanticLabel == label,
      ),
      matching: find.byType(EditableText),
    );

    Finder bubble(String fileName) => find.byWidgetPredicate(
      (w) => w is FileBubble && w.item.name == fileName,
    );

    FileState? bubbleState(String fileName) {
      final found = bubble(fileName).evaluate();
      if (found.isEmpty) return null;
      return (found.first.widget as FileBubble).item.state;
    }

    /// Waits until the bubble of [fileName] shows [word] in its status line.
    Future<void> waitBubble(
      String fileName,
      String word, {
      Duration timeout = const Duration(seconds: 60),
    }) => waitFor(
      find.descendant(
        of: bubble(fileName),
        matching: find.textContaining(word, findRichText: true),
      ),
      timeout: timeout,
      what: '"$word" on $fileName',
    );

    Transfer? transferOf(String fileName) {
      for (final t in container.read(transfersProvider).reversed) {
        if (t.files.any((f) => f.name == fileName)) return t;
      }
      return null;
    }

    /// Back to the chat list (phone) or the bare shell (desktop).
    Future<void> home() async {
      synkNavigatorKey.currentState?.popUntil((r) => r.isFirst);
      await settle();
      if (!desktop()) {
        final tab = find.text(l10n.tabChats);
        if (tab.evaluate().isNotEmpty) await tester.tap(tab.last);
        await settle();
      }
    }

    Future<void> openChat(String username) async {
      await home();
      final row = find.text('@$username');
      await waitFor(row, what: 'the chat row of @$username');
      await tester.tap(row.first);
      await waitFor(
        iconButton(l10n.attachFiles),
        what: 'the conversation with @$username',
      );
      await settle();
    }

    Future<void> openAddPerson() async {
      await home();
      await tester.tap(iconButton(l10n.addPerson).first);
      await waitFor(field(l10n.pasteInviteHint), what: 'Add a person');
    }

    /// Writes [size] random bytes into the app's temporary directory.
    Future<({PickedFile file, String sha256})> appFile(
      String name,
      int size,
    ) async {
      final f = File('${outDir.path}/$name');
      final sink = f.openWrite();
      final rnd = Random();
      var left = size;
      while (left > 0) {
        final n = min(left, 1 << 20);
        final words = Uint32List((n + 3) ~/ 4);
        for (var i = 0; i < words.length; i++) {
          words[i] = rnd.nextInt(1 << 32);
        }
        sink.add(words.buffer.asUint8List(0, n));
        left -= n;
      }
      await sink.close();
      final digest = await sha256.bind(f.openRead()).first;
      return (
        file: PickedFile(path: f.path, name: name, size: size),
        sha256: digest.toString(),
      );
    }

    /// Attach (through the test picker) and send [file] in the open chat.
    Future<void> sendFromApp(PickedFile file) async {
      _picks
        ..clear()
        ..add(file);
      await tester.tap(iconButton(l10n.attachFiles));
      await waitFor(
        find.text(file.name),
        what: '${file.name} in the composer tray',
      );
      await settle();
      await tester.tap(iconButton(l10n.send));
      await waitFor(bubble(file.name), what: 'the bubble of ${file.name}');
    }

    // --- 0. clean first launch ------------------------------------------

    await step(
      'first launch → Set up → register → Chats',
      critical: true,
      () async {
        await driver.call('/ping');
        final support = await getApplicationSupportDirectory();
        final engineDir = Directory('${support.path}/engine');
        if (engineDir.existsSync()) engineDir.deleteSync(recursive: true);
        final prefs = await SharedPreferences.getInstance();
        await prefs.clear();

        container = runSynk(
          overrides: [
            filePickerProvider.overrideWithValue(() async {
              final out = List.of(_picks);
              _picks.clear();
              return out;
            }),
          ],
        );
        await waitFor(
          find.text(l10n.setUpTitle),
          timeout: const Duration(seconds: 90),
          what: 'Set up',
        );
        await shot('01-set-up');
        await tester.enterText(find.byType(EditableText).first, me);
        await settle();
        await tester.tap(find.byType(PrimaryButton));
        await waitFor(
          find.byWidgetPredicate(
            (w) =>
                w is Text &&
                (w.data == l10n.chatsEmptyTitle || w.data == l10n.pickChat),
          ),
          timeout: const Duration(seconds: 60),
          what: 'Chats after registration',
        );
        expect(container.read(identityProvider).username, me);
        await shot('02-chats-empty');
      },
    );

    await driver.register('bob', bob);
    await driver.register('carol', carol);

    // --- 1. invites both ways -------------------------------------------

    await step('app invite → cli accepts → contact in Chats', () async {
      await openAddPerson();
      final linkField = find.byWidgetPredicate(
        (w) =>
            w is TextField &&
            (w.controller?.text.startsWith('synk://i/') ?? false),
      );
      await waitFor(linkField, what: 'the invite link');
      final link =
          (linkField.evaluate().first.widget as TextField).controller!.text;
      await shot('03-add-person');
      await driver.acceptInvite('bob', link);
      await home();
      await waitFor(
        find.text('@$bob'),
        timeout: const Duration(seconds: 30),
        what: '@$bob in Chats',
      );
      final c = container.read(contactsProvider).byUsername(bob);
      expect(c, isNotNull);
      expect(c!.canSend, isTrue, reason: 'a connected contact can be sent to');
    });

    await step(
      'cli invite → paste in app → Connect → contact in Chats',
      () async {
        final link = await driver.createInvite('carol');
        await openAddPerson();
        await tester.enterText(field(l10n.pasteInviteHint), link);
        await settle();
        await tester.tap(find.text(l10n.open));
        await waitFor(
          find.text(l10n.connectTitle(carol)),
          what: 'the Invite confirmation for @$carol',
        );
        await shot('04-invite-confirmation');
        await tester.tap(find.text(l10n.connect));
        await waitUntil(
          () => container.read(contactsProvider).byUsername(carol),
          what: '@$carol as a contact',
        );
        await home();
        await waitFor(find.text('@$carol'), what: '@$carol in Chats');
        await shot('05-chats-contacts');
        final peers = await driver.contacts('carol');
        expect(peers, contains(me));
      },
    );

    // --- 2. transfers both ways -------------------------------------------

    await step('send app → cli: Delivered, byte-identical', () async {
      await driver.startRecv('bob');
      await openChat(bob);
      await waitFor(
        find.text(l10n.routeDirect),
        timeout: const Duration(seconds: 45),
        what: '@$bob online (Direct)',
      );
      final name = 'e2e-$run-a.bin';
      final f = await appFile(name, 300 * 1024);
      await sendFromApp(f.file);
      await waitBubble(name, l10n.fileDelivered);
      expect(await driver.received('bob', name), f.sha256);
      await shot('06-conversation-delivered');
    });

    await step(
      'send cli → app: Saved in the conversation, byte-identical',
      () async {
        final name = 'e2e-$run-b.bin';
        final src = await driver.makeFile('bob', name, 400 * 1024);
        await openChat(bob);
        // One engine per device: the sending synk-cli is bob's only process.
        await driver.stopRecv('bob');
        await driver.send('bob', me, [src.path], wait: true);
        await waitBubble(name, l10n.fileSaved);
        final sent = await driver.waitSend('bob');
        expect(sent['code'], 0, reason: 'synk-cli send: ${sent['tail']}');
        final t = transferOf(name);
        expect(t?.direction, TransferDirection.incoming);
        final saved = await driver.appFile(platform, name);
        expect(saved?.sha256, src.sha256);
        // Where the person finds it (Android: published to Download/Synk).
        expect(
          saved?.dir,
          Platform.isAndroid
              ? '/sdcard/Download/Synk'
              : endsWith('/Downloads/Synk'),
        );
        await shot('07-conversation-saved');
      },
    );

    // --- 3. offline receiver: held, then delivered ------------------------

    await step('offline receiver: Held · N h left, then Delivered', () async {
      await driver.stopRecv('bob');
      await openChat(bob);
      await waitFor(
        find.text(l10n.statusOffline),
        timeout: const Duration(seconds: 90),
        what: '@$bob offline',
      );
      final name = 'e2e-$run-c.bin';
      final f = await appFile(name, 200 * 1024);
      await sendFromApp(f.file);
      await waitFor(
        find.descendant(
          of: bubble(name),
          matching: find.textContaining('Held ·', findRichText: true),
        ),
        timeout: const Duration(seconds: 90),
        what: 'Held on $name',
      );
      expect(bubbleState(name), isA<FileHeld>());
      await shot('08-conversation-held');
      await driver.startRecv('bob');
      await waitBubble(
        name,
        l10n.fileDelivered,
        timeout: const Duration(minutes: 2),
      );
      expect(await driver.received('bob', name), f.sha256);
    });

    // --- 4. kill the receiver mid-transfer, restart: resumes --------------

    await step('kill cli mid-transfer of $_bigMb MB, restart → Delivered', () async {
      await driver.stopRecv('bob');
      // Through the relay (about 8 MiB/s): slow enough to kill mid-way.
      await driver.startRecv('bob', relayOnly: true);
      await openChat(bob);
      await waitFor(
        find.text(l10n.routeDirect),
        timeout: const Duration(seconds: 90),
        what: '@$bob online again',
      );
      final name = 'e2e-$run-big.bin';
      final f = await appFile(name, _bigMb * 1024 * 1024);
      await sendFromApp(f.file);
      final killed = await driver.killRecvAt('bob', 8 * 1024 * 1024);
      expect(killed['killed'], isTrue, reason: '$killed');
      final atKill = transferOf(name);
      expect(atKill?.status.phase, isNot(TransferPhase.delivered));
      // The receiver is gone: the send waits, Paused or (once the server
      // reports the receiver offline) through the hold store as Held.
      final waiting = await waitUntil(
        () => switch (bubbleState(name)) {
          final FilePaused s => s,
          final FileHeld s => s,
          _ => null,
        },
        timeout: const Duration(seconds: 60),
        what: 'Paused or Held on $name after the kill',
      );
      await driver.log(
        'after the kill at ${killed['partial']} bytes: ${waiting.runtimeType}',
      );
      await shot('09-conversation-after-kill');
      await driver.startRecv('bob');
      await waitBubble(
        name,
        l10n.fileDelivered,
        timeout: const Duration(minutes: 3),
      );
      await driver.log('resumed: ${await driver.recvSummary('bob')}');
      expect(await driver.received('bob', name, timeout: 120), f.sha256);
    });

    // --- 5. Transfers, Transfer details, You ------------------------------

    await step('Transfers shows the finished sends', () async {
      await home();
      if (desktop()) {
        await tester.tap(
          find.byWidgetPredicate(
            (w) => w.runtimeType.toString() == '_TransfersSummaryRow',
          ),
        );
      } else {
        await tester.tap(find.text(l10n.tabTransfers).last);
      }
      await waitFor(
        find.text(l10n.sectionDoneToday.toUpperCase()),
        what: 'Done today in Transfers',
      );
      // Finished rows show the name and size with a check mark.
      for (final f in ['a', 'b', 'c']) {
        expect(find.text('e2e-$run-$f.bin'), findsOneWidget);
      }
      await shot('10-transfers');
    });

    await step('Transfer details shows sensible values', () async {
      final name = 'e2e-$run-a.bin';
      await openChat(bob);
      await tester.tap(find.text(name));
      await waitFor(find.byType(TransferDetailsView), what: 'Transfer details');
      final details = find.byType(TransferDetailsView);
      Finder inDetails(Finder f) => find.descendant(of: details, matching: f);
      await waitFor(inDetails(find.text(l10n.detailsRoute)), what: 'Route row');
      expect(inDetails(find.text(name)), findsOneWidget);
      expect(inDetails(find.text(l10n.toUser(bob))), findsOneWidget);
      expect(inDetails(find.text(l10n.fileDelivered)), findsOneWidget);
      expect(
        inDetails(
          find.byWidgetPredicate(
            (w) =>
                w is Text &&
                (w.data == l10n.routeDirect ||
                    w.data?.startsWith('${l10n.routeDirect} ·') == true ||
                    w.data == l10n.routeRelayed),
          ),
        ),
        findsOneWidget,
      );
      expect(inDetails(find.text(l10n.detailsVerified)), findsOneWidget);
      await shot('11-transfer-details');
      if (!desktop()) await home();
    });

    await step('You loads', () async {
      await home();
      if (desktop()) {
        await tester.tap(
          find.byWidgetPredicate((w) => w.runtimeType.toString() == '_YouRow'),
        );
      } else {
        await tester.tap(find.text(l10n.tabYou).last);
      }
      await waitFor(find.text(l10n.showCode), what: 'You');
      expect(find.textContaining(me), findsWidgets);
      expect(find.text(l10n.saveFilesTo), findsOneWidget);
      await shot('12-you');
    });

    await driver.stopRecv('bob');
    for (final f in outDir.listSync()) {
      f.deleteSync();
    }

    final summary = results.entries
        .map(
          (e) =>
              '${e.value == 'passed' ? 'PASS' : 'FAIL'}  ${e.key}'
              '${e.value == 'passed' ? '' : '\n      ${e.value}'}',
        )
        .join('\n');
    debugPrint('E2E summary ($platform, run $run):\n$summary');
    await driver.log('summary ($platform, run $run):\n$summary');
    final failed = results.values.where((v) => v != 'passed').length;
    expect(failed, 0, reason: summary);
  }, timeout: const Timeout(Duration(minutes: 20)));
}

String _slug(String s) => s
    .toLowerCase()
    .replaceAll(RegExp('[^a-z0-9]+'), '-')
    .replaceAll(RegExp('^-|-\$'), '');
