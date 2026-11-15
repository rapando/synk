import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:share_plus/share_plus.dart';
import 'package:synk_platform_keys/synk_platform_keys.dart';

import '../engine/platform_keys.dart';

/// What the platform says about this device.
@immutable
class DeviceInfo {
  const DeviceInfo({required this.name, required this.biometrics});

  /// "Pixel 9", "Sam's MacBook Pro"; empty when unknown.
  final String name;

  /// A fingerprint (Android) or Touch ID (macOS) is enrolled.
  final bool biometrics;
}

/// Device name and biometrics, read once from the native plugin. Unknown
/// (no plugin, an error) reads as no name and no biometrics.
final deviceInfoProvider = FutureProvider<DeviceInfo>((ref) async {
  final a = await callNative(synkPlatformKeysChannel, 'deviceInfo', const {});
  if (a.status != 'ok') return const DeviceInfo(name: '', biometrics: false);
  return DeviceInfo(
    name: a.field<String>('name') ?? '',
    biometrics: a.field<bool>('biometrics') ?? false,
  );
});

/// macOS wording ("Touch ID", "login password") instead of Android's.
final isMacOSProvider = Provider<bool>(
  (ref) => defaultTargetPlatform == TargetPlatform.macOS,
);

/// The "Use mobile data" setting applies (Android only: desktops have no
/// mobile data to save).
final mobileDataSettingProvider = Provider<bool>(
  (ref) =>
      !ref.watch(isMacOSProvider) &&
      defaultTargetPlatform == TargetPlatform.android,
);

/// Files can be dropped onto a conversation (macOS; `desktop_drop`).
final dropEnabledProvider = Provider<bool>((ref) => ref.watch(isMacOSProvider));

/// Hands [text] to the system share sheet (Android). Overridden in tests.
final shareTextProvider = Provider<Future<void> Function(String text)>(
  (ref) => (text) async {
    await SharePlus.instance.share(ShareParams(text: text));
  },
);
