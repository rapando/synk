import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'synk_icon.dart';

/// The extension label of [name] ("PDF", "MOV"), or null when it has none
/// or is too long to read as a label.
String? fileExtensionLabel(String name) {
  final dot = name.lastIndexOf('.');
  if (dot <= 0 || dot == name.length - 1) return null;
  final ext = name.substring(dot + 1);
  if (ext.runes.length > 4) return null;
  return ext.toUpperCase();
}

/// A 44 px neutral tile for one file: its extension in mono, or its
/// [thumbnail] when it has one. While a file moves or is paused ([progress]
/// set) the tile is round with a circular progress ring around it and
/// [centre] (the pause or play icon) in the middle.
///
/// The ring paints itself: only this widget repaints on a progress update.
class SynkFileTile extends StatelessWidget {
  const SynkFileTile({
    super.key,
    required this.name,
    this.thumbnail,
    this.progress,
    this.paused = false,
    this.centre,
    this.glyph,
    this.glyphColor,
  });

  final String name;
  final Widget? thumbnail;

  /// 0 to 1 while moving or paused; null draws no ring.
  final double? progress;
  final bool paused;

  /// Replaces the extension label (pause or play while a ring shows).
  final Widget? centre;

  /// An icon in place of the extension label (waiting, done rows).
  final SynkGlyph? glyph;
  final Color? glyphColor;

  @override
  Widget build(BuildContext context) {
    final ringed = progress != null;
    final side = ringed ? SynkSizes.fileTileRinged : SynkSizes.fileTile;
    final thumb = thumbnail;
    final label = fileExtensionLabel(name);
    final Widget inner =
        centre ??
        (glyph != null
            ? SynkIcon(glyph!, color: glyphColor ?? SynkColors.textMuted)
            : thumb ??
                  (label != null
                      ? Text(
                          label,
                          // High-contrast: the tile is a lifted surface.
                          style: SynkText.extension,
                          maxLines: 1,
                        )
                      : const SynkIcon(
                          SynkGlyph.file,
                          color: SynkColors.textMuted,
                        )));
    final tile = Container(
      width: side,
      height: side,
      alignment: Alignment.center,
      clipBehavior: Clip.antiAlias,
      decoration: BoxDecoration(
        color: SynkColors.tile,
        shape: ringed ? BoxShape.circle : BoxShape.rectangle,
        borderRadius: ringed ? null : BorderRadius.circular(SynkRadii.tile),
      ),
      child: inner,
    );
    return ExcludeSemantics(
      child: SizedBox.square(
        dimension: SynkSizes.ring,
        child: Stack(
          alignment: Alignment.center,
          children: [
            if (ringed)
              Positioned.fill(
                child: RepaintBoundary(
                  child: CustomPaint(
                    painter: _RingPainter(
                      value: progress!.clamp(0.0, 1.0),
                      color: paused ? SynkColors.amber : SynkColors.cyanSolid,
                    ),
                  ),
                ),
              ),
            tile,
          ],
        ),
      ),
    );
  }
}

/// Percent of [value] as a screen-reader value, for the widget that wraps a
/// ringed tile.
String ringPercent(BuildContext context, double value) =>
    AppLocalizations.of(context).percent((value.clamp(0.0, 1.0) * 100).round());

class _RingPainter extends CustomPainter {
  const _RingPainter({required this.value, required this.color});

  final double value;
  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final stroke = SynkSizes.ringStroke;
    final rect = Offset.zero & size;
    final arc = rect.deflate(stroke / 2);
    canvas.drawArc(
      arc,
      0,
      math.pi * 2,
      false,
      Paint()
        ..color = SynkColors.track
        ..style = PaintingStyle.stroke
        ..strokeWidth = stroke
        ..isAntiAlias = true,
    );
    if (value <= 0) return;
    canvas.drawArc(
      arc,
      -math.pi / 2,
      math.pi * 2 * value,
      false,
      Paint()
        ..color = color
        ..style = PaintingStyle.stroke
        ..strokeWidth = stroke
        ..strokeCap = StrokeCap.round
        ..isAntiAlias = true,
    );
  }

  @override
  bool shouldRepaint(_RingPainter old) =>
      old.value != value || old.color != color;
}
