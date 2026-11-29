import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../engine/ui_mapping.dart';
import '../l10n/app_localizations.dart';
import '../state/pending_sends.dart';
import '../state/guest_receive.dart';
import '../state/shell.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'add_person_screen.dart';
import 'album_screen.dart';
import 'chats_screen.dart';
import 'conversation_screen.dart';
import 'mobile_data_prompt.dart';
import 'navigation.dart';
import 'transfers_screen.dart';
import 'you_screen.dart';

/// The registered app: three tabs on a phone, two columns on desktop
/// (sidebar = chats list with a Transfers summary and a You row at the
/// bottom; the right pane shows the chosen conversation, Transfers, You, or
/// Add a person).
class AppShell extends ConsumerWidget {
  const AppShell({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final shell = ref.watch(shellProvider);
    final notifier = ref.read(shellProvider.notifier);
    // Sends waiting for Wi-Fi go out once off mobile data, whatever is open.
    ref.listen(pendingSendsProvider, (_, _) {});
    void closePane() => notifier.showPane(const EmptyPane());
    return MobileDataPrompt(
      child: Scaffold(
        backgroundColor: SynkColors.canvas,
        body: SynkScaffold(
          currentTab: shell.tab,
          onTabSelected: notifier.selectTab,
          chats: const ChatsScreen(),
          transfers: const TransfersScreen(),
          you: const YouScreen(),
          sidebar: const _Sidebar(),
          desktopContent: switch (shell.pane) {
            EmptyPane() => const _EmptyPane(),
            ChatPane(:final username) => ConversationScreen(
              key: ValueKey(username),
              username: username,
            ),
            AlbumPane(:final albumId) => AlbumScreen(
              key: ValueKey(albumId),
              albumId: albumId,
            ),
            TransfersPane() => const TransfersScreen(),
            YouPane() => Align(
              alignment: AlignmentDirectional.topStart,
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: SynkSizes.youPane),
                child: const YouScreen(),
              ),
            ),
            AddPersonPane() => AddPersonScreen(onBack: closePane),
          },
        ),
      ),
    );
  }
}

/// Desktop right pane before a chat is picked: "Pick a chat to send files.",
/// or the phone's empty state ("No one here yet", Add a person) while there
/// are no contacts.
class _EmptyPane extends ConsumerWidget {
  const _EmptyPane();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final empty = ref.watch(contactsProvider.select((c) => c.contacts.isEmpty));
    if (empty) return const ChatsEmpty();
    return Center(
      child: Text(
        AppLocalizations.of(context).pickChat,
        style: SynkText.body.copyWith(color: SynkColors.textMuted),
      ),
    );
  }
}

class _Sidebar extends ConsumerStatefulWidget {
  const _Sidebar();

  @override
  ConsumerState<_Sidebar> createState() => _SidebarState();
}

class _SidebarState extends ConsumerState<_Sidebar> {
  final _search = TextEditingController();
  bool _searching = false;

  @override
  void dispose() {
    _search.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final pane = ref.watch(shellProvider.select((s) => s.pane));
    final empty =
        ref.watch(contactsProvider.select((c) => c.contacts.isEmpty)) &&
        ref.watch(guestTransfersProvider).isEmpty;
    final show = ref.read(shellProvider.notifier).showPane;
    return SafeArea(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              const SizedBox(width: SynkSpace.s8),
              Expanded(
                child: Semantics(
                  header: true,
                  child: Text(l10n.tabChats, style: SynkText.titleSmall),
                ),
              ),
              if (!empty)
                IconCircleButton(
                  glyph: SynkGlyph.search,
                  semanticLabel: l10n.search,
                  onPressed: () => setState(() {
                    _searching = !_searching;
                    if (!_searching) _search.clear();
                  }),
                ),
              IconCircleButton(
                glyph: SynkGlyph.plus,
                semanticLabel: l10n.addPerson,
                onPressed: () => openAddPerson(context, ref),
                filled: true,
              ),
            ],
          ),
          if (_searching && !empty)
            Padding(
              padding: const EdgeInsets.only(bottom: SynkSpace.s4),
              child: SynkTextField(
                controller: _search,
                autofocus: true,
                hintText: l10n.searchHint,
                semanticLabel: l10n.search,
                onChanged: (_) => setState(() {}),
              ),
            ),
          Expanded(
            child: empty
                ? const SizedBox.shrink()
                : ChatList(
                    query: _search.text,
                    compact: true,
                    selected: switch (pane) {
                      ChatPane(:final username) => username,
                      _ => null,
                    },
                    selectedAlbum: switch (pane) {
                      AlbumPane(:final albumId) => albumId,
                      _ => null,
                    },
                  ),
          ),
          _TransfersSummaryRow(
            selected: pane is TransfersPane,
            onTap: () => show(const TransfersPane()),
          ),
          _YouRow(
            selected: pane is YouPane,
            onTap: () => show(const YouPane()),
          ),
        ],
      ),
    );
  }
}

/// "2 active · 94 MB/s" while sends move, else "2 waiting" (paused, held,
/// waiting for Wi-Fi), else "No transfers".
class _TransfersSummaryRow extends ConsumerWidget {
  const _TransfersSummaryRow({required this.selected, required this.onTap});

  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final counts = ref.watch(transfersProvider.select(TransferCounts.of));
    final ids = counts.moving;
    var speed = 0.0;
    for (final id in ids) {
      speed +=
          ref.watch(transferDetailsProvider(id)).value?.speedBytesPerSecond ??
          0;
    }
    final String text;
    if (ids.isEmpty) {
      text = counts.waiting > 0
          ? l10n.transfersWaiting(counts.waiting)
          : l10n.transfersNone;
    } else if (speed > 0) {
      text = [
        l10n.transfersActive(ids.length),
        l10n.speed(formatBytes(l10n, speed.round())),
      ].join(l10n.statusSeparator);
    } else {
      text = l10n.transfersActive(ids.length);
    }
    return SynkListRow(
      inset: true,
      selected: selected,
      leading: const SynkIcon(SynkGlyph.swap, color: SynkColors.textMuted),
      title: text,
      titleTone: SynkTone.muted,
      onTap: onTap,
    );
  }
}

/// Avatar and @username; opens You.
class _YouRow extends ConsumerWidget {
  const _YouRow({required this.selected, required this.onTap});

  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final Identity identity = ref.watch(identityProvider);
    final name = identity.username ?? '';
    return SynkListRow(
      inset: true,
      selected: selected,
      leading: SynkAvatar(name: name, size: SynkAvatarSize.compact),
      title: '@$name',
      titleMono: true,
      onTap: onTap,
    );
  }
}
