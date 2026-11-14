import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import 'gallery/gallery_screen.dart';
import 'l10n/app_localizations.dart';
import 'lock/app_lock.dart';
import 'lock/lock_screen.dart';
import 'screens/navigation.dart';
import 'screens/root.dart';
import 'theme/theme.dart';

const bool _openGallery = bool.fromEnvironment('SYNK_GALLERY');

class SynkApp extends StatelessWidget {
  const SynkApp({super.key, this.lock});

  /// The app lock; null runs without one (tests).
  final AppLock? lock;

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      onGenerateTitle: (context) => AppLocalizations.of(context).appTitle,
      debugShowCheckedModeBanner: false,
      theme: buildSynkTheme(),
      themeMode: ThemeMode.dark,
      // English only: the app delegate plus MaterialApp's default English
      // material and widgets localisations.
      localizationsDelegates: const [AppLocalizations.delegate],
      supportedLocales: AppLocalizations.supportedLocales,
      navigatorKey: synkNavigatorKey,
      home: const SynkRoot(),
      builder: switch (lock) {
        final AppLock lock => (context, child) => AppLockGate(
          lock: lock,
          child: child ?? const SizedBox.shrink(),
        ),
        null => null,
      },
      // Debug-only gallery route. `--dart-define=SYNK_GALLERY=true` opens it
      // at launch for visual review (desktop ignores `flutter run --route`).
      initialRoute: kDebugMode && _openGallery ? GalleryScreen.routeName : null,
      routes: {
        if (kDebugMode) GalleryScreen.routeName: (_) => const GalleryScreen(),
      },
    );
  }
}
