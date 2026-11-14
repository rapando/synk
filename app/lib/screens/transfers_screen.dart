import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../l10n/app_localizations.dart';
import '../theme/tokens.dart';

/// The Transfers tab. Task 15 stub (title only); task 16 adds Active,
/// Waiting, Done today and Pause all / Resume all.
class TransfersScreen extends StatelessWidget {
  const TransfersScreen({super.key});

  @override
  Widget build(BuildContext context) => ColoredBox(
    color: SynkColors.canvas,
    child: SafeArea(
      bottom: false,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          SynkTopBar(title: AppLocalizations.of(context).tabTransfers),
        ],
      ),
    ),
  );
}
