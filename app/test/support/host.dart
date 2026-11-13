import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/l10n/app_localizations.dart';
import 'package:synk/theme/theme.dart';
import 'package:synk/theme/tokens.dart';

const _boundary = Key('golden-boundary');

/// The app theme and localisations around [child].
Widget themed(Widget child) => MaterialApp(
  debugShowCheckedModeBanner: false,
  theme: buildSynkTheme(),
  localizationsDelegates: const [AppLocalizations.delegate],
  supportedLocales: AppLocalizations.supportedLocales,
  home: child,
);

/// Renders [child] on the canvas at [width] (plus a 16 px gutter) and
/// compares it with `goldens/<name>.png`.
Future<void> expectGolden(
  WidgetTester tester,
  String name,
  Widget child, {
  double width = 360,
}) async {
  tester.view.physicalSize = const Size(1400, 2400);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);

  await tester.pumpWidget(
    themed(
      Scaffold(
        backgroundColor: SynkColors.canvas,
        body: Align(
          alignment: Alignment.topLeft,
          child: RepaintBoundary(
            key: _boundary,
            child: ColoredBox(
              color: SynkColors.canvas,
              child: SizedBox(
                width: width + 2 * SynkSpace.gutter,
                child: Padding(
                  padding: const EdgeInsets.all(SynkSpace.gutter),
                  child: child,
                ),
              ),
            ),
          ),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
  await expectLater(
    find.byKey(_boundary),
    matchesGoldenFile('goldens/$name.png'),
  );
}
