import 'package:material_ui/material_ui.dart';

import 'tokens.dart';
import 'typography.dart';

/// The single, dark app theme.
ThemeData buildSynkTheme() {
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
    colorScheme: scheme,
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
