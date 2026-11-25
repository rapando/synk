@Tags(['golden'])
library;

import 'package:flutter_test/flutter_test.dart';
import 'package:synk/app.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';

import '../support/app_host.dart';
import '../support/fixtures.dart';

/// Guest receive goldens (SPEC §4 "Guest receive", §7) at phone (390×844)
/// and desktop (1280×800) size, written to
/// `goldens/screens/guest_<state>_<phone|desktop>.png`.
void main() {
  const sizes = {'phone': phoneSize, 'desktop': desktopSize};

  Future<void> golden(WidgetTester tester, String name) async {
    await tester.pumpAndSettle();
    await expectLater(
      find.byType(SynkApp),
      matchesGoldenFile('goldens/screens/$name.png'),
    );
  }

  FakeEngine engine() => registeredEngine(
    contacts: sampleContacts(),
    transfers: sampleTransfers(),
  );

  Future<void> openReceive(WidgetTester tester) async {
    await tester.tap(find.bySemanticsLabel('Add a person'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Receive from anyone'));
    await tester.pumpAndSettle();
  }

  /// A guest batch that the owner allowed; returns the transfer id.
  Future<String> allowed(
    WidgetTester tester,
    FakeEngine engine,
    Map<String, int> files,
  ) async {
    final batch = engine.simulateGuestOffer(files);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Allow'));
    await tester.pumpAndSettle();
    return engine.guestTransfers[batch]!;
  }

  Future<void> openGuest(WidgetTester tester) async {
    await tester.tap(find.text('Guest'));
    await tester.pumpAndSettle();
  }

  for (final MapEntry(key: label, value: size) in sizes.entries) {
    testWidgets('Guest link waiting, $label', (tester) async {
      await pumpApp(
        tester,
        engine(),
        size: size,
        platform: iosOnPhone(size),
        macOS: true,
      );
      await openReceive(tester);
      await golden(tester, 'guest_link_waiting_$label');
    });

    testWidgets('Guest no Wi-Fi, $label', (tester) async {
      await pumpApp(
        tester,
        engine()..noLocalNetwork = true,
        size: size,
        platform: iosOnPhone(size),
        macOS: true,
      );
      await openReceive(tester);
      await golden(tester, 'guest_no_wifi_$label');
    });

    testWidgets('Guest approval, $label', (tester) async {
      final e = engine();
      await pumpApp(tester, e, size: size, platform: iosOnPhone(size));
      e.simulateGuestOffer({
        'IMG_0042.jpg': 2400000,
        'IMG_0043.jpg': 3100000,
        'Boarding pass.pdf': 180000,
      }, device: 'iPhone');
      await golden(tester, 'guest_approval_$label');
    });

    testWidgets('Guest receiving, $label', (tester) async {
      final e = engine();
      await pumpApp(tester, e, size: size, platform: iosOnPhone(size));
      final id = await allowed(tester, e, {
        'IMG_0042.jpg': 2400000,
        'Boarding pass.pdf': 180000,
      });
      e.simulateProgress(id, 1300000);
      await openGuest(tester);
      await golden(tester, 'guest_receiving_$label');
    });

    testWidgets('Guest saved, $label', (tester) async {
      final e = engine();
      await pumpApp(tester, e, size: size, platform: iosOnPhone(size));
      final id = await allowed(tester, e, {
        'IMG_0042.jpg': 2400000,
        'Boarding pass.pdf': 180000,
      });
      e.simulateComplete(id);
      await openGuest(tester);
      await golden(tester, 'guest_saved_$label');
    });

    testWidgets('Guest declined, $label', (tester) async {
      final e = engine();
      await pumpApp(
        tester,
        e,
        size: size,
        platform: iosOnPhone(size),
        macOS: true,
      );
      await openReceive(tester);
      e.simulateGuestOffer({'IMG_0042.jpg': 2400000}, device: 'iPhone');
      await tester.pumpAndSettle();
      await tester.tap(find.text('Decline'));
      await golden(tester, 'guest_declined_$label');
    });

    testWidgets('Guest link expired, $label', (tester) async {
      final e = engine();
      await pumpApp(
        tester,
        e,
        size: size,
        platform: iosOnPhone(size),
        macOS: true,
      );
      await openReceive(tester);
      e.simulateGuestEnded();
      await golden(tester, 'guest_expired_$label');
    });

    testWidgets('Guest files expired and failed, $label', (tester) async {
      final e = engine();
      await pumpApp(tester, e, size: size, platform: iosOnPhone(size));
      final first = await allowed(tester, e, {'IMG_0042.jpg': 2400000});
      e.simulatePhase(first, TransferPhase.expired);
      final second = await allowed(tester, e, {'Boarding pass.pdf': 180000});
      e.simulatePhase(
        second,
        TransferPhase.failed,
        errorCode: 'verification_failed',
        errorMessage: 'The file did not arrive intact.',
      );
      await openGuest(tester);
      await golden(tester, 'guest_files_ended_$label');
    });
  }
}
