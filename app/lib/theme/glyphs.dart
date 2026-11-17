import 'dart:ui' show Offset, Path, Radius, Rect, RRect;

/// Stroke icons from the approved mockups, drawn on a 24-unit grid with round
/// caps and joins. Painted by `SynkIcon`; geometry lives here with the other
/// design tokens.
enum SynkGlyph {
  chat,
  swap,
  user,
  plus,
  up,
  file,
  check,
  pause,
  clock,
  search,
  back,
  phone,
  laptop,
  lock,
  play,
  close,
  checkDouble,
  chevron,
  qr,
  faceId,
  fingerprint,
  info;

  /// The glyph outline in 24-unit grid coordinates.
  Path get path {
    final p = Path();
    switch (this) {
      case SynkGlyph.chat:
        p
          ..moveTo(4, 5)
          ..lineTo(20, 5)
          ..lineTo(20, 16)
          ..lineTo(9, 16)
          ..lineTo(4, 20)
          ..close();
      case SynkGlyph.swap:
        p
          ..moveTo(4, 8)
          ..lineTo(18, 8)
          ..lineTo(15, 5)
          ..moveTo(20, 16)
          ..lineTo(6, 16)
          ..lineTo(9, 19);
      case SynkGlyph.user:
        p
          ..addOval(Rect.fromCircle(center: const Offset(12, 8), radius: 4))
          ..moveTo(4, 20)
          ..cubicTo(5.5, 16, 9, 15, 12, 15)
          ..cubicTo(15, 15, 18.5, 16, 20, 20);
      case SynkGlyph.plus:
        p
          ..moveTo(12, 5)
          ..lineTo(12, 19)
          ..moveTo(5, 12)
          ..lineTo(19, 12);
      case SynkGlyph.up:
        p
          ..moveTo(12, 19)
          ..lineTo(12, 5)
          ..moveTo(6, 11)
          ..lineTo(12, 5)
          ..lineTo(18, 11);
      case SynkGlyph.file:
        p
          ..moveTo(6, 3)
          ..lineTo(14, 3)
          ..lineTo(18, 7)
          ..lineTo(18, 21)
          ..lineTo(6, 21)
          ..close()
          ..moveTo(14, 3)
          ..lineTo(14, 7)
          ..lineTo(18, 7);
      case SynkGlyph.check:
        p
          ..moveTo(5, 12)
          ..lineTo(10, 17)
          ..lineTo(19, 7);
      case SynkGlyph.pause:
        p
          ..moveTo(8, 5)
          ..lineTo(8, 19)
          ..moveTo(16, 5)
          ..lineTo(16, 19);
      case SynkGlyph.clock:
        p
          ..addOval(Rect.fromCircle(center: const Offset(12, 12), radius: 9))
          ..moveTo(12, 7)
          ..lineTo(12, 12)
          ..lineTo(15, 14);
      case SynkGlyph.search:
        p
          ..addOval(Rect.fromCircle(center: const Offset(11, 11), radius: 6))
          ..moveTo(16, 16)
          ..lineTo(20, 20);
      case SynkGlyph.back:
        p
          ..moveTo(15, 5)
          ..lineTo(8, 12)
          ..lineTo(15, 19);
      case SynkGlyph.phone:
        p.addRRect(
          RRect.fromRectAndRadius(
            const Rect.fromLTWH(7, 3, 10, 18),
            const Radius.circular(2),
          ),
        );
      case SynkGlyph.laptop:
        p
          ..moveTo(5, 6)
          ..lineTo(19, 6)
          ..lineTo(19, 15)
          ..lineTo(5, 15)
          ..close()
          ..moveTo(3, 18)
          ..lineTo(21, 18);
      case SynkGlyph.lock:
        p
          ..addRRect(
            RRect.fromRectAndRadius(
              const Rect.fromLTWH(5, 11, 14, 9),
              const Radius.circular(2),
            ),
          )
          ..moveTo(8, 11)
          ..lineTo(8, 8)
          ..arcToPoint(const Offset(16, 8), radius: const Radius.circular(4))
          ..lineTo(16, 11);
      case SynkGlyph.play:
        p
          ..moveTo(9, 6)
          ..lineTo(18, 12)
          ..lineTo(9, 18)
          ..close();
      case SynkGlyph.close:
        p
          ..moveTo(6, 6)
          ..lineTo(18, 18)
          ..moveTo(18, 6)
          ..lineTo(6, 18);
      case SynkGlyph.checkDouble:
        p
          ..moveTo(2, 12)
          ..lineTo(7, 17)
          ..lineTo(16, 7)
          ..moveTo(11, 16)
          ..lineTo(12, 17)
          ..lineTo(22, 7);
      case SynkGlyph.chevron:
        p
          ..moveTo(9, 5)
          ..lineTo(16, 12)
          ..lineTo(9, 19);
      case SynkGlyph.qr:
        p
          ..addRRect(
            RRect.fromRectAndRadius(
              const Rect.fromLTWH(4, 4, 6, 6),
              const Radius.circular(1),
            ),
          )
          ..addRRect(
            RRect.fromRectAndRadius(
              const Rect.fromLTWH(14, 4, 6, 6),
              const Radius.circular(1),
            ),
          )
          ..addRRect(
            RRect.fromRectAndRadius(
              const Rect.fromLTWH(4, 14, 6, 6),
              const Radius.circular(1),
            ),
          )
          ..moveTo(14, 14)
          ..lineTo(14, 14.1)
          ..moveTo(20, 14)
          ..lineTo(20, 14.1)
          ..moveTo(17, 17)
          ..lineTo(17, 17.1)
          ..moveTo(14, 20)
          ..lineTo(14, 20.1)
          ..moveTo(20, 20)
          ..lineTo(20, 20.1);
      case SynkGlyph.faceId:
        p
          ..moveTo(4, 8)
          ..lineTo(4, 6)
          ..quadraticBezierTo(4, 4, 6, 4)
          ..lineTo(8, 4)
          ..moveTo(16, 4)
          ..lineTo(18, 4)
          ..quadraticBezierTo(20, 4, 20, 6)
          ..lineTo(20, 8)
          ..moveTo(20, 16)
          ..lineTo(20, 18)
          ..quadraticBezierTo(20, 20, 18, 20)
          ..lineTo(16, 20)
          ..moveTo(8, 20)
          ..lineTo(6, 20)
          ..quadraticBezierTo(4, 20, 4, 18)
          ..lineTo(4, 16)
          ..moveTo(9, 9.5)
          ..lineTo(9, 11)
          ..moveTo(15, 9.5)
          ..lineTo(15, 11)
          ..moveTo(12, 9.5)
          ..lineTo(12, 13)
          ..lineTo(11, 13)
          ..moveTo(9, 15.5)
          ..quadraticBezierTo(12, 18, 15, 15.5);
      case SynkGlyph.fingerprint:
        p
          ..moveTo(5, 10)
          ..arcToPoint(const Offset(19, 10), radius: const Radius.circular(7))
          ..lineTo(19, 13)
          ..moveTo(8, 20)
          ..lineTo(8, 10)
          ..arcToPoint(const Offset(16, 10), radius: const Radius.circular(4))
          ..lineTo(16, 15)
          ..lineTo(15, 19)
          ..moveTo(12, 10)
          ..lineTo(12, 15)
          ..quadraticBezierTo(12, 18, 10.5, 20.5)
          ..moveTo(5, 14)
          ..lineTo(5, 15)
          ..quadraticBezierTo(5, 18, 4, 20);
      case SynkGlyph.info:
        p
          ..addOval(const Rect.fromLTWH(3, 3, 18, 18))
          ..moveTo(12, 11)
          ..lineTo(12, 16)
          ..moveTo(12, 8)
          ..lineTo(12, 8.1);
    }
    return p;
  }
}
