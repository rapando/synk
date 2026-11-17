import 'package:material_ui/material_ui.dart';

/// How the running platform styles chrome. Reads `Theme.of(context).platform`
/// so tests and goldens can pick iOS or Android with the theme alone.
extension SynkPlatformStyle on BuildContext {
  TargetPlatform get _platform => Theme.of(this).platform;

  /// iPhone or iPad: large titles, an iOS tab bar, Cupertino dialogs.
  bool get isIOS => _platform == TargetPlatform.iOS;

  /// Apple platforms: Cupertino dialogs and edge-swipe back.
  bool get isApple => isIOS || _platform == TargetPlatform.macOS;
}
