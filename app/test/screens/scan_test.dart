import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/components/components.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/platform/code_scanner.dart';
import 'package:synk/screens/invite_confirmation_screen.dart';
import 'package:synk/screens/scan_screen.dart';

import '../support/app_host.dart';

/// A scanner with no camera: the test drives it.
class _FakeScanner {
  ScanHandlers? handlers;
  int built = 0;
  int disposed = 0;

  CodeScannerBuilder get builder =>
      (context, h) => _Probe(this, h);
}

class _Probe extends StatefulWidget {
  const _Probe(this.scanner, this.handlers);

  final _FakeScanner scanner;
  final ScanHandlers handlers;

  @override
  State<_Probe> createState() => _ProbeState();
}

class _ProbeState extends State<_Probe> {
  @override
  void initState() {
    super.initState();
    widget.scanner.built++;
  }

  @override
  void dispose() {
    widget.scanner.disposed++;
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    widget.scanner.handlers = widget.handlers;
    return const SizedBox.expand();
  }
}

Future<void> _openScan(WidgetTester tester) async {
  await tester.tap(find.text('You'));
  await tester.pumpAndSettle();
  await tester.tap(find.text('Scan a code'));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('a Synk code opens the confirmation with the switch on', (
    tester,
  ) async {
    final scanner = _FakeScanner();
    final engine = registeredEngine();
    engine.invitesFromOthers['synk://i/abc'] = 'sam.mac';
    await pumpApp(
      tester,
      engine,
      overrides: [codeScannerProvider.overrideWithValue(scanner.builder)],
    );
    await _openScan(tester);
    expect(find.byType(ScanScreen), findsOneWidget);
    expect(
      find.text('Point the camera at the code on your other device.'),
      findsOneWidget,
    );

    scanner.handlers!.onCode('synk://i/abc');
    await tester.pumpAndSettle();
    // The camera view was disposed (the camera stops) and nothing is
    // connected until the person confirms.
    expect(find.byType(ScanScreen), findsNothing);
    expect(scanner.disposed, 1);
    expect(find.byType(InviteConfirmationScreen), findsOneWidget);
    expect(find.text('Connect with @sam.mac?'), findsOneWidget);
    expect(engine.calls, isNot(contains('acceptInvite')));
    expect(tester.widget<SynkToggle>(find.byType(SynkToggle)).value, isTrue);

    await tester.tap(find.text('Connect'));
    await tester.pumpAndSettle();
    expect(engine.calls, contains('setMyDevice:sam.mac:true'));
    expect(engine.state.contacts.byUsername('sam.mac')!.isMine, isTrue);
  });

  testWidgets('a code that is not a Synk link is refused in a sentence', (
    tester,
  ) async {
    final scanner = _FakeScanner();
    await pumpApp(
      tester,
      registeredEngine(),
      overrides: [codeScannerProvider.overrideWithValue(scanner.builder)],
    );
    await _openScan(tester);
    scanner.handlers!.onCode('https://example.com/hello');
    await tester.pumpAndSettle();
    expect(find.text("That isn't a Synk code."), findsOneWidget);
    expect(find.byType(ScanScreen), findsOneWidget);
    expect(find.byType(InviteConfirmationScreen), findsNothing);
  });

  testWidgets('camera permission denied: a sentence and Open Settings', (
    tester,
  ) async {
    final scanner = _FakeScanner();
    var opened = 0;
    await pumpApp(
      tester,
      registeredEngine(),
      overrides: [
        codeScannerProvider.overrideWithValue(scanner.builder),
        openAppSettingsProvider.overrideWithValue(() async => opened++),
      ],
    );
    await _openScan(tester);
    scanner.handlers!.onFailure(ScanFailure.permissionDenied);
    await tester.pumpAndSettle();
    expect(
      find.text(
        'Synk needs the camera to scan a code. You can allow it in Settings.',
      ),
      findsOneWidget,
    );
    await tester.tap(find.text('Open Settings'));
    expect(opened, 1);
    // The close button leaves.
    await tester.tap(find.bySemanticsLabel('Close'));
    await tester.pumpAndSettle();
    expect(find.byType(ScanScreen), findsNothing);
  });

  testWidgets('the close button stops the camera', (tester) async {
    final scanner = _FakeScanner();
    await pumpApp(
      tester,
      registeredEngine(),
      overrides: [codeScannerProvider.overrideWithValue(scanner.builder)],
    );
    await _openScan(tester);
    await tester.tap(find.bySemanticsLabel('Close'));
    await tester.pumpAndSettle();
    expect(scanner.disposed, 1);
  });

  testWidgets('desktop: no Scan, the code says to scan from the phone', (
    tester,
  ) async {
    await pumpApp(tester, registeredEngine(), size: desktopSize, macOS: true);
    await tester.tap(find.text('@sam.pixel'));
    await tester.pumpAndSettle();
    expect(find.text('Scan a code'), findsNothing);
    await tester.tap(find.text('Show code'));
    await tester.pumpAndSettle();
    expect(find.text('Scan this code from your phone.'), findsOneWidget);
  });

  testWidgets('Show code asks whether a new contact is your device', (
    tester,
  ) async {
    final engine = registeredEngine();
    await pumpApp(tester, engine);
    await tester.tap(find.text('You'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show code'));
    await tester.pumpAndSettle();
    expect(find.text('Scan this code from your phone.'), findsNothing);

    // The other device accepted the code: connected, not yet marked mine.
    engine.setContacts(
      ContactsState(contacts: [FakeEngine.contact('sam.mac')]),
    );
    await tester.pumpAndSettle();
    expect(find.text('Is @sam.mac your device?'), findsOneWidget);
    expect(engine.state.contacts.byUsername('sam.mac')!.isMine, isFalse);

    await tester.tap(find.text("Yes, it's mine"));
    await tester.pumpAndSettle();
    expect(engine.state.contacts.byUsername('sam.mac')!.isMine, isTrue);
  });

  testWidgets('answering No leaves the contact as a person', (tester) async {
    final engine = registeredEngine();
    await pumpApp(tester, engine);
    await tester.tap(find.text('You'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show code'));
    await tester.pumpAndSettle();
    engine.setContacts(
      ContactsState(contacts: [FakeEngine.contact('stranger')]),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text("No, it isn't"));
    await tester.pumpAndSettle();
    expect(engine.state.contacts.byUsername('stranger')!.isMine, isFalse);
    expect(find.text('Is @stranger your device?'), findsNothing);
  });
}
