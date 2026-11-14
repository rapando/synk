import 'dart:async';

import 'package:connectivity_plus/connectivity_plus.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

/// The network this device is on, as far as the route line and the
/// mobile-data rule care.
enum NetworkKind {
  wifi,
  ethernet,

  /// Mobile data: metered (SPEC §7, 100 MB question, Wait for Wi-Fi).
  cellular,
  other,
  none,
  unknown,
}

extension NetworkKindMetered on NetworkKind {
  /// Cellular is metered; everything else is not (connectivity_plus does
  /// not report a metered Wi-Fi hotspot).
  bool get metered => this == NetworkKind.cellular;
}

/// Maps connectivity_plus's list (several at once, e.g. Wi-Fi + VPN) to one
/// kind. Wi-Fi or Ethernet win over cellular: the OS routes through them.
@visibleForTesting
NetworkKind networkKindOf(List<ConnectivityResult> results) {
  if (results.contains(ConnectivityResult.wifi)) return NetworkKind.wifi;
  if (results.contains(ConnectivityResult.ethernet)) {
    return NetworkKind.ethernet;
  }
  if (results.contains(ConnectivityResult.mobile)) return NetworkKind.cellular;
  if (results.isEmpty || results.every((r) => r == ConnectivityResult.none)) {
    return NetworkKind.none;
  }
  return NetworkKind.other;
}

/// Where network changes come from. Tests override [networkSourceProvider].
abstract interface class NetworkSource {
  Future<NetworkKind> current();

  /// Every change (connectivity_plus drops repeats of the same kind).
  Stream<NetworkKind> changes();
}

class ConnectivityNetworkSource implements NetworkSource {
  ConnectivityNetworkSource([Connectivity? connectivity])
    : _connectivity = connectivity ?? Connectivity();

  final Connectivity _connectivity;

  @override
  Future<NetworkKind> current() async {
    try {
      return networkKindOf(await _connectivity.checkConnectivity());
    } on Object {
      return NetworkKind.unknown;
    }
  }

  @override
  Stream<NetworkKind> changes() => _connectivity.onConnectivityChanged
      .map(networkKindOf)
      .handleError((Object _) {});
}

final networkSourceProvider = Provider<NetworkSource>(
  (ref) => ConnectivityNetworkSource(),
);

/// The current network kind; unknown until the first answer.
final networkKindProvider = StreamProvider<NetworkKind>((ref) async* {
  final source = ref.watch(networkSourceProvider);
  yield await source.current();
  yield* source.changes();
});
