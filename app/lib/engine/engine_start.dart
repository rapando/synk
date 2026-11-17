import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:path_provider/path_provider.dart';

import '../platform/save_location.dart';
import '../platform/send_sources.dart';
import '../platform/synk_platform.dart';
import '../src/rust/frb_generated.dart';
import '../state/platform_info.dart';
import 'engine_backend.dart';
import 'models.dart';
import 'native_engine.dart';
import 'providers.dart';

/// Build-time settings (`--dart-define`).
const _serverUrl = String.fromEnvironment('SYNK_SERVER_URL');
const _relayUrl = String.fromEnvironment('SYNK_RELAY_URL');
const _publicDomain = String.fromEnvironment('SYNK_PUBLIC_DOMAIN');
const _appVersion = String.fromEnvironment(
  'SYNK_APP_VERSION',
  defaultValue: 'dev',
);

/// `--dart-define=SYNK_INSECURE_KEYS=true`: INSECURE development keys in plain
/// files instead of the hardware keys. Ignored in release builds (the Rust
/// side refuses them there too).
const bool insecureKeysRequested = bool.fromEnvironment('SYNK_INSECURE_KEYS');

/// Whether this run uses the insecure software keys.
bool get useSoftwareKeys => insecureKeysRequested && !kReleaseMode;

bool _rustLoaded = false;

/// Why the engine cannot start without a server address, or null when
/// [serverUrl] is set. A release build gets [EngineNoServerAddress] (a plain
/// message for the user); a debug build keeps the technical one.
EngineStartFailure? missingServerAddress(
  String serverUrl, {
  bool releaseMode = kReleaseMode,
}) {
  if (serverUrl.isNotEmpty) return null;
  return releaseMode
      ? const EngineNoServerAddress()
      : const EngineStartFailure('SYNK_SERVER_URL is not set');
}

/// Loads the native library (once) and starts the engine with the hardware
/// [keys] (or the insecure software keys when [useSoftwareKeys]).
///
/// Save folder: Android, the app's own external `Download/Synk` (the
/// verified files are then published to the public `Download/Synk`,
/// `platform/saved_files.dart`); macOS, the real `~/Downloads/Synk` or the
/// folder chosen on You; iOS, the hidden `Application Support/incoming`
/// (`.synkpart` files stay out of the Files app), from which each Saved file
/// is moved into Documents, shown in the Files app (`platform/saved_files.dart`,
/// `ios/Runner/SynkFiles.swift`). On macOS and iOS the stored bookmarks of
/// files being sent are resolved first, so the engine can re-open them when it
/// resumes those sends (PROTOCOL §11 R4).
///
/// Throws [EngineStartFailure] with a detail that is safe to show (an engine
/// error's message, or the error's type; never keys or tokens).
Future<StartedEngine> startEngine({
  required PlatformKeys keys,
  required SynkPlatform platform,
}) async {
  final missing = missingServerAddress(_serverUrl);
  if (missing != null) throw missing;
  try {
    if (!_rustLoaded) {
      await RustLib.init();
      _rustLoaded = true;
    }
    final support = await getApplicationSupportDirectory();
    final sep = Platform.pathSeparator;
    final dataDir = Directory('${support.path}${sep}engine');
    String? savePath;
    if (Platform.isMacOS) {
      await SendSources(platform: platform, macOS: true).restoreAccess();
      savePath = await resolveMacSaveDir(platform);
    } else if (platformIsIOS) {
      await SendSources(
        platform: platform,
        macOS: false,
        iOS: true,
      ).restoreAccess();
      // `SynkFiles.incomingFolder` on the native side.
      savePath = '${support.path}${sep}incoming';
    }
    if (savePath == null) {
      final downloads = await getDownloadsDirectory();
      savePath = '${(downloads ?? support).path}${sep}Synk';
    }
    final saveDir = Directory(savePath);
    await dataDir.create(recursive: true);
    await saveDir.create(recursive: true);
    final config = EngineConfig(
      serverUrl: _serverUrl,
      relayUrl: _relayUrl.isEmpty ? null : _relayUrl,
      publicDomain: _publicDomain.isEmpty ? null : _publicDomain,
      dataDir: dataDir.path,
      saveDir: saveDir.path,
      appVersion: _appVersion,
    );
    final EngineBackend backend = useSoftwareKeys
        ? await NativeEngine.startWithSoftwareKeys(config)
        : await NativeEngine.start(config, keys: keys);
    return StartedEngine(backend: backend, saveDir: saveDir.path);
  } on EngineError catch (e) {
    debugPrint('Synk: the engine did not start (${e.code.name})');
    throw EngineStartFailure(e.message);
  } catch (e) {
    debugPrint('Synk: the engine did not start (${e.runtimeType})');
    throw EngineStartFailure(e.runtimeType.toString());
  }
}
