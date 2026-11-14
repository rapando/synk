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

/// Label/value list for transfer details: muted labels on the left, mono
/// tabular values on the right.
class KeyValueGrid extends StatelessWidget {
  const KeyValueGrid({super.key, required this.entries});

  final List<(String, String)> entries;

  @override
  Widget build(BuildContext context) => Column(
    mainAxisSize: MainAxisSize.min,
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      for (var i = 0; i < entries.length; i++) ...[
        if (i > 0) const SizedBox(height: SynkSpace.s8),
        MergeSemantics(
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.baseline,
            textBaseline: TextBaseline.alphabetic,
            children: [
              Expanded(
                child: Text(
                  entries[i].$1,
                  style: SynkText.body.copyWith(color: SynkColors.textMuted),
                ),
              ),
              const SizedBox(width: SynkSpace.s12),
              Text(
                entries[i].$2,
                textAlign: TextAlign.end,
                style: SynkText.mono,
              ),
            ],
          ),
        ),
      ],
    ],
  );
}

/// Opens [SynkSheet] content from [builder] as a modal bottom sheet.
Future<T?> showSynkSheet<T>(BuildContext context, WidgetBuilder builder) =>
    showModalBottomSheet<T>(
      context: context,
      isScrollControlled: true,
      useSafeArea: true,
      elevation: 0,
      backgroundColor: SynkColors.surface1,
      barrierColor: SynkColors.scrim,
      shape: const RoundedRectangleBorder(
        borderRadius: BorderRadius.vertical(
          top: Radius.circular(SynkRadii.sheet),
        ),
      ),
      builder: builder,
    );
