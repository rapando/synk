import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:synk_platform_keys/synk_platform_keys.dart';

import 'engine_backend.dart';

/// Text for the native unlock prompt: [title] on Android, [reason] on macOS
/// ("Synk is trying to `reason`.").
@immutable
class PromptText {
  const PromptText({required this.title, required this.reason});

  final String title;
  final String reason;
}

/// [PlatformKeys] over the native plugin (`app/packages/synk_platform_keys`):
/// Android Keystore (StrongBox when present) + BiometricPrompt, macOS Secure
/// Enclave (or the Keychain fallback) + LocalAuthentication. Parameters and
/// the macOS path in use: `docs/SPEC.md` §11.
///
/// Never throws: a channel error, a missing plugin, or a malformed answer
/// becomes `failed`. `unavailable` is kept for the one case the platform names
/// it: no screen lock or login password. Details never contain key material.
class ChannelPlatformKeys implements PlatformKeys {
  ChannelPlatformKeys({
    required this.registerPrompt,
    required this.rotatePrompt,
    MethodChannel? channel,
  }) : _channel = channel ?? synkPlatformKeysChannel;

  final PromptText registerPrompt;
  final PromptText rotatePrompt;
  final MethodChannel _channel;

  @override
  Future<DeviceKeyResult> deviceKey({required bool create}) async {
    final a = await _call('deviceKey', {'create': create});
    final detail = a.detail;
    return switch (a.status) {
      'ready' => switch (a.bytes('publicKey')) {
        final Uint8List key when key.length == 65 && key[0] == 4 =>
          DeviceKeyResult.ready(key),
        _ => const DeviceKeyResult.failed(
          'the platform returned a malformed public key',
        ),
      },
      'missing' => const DeviceKeyResult.missing(),
      'invalidated' => DeviceKeyResult.invalidated(detail),
      'unavailable' => DeviceKeyResult.unavailable(detail),
      _ => DeviceKeyResult.failed(detail ?? 'unexpected answer'),
    };
  }

  @override
  Future<bool> deleteDeviceKey() async {
    final a = await _call('deleteDeviceKey', const {});
    return a.status == 'ok';
  }

  @override
  Future<SignResult> sign(SignPurpose purpose, List<Uint8List> messages) async {
    final prompt = switch (purpose) {
      SignPurpose.register => registerPrompt,
      SignPurpose.rotateKeys => rotatePrompt,
    };
    final a = await _call('sign', {
      'messages': messages,
      'title': prompt.title,
      'reason': prompt.reason,
    });
    final detail = a.detail;
    switch (a.status) {
      case 'signed':
        final sigs = a.byteList('signatures');
        if (sigs == null || sigs.length != messages.length) {
          return const SignResult.failed('wrong number of signatures');
        }
        return SignResult.signed(sigs);
      case 'cancelled':
        return const SignResult.cancelled();
      case 'invalidated':
        return SignResult.invalidated(detail);
      case 'unavailable':
        return SignResult.unavailable(detail);
      default:
        return SignResult.failed(detail ?? 'unexpected answer');
    }
  }

  @override
  Future<SecretResult> wrap(Uint8List plaintext) => _secret('wrap', plaintext);

  @override
  Future<SecretResult> unwrap(Uint8List wrapped) => _secret('unwrap', wrapped);

  Future<SecretResult> _secret(String method, Uint8List data) async {
    final a = await _call(method, {'data': data});
    final detail = a.detail;
    return switch (a.status) {
      'ok' => switch (a.bytes('bytes')) {
        final Uint8List bytes => SecretResult.ok(bytes),
        null => const SecretResult.failed('no bytes in the answer'),
      },
      'unavailable' => SecretResult.unavailable(detail),
      'invalidated' => SecretResult.invalidated(detail),
      _ => SecretResult.failed(detail ?? 'unexpected answer'),
    };
  }

  Future<NativeAnswer> _call(String method, Map<String, Object?> args) =>
      callNative(_channel, method, args);
}

/// One native answer: `{status, detail?, …}`.
@immutable
class NativeAnswer {
  const NativeAnswer(this.status, this.detail, this._fields);

  final String status;
  final String? detail;
  final Map<Object?, Object?> _fields;

  /// A field of type [T], or null.
  T? field<T>(String key) => switch (_fields[key]) {
    final T v => v,
    _ => null,
  };

  Uint8List? bytes(String key) => switch (_fields[key]) {
    final Uint8List b => b,
    _ => null,
  };

  List<Uint8List>? byteList(String key) {
    final v = _fields[key];
    if (v is! List) return null;
    final out = <Uint8List>[];
    for (final e in v) {
      if (e is! Uint8List) return null;
      out.add(e);
    }
    return out;
  }
}

/// Calls [method]; a channel error, a missing plugin, or a malformed answer is
/// `failed` with the error's type (never its payload). A missing plugin is not
/// `unavailable`: that status means only "no screen lock or login password".
Future<NativeAnswer> callNative(
  MethodChannel channel,
  String method,
  Map<String, Object?> args,
) async {
  try {
    final raw = await channel.invokeMethod<Object?>(method, args);
    if (raw is Map && raw['status'] is String) {
      final detail = raw['detail'];
      return NativeAnswer(
        raw['status'] as String,
        detail is String ? detail : null,
        raw,
      );
    }
    return const NativeAnswer('failed', 'malformed answer', {});
  } on MissingPluginException {
    return const NativeAnswer('failed', 'no native key plugin', {});
  } on PlatformException catch (e) {
    return NativeAnswer('failed', 'platform error ${e.code}', const {});
  } catch (e) {
    return NativeAnswer('failed', e.runtimeType.toString(), const {});
  }
}
