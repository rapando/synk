import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';

/// Amber notice shown while this device has no connection.
class ConnectionBanner extends StatelessWidget {
  const ConnectionBanner({super.key});

  @override
  Widget build(BuildContext context) => NoticeBanner(
    text: AppLocalizations.of(context).connectionBanner,
    tone: SynkTone.waiting,
  );
}

/// A one-line notice above a conversation: amber (waiting) or rose (failed,
/// e.g. the key-change warning).
class NoticeBanner extends StatelessWidget {
  const NoticeBanner({super.key, required this.text, required this.tone});

  final String text;

  /// [SynkTone.waiting] or [SynkTone.failed].
  final SynkTone tone;

  @override
  Widget build(BuildContext context) => Semantics(
    liveRegion: true,
    child: Container(
      width: double.infinity,
      padding: const EdgeInsets.symmetric(
        vertical: SynkSpace.s8,
        horizontal: SynkSpace.s12,
      ),
      decoration: BoxDecoration(
        color: tone == SynkTone.failed
            ? SynkColors.roseWash
            : SynkColors.amberWash,
        borderRadius: BorderRadius.circular(SynkRadii.medium),
      ),
      child: Text(text, style: SynkText.caption.copyWith(color: tone.color)),
    ),
  );
}
