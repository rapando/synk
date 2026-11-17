import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../l10n/app_localizations.dart';
import '../platform/code_scanner.dart';
import '../platform/entry_points.dart' show isInviteLink;
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'navigation.dart';

/// Scan a code (phones): the camera reads the code on another of the
/// person's devices (You > Show code). A Synk link goes to the Invite
/// confirmation with "This is my device" already on; nothing is connected
/// until the person confirms there. Anything else is refused with a sentence.
class ScanScreen extends ConsumerStatefulWidget {
  const ScanScreen({super.key});

  @override
  ConsumerState<ScanScreen> createState() => _ScanScreenState();
}

class _ScanScreenState extends ConsumerState<ScanScreen> {
  bool _handled = false;
  bool _notSynk = false;
  ScanFailure? _failure;

  void _onCode(String text) {
    if (_handled || !mounted) return;
    final link = text.trim();
    if (!isInviteLink(link)) {
      if (!_notSynk) setState(() => _notSynk = true);
      return;
    }
    _handled = true;
    // Replaces this screen, so the camera stops before the confirmation.
    Navigator.of(context).pushReplacement(inviteRoute(link, mine: true));
  }

  void _onFailure(ScanFailure failure) {
    if (!mounted || _failure == failure) return;
    setState(() => _failure = failure);
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final failure = _failure;
    final Widget body;
    if (failure != null) {
      body = _Message(
        text: failure == ScanFailure.permissionDenied
            ? l10n.scanCameraDenied
            : l10n.scanCameraUnavailable,
        action: failure == ScanFailure.permissionDenied
            ? SecondaryButton(
                label: l10n.openSettings,
                onPressed: () => ref.read(openAppSettingsProvider)(),
              )
            : null,
      );
    } else {
      body = Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Expanded(
            child: ClipRRect(
              borderRadius: BorderRadius.circular(SynkRadii.group),
              child: ColoredBox(
                color: SynkColors.surface1,
                child: ref.watch(codeScannerProvider)(
                  context,
                  ScanHandlers(onCode: _onCode, onFailure: _onFailure),
                ),
              ),
            ),
          ),
          const SizedBox(height: SynkSpace.s16),
          Semantics(
            liveRegion: true,
            child: Text(
              _notSynk ? l10n.scanNotSynk : l10n.scanHint,
              textAlign: TextAlign.center,
              style: SynkText.body.copyWith(
                color: _notSynk ? SynkTone.failed.color : SynkColors.textMuted,
              ),
            ),
          ),
        ],
      );
    }

    return Scaffold(
      backgroundColor: SynkColors.canvas,
      body: SafeArea(
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SynkTopBar(
              title: l10n.scanCode,
              actions: [
                SynkTappable(
                  onTap: () => Navigator.of(context).maybePop(),
                  semanticLabel: l10n.close,
                  child: const SynkIcon(
                    SynkGlyph.close,
                    color: SynkColors.textMuted,
                  ),
                ),
              ],
            ),
            Expanded(
              child: Center(
                child: ConstrainedBox(
                  constraints: const BoxConstraints(
                    maxWidth: SynkSizes.formColumn,
                  ),
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(
                      SynkSpace.gutter,
                      SynkSpace.s8,
                      SynkSpace.gutter,
                      SynkSpace.gutter,
                    ),
                    child: body,
                  ),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _Message extends StatelessWidget {
  const _Message({required this.text, this.action});

  final String text;
  final Widget? action;

  @override
  Widget build(BuildContext context) => Column(
    mainAxisAlignment: MainAxisAlignment.center,
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      Semantics(
        liveRegion: true,
        child: Text(text, textAlign: TextAlign.center, style: SynkText.body),
      ),
      if (action case final a?) ...[const SizedBox(height: SynkSpace.s20), a],
    ],
  );
}
