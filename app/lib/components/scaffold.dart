import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'synk_icon.dart';
import 'tappable.dart';

/// The three top-level areas, in tab order.
enum SynkTab { chats, transfers, you }

/// Adaptive app shell.
///
/// Narrower than [SynkSizes.desktopBreakpoint]: the current tab body above a
/// bottom tab bar (Chats, Transfers, You).
///
/// At or above it: two columns, a 210–260 px [sidebar] and a content pane
/// showing [desktopContent], or the current tab body when that is null.
///
/// The layout follows the space this widget is given, not the window, so it
/// also works inside a frame.
class SynkScaffold extends StatelessWidget {
  const SynkScaffold({
    super.key,
    required this.currentTab,
    required this.onTabSelected,
    required this.chats,
    required this.transfers,
    required this.you,
    required this.sidebar,
    this.desktopContent,
  });

  final SynkTab currentTab;
  final ValueChanged<SynkTab> onTabSelected;
  final Widget chats;
  final Widget transfers;
  final Widget you;

  /// Left column on desktop (the chat list).
  final Widget sidebar;

  /// Right column on desktop; defaults to the current tab body.
  final Widget? desktopContent;

  Widget get _body => switch (currentTab) {
    SynkTab.chats => chats,
    SynkTab.transfers => transfers,
    SynkTab.you => you,
  };

  @override
  Widget build(BuildContext context) => ColoredBox(
    color: SynkColors.canvas,
    child: DefaultTextStyle(
      style: SynkText.body,
      child: LayoutBuilder(
        builder: (context, constraints) {
          if (constraints.maxWidth >= SynkSizes.desktopBreakpoint) {
            final sidebarWidth =
                (constraints.maxWidth * SynkSizes.sidebarFraction)
                    .clamp(SynkSizes.sidebarMin, SynkSizes.sidebarMax)
                    .toDouble();
            return Row(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Container(
                  width: sidebarWidth,
                  padding: const EdgeInsets.symmetric(
                    vertical: SynkSpace.s14,
                    horizontal: SynkSpace.s12,
                  ),
                  decoration: const BoxDecoration(
                    color: SynkColors.surface1,
                    border: BorderDirectional(
                      end: BorderSide(
                        color: SynkColors.line,
                        width: SynkSizes.hairline,
                      ),
                    ),
                  ),
                  child: sidebar,
                ),
                Expanded(child: desktopContent ?? _body),
              ],
            );
          }
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Expanded(child: _body),
              _TabBar(current: currentTab, onSelected: onTabSelected),
            ],
          );
        },
      ),
    ),
  );
}

class _TabBar extends StatelessWidget {
  const _TabBar({required this.current, required this.onSelected});

  final SynkTab current;
  final ValueChanged<SynkTab> onSelected;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    return Container(
      decoration: const BoxDecoration(
        border: Border(
          top: BorderSide(color: SynkColors.line, width: SynkSizes.hairline),
        ),
      ),
      // Mockup padding is 10/14; each item's 44 px hit area adds about 4 px
      // above and below the icon and label, so the padding gives that back.
      padding: const EdgeInsets.only(top: SynkSpace.s6, bottom: SynkSpace.s10),
      child: SafeArea(
        top: false,
        child: Row(
          children: [
            for (final tab in SynkTab.values)
              Expanded(
                child: _TabItem(
                  glyph: switch (tab) {
                    SynkTab.chats => SynkGlyph.chat,
                    SynkTab.transfers => SynkGlyph.swap,
                    SynkTab.you => SynkGlyph.user,
                  },
                  label: switch (tab) {
                    SynkTab.chats => l10n.tabChats,
                    SynkTab.transfers => l10n.tabTransfers,
                    SynkTab.you => l10n.tabYou,
                  },
                  selected: tab == current,
                  onTap: () => onSelected(tab),
                ),
              ),
          ],
        ),
      ),
    );
  }
}

class _TabItem extends StatelessWidget {
  const _TabItem({
    required this.glyph,
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final SynkGlyph glyph;
  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final color = selected ? SynkColors.cyan : SynkColors.textMuted;
    return SynkTappable(
      onTap: onTap,
      selected: selected,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          SynkIcon(glyph, color: color),
          const SizedBox(height: SynkSpace.s3),
          Text(label, style: SynkText.micro.copyWith(color: color)),
        ],
      ),
    );
  }
}
