import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:path_provider/path_provider.dart';

import 'engine_backend.dart';
import 'native_engine.dart';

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

/// Starts the engine with the hardware [keys] (or the insecure software keys
/// when [useSoftwareKeys]). Null when no server is configured
/// (`SYNK_SERVER_URL`) or the start failed; the app then runs without one.
Future<EngineBackend?> startEngine({required PlatformKeys keys}) async {
  if (_serverUrl.isEmpty) {
    debugPrint('Synk: SYNK_SERVER_URL is not set; the engine is not started');
    return null;
  }
  try {
    final support = await getApplicationSupportDirectory();
    final downloads = await getDownloadsDirectory();
    final sep = Platform.pathSeparator;
    final dataDir = Directory('${support.path}${sep}engine');
    final saveDir = Directory('${(downloads ?? support).path}${sep}Synk');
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
    return useSoftwareKeys
        ? await NativeEngine.startWithSoftwareKeys(config)
        : await NativeEngine.start(config, keys: keys);
  } catch (e) {
    debugPrint('Synk: the engine did not start (${e.runtimeType})');
    return null;
  }
}
