import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import 'components/components.dart';
import 'engine/engine_repository.dart';
import 'gallery/gallery_screen.dart';
import 'l10n/app_localizations.dart';
import 'lock/app_lock.dart';
import 'lock/lock_screen.dart';
import 'theme/theme.dart';
import 'theme/tokens.dart';
import 'theme/typography.dart';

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
      home: const HomeScreen(),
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

class HomeScreen extends ConsumerWidget {
  const HomeScreen({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final version = ref.watch(engineVersionProvider);
    final l10n = AppLocalizations.of(context);
    return Scaffold(
      body: SafeArea(
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(
              maxWidth: SynkSizes.galleryColumn,
            ),
            child: Padding(
              padding: const EdgeInsets.all(SynkSpace.gutter),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(version, style: SynkText.monoSmall),
                  if (kDebugMode) ...[
                    const SizedBox(height: SynkSpace.s16),
                    SecondaryButton(
                      label: l10n.openGallery,
                      onPressed: () =>
                          Navigator.of(context)
                              .pushNamed(GalleryScreen.routeName),
                    ),
                  ],
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}
