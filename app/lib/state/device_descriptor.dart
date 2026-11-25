import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../engine/models.dart';
import 'platform_info.dart';

/// What this device tells the server about itself, built from the platform's
/// `deviceInfo`. The one place that does this: used for registration and for
/// username recovery.
Future<DeviceDescriptor> buildDeviceDescriptor(WidgetRef ref) async {
  final info = await ref.read(deviceInfoProvider.future);
  return DeviceDescriptor(
    platform: info.platform.isEmpty ? 'other' : info.platform,
    stableId: info.stableId,
    model: info.model,
    os: info.osVersion,
    name: info.name,
  );
}
