import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/platform_keys.dart';
import 'package:synk/state/platform_info.dart';

const _channel = MethodChannel('test/device_info');

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late Object? answer;

  setUp(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, (call) async {
          expect(call.method, 'deviceInfo');
          if (answer is PlatformException) throw answer! as PlatformException;
          return answer;
        });
  });

  tearDown(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, null);
  });

  Future<DeviceInfo> read() async =>
      DeviceInfo.fromAnswer(await callNative(_channel, 'deviceInfo', const {}));

  test('reads the identity fields beside the existing ones', () async {
    answer = {
      'status': 'ok',
      'name': 'Pixel 9',
      'biometrics': true,
      'platform': 'android',
      'stableId': '0123456789abcdef',
      'model': 'Google Pixel 9',
      'osVersion': 'Android 15',
    };
    final i = await read();
    expect(i.name, 'Pixel 9');
    expect(i.biometrics, isTrue);
    expect(i.platform, 'android');
    expect(i.stableId, '0123456789abcdef');
    expect(i.model, 'Google Pixel 9');
    expect(i.osVersion, 'Android 15');
  });

  test('an older plugin without the new fields reads as unknown', () async {
    answer = {'status': 'ok', 'name': 'Mac', 'biometrics': false};
    final i = await read();
    expect(i.name, 'Mac');
    expect(i.platform, '');
    expect(i.stableId, '');
    expect(i.model, '');
    expect(i.osVersion, '');
  });

  test('iOS keeps its biometric kind and an empty id stays empty', () async {
    answer = {
      'status': 'ok',
      'name': 'iPhone',
      'biometrics': true,
      'biometricKind': 'face',
      'platform': 'ios',
      'stableId': '',
      'model': 'iPhone15,2',
      'osVersion': 'iOS 18.1',
    };
    final i = await read();
    expect(i.biometricKind, BiometricKind.face);
    expect(i.stableId, '');
    expect(i.model, 'iPhone15,2');
  });

  test('wrong types and non-ok answers give safe defaults', () async {
    answer = {'status': 'ok', 'stableId': 5, 'platform': null};
    expect((await read()).stableId, '');
    answer = {'status': 'unavailable', 'stableId': 'x'};
    expect((await read()).stableId, '');
    answer = PlatformException(code: 'boom');
    expect((await read()).platform, '');
  });
}
