import 'dart:math' as math;

import 'package:intl/intl.dart';
import 'package:material_ui/material_ui.dart';

import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'file_item.dart';
import 'format.dart';
import 'middle_ellipsis.dart';
import 'file_tile.dart';
import 'synk_icon.dart';
import 'tappable.dart';

/// One file in a conversation: optional media thumbnail, name, one status
/// line, optional progress bar, optional note, and the one follow-up action:
/// "Send again" for expired files and the sender's failed or cancelled ones
/// ([onSendAgain]), "Retry" for the receiver's failed ones ([onRetry]), "Download now" for files waiting for
/// Wi-Fi ([onDownloadNow]).
class FileBubble extends StatelessWidget {
  const FileBubble({
    super.key,
    required this.item,
    this.thumbnail,
    this.onTap,
    this.onPause,
    this.onResume,
    this.onSendAgain,
    this.onRetry,
    this.onDownloadNow,
    this.onMenu,
    this.widthFraction = SynkSizes.bubbleFraction,
  });

  final FileItem item;

  /// Media preview slot; shown in the file tile in place of the extension.
  final Widget? thumbnail;

  /// Opens transfer details.
  final VoidCallback? onTap;

  /// Shown as a trailing pause icon while sending or receiving.
  final VoidCallback? onPause;

  /// Shown as a trailing play icon while paused.
  final VoidCallback? onResume;
  final VoidCallback? onSendAgain;
  final VoidCallback? onRetry;
  final VoidCallback? onDownloadNow;

  /// Long press (touch) or secondary click (mouse): the bubble's menu.
  final VoidCallback? onMenu;

  /// Maximum width as a fraction of the conversation column.
  final double widthFraction;

  static String stateLabel(AppLocalizations l10n, FileItem item) {
    final state = item.state;
    final left = item.timeLeft;
    final word = switch (state) {
      FileSending() => l10n.fileSending,
      FileReceiving() => l10n.fileReceiving,
      FilePaused() => l10n.filePaused,
      FileHeld(:final hoursLeft) => l10n.fileHeld(hoursLeft),
      FileDelivered() => l10n.fileDelivered,
      FileSaved() => l10n.fileSaved,
      FileExpired() => l10n.fileExpired,
      FileFailed() => l10n.fileFailed,
      FileCancelled() => l10n.fileCancelled,
      FileWaitingForWifi() => l10n.fileWaitingForWifi,
    };
    final moving = state is FileSending || state is FileReceiving;
    if (moving && left != null) {
      return '$word${l10n.statusSeparator}'
          '${l10n.timeLeft(formatDuration(l10n, left))}';
    }
    return word;
  }

  static String sizeLabel(AppLocalizations l10n, FileItem item) =>
      item.state.showsProgress
      ? formatProgress(l10n, item.doneBytes, item.totalBytes)
      : formatBytes(l10n, item.totalBytes);

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final state = item.state;
    final outgoing = item.direction == FileDirection.outgoing;
    final thumb = thumbnail;
    final note = item.note;

    final progress = state.showsProgress ? item.progress : null;
    final paused = state is FilePaused;
    // Pause or play sits in the middle of the ring.
    Widget? centre;
    String? controlLabel;
    VoidCallback? controlTap;
    if ((state is FileSending || state is FileReceiving) && onPause != null) {
      centre = const SynkIcon(SynkGlyph.pause, color: SynkColors.textHigh);
      controlLabel = l10n.pause;
      controlTap = onPause;
    } else if (state is FilePaused && onResume != null) {
      centre = const SynkIcon(SynkGlyph.play, color: SynkColors.textHigh);
      controlLabel = l10n.resume;
      controlTap = onResume;
    }

    Widget? action;
    // Expired: Send again. Failed or cancelled: Send again for the sender,
    // Retry for the receiver.
    final ended =
        state is FileExpired ||
        (outgoing && (state is FileFailed || state is FileCancelled));
    if (ended && onSendAgain != null) {
      action = _action(l10n.sendAgain, onSendAgain);
    } else if (state is FileFailed && onRetry != null) {
      action = _action(l10n.retry, onRetry);
    } else if (state is FileWaitingForWifi && onDownloadNow != null) {
      action = _action(l10n.downloadNow, onDownloadNow);
    }

    // Fixed widths around the name and the status line: padding and the file
    // tile (with its ring).
    const chrome = 2 * SynkSpace.s12 + SynkSizes.ring + SynkSpace.s10;
    final size = '${sizeLabel(l10n, item)}${l10n.statusSeparator}';
    final stateText = stateLabel(l10n, item);

    Widget sized(
      double maxWidth,
      String name, {
      required bool statusFits,
      required bool stateFits,
    }) {
      final stateSpan = TextStyle(color: state.tone.color);
      // The status line is never cut in the state word: when even the widest
      // bubble is too narrow, the size gives way first (and in a pane too
      // narrow for the state alone, the state is all there is).
      final Widget status = !stateFits
          ? Text(
              stateText,
              style: SynkText.status.merge(stateSpan),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            )
          : statusFits
          ? Text.rich(
              TextSpan(
                children: [
                  TextSpan(text: size),
                  TextSpan(text: stateText, style: stateSpan),
                ],
              ),
              style: SynkText.status,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            )
          : Row(
              children: [
                Flexible(
                  child: Text(
                    size,
                    style: SynkText.status,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                Text(
                  stateText,
                  style: SynkText.status.merge(stateSpan),
                  maxLines: 1,
                  softWrap: false,
                ),
              ],
            );

      Widget tile = SynkFileTile(
        name: item.name,
        thumbnail: thumb,
        progress: progress,
        paused: paused,
        centre: centre,
      );
      if (controlTap != null) {
        tile = SynkTappable(
          onTap: controlTap,
          semanticLabel: controlLabel,
          child: tile,
        );
      } else if (progress != null) {
        tile = Semantics(value: ringPercent(context, progress), child: tile);
      }

      final fileRow = Row(
        children: [
          tile,
          const SizedBox(width: SynkSpace.s10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Semantics(
                  label: item.name,
                  child: ExcludeSemantics(
                    child: Text(
                      name,
                      style: SynkText.bodyStrong,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                ),
                status,
              ],
            ),
          ),
        ],
      );

      final stamp = _stamp(l10n, state, outgoing);
      final content = Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: _gapped([
          fileRow,
          if (note != null && note.isNotEmpty) Text(note, style: SynkText.body),
          ?action,
          ?stamp,
        ]),
      );

      Widget bubble = DecoratedBox(
        decoration: BoxDecoration(
          color: outgoing ? SynkColors.bubbleOutgoing : SynkColors.surface2,
          borderRadius: BorderRadiusDirectional.only(
            topStart: const Radius.circular(SynkRadii.message),
            topEnd: const Radius.circular(SynkRadii.message),
            bottomStart: Radius.circular(
              outgoing ? SynkRadii.message : SynkRadii.messageTail,
            ),
            bottomEnd: Radius.circular(
              outgoing ? SynkRadii.messageTail : SynkRadii.message,
            ),
          ),
        ),
        child: Padding(
          padding: const EdgeInsets.symmetric(
            vertical: SynkSpace.s10,
            horizontal: SynkSpace.s12,
          ),
          child: content,
        ),
      );

      final tap = onTap;
      final menu = onMenu;
      if (tap != null || menu != null) {
        bubble = GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: tap,
          onLongPress: menu,
          onSecondaryTap: menu,
          child: MouseRegion(
            cursor: tap != null ? SystemMouseCursors.click : MouseCursor.defer,
            child: bubble,
          ),
        );
      }

      return state.showsProgress
          ? SizedBox(width: maxWidth, child: bubble)
          : ConstrainedBox(
              constraints: BoxConstraints(maxWidth: maxWidth),
              child: IntrinsicWidth(child: bubble),
            );
    }

    return Align(
      heightFactor: 1,
      alignment: outgoing
          ? AlignmentDirectional.centerEnd
          : AlignmentDirectional.centerStart,
      child: LayoutBuilder(
        builder: (context, constraints) {
          final scaler = MediaQuery.textScalerOf(context);
          final direction = Directionality.of(context);
          final base = DefaultTextStyle.of(context).style;
          // Wide enough for the whole status line when the pane allows it,
          // even past the usual fraction; the name is shortened instead.
          final statusWidth = textWidth(
            '$size$stateText',
            base.merge(SynkText.status),
            textScaler: scaler,
            textDirection: direction,
          ).ceilToDouble();
          final stateWidth = textWidth(
            stateText,
            base.merge(SynkText.status),
            textScaler: scaler,
            textDirection: direction,
          ).ceilToDouble();
          final pane = constraints.maxWidth;
          final max = math.max(
            pane * widthFraction,
            math.min(statusWidth + chrome, pane),
          );
          final name = middleEllipsis(
            item.name,
            base.merge(SynkText.bodyStrong),
            math.max(0, max - chrome),
            textScaler: scaler,
            textDirection: direction,
          );
          return Semantics(
            container: true,
            child: sized(
              max,
              name,
              statusFits: statusWidth + chrome <= max,
              stateFits: stateWidth + chrome <= max,
            ),
          );
        },
      ),
    );
  }

  /// Time bottom-right, with the delivery ticks on outgoing files: one
  /// check for Delivered, two for Saved.
  Widget? _stamp(AppLocalizations l10n, FileState state, bool outgoing) {
    final at = item.at;
    final ticks = outgoing
        ? switch (state) {
            FileDelivered() => SynkGlyph.check,
            FileSaved() => SynkGlyph.checkDouble,
            _ => null,
          }
        : null;
    if (at == null && ticks == null) return null;
    return ExcludeSemantics(
      child: Row(
        mainAxisAlignment: MainAxisAlignment.end,
        children: [
          if (at != null)
            Text(DateFormat.Hm().format(at), style: SynkText.micro),
          if (ticks != null) ...[
            const SizedBox(width: SynkSpace.s4),
            SynkIcon(ticks, size: SynkSizes.tick, color: SynkColors.emerald),
          ],
        ],
      ),
    );
  }

  static Widget _action(String label, VoidCallback? onTap) => SynkTappable(
    onTap: onTap,
    alignment: AlignmentDirectional.centerStart,
    child: Text(label, style: SynkText.status.copyWith(color: SynkColors.cyan)),
  );

  static List<Widget> _gapped(List<Widget> children) => [
    for (var i = 0; i < children.length; i++) ...[
      if (i > 0) const SizedBox(height: SynkSpace.s6),
      children[i],
    ],
  ];
}

/// Placeholder for a media thumbnail: the mockup gradient with a play icon.
class SynkThumbnailPlaceholder extends StatelessWidget {
  const SynkThumbnailPlaceholder({super.key, this.glyph = SynkGlyph.play});

  final SynkGlyph glyph;

  @override
  Widget build(BuildContext context) => DecoratedBox(
    decoration: const BoxDecoration(
      gradient: LinearGradient(
        begin: Alignment.topLeft,
        end: Alignment.bottomRight,
        colors: SynkColors.thumbGradient,
        stops: SynkColors.thumbGradientStops,
      ),
    ),
    child: Center(child: SynkIcon(glyph, color: SynkColors.textHigh)),
  );
}
