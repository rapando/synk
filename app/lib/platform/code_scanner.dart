import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:mobile_scanner/mobile_scanner.dart';
import 'package:synk_platform_keys/synk_platform_keys.dart';
import 'package:url_launcher/url_launcher.dart';

import '../engine/platform_keys.dart';
import '../state/platform_info.dart';

/// Why the camera could not be used.
enum ScanFailure { permissionDenied, unavailable }

/// What a scanner view reports: a decoded code, or that it cannot scan.
@immutable
class ScanHandlers {
  const ScanHandlers({required this.onCode, required this.onFailure});

  /// The text of a code the camera read. May repeat; the screen decides.
  final ValueChanged<String> onCode;
  final ValueChanged<ScanFailure> onFailure;
}

/// Builds the camera preview that reads codes. The interface the Scan screen
/// uses, so tests plug in a fake (no camera in tests). The view starts the
/// camera when built and stops it when disposed.
typedef CodeScannerBuilder = Widget Function(
  BuildContext context,
  ScanHandlers handlers,
);

final codeScannerProvider = Provider<CodeScannerBuilder>(
  (ref) =>
      (context, handlers) => _CameraView(handlers: handlers),
);

/// "Scan a code" is offered on phones only (iOS and Android).
final scanSupportedProvider = Provider<bool>(
  (ref) =>
      !ref.watch(isMacOSProvider) &&
      (defaultTargetPlatform == TargetPlatform.android ||
          ref.watch(isIOSProvider)),
);

/// Opens this app's page in system Settings (after the camera was denied).
final openAppSettingsProvider = Provider<Future<void> Function()>(
  (ref) => () async {
    if (defaultTargetPlatform == TargetPlatform.iOS) {
      await launchUrl(Uri.parse('app-settings:'));
    } else {
      await callNative(synkPlatformKeysChannel, 'openAppSettings', const {});
    }
  },
);

class _CameraView extends StatefulWidget {
  const _CameraView({required this.handlers});

  final ScanHandlers handlers;

  @override
  State<_CameraView> createState() => _CameraViewState();
}

class _CameraViewState extends State<_CameraView> {
  final _controller = MobileScannerController(
    formats: const [BarcodeFormat.qrCode],
    detectionSpeed: DetectionSpeed.noDuplicates,
  );

  @override
  void dispose() {
    // Stops the camera.
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => MobileScanner(
    controller: _controller,
    onDetect: (capture) {
      for (final b in capture.barcodes) {
        final text = b.rawValue;
        if (text != null) {
          widget.handlers.onCode(text);
          return;
        }
      }
    },
    errorBuilder: (context, error) {
      // Reported after the frame, never while building.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        widget.handlers.onFailure(
          error.errorCode == MobileScannerErrorCode.permissionDenied
              ? ScanFailure.permissionDenied
              : ScanFailure.unavailable,
        );
      });
      return const SizedBox.expand();
    },
  );
}
