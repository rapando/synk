import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:synk/app.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/engine/providers.dart';
import 'package:synk/lock/app_lock.dart';
import 'package:synk/state/clock.dart';
import 'package:synk/screens/navigation.dart';
import 'package:synk/platform/file_actions.dart';
import 'package:synk/platform/connectivity.dart';
import 'package:synk/platform/file_picker.dart';
import 'package:synk/platform/synk_platform.dart';
import 'package:synk/state/platform_info.dart';

import 'fake_platform.dart';

/// Fixed "now" for screens and the fake engine (Saturday 14 Nov 2026, 15:00).
final testNow = DateTime(2026, 11, 14, 15);

const phoneSize = Size(390, 844);
const desktopSize = Size(1280, 800);

/// The phone goldens are taken as iOS (large titles, iOS tab bar); the
/// desktop ones keep the test default.
TargetPlatform? iosOnPhone(Size size) =>
    size == phoneSize ? TargetPlatform.iOS : null;

/// Everything the app reads from outside, in a test.
class AppHarness {
  AppHarness(this.engine);

  final FakeEngine engine;

  /// Texts handed to the share sheet.
  final List<String> shared = [];

  /// What the next file-picker call returns (then it is cleared).
  List<PickedFile> nextPick = const [];

  /// How often the file picker was opened.
  int picks = 0;

  /// Open / Show in folder / Share calls on received files.
  final RecordingFileActions files = RecordingFileActions();

  /// The native side (`synk/platform`).
  final FakeSynkPlatform platform = FakeSynkPlatform();

  /// Connectivity.
  final FakeNetworkSource network = FakeNetworkSource();

  /// Completes the engine start (see [pumpApp] `startNow: false`).
  final Completer<StartedEngine> start = Completer();

  StartedEngine get started =>
      StartedEngine(backend: engine, saveDir: '/Users/sam/Downloads/Synk');
}

/// Pumps [SynkApp] at [size] with [engine] behind it. With `startNow: false`
/// the engine start waits for `harness.start` (the splash stays up).
Future<AppHarness> pumpApp(
  WidgetTester tester,
  FakeEngine engine, {
  Size size = phoneSize,
  bool startNow = true,
  bool biometrics = true,
  BiometricKind biometricKind = BiometricKind.unknown,
  bool macOS = false,

  /// A phone: the attach button offers Photos and videos.
  bool photoPicker = false,
  TargetPlatform? platform,
  String deviceName = 'Pixel 9',

  /// Replaces the built `deviceInfo` (identity fields for the descriptor).
  DeviceInfo? deviceInfo,
  Map<String, Object> prefs = const {},
  EngineStarter? starter,
  List<PlatformEntry> initialEntries = const [],
  void Function(AppHarness harness)? setUp,
  List<Override> overrides = const [],

  /// The app lock (null: none, like most tests).
  AppLock? lock,
}) async {
  // The theme (and so the iOS or Android chrome) follows the target
  // platform; tests run as Android unless they ask otherwise.
  if (platform != null) {
    debugDefaultTargetPlatformOverride = platform;
    addTearDown(() => debugDefaultTargetPlatformOverride = null);
  }
  SharedPreferences.setMockInitialValues(prefs);
  EditableText.debugDeterministicCursor = true;
  addTearDown(() => EditableText.debugDeterministicCursor = false);
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);

  final harness = AppHarness(engine);
  harness.platform.initial = initialEntries;
  setUp?.call(harness);
  if (startNow) harness.start.complete(harness.started);

  await tester.pumpWidget(
    ProviderScope(
      retry: (_, _) => null,
      overrides: [
        engineStarterProvider.overrideWithValue(
          starter ?? () => harness.start.future,
        ),
        deviceInfoProvider.overrideWith(
          (ref) async =>
              deviceInfo ??
              DeviceInfo(
                name: deviceName,
                biometrics: biometrics,
                biometricKind: biometricKind,
              ),
        ),
        isMacOSProvider.overrideWithValue(macOS),
        photoPickerEnabledProvider.overrideWithValue(photoPicker),
        clockProvider.overrideWithValue(() => testNow),
        synkPlatformProvider.overrideWithValue(harness.platform),
        networkSourceProvider.overrideWithValue(harness.network),
        shareTextProvider.overrideWithValue((text) async {
          harness.shared.add(text);
        }),
        filePickerProvider.overrideWithValue(() async {
          harness.picks += 1;
          final files = harness.nextPick;
          harness.nextPick = const [];
          return files;
        }),
        fileActionsProvider.overrideWith((ref) {
          harness.files.macOS = ref.watch(isMacOSProvider);
          return harness.files;
        }),
        ...overrides,
      ],
      child: SynkApp(lock: lock),
    ),
  );
  await tester.pumpAndSettle();
  return harness;
}

/// A fake engine whose clock is [testNow].
FakeEngine unregisteredEngine() => FakeEngine(clock: () => testNow);

FakeEngine registeredEngine({
  List<Contact> contacts = const [],
  List<Transfer> transfers = const [],
  List<Album> albums = const [],
  AccountStatus account = AccountStatus.unknown,
}) => FakeEngine.registered(
  'sam.pixel',
  contacts: contacts,
  transfers: transfers,
  albums: albums,
  clock: () => testNow,
  account: account,
);

/// Opens an invite link the way task 17's deep-link handler will.
void openInviteLink(WidgetTester tester, String link) {
  final container = ProviderScope.containerOf(
    tester.element(find.byType(SynkApp)),
  );
  openInvite(container.read, link);
}

/// [FileActions] that records calls: `open:<path>`, `reveal:<path>`,
/// `share:<path>`. macOS: Open and Show in folder; otherwise Share.
class RecordingFileActions implements FileActions {
  bool macOS = false;
  final List<String> calls = [];

  @override
  bool get canOpen => macOS;

  @override
  bool get canReveal => macOS;

  @override
  bool get canShare => !macOS;

  @override
  Future<bool> open(String path) async {
    calls.add('open:$path');
    return true;
  }

  @override
  Future<void> reveal(String path) async => calls.add('reveal:$path');

  @override
  Future<void> share(String path) async => calls.add('share:$path');
}
