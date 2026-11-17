import 'package:material_ui/material_ui.dart';

import 'tokens.dart';

/// Type styles from the mockups. Inter for interface text; JetBrains Mono
/// with tabular figures for numbers, sizes, and usernames.
abstract final class SynkText {
  static const double _lineHeight = 1.4;
  static const List<FontFeature> _tabular = [FontFeature.tabularFigures()];

  static const TextStyle _sans = TextStyle(
    fontFamily: SynkFonts.sans,
    height: _lineHeight,
    color: SynkColors.textHigh,
    fontWeight: FontWeight.w400,
    // Keep goldens and layout identical across platforms.
    leadingDistribution: TextLeadingDistribution.even,
  );

  static const TextStyle _mono = TextStyle(
    fontFamily: SynkFonts.mono,
    height: _lineHeight,
    color: SynkColors.textHigh,
    fontWeight: FontWeight.w400,
    fontFeatures: _tabular,
    leadingDistribution: TextLeadingDistribution.even,
  );

  /// Large one-off heading (set-up screen).
  static final TextStyle display = _sans.copyWith(
    fontSize: 22,
    fontWeight: FontWeight.w600,
  );

  /// Large screen title on iOS (Chats, Transfers, You).
  static final TextStyle largeTitle = _sans.copyWith(
    fontSize: 34,
    fontWeight: FontWeight.w700,
    height: 1.2,
  );

  /// Friendly title on Set up and the lock screen.
  static final TextStyle hero = _sans.copyWith(
    fontSize: 28,
    fontWeight: FontWeight.w700,
    height: 1.2,
  );

  /// File extension label on a file tile (PDF, MOV).
  static final TextStyle extension = _mono.copyWith(
    fontSize: 11,
    fontWeight: FontWeight.w500,
    height: 1,
  );

  /// Title of a row in an inset grouped list.
  static final TextStyle groupTitle = _sans.copyWith(fontSize: 16);

  /// Chat row name.
  static final TextStyle chatName = _mono.copyWith(
    fontSize: 15,
    fontWeight: FontWeight.w500,
    height: 1.3,
  );

  /// The "Synk" wordmark (splash, Set up); coloured cyan where used.
  static final TextStyle wordmark = _sans.copyWith(
    fontSize: 20,
    fontWeight: FontWeight.w600,
    color: SynkColors.cyan,
  );

  /// Invite confirmation question.
  static final TextStyle heading = _sans.copyWith(
    fontSize: 19,
    fontWeight: FontWeight.w600,
  );

  /// Screen title in the top bar.
  static final TextStyle title = _sans.copyWith(
    fontSize: 17,
    fontWeight: FontWeight.w600,
  );

  /// Conversation header and sheet headings.
  static final TextStyle titleSmall = _sans.copyWith(
    fontSize: 15,
    fontWeight: FontWeight.w600,
  );

  /// List-row title.
  static final TextStyle rowTitle = _sans.copyWith(
    fontSize: 14,
    fontWeight: FontWeight.w500,
  );

  /// Base body text.
  static final TextStyle body = _sans.copyWith(fontSize: 13);

  /// File name inside a bubble.
  static final TextStyle bodyStrong = body.copyWith(
    fontWeight: FontWeight.w500,
  );

  /// Row subtitles, banners, hints.
  static final TextStyle caption = _sans.copyWith(
    fontSize: 12,
    color: SynkColors.textMuted,
  );

  /// Status line inside a bubble; header route line.
  static final TextStyle status = _sans.copyWith(
    fontSize: 11.5,
    color: SynkColors.textMuted,
  );

  /// Times and tab labels.
  static final TextStyle micro = _sans.copyWith(
    fontSize: 11,
    color: SynkColors.textMuted,
  );

  /// Upper-case section label.
  static final TextStyle sectionLabel = _sans.copyWith(
    fontSize: 11,
    fontWeight: FontWeight.w600,
    letterSpacing: 0.77,
    color: SynkColors.textMuted,
  );

  /// Pill label.
  static final TextStyle pill = _sans.copyWith(
    fontSize: 11,
    fontWeight: FontWeight.w600,
    letterSpacing: 0.33,
  );

  /// Button label.
  static final TextStyle button = _sans.copyWith(
    fontSize: 14,
    fontWeight: FontWeight.w600,
  );

  /// Inline text action at row size ("Show code", "Cancel").
  static final TextStyle action = _sans.copyWith(fontSize: 13);

  /// Emphasised inline action inside a field ("Add").
  static final TextStyle actionStrong = action.copyWith(
    fontWeight: FontWeight.w600,
  );

  /// Avatar initials, by avatar size.
  static final TextStyle avatarSmall = _sans.copyWith(
    fontSize: 12,
    fontWeight: FontWeight.w600,
  );
  static final TextStyle avatar = _sans.copyWith(
    fontSize: 13,
    fontWeight: FontWeight.w600,
  );
  static final TextStyle avatarRow = _sans.copyWith(
    fontSize: 18,
    fontWeight: FontWeight.w600,
  );
  static final TextStyle avatarLarge = _sans.copyWith(
    fontSize: 22,
    fontWeight: FontWeight.w600,
  );

  /// Mono text at row-title size (usernames as titles, input text).
  static final TextStyle monoLarge = _mono.copyWith(fontSize: 14);

  /// Mono values (key-value grid).
  static final TextStyle mono = _mono.copyWith(fontSize: 13);

  /// Mono subtitle (usernames under a device name).
  static final TextStyle monoSmall = _mono.copyWith(
    fontSize: 12,
    color: SynkColors.textMuted,
  );

  /// Big percentage in the transfer-details sheet.
  static final TextStyle monoDisplay = _mono.copyWith(
    fontSize: 36,
    fontWeight: FontWeight.w500,
  );
}
