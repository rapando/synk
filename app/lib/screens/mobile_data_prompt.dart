import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';

/// Warns once per incoming send that is over the mobile-data limit and held
/// back by the engine: "Download now" starts it, "Wait for Wi-Fi" leaves it
/// waiting (it still starts by itself on Wi-Fi, or from its Download now).
class MobileDataPrompt extends ConsumerStatefulWidget {
  const MobileDataPrompt({super.key, required this.child});

  final Widget child;

  @override
  ConsumerState<MobileDataPrompt> createState() => _MobileDataPromptState();
}

class _MobileDataPromptState extends ConsumerState<MobileDataPrompt> {
  final _asked = <String>{};
  bool _showing = false;

  void _check(List<Transfer> transfers) {
    if (_showing) return;
    for (final t in transfers) {
      if (t.isOutgoing || t.status.isFinished || !t.status.needsDecision) {
        continue;
      }
      if (!_asked.add(t.id)) continue;
      _ask(t);
      return;
    }
  }

  Future<void> _ask(Transfer t) async {
    _showing = true;
    final l10n = AppLocalizations.of(context);
    final download = await showSynkDialog<bool>(
      context,
      title: l10n.mobileDataReceiveTitle(formatBytes(l10n, t.totalBytes)),
      body: l10n.mobileDataWarning,
      actions: [
        SynkDialogAction(label: l10n.waitForWifi, value: false),
        SynkDialogAction(
          label: l10n.downloadNow,
          value: true,
          emphasised: true,
        ),
      ],
    );
    _showing = false;
    if (download == true) {
      await ref.read(transfersRepositoryProvider).accept(t.id);
    }
    if (mounted) _check(ref.read(transfersProvider));
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<List<Transfer>>(transfersProvider, (_, next) => _check(next));
    return widget.child;
  }
}
