import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';

void main() {
  test('recovery: not taken, pending, approved', () async {
    final e = FakeEngine();
    await expectLater(
      e.recoverUsername('sam'),
      throwsA(
        isA<EngineError>().having(
          (x) => x.code,
          'code',
          EngineErrorCode.usernameNotTaken,
        ),
      ),
    );
    e.takenUsernames.add('sam');
    const device = DeviceDescriptor(platform: 'android', stableId: 'x');
    final id = await e.recoverUsername('sam', device: device);
    expect(id.pendingRecovery?.username, 'sam');
    expect(e.recoverDevices.last, device);
    expect((await e.recoveryStatus()).state, RecoveryState.pending);
    e.recoveryDecision = RecoveryState.approved;
    expect((await e.recoveryStatus()).state, RecoveryState.approved);
    expect((await e.wipeIdentity()).isRegistered, isFalse);
  });

  test('recovery: rejected and cancelled clear the request', () async {
    final e = FakeEngine()..takenUsernames.add('sam');
    await e.recoverUsername('sam');
    e.recoveryDecision = RecoveryState.rejected;
    expect((await e.recoveryStatus()).state, RecoveryState.rejected);
    await expectLater(e.recoveryStatus(), throwsA(isA<EngineError>()));
    await e.recoverUsername('sam');
    expect((await e.cancelRecovery()).state, RecoveryState.closed);
  });
}
