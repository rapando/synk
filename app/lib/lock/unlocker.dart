import 'package:flutter/services.dart';
import 'package:synk_platform_keys/synk_platform_keys.dart';

import '../engine/platform_keys.dart';

/// The answer of one native unlock prompt.
enum UnlockOutcome {
  unlocked,
  cancelled,

  /// No screen lock / passcode, no prompt possible right now, or locked out.
  unavailable,
  failed,
}

/// The device's own unlock (biometrics with passcode fallback). Never an
/// app-defined PIN.
abstract interface class Unlocker {
  Future<UnlockOutcome> unlock();
}

/// [Unlocker] over the native plugin: BiometricPrompt (Class 3 biometric or
/// device credential) on Android, LocalAuthentication
/// `.deviceOwnerAuthentication` on macOS.
class ChannelUnlocker implements Unlocker {
  ChannelUnlocker({required this.prompt, MethodChannel? channel})
    : _channel = channel ?? synkPlatformKeysChannel;

  final PromptText prompt;
  final MethodChannel _channel;

  @override
  Future<UnlockOutcome> unlock() async {
    final a = await callNative(_channel, 'unlock', {
      'title': prompt.title,
      'reason': prompt.reason,
    });
    return switch (a.status) {
      'unlocked' => UnlockOutcome.unlocked,
      'cancelled' => UnlockOutcome.cancelled,
      'unavailable' => UnlockOutcome.unavailable,
      _ => UnlockOutcome.failed,
    };
  }
}
