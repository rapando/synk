import 'package:material_ui/material_ui.dart';

import '../theme/tokens.dart';
import '../theme/typography.dart';

/// Bottom-sheet container with a grab handle. Children are spaced 14 px.
class SynkSheet extends StatelessWidget {
  const SynkSheet({super.key, required this.children});

  final List<Widget> children;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.fromLTRB(
        SynkSpace.s18,
        SynkSpace.s10,
        SynkSpace.s18,
        SynkSpace.s20,
      ),
      decoration: const BoxDecoration(
        color: SynkColors.surface1,
        borderRadius: BorderRadius.vertical(
          top: Radius.circular(SynkRadii.sheet),
        ),
        border: Border(
          top: BorderSide(color: SynkColors.line, width: SynkSizes.hairline),
        ),
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Center(
            child: ExcludeSemantics(
              child: Container(
                width: SynkSizes.grabWidth,
                height: SynkSizes.grabHeight,
                decoration: BoxDecoration(
                  color: SynkColors.grab,
                  borderRadius: BorderRadius.circular(SynkRadii.small),
                ),
              ),
            ),
          ),
          for (final child in children) ...[
            const SizedBox(height: SynkSpace.s14),
            child,
          ],
        ],
      ),
    );
  }
}

/// Label/value rows for transfer details as an inset grouped list: muted
/// labels on the left, mono tabular values on the right, hairlines between.
class KeyValueGrid extends StatelessWidget {
  const KeyValueGrid({super.key, required this.entries});

  final List<(String, String)> entries;

  @override
  Widget build(BuildContext context) => ClipRRect(
    borderRadius: BorderRadius.circular(SynkRadii.group),
    child: ColoredBox(
      color: SynkColors.surface2,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          for (var i = 0; i < entries.length; i++) ...[
            if (i > 0)
              const Padding(
                padding: EdgeInsetsDirectional.only(start: SynkSpace.s14),
                child: SizedBox(
                  height: SynkSizes.hairline,
                  child: ColoredBox(color: SynkColors.line),
                ),
              ),
            MergeSemantics(
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  vertical: SynkSpace.s12,
                  horizontal: SynkSpace.s14,
                ),
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.baseline,
                  textBaseline: TextBaseline.alphabetic,
                  children: [
                    Text(
                      entries[i].$1,
                      style: SynkText.body.copyWith(
                        color: SynkColors.textMuted,
                      ),
                    ),
                    const SizedBox(width: SynkSpace.s12),
                    Expanded(
                      child: Text(
                        entries[i].$2,
                        textAlign: TextAlign.end,
                        style: SynkText.mono,
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ],
        ],
      ),
    ),
  );
}

/// Opens [SynkSheet] content from [builder] as a modal bottom sheet.
///
/// With [dismissible] false the sheet closes only by its own buttons (a
/// question that must be answered).
Future<T?> showSynkSheet<T>(
  BuildContext context,
  WidgetBuilder builder, {
  bool dismissible = true,
}) => showModalBottomSheet<T>(
  context: context,
  isScrollControlled: true,
  isDismissible: dismissible,
  enableDrag: dismissible,
  useSafeArea: true,
  elevation: 0,
  backgroundColor: SynkColors.surface1,
  barrierColor: SynkColors.scrim,
  shape: const RoundedRectangleBorder(
    borderRadius: BorderRadius.vertical(top: Radius.circular(SynkRadii.sheet)),
  ),
  builder: builder,
);
