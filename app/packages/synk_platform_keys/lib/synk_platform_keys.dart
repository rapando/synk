/// Raw channel to Synk's native key code (Android Keystore + BiometricPrompt;
/// macOS Secure Enclave / Keychain + LocalAuthentication).
///
/// Every method answers a map `{status: String, …, detail: String?}` and never
/// throws on the native side; the app maps the answers to its own types
/// (`app/lib/engine/platform_keys.dart`, `app/lib/lock/`).
///
/// | method | arguments | answer |
/// |---|---|---|
/// | `deviceKey` | `create: bool` | `ready` (+`publicKey`, 65-byte SEC1) / `missing` / `invalidated` / `unavailable` / `failed` |
/// | `deleteDeviceKey` | — | `ok` / `failed` |
/// | `sign` | `messages: List<Uint8List>`, `title`, `reason` | `signed` (+`signatures`, DER) / `cancelled` / `invalidated` / `unavailable` / `failed` |
/// | `wrap`, `unwrap` | `data: Uint8List` | `ok` (+`bytes`) / `unavailable` / `invalidated` / `failed` |
/// | `unlock` | `title`, `reason` | `unlocked` / `cancelled` / `unavailable` / `failed` |
/// | `deviceInfo` | — | `ok` (+`name`: device name, `biometrics`: bool, a biometric is enrolled) |
///
/// `unavailable` is meant for one case: the device cannot authenticate the
/// user (no screen lock or login password); the app shows it as "set a screen
/// lock". Any other problem (Secure Enclave, Keystore, Keychain status) is
/// `failed` with its code in `detail`. macOS follows this; Android still
/// answers `unavailable` for a few prompt and key errors.
library;

import 'package:flutter/services.dart';

/// The channel the Android and macOS plugin classes listen on.
const MethodChannel synkPlatformKeysChannel = MethodChannel(
  'dev.synk/platform_keys',
);
