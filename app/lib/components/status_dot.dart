import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/tokens.dart';

enum Presence { online, offline, waiting }

/// A 7 px presence dot. Silent to screen readers unless [announce] is set,
/// because it normally sits next to a word that says the same thing.
class StatusDot extends StatelessWidget {
  const StatusDot(this.presence, {super.key, this.announce = false});

  final Presence presence;
  final bool announce;

  Color get _color => switch (presence) {
    Presence.online => SynkColors.emerald,
    Presence.offline => SynkColors.textMuted,
    Presence.waiting => SynkColors.amber,
  };

  @override
  Widget build(BuildContext context) {
    final dot = Container(
      width: SynkSizes.statusDot,
      height: SynkSizes.statusDot,
      decoration: BoxDecoration(color: _color, shape: BoxShape.circle),
    );
    if (!announce) return ExcludeSemantics(child: dot);
    final l10n = AppLocalizations.of(context);
    final label = switch (presence) {
      Presence.online => l10n.statusOnline,
      Presence.offline => l10n.statusOffline,
      Presence.waiting => l10n.statusWaiting,
    };
    return Semantics(label: label, child: dot);
  }
}
