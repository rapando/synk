import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// The person's transfer settings on You. Stored in shared preferences.
@immutable
class SynkSettings {
  const SynkSettings({this.useMobileData = true, this.compress = true});

  /// Off: wait for Wi-Fi. (Stored only: the network type is known since
  /// task 17, but the engine has no switch to hold every transfer on mobile
  /// data; see `pending.md`.)
  final bool useMobileData;

  /// Compress when it helps. (Stored only: the bridge exposes no compression
  /// switch yet; see `pending.md`.)
  final bool compress;

  SynkSettings copyWith({bool? useMobileData, bool? compress}) => SynkSettings(
    useMobileData: useMobileData ?? this.useMobileData,
    compress: compress ?? this.compress,
  );

  @override
  bool operator ==(Object other) =>
      other is SynkSettings &&
      other.useMobileData == useMobileData &&
      other.compress == compress;

  @override
  int get hashCode => Object.hash(useMobileData, compress);
}

class SettingsNotifier extends AsyncNotifier<SynkSettings> {
  static const _mobileDataKey = 'synk.use_mobile_data';
  static const _compressKey = 'synk.compress';

  @override
  Future<SynkSettings> build() async {
    final prefs = await SharedPreferences.getInstance();
    const defaults = SynkSettings();
    return SynkSettings(
      useMobileData: prefs.getBool(_mobileDataKey) ?? defaults.useMobileData,
      compress: prefs.getBool(_compressKey) ?? defaults.compress,
    );
  }

  Future<void> setUseMobileData(bool value) async {
    final current = state.value ?? const SynkSettings();
    state = AsyncData(current.copyWith(useMobileData: value));
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_mobileDataKey, value);
  }

  Future<void> setCompress(bool value) async {
    final current = state.value ?? const SynkSettings();
    state = AsyncData(current.copyWith(compress: value));
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_compressKey, value);
  }
}

final settingsProvider = AsyncNotifierProvider<SettingsNotifier, SynkSettings>(
  SettingsNotifier.new,
);
