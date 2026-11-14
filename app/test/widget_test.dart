import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/providers.dart';

import 'support/app_host.dart';

void main() {
  testWidgets('splash until the engine is up, then Set up', (tester) async {
    final h = await pumpApp(tester, unregisteredEngine(), startNow: false);
    expect(find.text('Synk'), findsOneWidget);
    expect(find.text('Pick a username'), findsNothing);

    h.start.complete(h.started);
    await tester.pumpAndSettle();
    expect(find.text('Pick a username'), findsOneWidget);
  });

  testWidgets('a failed start says so and Try again starts again', (
    tester,
  ) async {
    final engine = unregisteredEngine();
    var attempts = 0;
    await pumpApp(
      tester,
      engine,
      starter: () async {
        attempts++;
        if (attempts == 1) {
          throw const EngineStartFailure('cannot open the engine store');
        }
        return StartedEngine(backend: engine, saveDir: '/tmp/Synk');
      },
    );
    expect(find.text("Synk couldn't start."), findsOneWidget);
    expect(find.text('Cannot open the engine store.'), findsOneWidget);

    await tester.tap(find.text('Try again'));
    await tester.pumpAndSettle();
    expect(attempts, 2);
    expect(find.text('Pick a username'), findsOneWidget);
  });

  testWidgets('a registered device opens in Chats', (tester) async {
    await pumpApp(tester, registeredEngine());
    expect(find.text('Chats'), findsWidgets);
    expect(find.text('No one here yet'), findsOneWidget);
    expect(find.text('Pick a username'), findsNothing);
  });
}
