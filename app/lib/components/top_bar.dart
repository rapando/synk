import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'synk_icon.dart';
import 'tappable.dart';

/// A screen's top bar (mockup `.ph-top`): optional back arrow, title,
/// optional one-line subtitle, and trailing actions.
class SynkTopBar extends StatelessWidget {
  const SynkTopBar({
    super.key,
    required this.title,
    this.onBack,
    this.subtitle,
    this.actions = const [],
    this.titleStyle,
  });

  final String title;

  /// Shows the back arrow when set.
  final VoidCallback? onBack;

  /// A one-line widget under the title (conversation route line).
  final Widget? subtitle;
  final List<Widget> actions;

  /// Defaults to [SynkText.title].
  final TextStyle? titleStyle;

  @override
  Widget build(BuildContext context) {
    final back = onBack;
    final sub = subtitle;
    return Padding(
      // The back arrow's 44 px hit area replaces part of the start padding.
      padding: EdgeInsetsDirectional.fromSTEB(
        back == null ? SynkSpace.s16 : SynkSpace.s4,
        SynkSpace.s14,
        SynkSpace.s12,
        SynkSpace.s8,
      ),
      child: Row(
        children: [
          if (back != null)
            SynkTappable(
              onTap: back,
              semanticLabel: AppLocalizations.of(context).back,
              child: const SynkIcon(SynkGlyph.back),
            ),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Semantics(
                  header: true,
                  child: Text(
                    title,
                    style: titleStyle ?? SynkText.title,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                ?sub,
              ],
            ),
          ),
          ...actions,
        ],
      ),
    );
  }
}
