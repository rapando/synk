import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:share_plus/share_plus.dart';
import 'package:synk_platform_keys/synk_platform_keys.dart';

import '../engine/platform_keys.dart';

/// The running OS is macOS. Read by widgets outside Riverpod (the lock
/// screen); everything else watches [isMacOSProvider].
bool get platformIsMacOS => defaultTargetPlatform == TargetPlatform.macOS;

/// The running OS is iOS (iPhone or iPad).
bool get platformIsIOS => defaultTargetPlatform == TargetPlatform.iOS;

/// The kind of biometric enrolled, as `deviceInfo` reports it.
enum BiometricKind {
  /// Not reported (Android, macOS, older plugins): the platform default
  /// applies (fingerprint on Android, Touch ID on macOS).
  unknown,
  face,
  touch,
}

/// What the platform says about this device.
@immutable
class DeviceInfo {
  const DeviceInfo({
    required this.name,
    required this.biometrics,
    this.biometricKind = BiometricKind.unknown,
    this.platform = '',
    this.stableId = '',
    this.model = '',
    this.osVersion = '',
  });

  /// Reads a native `deviceInfo` answer. Anything but `ok` is "nothing known".
  factory DeviceInfo.fromAnswer(NativeAnswer a) {
    if (a.status != 'ok') return const DeviceInfo(name: '', biometrics: false);
    return DeviceInfo(
      name: a.field<String>('name') ?? '',
      biometrics: a.field<bool>('biometrics') ?? false,
      biometricKind: switch (a.field<String>('biometricKind')) {
        'face' => BiometricKind.face,
        'touch' => BiometricKind.touch,
        _ => BiometricKind.unknown,
      },
      platform: a.field<String>('platform') ?? '',
      stableId: a.field<String>('stableId') ?? '',
      model: a.field<String>('model') ?? '',
      osVersion: a.field<String>('osVersion') ?? '',
    );
  }

  /// "Pixel 9", "Sam's MacBook Pro"; empty when unknown.
  final String name;

  /// A fingerprint (Android), Touch ID (macOS), or Face ID / Touch ID (iOS)
  /// is enrolled.
  final bool biometrics;

  /// Which biometric, when the plugin says (`biometricKind`: `face` or
  /// `touch`; iOS).
  final BiometricKind biometricKind;

  /// `android`, `ios` or `macos`; empty when unknown.
  final String platform;

  /// Raw platform-stable device id (survives clearing app data). Only the Rust
  /// side hashes it for the server; never log, show, or send it raw. Empty
  /// means unknown.
  final String stableId;

  /// "Google Pixel 9", "iPhone15,2", "Mac14,2"; empty when unknown.
  final String model;

  /// "Android 15", "iOS 18.1", "macOS 15.2"; empty when unknown.
  final String osVersion;
}

/// Device name, biometrics and identity fields, read once from the native
/// plugin. Unknown (no plugin, an error) reads as empty.
final deviceInfoProvider = FutureProvider<DeviceInfo>((ref) async {
  return DeviceInfo.fromAnswer(
    await callNative(synkPlatformKeysChannel, 'deviceInfo', const {}),
  );
});

/// macOS wording ("Touch ID", "login password") instead of Android's.
final isMacOSProvider = Provider<bool>((ref) => platformIsMacOS);

/// iOS behaviour: received files are saved straight into the app's Documents
/// folder (visible in the Files app), so nothing is published to a public
/// Downloads folder; passcode and Face ID / Touch ID wording.
final isIOSProvider = Provider<bool>(
  (ref) => !ref.watch(isMacOSProvider) && platformIsIOS,
);

/// The "Use mobile data" setting applies (phones: Android and iOS; desktops
/// have no mobile data to save).
final mobileDataSettingProvider = Provider<bool>(
  (ref) =>
      !ref.watch(isMacOSProvider) &&
      (defaultTargetPlatform == TargetPlatform.android ||
          ref.watch(isIOSProvider)),
);

/// The attach button offers "Photos and videos" (the system photo picker)
/// beside "Files": phones only.
final photoPickerEnabledProvider = Provider<bool>(
  (ref) => ref.watch(mobileDataSettingProvider),
);

/// Files can be dropped onto a conversation (macOS; `desktop_drop`).
final dropEnabledProvider = Provider<bool>((ref) => ref.watch(isMacOSProvider));

/// Hands [text] to the system share sheet (Android). Overridden in tests.
final shareTextProvider = Provider<Future<void> Function(String text)>(
  (ref) => (text) async {
    await SharePlus.instance.share(ShareParams(text: text));
  },
);
