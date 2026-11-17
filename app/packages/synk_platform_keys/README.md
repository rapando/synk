# synk_platform_keys

Native half of Synk's `PlatformKeys` (task 14): hardware device key, key wrapping, and the unlock prompt for Android (Kotlin, `android/`), macOS (Swift, `macos/`), and iOS (Swift, `ios/`; real device only, manual checks in `ios/NATIVE_TESTS.md`). One `MethodChannel` (`dev.synk/platform_keys`, see `lib/synk_platform_keys.dart` for the method table); the Dart mapping lives in the app (`lib/engine/platform_keys.dart`, `lib/lock/`).

Android needs the host activity to be a `FlutterFragmentActivity` (BiometricPrompt). Key parameters and the macOS path in use are recorded in `docs/SPEC.md` §11.
