import 'package:material_ui/material_ui.dart';

/// Design tokens. Values come from the approved mockups
/// (`docs/design/review-mockups.html`, the `--m-*` product palette and the
/// product-mock CSS). Widgets reference tokens by name and never use literal
/// colours, sizes, or font names.
abstract final class SynkColors {
  static const Color transparent = Color(0x00000000);

  // Surfaces.
  static const Color canvas = Color(0xFF0B0F17);
  static const Color surface1 = Color(0xFF131B2E);
  static const Color surface2 = Color(0xFF1E293B);

  /// 1 px separators and borders (white at 8%).
  static const Color line = Color(0x14FFFFFF);

  /// Progress-bar track (white at 9%).
  static const Color track = Color(0x17FFFFFF);

  /// Sheet grab handle (white at 20%).
  static const Color grab = Color(0x33FFFFFF);

  /// Dim layer behind a sheet.
  static const Color scrim = Color(0x9905080E);

  // Text.
  static const Color textHigh = Color(0xFFF1F5F9);
  static const Color textMuted = Color(0xFF8492A6);

  // Signal. Cyan text and icons use [cyan]; filled cyan surfaces use
  // [cyanSolid] with [onCyan] content.
  static const Color cyan = Color(0xFF22D3EE);
  static const Color cyanSolid = Color(0xFF06B6D4);
  static const Color onCyan = Color(0xFF06222A);
  static const Color emerald = Color(0xFF34D399);
  static const Color amber = Color(0xFFFBBF24);
  static const Color rose = Color(0xFFFB7185);
  static const Color blue = Color(0xFF60A5FA);

  /// Outgoing bubble fill: cyan at 16% over the canvas.
  static const Color bubbleOutgoing = Color(0xFF0A2A35);

  /// File tile inside a bubble or row (white at 8%, a neutral lift).
  static const Color tile = Color(0x14FFFFFF);

  /// Switch track when off (white at 16%).
  static const Color toggleOff = Color(0x29FFFFFF);

  /// Avatar tints: the five signal colours at 18%. A name picks one by hash.
  static const List<Color> avatarTints = [
    Color(0x2E22D3EE),
    Color(0x2E60A5FA),
    Color(0x2E34D399),
    Color(0x2EFBBF24),
    Color(0x2EFB7185),
  ];

  /// Tab-bar hairline and the translucent search field (white at 7%).
  static const Color field = Color(0x12FFFFFF);

  /// Connection-banner fill (amber at 10%).
  static const Color amberWash = Color(0x1AFBBF24);

  /// Key-change banner fill (rose at 10%).
  static const Color roseWash = Color(0x1AFB7185);

  /// Desktop drop overlay fill (canvas at 85%).
  static const Color dropScrim = Color(0xD90B0F17);

  /// Desktop drop-zone dashed border (cyan at 40%).
  static const Color dropBorder = Color(0x6622D3EE);

  /// Media thumbnail placeholder gradient.
  static const List<Color> thumbGradient = [
    Color(0xFF12303A),
    Color(0xFF1A2440),
    Color(0xFF0E1A2C),
  ];
  static const List<double> thumbGradientStops = [0, 0.6, 1];
}

/// Spacing. Named by pixel value; the mockups use a 4 px rhythm with a few
/// half steps (6, 10, 14, 18) and two hairline offsets (3, 7).
abstract final class SynkSpace {
  static const double s2 = 2;
  static const double s3 = 3;
  static const double s4 = 4;
  static const double s5 = 5;
  static const double s6 = 6;
  static const double s7 = 7;
  static const double s8 = 8;
  static const double s9 = 9;
  static const double s10 = 10;
  static const double s12 = 12;
  static const double s14 = 14;
  static const double s16 = 16;
  static const double s18 = 18;
  static const double s20 = 20;
  static const double s24 = 24;
  static const double s28 = 28;
  static const double s32 = 32;
  static const double s48 = 48;

  /// Top of the Set up column (mockup screen 1).
  static const double s72 = 72;

  /// Top of the Invite confirmation column (mockup screen 8).
  static const double s120 = 120;

  /// Screen gutter.
  static const double gutter = s16;
}

/// Corner radii as used in the mockups.
abstract final class SynkRadii {
  /// Progress bars, thumbnails, selected desktop rows.
  static const double small = 9;

  /// Device avatars, the connection banner.
  static const double medium = 10;

  /// Inputs and the desktop drop zone.
  static const double field = 12;

  /// File bubbles and the desktop window.
  static const double bubble = 14;

  /// Message bubble corners, and the small corner on the tail side.
  static const double message = 18;
  static const double messageTail = 6;

  /// Inset grouped lists and sheet groups.
  static const double group = 12;

  /// File tile in a bubble or row.
  static const double tile = 11;

  /// Top corners of a bottom sheet.
  static const double sheet = 22;

  /// Phone frame in the gallery.
  static const double frame = 28;

  /// The app mark on Set up and the lock screen.
  static const double mark = 20;

  /// Pills, buttons, circles.
  static const double full = 999;
}

/// Fixed component dimensions.
abstract final class SynkSizes {
  static const double hairline = 1;
  static const double icon = 18;

  /// Icon stroke width in the 24-unit icon grid.
  static const double iconStroke = 1.8;
  static const double iconStrokeFilled = 2.4;
  static const double iconGrid = 24;

  static const double avatar = 36;

  /// Avatar in a phone list row.
  static const double avatarRow = 48;
  static const double avatarHeader = 32;

  /// Chats row height (avatar plus 4 px above and below).
  static const double chatRow = 56;
  static const double tabBar = 49;
  static const double tabIcon = 24;
  static const double navBar = 72;

  /// File tile side, and the progress ring drawn around it.
  static const double tick = 14;
  static const double fileTile = 44;
  static const double fileTileRinged = 40;
  static const double ring = 50;
  static const double ringStroke = 2.5;

  /// Composer field and send button inside it.
  static const double composerField = 44;
  static const double sendButton = 32;
  static const double searchField = 36;

  /// Large iOS-style screen title row.
  static const double appMark = 72;
  static const double appMarkGlyph = 36;
  static const double biometricGlyph = 72;
  static const double buttonHeight = 50;
  static const double chevron = 16;
  static const double settingsRow = 52;
  static const double dialogRadius = 28;
  static const double dialogMax = 320;
  static const double avatarCompact = 28;
  static const double avatarLarge = 64;
  static const double statusDot = 7;
  static const double progressBar = 4;
  static const double circleButton = 36;

  /// Minimum tap target for anything tappable.
  static const double tapTarget = 44;

  static const double toggleWidth = 51;
  static const double toggleHeight = 31;
  static const double toggleKnob = 27;
  static const double toggleInset = 2;

  static const double grabWidth = 36;
  static const double grabHeight = 4;

  static const double thumbnailHeight = 96;

  /// Bubble width as a fraction of the conversation width.
  static const double bubbleFraction = 0.88;
  static const double bubbleFractionDesktop = 0.6;

  /// Width at and above which the two-column desktop layout is used.
  static const double desktopBreakpoint = 720;
  static const double sidebarMin = 210;
  static const double sidebarMax = 260;

  /// Sidebar width as a fraction of the window, clamped to min/max.
  static const double sidebarFraction = 0.25;

  /// Gallery frames.
  static const double phoneFrameWidth = 360;
  static const double phoneFrameHeight = 600;
  static const double desktopFrameWidth = 760;
  static const double desktopFrameHeight = 440;

  /// Centred single-column screens (Set up, Invite confirmation, splash) on
  /// wide windows.
  static const double formColumn = 420;

  /// Side of the invite QR code (plus its light quiet zone).
  static const double qrCode = 200;

  /// Width of the component column in the gallery.
  static const double galleryColumn = 520;

  /// Transfer details as a right-hand panel on desktop.
  static const double detailsPanel = 340;

  /// Narrowest conversation beside the details panel; below it the panel
  /// covers the conversation as a sheet.
  static const double conversationMin = 480;

  /// Maximum width of the You pane on desktop.
  static const double youPane = 560;

  /// Dash and gap of the desktop drop overlay border.
  static const double dropDash = 6;
  static const double dropGap = 4;

  /// Maximum height of the picked-files list in the composer tray.
  static const double trayList = 168;

  /// The widest the "Album: name" chip grows beside the note field.
  static const double chipMax = 180;
}

/// Opacities.
abstract final class SynkOpacity {
  /// A control that cannot be used right now.
  static const double disabled = 0.4;
}

/// Font family names; must match `pubspec.yaml`.
abstract final class SynkFonts {
  static const String sans = 'Inter';
  static const String mono = 'JetBrains Mono';
}

abstract final class SynkDurations {
  static const Duration toggle = Duration(milliseconds: 150);

  /// Scrolling a conversation to its newest file.
  static const Duration scroll = Duration(milliseconds: 200);
}
