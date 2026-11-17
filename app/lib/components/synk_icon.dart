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
    this.filled = false,
  });

  final SynkGlyph glyph;

  /// Defaults to the ambient text colour.
  final Color? color;
  final double size;
  final String? semanticLabel;

  /// The filled form (selected tab): the outline is filled and bolder.
  final bool filled;

  @override
  Widget build(BuildContext context) {
    final paint = CustomPaint(
      size: Size.square(size),
      painter: _GlyphPainter(
        glyph,
        color ??
            DefaultTextStyle.of(context).style.color ??
            SynkColors.textHigh,
        filled,
      ),
    );
    final label = semanticLabel;
    if (label == null) return ExcludeSemantics(child: paint);
    return Semantics(label: label, image: true, child: paint);
  }
}

class _GlyphPainter extends CustomPainter {
  const _GlyphPainter(this.glyph, this.color, this.filled);

  final SynkGlyph glyph;
  final Color color;
  final bool filled;

  @override
  void paint(Canvas canvas, Size size) {
    final scale = size.shortestSide / SynkSizes.iconGrid;
    canvas.scale(scale);
    if (filled) {
      canvas.drawPath(
        glyph.path,
        Paint()
          ..color = color
          ..style = PaintingStyle.fill
          ..isAntiAlias = true,
      );
    }
    canvas.drawPath(
      glyph.path,
      Paint()
        ..color = color
        ..style = PaintingStyle.stroke
        ..strokeWidth = filled
            ? SynkSizes.iconStrokeFilled
            : SynkSizes.iconStroke
        ..strokeCap = StrokeCap.round
        ..strokeJoin = StrokeJoin.round
        ..isAntiAlias = true,
    );
  }

  @override
  bool shouldRepaint(_GlyphPainter old) =>
      old.glyph != glyph || old.color != color || old.filled != filled;
}
