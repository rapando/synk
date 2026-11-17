import 'package:cupertino_ui/cupertino_ui.dart'
    show
        CupertinoPageTransitionsBuilder,
        CupertinoTextThemeData,
        CupertinoThemeData;
import 'package:material_ui/material_ui.dart';

import 'tokens.dart';
import 'typography.dart';

/// The single, dark app theme.
ThemeData buildSynkTheme({TargetPlatform? platform}) {
  const scheme = ColorScheme.dark(
    surface: SynkColors.canvas,
    onSurface: SynkColors.textHigh,
    onSurfaceVariant: SynkColors.textMuted,
    surfaceContainerLow: SynkColors.surface1,
    surfaceContainer: SynkColors.surface1,
    surfaceContainerHigh: SynkColors.surface2,
    primary: SynkColors.cyanSolid,
    onPrimary: SynkColors.onCyan,
    secondary: SynkColors.cyan,
    tertiary: SynkColors.emerald,
    error: SynkColors.rose,
    outline: SynkColors.line,
    outlineVariant: SynkColors.line,
    scrim: SynkColors.scrim,
  );

  return ThemeData(
    brightness: Brightness.dark,
    platform: platform,
    colorScheme: scheme,
    // Edge-swipe back on iOS and macOS; Android keeps its own transition.
    pageTransitionsTheme: const PageTransitionsTheme(
      builders: {
        TargetPlatform.iOS: CupertinoPageTransitionsBuilder(),
        TargetPlatform.macOS: CupertinoPageTransitionsBuilder(),
      },
    ),
    // Cupertino widgets (dialogs) take the app's colour and font.
    cupertinoOverrideTheme: CupertinoThemeData(
      brightness: Brightness.dark,
      primaryColor: SynkColors.cyan,
      scaffoldBackgroundColor: SynkColors.canvas,
      textTheme: CupertinoTextThemeData(
        primaryColor: SynkColors.cyan,
        textStyle: SynkText.body.copyWith(fontSize: 17),
        actionTextStyle: SynkText.body.copyWith(
          fontSize: 17,
          color: SynkColors.cyan,
        ),
      ),
    ),
    navigationBarTheme: NavigationBarThemeData(
      height: SynkSizes.navBar,
      elevation: 0,
      backgroundColor: SynkColors.surface1,
      surfaceTintColor: SynkColors.transparent,
      shadowColor: SynkColors.transparent,
      indicatorColor: SynkColors.avatarTints.first,
      labelTextStyle: WidgetStateProperty.resolveWith(
        (states) => SynkText.micro.copyWith(
          color: states.contains(WidgetState.selected)
              ? SynkColors.textHigh
              : SynkColors.textMuted,
          fontWeight: states.contains(WidgetState.selected)
              ? FontWeight.w600
              : FontWeight.w500,
        ),
      ),
    ),
    dialogTheme: DialogThemeData(
      backgroundColor: SynkColors.surface2,
      surfaceTintColor: SynkColors.transparent,
      shadowColor: SynkColors.transparent,
      elevation: 0,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(SynkSizes.dialogRadius),
      ),
      titleTextStyle: SynkText.heading,
      contentTextStyle: SynkText.body.copyWith(color: SynkColors.textMuted),
    ),
    scaffoldBackgroundColor: SynkColors.canvas,
    canvasColor: SynkColors.canvas,
    fontFamily: SynkFonts.sans,
    dividerColor: SynkColors.line,
    splashFactory: NoSplash.splashFactory,
    highlightColor: SynkColors.line,
    hoverColor: SynkColors.line,
    focusColor: SynkColors.line,
    textSelectionTheme: const TextSelectionThemeData(
      cursorColor: SynkColors.cyan,
      selectionColor: SynkColors.dropBorder,
      selectionHandleColor: SynkColors.cyan,
    ),
    textTheme: TextTheme(
      headlineSmall: SynkText.display,
      titleLarge: SynkText.title,
      titleMedium: SynkText.titleSmall,
      titleSmall: SynkText.rowTitle,
      bodyLarge: SynkText.rowTitle,
      bodyMedium: SynkText.body,
      bodySmall: SynkText.caption,
      labelLarge: SynkText.button,
      labelMedium: SynkText.pill,
      labelSmall: SynkText.micro,
    ),
  );
}
