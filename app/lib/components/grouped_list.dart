import 'package:material_ui/material_ui.dart';

import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'synk_icon.dart';
import 'tappable.dart';

/// An inset grouped list (iOS Settings style): a small-caps [header], then
/// rounded rows on one surface separated by hairlines that start at
/// [dividerInset].
class SynkGroup extends StatelessWidget {
  const SynkGroup({
    super.key,
    this.header,
    required this.rows,
    this.footer,
    this.dividerInset = SynkSpace.s16,
  });

  final String? header;
  final List<Widget> rows;
  final String? footer;
  final double dividerInset;

  @override
  Widget build(BuildContext context) {
    final head = header;
    final foot = footer;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (head != null)
          Padding(
            padding: const EdgeInsetsDirectional.only(
              start: SynkSpace.s16,
              bottom: SynkSpace.s6,
            ),
            child: Semantics(
              header: true,
              child: Text(head.toUpperCase(), style: SynkText.sectionLabel),
            ),
          ),
        ClipRRect(
          borderRadius: BorderRadius.circular(SynkRadii.group),
          child: ColoredBox(
            color: SynkColors.surface1,
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                for (var i = 0; i < rows.length; i++) ...[
                  if (i > 0)
                    Padding(
                      padding: EdgeInsetsDirectional.only(start: dividerInset),
                      child: const SizedBox(
                        height: SynkSizes.hairline,
                        child: ColoredBox(color: SynkColors.line),
                      ),
                    ),
                  rows[i],
                ],
              ],
            ),
          ),
        ),
        if (foot != null)
          Padding(
            padding: const EdgeInsetsDirectional.only(
              start: SynkSpace.s16,
              end: SynkSpace.s16,
              top: SynkSpace.s6,
            ),
            child: Text(foot, style: SynkText.caption),
          ),
      ],
    );
  }
}

/// One row of a [SynkGroup]: optional leading, title, optional one-line
/// subtitle, trailing widget or a chevron. At least 52 px tall.
class SynkGroupRow extends StatelessWidget {
  const SynkGroupRow({
    super.key,
    required this.title,
    this.subtitle,
    this.leading,
    this.trailing,
    this.chevron = false,
    this.onTap,
    this.titleTone = SynkTone.high,
    this.titleMono = false,
    this.centred = false,
    this.subtitlePresence,
  });

  final String title;
  final String? subtitle;
  final Widget? leading;
  final Widget? trailing;

  /// A disclosure chevron at the end (the row opens something).
  final bool chevron;
  final VoidCallback? onTap;
  final SynkTone titleTone;
  final bool titleMono;

  /// Centred title (a lone destructive row).
  final bool centred;

  /// A small dot before the subtitle.
  final Widget? subtitlePresence;

  @override
  Widget build(BuildContext context) {
    final lead = leading;
    final sub = subtitle;
    final trail = trailing;
    final text = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: centred
          ? CrossAxisAlignment.center
          : CrossAxisAlignment.start,
      children: [
        Text(
          title,
          style: (titleMono ? SynkText.monoLarge : SynkText.groupTitle)
              .copyWith(color: titleTone.color),
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        ),
        if (sub != null)
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              ?subtitlePresence,
              if (subtitlePresence != null) const SizedBox(width: SynkSpace.s4),
              Flexible(
                child: Text(
                  sub,
                  style: SynkText.caption,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
      ],
    );
    final row = Container(
      constraints: const BoxConstraints(minHeight: SynkSizes.settingsRow),
      padding: const EdgeInsets.symmetric(
        vertical: SynkSpace.s8,
        horizontal: SynkSpace.s16,
      ),
      child: Row(
        children: [
          if (lead != null) ...[lead, const SizedBox(width: SynkSpace.s12)],
          Expanded(child: text),
          if (trail != null) ...[const SizedBox(width: SynkSpace.s12), trail],
          if (chevron) ...[
            const SizedBox(width: SynkSpace.s8),
            const SynkIcon(
              SynkGlyph.chevron,
              size: SynkSizes.chevron,
              color: SynkColors.textMuted,
            ),
          ],
        ],
      ),
    );
    if (onTap == null) return Semantics(container: true, child: row);
    return SynkTappable(
      onTap: onTap,
      alignment: AlignmentDirectional.centerStart,
      child: row,
    );
  }
}
