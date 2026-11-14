import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';

/// The conversation with one contact.
///
/// Task 15 stub: header with the username and one word (Direct, Relayed,
/// Online, Offline) and an empty body. Task 16 adds the file bubbles, the
/// composer (disabled when `Contact.canSend` is false: key changed), and the
/// Transfer details sheet/panel.
class ConversationScreen extends ConsumerWidget {
  const ConversationScreen({super.key, required this.username, this.onBack});

  /// Without `@`.
  final String username;

  /// Back arrow (phone); null in the desktop pane.
  final VoidCallback? onBack;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final contact = ref.watch(
      contactsProvider.select((c) => c.byUsername(username)),
    );
    final route = ref.watch(conversationProvider(username).select(_liveRoute));
    final online = contact?.online ?? false;
    final word = switch (route) {
      TransferRoute.direct => l10n.routeDirect,
      TransferRoute.relayed => l10n.routeRelayed,
      _ => online ? l10n.statusOnline : l10n.statusOffline,
    };
    return Scaffold(
      backgroundColor: SynkColors.canvas,
      body: SafeArea(
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            DecoratedBox(
              decoration: const BoxDecoration(
                border: Border(
                  bottom: BorderSide(
                    color: SynkColors.line,
                    width: SynkSizes.hairline,
                  ),
                ),
              ),
              child: SynkTopBar(
                title: '@$username',
                titleStyle: SynkText.titleSmall,
                onBack: onBack,
                subtitle: Row(
                  children: [
                    StatusDot(online ? Presence.online : Presence.offline),
                    const SizedBox(width: SynkSpace.s5),
                    Text(word, style: SynkText.status),
                  ],
                ),
              ),
            ),
            const Expanded(child: SizedBox.shrink()),
          ],
        ),
      ),
    );
  }

  /// The route of the newest send still moving, if any.
  static TransferRoute _liveRoute(List<Transfer> sends) {
    for (final t in sends.reversed) {
      if (t.live && !t.status.isFinished) return t.route;
    }
    return TransferRoute.unknown;
  }
}
