import 'package:material_ui/material_ui.dart';

import '../theme/tokens.dart';
import '../theme/typography.dart';

/// A short floating notice ("Connected with @name", "Link copied").
void showSynkToast(BuildContext context, String text) {
  final messenger = ScaffoldMessenger.maybeOf(context);
  if (messenger == null) return;
  messenger
    ..hideCurrentSnackBar()
    ..showSnackBar(
      SnackBar(
        content: Text(text, style: SynkText.body),
        backgroundColor: SynkColors.surface2,
        elevation: 0,
        behavior: SnackBarBehavior.floating,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(SynkRadii.field),
          side: const BorderSide(
            color: SynkColors.line,
            width: SynkSizes.hairline,
          ),
        ),
      ),
    );
}
