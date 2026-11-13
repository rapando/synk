import 'package:material_ui/material_ui.dart';

import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'synk_icon.dart';

enum SynkAvatarSize {
  /// Desktop sidebar rows.
  compact,

  /// List rows.
  regular,

  /// Invite confirmation.
  large,
}

/// A person (initial in a circle) or a device (icon in a rounded square).
/// Decorative: the name next to it carries the meaning.
class SynkAvatar extends StatelessWidget {
  /// A person; [name] may include a leading `@`.
  const SynkAvatar({
    super.key,
    required String this.name,
    this.size = SynkAvatarSize.regular,
  }) : glyph = null;

  /// One of the user's own devices.
  const SynkAvatar.device({
    super.key,
    required SynkGlyph this.glyph,
    this.size = SynkAvatarSize.regular,
  }) : name = null;

  final String? name;
  final SynkGlyph? glyph;
  final SynkAvatarSize size;

  double get _extent => switch (size) {
    SynkAvatarSize.compact => SynkSizes.avatarCompact,
    SynkAvatarSize.regular => SynkSizes.avatar,
    SynkAvatarSize.large => SynkSizes.avatarLarge,
  };

  TextStyle get _style => switch (size) {
    SynkAvatarSize.compact => SynkText.avatarSmall,
    SynkAvatarSize.regular => SynkText.avatar,
    SynkAvatarSize.large => SynkText.avatarLarge,
  };

  static String initialOf(String name) {
    final trimmed = name.trim().replaceFirst(RegExp('^@'), '');
    if (trimmed.isEmpty) return '';
    return String.fromCharCode(trimmed.runes.first).toUpperCase();
  }

  @override
  Widget build(BuildContext context) {
    final device = glyph;
    return ExcludeSemantics(
      child: Container(
        width: _extent,
        height: _extent,
        alignment: Alignment.center,
        decoration: BoxDecoration(
          color: SynkColors.surface2,
          shape: device == null ? BoxShape.circle : BoxShape.rectangle,
          borderRadius: device == null
              ? null
              : BorderRadius.circular(SynkRadii.medium),
        ),
        child: device == null
            ? Text(initialOf(name ?? ''), style: _style)
            : SynkIcon(device, color: SynkColors.textMuted),
      ),
    );
  }
}
