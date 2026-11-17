import 'package:material_ui/material_ui.dart';

import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'status_dot.dart';
import 'tappable.dart';

/// A plain list row: leading, title, one-line subtitle, trailing.
///
/// No surface of its own, except the [selected] row in the desktop sidebar.
class SynkListRow extends StatelessWidget {
  const SynkListRow({
    super.key,
    required this.title,
    this.leading,
    this.subtitle,
    this.subtitleTone = SynkTone.muted,
    this.subtitlePresence,
    this.titleTone = SynkTone.high,
    this.titleMono = false,
    this.subtitleMono = false,
    this.trailing,
    this.bottom,
    this.onTap,
    this.selected = false,
    this.inset = false,
  });

  final String title;
  final Widget? leading;
  final String? subtitle;

  /// Colour of the subtitle: motion, done, waiting, failed, or muted.
  final SynkTone subtitleTone;

  /// Optional presence dot before the subtitle.
  final Presence? subtitlePresence;
  final SynkTone titleTone;

  /// Usernames are set in mono.
  final bool titleMono;
  final bool subtitleMono;

  /// A [SynkRowTime], a [SynkRowAction], or any small widget.
  final Widget? trailing;

  /// Extra content under the subtitle, such as a progress bar.
  final Widget? bottom;
  final VoidCallback? onTap;

  /// Highlighted row in the desktop sidebar.
  final bool selected;

  /// Desktop-sidebar padding (rows sit inside a padded sidebar).
  final bool inset;

  @override
  Widget build(BuildContext context) {
    final titleStyle = (titleMono ? SynkText.monoLarge : SynkText.rowTitle)
        .copyWith(fontWeight: FontWeight.w500, color: titleTone.color);
    final subtitleStyle = (subtitleMono ? SynkText.monoSmall : SynkText.caption)
        .copyWith(color: subtitleTone.color);
    final presence = subtitlePresence;
    final sub = subtitle;
    final below = bottom;
    final lead = leading;
    final trail = trailing;

    final text = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(
          title,
          style: titleStyle,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        ),
        if (sub != null)
          Row(
            children: [
              if (presence != null) ...[
                StatusDot(presence),
                const SizedBox(width: SynkSpace.s4),
              ],
              Expanded(
                child: Text(
                  sub,
                  style: subtitleStyle,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
        if (below != null) ...[const SizedBox(height: SynkSpace.s6), below],
      ],
    );

    final row = Container(
      padding: inset
          ? const EdgeInsets.symmetric(
              vertical: SynkSpace.s7,
              horizontal: SynkSpace.s8,
            )
          : const EdgeInsets.symmetric(vertical: SynkSpace.s8),
      decoration: selected
          ? BoxDecoration(
              color: SynkColors.surface2,
              borderRadius: BorderRadius.circular(SynkRadii.small),
            )
          : null,
      child: Row(
        children: [
          if (lead != null) ...[lead, const SizedBox(width: SynkSpace.s12)],
          Expanded(child: text),
          if (trail != null) ...[const SizedBox(width: SynkSpace.s12), trail],
        ],
      ),
    );

    if (onTap == null) {
      return Semantics(container: true, selected: selected, child: row);
    }
    return SynkTappable(
      onTap: onTap,
      selected: selected,
      alignment: AlignmentDirectional.centerStart,
      child: row,
    );
  }
}

/// Right-aligned time in a list row ("now", "14:02", "Tue").
class SynkRowTime extends StatelessWidget {
  const SynkRowTime(this.text, {super.key});

  final String text;

  @override
  Widget build(BuildContext context) => Text(text, style: SynkText.micro);
}

/// Inline text action at the end of a row ("Show code", "Cancel").
class SynkRowAction extends StatelessWidget {
  const SynkRowAction({
    super.key,
    required this.label,
    required this.onTap,
    this.tone = SynkTone.muted,
  });

  final String label;
  final VoidCallback? onTap;
  final SynkTone tone;

  @override
  Widget build(BuildContext context) => SynkTappable(
    onTap: onTap,
    alignment: AlignmentDirectional.centerEnd,
    child: Text(label, style: SynkText.action.copyWith(color: tone.color)),
  );
}

/// Upper-case group label above a run of rows ("My devices", "People").
class SectionLabel extends StatelessWidget {
  const SectionLabel(
    this.text, {
    super.key,
    this.first = false,
    this.inset = false,
  });

  final String text;

  /// The first label in a list sits closer to the top.
  final bool first;

  /// Desktop-sidebar inset, matching [SynkListRow.inset].
  final bool inset;

  @override
  Widget build(BuildContext context) => Padding(
    padding: EdgeInsetsDirectional.only(
      top: first ? SynkSpace.s6 : SynkSpace.s20,
      bottom: SynkSpace.s4,
      start: inset ? SynkSpace.s8 : 0,
      end: inset ? SynkSpace.s8 : 0,
    ),
    child: Semantics(
      header: true,
      child: Text(text.toUpperCase(), style: SynkText.sectionLabel),
    ),
  );
}
