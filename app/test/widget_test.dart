import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:synk/app.dart';
import 'package:synk/engine/engine_repository.dart';

void main() {
  // The native library is not loaded in unit tests, so the engine string is
  // overridden here. The real call is exercised by running the app.
  testWidgets('home screen shows the engine string', (tester) async {
    await tester.pumpWidget(
      ProviderScope(
        overrides: [
          engineVersionProvider.overrideWithValue('Synk engine test'),
        ],
        child: const SynkApp(),
      ),
    );

    expect(find.text('Synk engine test'), findsOneWidget);
  });
}
