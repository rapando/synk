import 'package:material_ui/material_ui.dart';

/// The width of [text] on one line in [style].
double textWidth(
  String text,
  TextStyle style, {
  TextScaler textScaler = TextScaler.noScaling,
  TextDirection textDirection = TextDirection.ltr,
}) {
  final painter = TextPainter(
    text: TextSpan(text: text, style: style),
    textDirection: textDirection,
    textScaler: textScaler,
    maxLines: 1,
  )..layout();
  final width = painter.width;
  painter.dispose();
  return width;
}

/// [text] shortened in the middle with "…" so that it fits [maxWidth] on one
/// line in [style], keeping its start and its end (the extension):
/// "e2e-9470-sm…ple.bin". Unchanged when it fits.
String middleEllipsis(
  String text,
  TextStyle style,
  double maxWidth, {
  TextScaler textScaler = TextScaler.noScaling,
  TextDirection textDirection = TextDirection.ltr,
}) {
  const ellipsis = '…';
  bool fits(String s) =>
      textWidth(
        s,
        style,
        textScaler: textScaler,
        textDirection: textDirection,
      ) <=
      maxWidth;
  if (fits(text)) return text;
  final chars = text.characters.toList();
  String keep(int n) {
    final tail = n ~/ 2;
    final head = n - tail;
    return [
      ...chars.take(head),
      ellipsis,
      ...chars.skip(chars.length - tail),
    ].join();
  }

  // The most characters that still fit, by bisection.
  var lo = 0;
  var hi = chars.length - 1;
  while (lo < hi) {
    final mid = (lo + hi + 1) ~/ 2;
    if (fits(keep(mid))) {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  return keep(lo);
}

/// [text] on one line, shortened in the middle ([middleEllipsis]) to the
/// width it gets; read out in full.
class MiddleEllipsisText extends StatelessWidget {
  const MiddleEllipsisText(this.text, {super.key, required this.style});

  final String text;
  final TextStyle style;

  @override
  Widget build(BuildContext context) => LayoutBuilder(
    builder: (context, constraints) {
      final max = constraints.maxWidth;
      final shown = max.isFinite
          ? middleEllipsis(
              text,
              DefaultTextStyle.of(context).style.merge(style),
              max,
              textScaler: MediaQuery.textScalerOf(context),
              textDirection: Directionality.of(context),
            )
          : text;
      return Semantics(
        label: text,
        excludeSemantics: true,
        child: Text(shown, style: style, maxLines: 1, softWrap: false),
      );
    },
  );
}
