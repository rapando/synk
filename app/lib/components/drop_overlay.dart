import 'package:material_ui/material_ui.dart';

import '../theme/tokens.dart';
import '../theme/typography.dart';

/// Shown over the conversation while files are dragged onto it (desktop):
/// a dashed cyan frame with one line ("Drop to send to @name").
class DropOverlay extends StatelessWidget {
  const DropOverlay({super.key, required this.label});

  final String label;

  @override
  Widget build(BuildContext context) => Semantics(
    liveRegion: true,
    child: ColoredBox(
      color: SynkColors.dropScrim,
      child: Padding(
        padding: const EdgeInsets.all(SynkSpace.s16),
        child: CustomPaint(
          painter: const _DashedFrame(),
          child: Center(
            child: Padding(
              padding: const EdgeInsets.all(SynkSpace.s16),
              child: Text(
                label,
                textAlign: TextAlign.center,
                style: SynkText.bodyStrong.copyWith(color: SynkColors.cyan),
              ),
            ),
          ),
        ),
      ),
    ),
  );
}

class _DashedFrame extends CustomPainter {
  const _DashedFrame();

  @override
  void paint(Canvas canvas, Size size) {
    final rect = RRect.fromRectAndRadius(
      Offset.zero & size,
      const Radius.circular(SynkRadii.field),
    ).deflate(SynkSizes.hairline / 2);
    final paint = Paint()
      ..color = SynkColors.dropBorder
      ..style = PaintingStyle.stroke
      ..strokeWidth = SynkSizes.hairline;
    for (final metric in (Path()..addRRect(rect)).computeMetrics()) {
      var d = 0.0;
      while (d < metric.length) {
        final end = (d + SynkSizes.dropDash).clamp(0.0, metric.length);
        canvas.drawPath(metric.extractPath(d, end), paint);
        d = end + SynkSizes.dropGap;
      }
    }
  }

  @override
  bool shouldRepaint(_DashedFrame oldDelegate) => false;
}
