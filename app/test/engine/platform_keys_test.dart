import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/engine_backend.dart';
import 'package:synk/engine/platform_keys.dart';
import 'package:synk/lock/unlocker.dart';

const _channel = MethodChannel('test/platform_keys');
const _register = PromptText(title: 'Create', reason: 'create');
const _rotate = PromptText(title: 'Renew', reason: 'renew');

Uint8List _bytes(int n, [int first = 4]) =>
    Uint8List.fromList([first, ...List.filled(n - 1, 7)]);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final calls = <MethodCall>[];
  late Object? Function(MethodCall) answer;

  setUp(() {
    calls.clear();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, (call) async {
          calls.add(call);
          final a = answer(call);
          if (a is PlatformException) throw a;
          return a;
        });
  });

  tearDown(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, null);
  });

  final keys = ChannelPlatformKeys(
    registerPrompt: _register,
    rotatePrompt: _rotate,
    channel: _channel,
  );

  group('deviceKey', () {
    test('ready with a 65-byte uncompressed key', () async {
      answer = (_) => {'status': 'ready', 'publicKey': _bytes(65)};
      final r = await keys.deviceKey(create: true);
      expect(r.status, DeviceKeyStatus.ready);
      expect(r.publicKey, hasLength(65));
      expect(calls.single.method, 'deviceKey');
      expect(calls.single.arguments, {'create': true});
    });

    test('a malformed key is failed', () async {
      answer = (_) => {'status': 'ready', 'publicKey': _bytes(33, 2)};
      expect(
        (await keys.deviceKey(create: false)).status,
        DeviceKeyStatus.failed,
      );
      answer = (_) => {'status': 'ready'};
      expect(
        (await keys.deviceKey(create: false)).status,
        DeviceKeyStatus.failed,
      );
    });

    // v0.3.0 on macOS: a Keychain error at creation looked like "no login
    // password". Only the platform's own `unavailable` means that.
    test('a creation or Keychain failure is failed with its detail', () async {
      answer = (_) => {
        'status': 'failed',
        'detail': 'could not store the device key: Keychain error -34018',
      };
      final r = await keys.deviceKey(create: true);
      expect(r.status, DeviceKeyStatus.failed);
      expect(r.detail, 'could not store the device key: Keychain error -34018');
      expect(r.publicKey, isNull);

      answer = (_) => {'status': 'nonsense'};
      final odd = await keys.deviceKey(create: false);
      expect(odd.status, DeviceKeyStatus.failed);
      expect(odd.detail, 'unexpected answer');
    });

    test('missing, invalidated, unavailable keep their detail', () async {
      answer = (_) => {'status': 'missing'};
      expect(
        (await keys.deviceKey(create: false)).status,
        DeviceKeyStatus.missing,
      );
      answer = (_) => {'status': 'invalidated', 'detail': 'gone'};
      final inv = await keys.deviceKey(create: false);
      expect(inv.status, DeviceKeyStatus.invalidated);
      expect(inv.detail, 'gone');
      answer = (_) => {'status': 'unavailable', 'detail': 'no lock'};
      final un = await keys.deviceKey(create: true);
      expect(un.status, DeviceKeyStatus.unavailable);
      expect(un.detail, 'no lock');
    });

    test('channel errors never throw and are failed', () async {
      answer = (_) => PlatformException(code: 'boom');
      final boom = await keys.deviceKey(create: false);
      expect(boom.status, DeviceKeyStatus.failed);
      expect(boom.detail, 'platform error boom');
      answer = (_) => 'not a map';
      expect(
        (await keys.deviceKey(create: false)).status,
        DeviceKeyStatus.failed,
      );
    });

    test('a missing plugin is failed, not "no screen lock"', () async {
      final none = ChannelPlatformKeys(
        registerPrompt: _register,
        rotatePrompt: _rotate,
        channel: const MethodChannel('test/no_plugin'),
      );
      final r = await none.deviceKey(create: true);
      expect(r.status, DeviceKeyStatus.failed);
      expect(r.detail, 'no native key plugin');
      expect((await none.wrap(_bytes(4))).status, SecretStatus.failed);
      expect(
        (await none.sign(SignPurpose.register, [_bytes(1)])).status,
        SignStatus.failed,
      );
      final unlocker = ChannelUnlocker(
        prompt: const PromptText(title: 'Unlock', reason: 'unlock'),
        channel: const MethodChannel('test/no_plugin'),
      );
      expect(await unlocker.unlock(), UnlockOutcome.failed);
    });
  });

  group('sign', () {
    test('one call for every message, with the purpose prompt', () async {
      answer = (_) => {
        'status': 'signed',
        'signatures': [_bytes(70, 0x30), _bytes(71, 0x30)],
      };
      final r = await keys.sign(SignPurpose.register, [_bytes(10), _bytes(20)]);
      expect(r.status, SignStatus.signed);
      expect(r.signatures, hasLength(2));
      final call = calls.single;
      expect(call.method, 'sign');
      final args = call.arguments as Map;
      expect(args['messages'], hasLength(2));
      expect(args['title'], 'Create');
      expect(args['reason'], 'create');

      await keys.sign(SignPurpose.rotateKeys, [_bytes(10)]);
      expect((calls.last.arguments as Map)['reason'], 'renew');
    });

    test('a wrong signature count fails', () async {
      answer = (_) => {
        'status': 'signed',
        'signatures': [_bytes(70, 0x30)],
      };
      final r = await keys.sign(SignPurpose.register, [_bytes(1), _bytes(2)]);
      expect(r.status, SignStatus.failed);
      expect(r.signatures, isNull);
    });

    test('outcomes map one to one', () async {
      for (final (status, expected) in [
        ('cancelled', SignStatus.cancelled),
        ('invalidated', SignStatus.invalidated),
        ('unavailable', SignStatus.unavailable),
        ('failed', SignStatus.failed),
        ('nonsense', SignStatus.failed),
      ]) {
        answer = (_) => {'status': status, 'detail': 'd'};
        final r = await keys.sign(SignPurpose.register, [_bytes(1)]);
        expect(r.status, expected, reason: status);
      }
      answer = (_) => PlatformException(code: 'x');
      expect(
        (await keys.sign(SignPurpose.register, [_bytes(1)])).status,
        SignStatus.failed,
      );
    });
  });

  group('wrap and unwrap', () {
    test('round trip through the channel', () async {
      answer = (call) => {
        'status': 'ok',
        'bytes': (call.arguments as Map)['data'],
      };
      final w = await keys.wrap(_bytes(8));
      expect(w.status, SecretStatus.ok);
      expect(w.bytes, _bytes(8));
      expect(calls.single.method, 'wrap');
      final u = await keys.unwrap(_bytes(8));
      expect(u.status, SecretStatus.ok);
      expect(calls.last.method, 'unwrap');
    });

    test('outcomes map one to one', () async {
      for (final (status, expected) in [
        ('unavailable', SecretStatus.unavailable),
        ('invalidated', SecretStatus.invalidated),
        ('failed', SecretStatus.failed),
        ('nonsense', SecretStatus.failed),
      ]) {
        answer = (_) => {'status': status};
        expect((await keys.unwrap(_bytes(4))).status, expected);
      }
      answer = (_) => {'status': 'ok'};
      expect((await keys.wrap(_bytes(4))).status, SecretStatus.failed);
    });
  });

  test('deleteDeviceKey', () async {
    answer = (_) => {'status': 'ok'};
    expect(await keys.deleteDeviceKey(), isTrue);
    answer = (_) => {'status': 'failed'};
    expect(await keys.deleteDeviceKey(), isFalse);
  });

  test('unlock outcomes', () async {
    final unlocker = ChannelUnlocker(
      prompt: const PromptText(title: 'Unlock', reason: 'unlock'),
      channel: _channel,
    );
    for (final (status, expected) in [
      ('unlocked', UnlockOutcome.unlocked),
      ('cancelled', UnlockOutcome.cancelled),
      ('unavailable', UnlockOutcome.unavailable),
      ('failed', UnlockOutcome.failed),
      ('nonsense', UnlockOutcome.failed),
    ]) {
      answer = (_) => {'status': status};
      expect(await unlocker.unlock(), expected);
    }
    expect(calls.last.method, 'unlock');
    expect(calls.last.arguments, {'title': 'Unlock', 'reason': 'unlock'});
  });
}
