import 'package:material_ui/material_ui.dart';

import '../theme/tokens.dart';

/// Shared tap behaviour: a hit area of at least [SynkSizes.tapTarget] in both
/// directions, keyboard activation, a click cursor, and button semantics.
///
/// The visual child keeps its own size and is aligned inside the hit area.
/// When [semanticLabel] is given it replaces the child's semantics (use it
/// for icon-only targets).
class SynkTappable extends StatelessWidget {
  const SynkTappable({
    super.key,
    required this.onTap,
    required this.child,
    this.semanticLabel,
    this.alignment = Alignment.center,
    this.selected,
    this.toggled,
  });

  final VoidCallback? onTap;
  final Widget child;
  final String? semanticLabel;
  final AlignmentGeometry alignment;
  final bool? selected;
  final bool? toggled;

  @override
  Widget build(BuildContext context) {
    final tap = onTap;
    return Semantics(
      container: true,
      button: toggled == null,
      enabled: tap != null,
      selected: selected,
      toggled: toggled,
      label: semanticLabel,
      excludeSemantics: semanticLabel != null,
      child: FocusableActionDetector(
        enabled: tap != null,
        mouseCursor: tap != null ? SystemMouseCursors.click : MouseCursor.defer,
        actions: <Type, Action<Intent>>{
          ActivateIntent: CallbackAction<ActivateIntent>(
            onInvoke: (_) {
              tap?.call();
              return null;
            },
          ),
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: tap,
          child: ConstrainedBox(
            constraints: const BoxConstraints(
              minWidth: SynkSizes.tapTarget,
              minHeight: SynkSizes.tapTarget,
            ),
            child: Align(
              alignment: alignment,
              widthFactor: 1,
              heightFactor: 1,
              child: child,
            ),
          ),
        ),
      ),
    );
  }
}
