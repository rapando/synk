import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/lock/app_lock.dart';
import 'package:synk/lock/lock_screen.dart';
import 'package:synk/lock/unlocker.dart';

import '../support/host.dart';

class _FakeUnlocker implements Unlocker {
  final answers = <UnlockOutcome>[];
  int calls = 0;
  Completer<UnlockOutcome>? pending;

  @override
  Future<UnlockOutcome> unlock() {
    calls++;
    if (pending != null) return pending!.future;
    return Future.value(
      answers.isEmpty ? UnlockOutcome.unlocked : answers.removeAt(0),
    );
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late _FakeUnlocker unlocker;
  late DateTime now;
  late AppLock lock;

  setUp(() {
    unlocker = _FakeUnlocker();
    now = DateTime(2026, 11, 14, 12);
    lock = AppLock(unlocker: unlocker, now: () => now);
  });

  tearDown(() => lock.dispose());

  test('locked at open; a cancelled prompt stays locked', () async {
    expect(lock.locked, isTrue);
    unlocker.answers.add(UnlockOutcome.cancelled);
    expect(await lock.unlock(), UnlockOutcome.cancelled);
    expect(lock.locked, isTrue);
    expect(await lock.unlock(), UnlockOutcome.unlocked);
    expect(lock.locked, isFalse);
  });

  test('unavailable and failed stay locked', () async {
    unlocker.answers
      ..add(UnlockOutcome.unavailable)
      ..add(UnlockOutcome.failed);
    await lock.unlock();
    await lock.unlock();
    expect(lock.locked, isTrue);
  });

  test('one prompt at a time', () async {
    unlocker.pending = Completer();
    final first = lock.unlock();
    expect(lock.busy, isTrue);
    expect(await lock.unlock(), isNull);
    unlocker.pending!.complete(UnlockOutcome.unlocked);
    expect(await first, UnlockOutcome.unlocked);
    expect(unlocker.calls, 1);
    expect(lock.busy, isFalse);
  });

  test('locks again after 5 minutes away, not before', () async {
    await lock.unlock();
    expect(lock.locked, isFalse);

    lock.lifecycleChanged(AppLifecycleState.inactive);
    lock.lifecycleChanged(AppLifecycleState.hidden);
    now = now.add(const Duration(minutes: 4, seconds: 59));
    lock.lifecycleChanged(AppLifecycleState.resumed);
    expect(lock.locked, isFalse);

    lock.lifecycleChanged(AppLifecycleState.paused);
    now = now.add(const Duration(minutes: 5));
    unlocker.pending = Completer();
    lock.lifecycleChanged(AppLifecycleState.resumed);
    expect(lock.locked, isTrue);
    // The prompt is asked for at once.
    expect(lock.busy, isTrue);
    unlocker.pending!.complete(UnlockOutcome.unlocked);
    await Future<void>.delayed(Duration.zero);
    expect(lock.locked, isFalse);
  });

  test('time away is counted from the first state change', () async {
    await lock.unlock();
    lock.lifecycleChanged(AppLifecycleState.inactive);
    now = now.add(const Duration(minutes: 3));
    lock.lifecycleChanged(AppLifecycleState.hidden);
    now = now.add(const Duration(minutes: 3));
    lock.lifecycleChanged(AppLifecycleState.resumed);
    expect(lock.locked, isTrue);
  });

  test('a disabled lock never locks', () async {
    final off = AppLock(unlocker: unlocker, enabled: false, now: () => now);
    expect(off.locked, isFalse);
    off.lifecycleChanged(AppLifecycleState.paused);
    now = now.add(const Duration(hours: 1));
    off.lifecycleChanged(AppLifecycleState.resumed);
    expect(off.locked, isFalse);
    expect(unlocker.calls, 0);
    off.dispose();
  });

  testWidgets('the gate hides the app and the button unlocks', (tester) async {
    unlocker.answers.add(UnlockOutcome.cancelled);
    await tester.pumpWidget(
      themed(AppLockGate(lock: lock, child: const Text('chats'))),
    );
    expect(find.text('Synk'), findsOneWidget);
    expect(find.text('Unlock'), findsOneWidget);
    expect(find.text('chats'), findsNothing);

    await tester.tap(find.text('Unlock'));
    await tester.pump();
    expect(find.byType(LockScreen), findsOneWidget);

    await tester.tap(find.text('Unlock'));
    await tester.pump();
    expect(find.byType(LockScreen), findsNothing);
    expect(find.text('chats'), findsOneWidget);
  });

  testWidgets(
    'iOS without a passcode: the screen-lock line, no Android detail',
    (tester) async {
      await tester.pumpWidget(
        themed(LockScreen(onUnlock: () {}, noScreenLock: true)),
      );
      expect(find.text('Set a screen lock to use Synk.'), findsOneWidget);
      expect(
        find.text(
          'Synk uses your PIN, pattern or fingerprint to protect your key.',
        ),
        findsNothing,
      );
      expect(find.text('Try again'), findsOneWidget);
    },
    variant: TargetPlatformVariant.only(TargetPlatform.iOS),
  );
}
