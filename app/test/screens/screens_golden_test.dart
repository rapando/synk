@Tags(['golden'])
library;

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/app.dart';
import 'package:synk/components/components.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';

import '../support/app_host.dart';
import '../support/fixtures.dart';

/// Screen goldens at phone (390×844) and desktop (1280×800) size, written to
/// `goldens/screens/<name>_<phone|desktop>.png`.
void main() {
  const sizes = {'phone': phoneSize, 'desktop': desktopSize};

  Future<void> golden(WidgetTester tester, String name) async {
    await tester.pumpAndSettle();
    await expectLater(
      find.byType(SynkApp),
      matchesGoldenFile('goldens/screens/$name.png'),
    );
  }

  bool desktop(Size size) => size == desktopSize;

  for (final MapEntry(key: label, value: size) in sizes.entries) {
    testWidgets('Set up, $label', (tester) async {
      await pumpApp(
        tester,
        unregisteredEngine(),
        size: size,
        platform: iosOnPhone(size),
      );
      await tester.enterText(find.byType(TextField), 'sam.pixel');
      await golden(tester, 'set_up_$label');
    });

    testWidgets('Set up, invalid username, $label', (tester) async {
      await pumpApp(
        tester,
        unregisteredEngine(),
        size: size,
        platform: iosOnPhone(size),
      );
      await tester.enterText(find.byType(TextField), 'Sam Pixel');
      await golden(tester, 'set_up_invalid_$label');
    });

    for (final status in [
      AccountStatus.pending,
      AccountStatus.rejected,
      AccountStatus.disabled,
    ]) {
      testWidgets('Account ${status.name}, $label', (tester) async {
        await pumpApp(
          tester,
          registeredEngine(account: status),
          size: size,
          platform: iosOnPhone(size),
        );
        await golden(tester, 'account_${status.name}_$label');
      });
    }

    testWidgets('Set up, recover offered, $label', (tester) async {
      final engine = unregisteredEngine()..takenUsernames.add('sam.pixel');
      await pumpApp(tester, engine, size: size, platform: iosOnPhone(size));
      await tester.enterText(find.byType(TextField), 'sam.pixel');
      await tester.pump();
      await tester.tap(find.byType(PrimaryButton));
      await golden(tester, 'set_up_recover_$label');
    });

    testWidgets('Recovery waiting, $label', (tester) async {
      final engine = unregisteredEngine()..takenUsernames.add('sam.pixel');
      await engine.recoverUsername('sam.pixel');
      await pumpApp(tester, engine, size: size, platform: iosOnPhone(size));
      await golden(tester, 'recovery_waiting_$label');
    });

    testWidgets('Chats, $label', (tester) async {
      await pumpApp(
        tester,
        sampleEngine(),
        size: size,
        platform: iosOnPhone(size),
      );
      await golden(tester, 'chats_$label');
    });

    testWidgets('Chats empty, $label', (tester) async {
      await pumpApp(
        tester,
        registeredEngine(),
        size: size,
        platform: iosOnPhone(size),
      );
      await golden(tester, 'chats_empty_$label');
    });

    testWidgets('Add a person, $label', (tester) async {
      await pumpApp(
        tester,
        sampleEngine(),
        size: size,
        platform: iosOnPhone(size),
      );
      await tester.tap(find.bySemanticsLabel('Add a person'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField).first, 'juma.w');
      await tester.tap(find.text('Add'));
      await golden(tester, 'add_person_$label');
    });

    testWidgets('Invite confirmation, $label', (tester) async {
      final engine = registeredEngine();
      engine.invitesFromOthers['synk://i/abc'] = 'sam.mac';
      await pumpApp(tester, engine, size: size, platform: iosOnPhone(size));
      openInviteLink(tester, 'synk://i/abc');
      await golden(tester, 'invite_$label');
    });

    testWidgets('Invite confirmation, used link, $label', (tester) async {
      final engine = registeredEngine();
      await pumpApp(tester, engine, size: size, platform: iosOnPhone(size));
      engine.failNext = const EngineError(
        EngineErrorCode.inviteUnavailable,
        'server answered 409 Conflict: invite already used',
      );
      openInviteLink(tester, 'synk://i/abc');
      await golden(tester, 'invite_used_$label');
    });

    testWidgets('You, $label', (tester) async {
      await pumpApp(
        tester,
        registeredEngine(
          contacts: [
            FakeEngine.contact('sam.mac', isMine: true),
            FakeEngine.contact('sam.iphone', isMine: true, online: false),
            FakeEngine.contact('elena.lens'),
          ],
        ),
        size: size,
        platform: iosOnPhone(size),
        prefs: {'synk.use_mobile_data': false},
      );
      await tester.tap(find.text(desktop(size) ? '@sam.pixel' : 'You'));
      await golden(tester, 'you_$label');
    });
  }
}
