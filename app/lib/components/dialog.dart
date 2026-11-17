import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoDialogAction;
import 'package:material_ui/material_ui.dart';

import '../theme/platform_style.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';

/// One button of a [showSynkDialog]. The [emphasised] one is the answer the
/// screen wants (bold on iOS, filled on Android).
class SynkDialogAction<T> {
  const SynkDialogAction({
    required this.label,
    required this.value,
    this.emphasised = false,
  });

  final String label;
  final T value;
  final bool emphasised;
}

/// A small alert in the platform's own style: a Cupertino alert on iOS and
/// macOS, a Material 3 dialog on Android. Resolves to the tapped action's
/// value, or null when it is dismissed.
Future<T?> showSynkDialog<T>(
  BuildContext context, {
  required String title,
  String? body,
  required List<SynkDialogAction<T>> actions,
}) => showAdaptiveDialog<T>(
  context: context,
  barrierColor: SynkColors.scrim,
  builder: (dialog) {
    final apple = dialog.isApple;
    void pick(T value) => Navigator.of(dialog).pop(value);
    return AlertDialog.adaptive(
      title: Text(title),
      content: body == null ? null : Text(body),
      actions: [
        for (final a in actions)
          if (apple)
            CupertinoDialogAction(
              isDefaultAction: a.emphasised,
              onPressed: () => pick(a.value),
              child: Text(a.label),
            )
          else if (a.emphasised)
            FilledButton(
              onPressed: () => pick(a.value),
              style: FilledButton.styleFrom(
                minimumSize: const Size(0, SynkSizes.tapTarget),
                backgroundColor: SynkColors.cyanSolid,
                foregroundColor: SynkColors.onCyan,
                textStyle: SynkText.button,
              ),
              child: Text(a.label),
            )
          else
            TextButton(
              onPressed: () => pick(a.value),
              style: TextButton.styleFrom(
                minimumSize: const Size(0, SynkSizes.tapTarget),
                foregroundColor: SynkColors.textHigh,
                textStyle: SynkText.button,
              ),
              child: Text(a.label),
            ),
      ],
    );
  },
);
