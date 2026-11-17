import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/theme/tokens.dart';

/// Loads the bundled fonts before any test runs so goldens render real
/// Inter and JetBrains Mono glyphs instead of the test font.
///
/// `SYNK_GOLDEN_TOLERANCE_PERCENT` (optional, for a CI runner whose macOS
/// anti-aliases glyphs differently): a golden passes when at most this share
/// of its pixels differs. Unset or 0 means an exact match (the default, and
/// what local runs and CI use today). Keep it small: one different letter in
/// an avatar is 0.01% of that golden.
Future<void> testExecutable(FutureOr<void> Function() testMain) async {
  TestWidgetsFlutterBinding.ensureInitialized();
  await _load(SynkFonts.sans, const [
    'Inter-Regular.ttf',
    'Inter-Medium.ttf',
    'Inter-SemiBold.ttf',
    'Inter-Bold.ttf',
  ]);
  // Cupertino widgets (the iOS dialogs) set these two families, which a real
  // iPhone resolves to San Francisco. Goldens use Inter in their place.
  for (final family in const [
    'CupertinoSystemText',
    'CupertinoSystemDisplay',
  ]) {
    await _load(family, const [
      'Inter-Regular.ttf',
      'Inter-Medium.ttf',
      'Inter-SemiBold.ttf',
      'Inter-Bold.ttf',
    ]);
  }
  await _load(SynkFonts.mono, const [
    'JetBrainsMono-Regular.ttf',
    'JetBrainsMono-Medium.ttf',
  ]);
  final tolerance = _goldenTolerance();
  final current = goldenFileComparator;
  if (tolerance > 0 && current is LocalFileComparator) {
    goldenFileComparator = _TolerantComparator(current.basedir, tolerance);
  }
  await testMain();
}

Future<void> _load(String family, List<String> files) async {
  final loader = FontLoader(family);
  for (final file in files) {
    loader.addFont(rootBundle.load('assets/fonts/$file'));
  }
  await loader.load();
}

/// The allowed share of differing pixels (0..1) from the environment.
double _goldenTolerance() {
  final raw = Platform.environment['SYNK_GOLDEN_TOLERANCE_PERCENT'];
  if (raw == null || raw.trim().isEmpty) return 0;
  final percent = double.tryParse(raw.trim());
  if (percent == null || percent < 0 || percent > 5) {
    throw ArgumentError.value(
      raw,
      'SYNK_GOLDEN_TOLERANCE_PERCENT',
      'expected a number from 0 to 5',
    );
  }
  return percent / 100;
}

/// [LocalFileComparator] that accepts a small share of differing pixels
/// (anti-aliasing of glyph edges differs between macOS releases). Anything
/// that passes only because of the tolerance is printed, so CI logs show it.
class _TolerantComparator extends LocalFileComparator {
  _TolerantComparator(Uri basedir, this.tolerance)
    : super(basedir.resolve('flutter_test_config.dart'));

  /// Allowed share of differing pixels, 0..1.
  final double tolerance;

  @override
  Future<bool> compare(Uint8List imageBytes, Uri golden) async {
    final result = await GoldenFileComparator.compareLists(
      imageBytes,
      await getGoldenBytes(golden),
    );
    try {
      if (result.passed) return true;
      if (result.diffPercent <= tolerance) {
        debugPrint(
          'golden $golden: ${(result.diffPercent * 100).toStringAsFixed(2)}% '
          'of pixels differ, within the '
          '${(tolerance * 100).toStringAsFixed(2)}% tolerance',
        );
        return true;
      }
      final error = await generateFailureOutput(result, golden, basedir);
      throw FlutterError(error);
    } finally {
      result.dispose();
    }
  }
}
