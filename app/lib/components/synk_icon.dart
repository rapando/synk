import 'package:material_ui/material_ui.dart';

import '../theme/glyphs.dart';
import '../theme/tokens.dart';

/// A stroke icon from the mockup icon set.
///
/// Decorative unless [semanticLabel] is given.
class SynkIcon extends StatelessWidget {
  const SynkIcon(
    this.glyph, {
    super.key,
    this.color,
    this.size = SynkSizes.icon,
    this.semanticLabel,
  });

  final SynkGlyph glyph;

  /// Defaults to the ambient text colour.
  final Color? color;
  final double size;
  final String? semanticLabel;

  @override
  Widget build(BuildContext context) {
    final paint = CustomPaint(
      size: Size.square(size),
      painter: _GlyphPainter(
        glyph,
        color ??
            DefaultTextStyle.of(context).style.color ??
            SynkColors.textHigh,
      ),
    );
    final label = semanticLabel;
    if (label == null) return ExcludeSemantics(child: paint);
    return Semantics(label: label, image: true, child: paint);
  }
}

class _GlyphPainter extends CustomPainter {
  const _GlyphPainter(this.glyph, this.color);

  final SynkGlyph glyph;
  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final scale = size.shortestSide / SynkSizes.iconGrid;
    canvas.scale(scale);
    canvas.drawPath(
      glyph.path,
      Paint()
        ..color = color
        ..style = PaintingStyle.stroke
        ..strokeWidth = SynkSizes.iconStroke
        ..strokeCap = StrokeCap.round
        ..strokeJoin = StrokeJoin.round
        ..isAntiAlias = true,
    );
  }

  @override
  bool shouldRepaint(_GlyphPainter old) =>
      old.glyph != glyph || old.color != color;
}
