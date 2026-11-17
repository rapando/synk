import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/platform_style.dart';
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

  static SynkGlyph _glyph(SynkTab tab) => switch (tab) {
    SynkTab.chats => SynkGlyph.chat,
    SynkTab.transfers => SynkGlyph.swap,
    SynkTab.you => SynkGlyph.user,
  };

  static String _label(AppLocalizations l10n, SynkTab tab) => switch (tab) {
    SynkTab.chats => l10n.tabChats,
    SynkTab.transfers => l10n.tabTransfers,
    SynkTab.you => l10n.tabYou,
  };

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    if (!context.isIOS) {
      // Android: Material 3 navigation bar with the pill indicator.
      return NavigationBar(
        selectedIndex: current.index,
        onDestinationSelected: (i) => onSelected(SynkTab.values[i]),
        destinations: [
          for (final tab in SynkTab.values)
            NavigationDestination(
              icon: SynkIcon(
                _glyph(tab),
                size: SynkSizes.tabIcon,
                color: SynkColors.textMuted,
              ),
              selectedIcon: SynkIcon(
                _glyph(tab),
                size: SynkSizes.tabIcon,
                color: SynkColors.textHigh,
                filled: true,
              ),
              label: _label(l10n, tab),
            ),
        ],
      );
    }
    // iOS: 49 px bar on surface-1 with a top hairline; the selected tab's
    // icon is filled.
    return DecoratedBox(
      decoration: const BoxDecoration(
        color: SynkColors.surface1,
        border: Border(
          top: BorderSide(color: SynkColors.line, width: SynkSizes.hairline),
        ),
      ),
      child: SafeArea(
        top: false,
        child: SizedBox(
          height: SynkSizes.tabBar,
          child: Row(
            children: [
              for (final tab in SynkTab.values)
                Expanded(
                  child: _TabItem(
                    glyph: _glyph(tab),
                    label: _label(l10n, tab),
                    selected: tab == current,
                    onTap: () => onSelected(tab),
                  ),
                ),
            ],
          ),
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
          SynkIcon(
            glyph,
            color: color,
            size: SynkSizes.tabIcon,
            filled: selected,
          ),
          const SizedBox(height: SynkSpace.s2),
          Text(label, style: SynkText.micro.copyWith(color: color)),
        ],
      ),
    );
  }
}
