import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';

/// Amber notice shown while this device has no connection.
class ConnectionBanner extends StatelessWidget {
  const ConnectionBanner({super.key});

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
        color: SynkColors.amberWash,
        borderRadius: BorderRadius.circular(SynkRadii.medium),
      ),
      child: Text(
        AppLocalizations.of(context).connectionBanner,
        style: SynkText.caption.copyWith(color: SynkColors.amber),
      ),
    ),
  );
}
