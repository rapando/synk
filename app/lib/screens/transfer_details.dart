import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:intl/intl.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../engine/ui_mapping.dart';
import '../l10n/app_localizations.dart';
import '../platform/connectivity.dart';
import '../platform/file_actions.dart';
import '../platform/saved_files.dart';
import '../state/clock.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'navigation.dart';
import 'transfer_actions.dart';

/// Opens Transfer details for send [id]: a bottom sheet on a phone. (On
/// desktop the screens show [TransferDetailsPanel] instead.)
Future<void> showTransferDetailsSheet(
  BuildContext context,
  String id, {
  int? fileIndex,
}) => showSynkSheet<void>(
  context,
  (_) => TransferDetailsView(id: id, fileIndex: fileIndex),
);

/// Transfer details as a 340 px right-hand panel (desktop).
class TransferDetailsPanel extends StatelessWidget {
  const TransferDetailsPanel({
    super.key,
    required this.id,
    this.fileIndex,
    required this.onClose,
  });

  final String id;
  final int? fileIndex;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) => Container(
    width: SynkSizes.detailsPanel,
    decoration: const BoxDecoration(
      color: SynkColors.surface1,
      border: BorderDirectional(
        start: BorderSide(color: SynkColors.line, width: SynkSizes.hairline),
      ),
    ),
    child: SafeArea(
      child: TransferDetailsView(
        id: id,
        fileIndex: fileIndex,
        onClose: onClose,
      ),
    ),
  );
}

/// Screen 4: name, From/To, percent and bytes, progress, the telemetry grid,
/// and the actions for the send's state. As a [SynkSheet] when [onClose] is
/// null, else as panel content with a close button.
class TransferDetailsView extends ConsumerWidget {
  const TransferDetailsView({
    super.key,
    required this.id,
    this.fileIndex,
    this.onClose,
  });

  final String id;

  /// The file that was tapped (its name is the title); null from Transfers.
  final int? fileIndex;
  final VoidCallback? onClose;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final t = ref.watch(transferProvider(id));
    if (t == null) return const SizedBox.shrink();
    final details = ref.watch(transferDetailsProvider(id)).value;
    final now = ref.watch(clockProvider)();
    final files = ref.watch(fileActionsProvider);
    final wifi = ref.watch(networkKindProvider).value == NetworkKind.wifi;
    final index = fileIndex;
    final saved = savedPathOf(t, index);
    final published = saved == null
        ? null
        : ref.watch(publishedFileProvider(saved));
    final title = index != null && index < t.files.length
        ? t.files[index].name
        : transferTitle(l10n, t);

    void run(Future<void> Function() call) => runTransferCall(context, call);

    final children = <Widget>[
      MergeSemantics(
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            Text(
              title,
              style: SynkText.titleSmall,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
            ),
            Text(peerLabel(l10n, t), style: SynkText.caption),
          ],
        ),
      ),
      ..._state(l10n, t, details, now),
      if (_grid(l10n, t, details, wifi: wifi) case final entries
          when entries.isNotEmpty)
        KeyValueGrid(entries: entries),
      ..._outcome(l10n, t, index, published?.displayPath),
      if (!t.isGuest) ?_actions(context, ref, l10n, t, index, files, run),
    ];

    final close = onClose;
    if (close == null) return SynkSheet(children: children);
    return ListView(
      padding: const EdgeInsets.fromLTRB(
        SynkSpace.s18,
        SynkSpace.s6,
        SynkSpace.s6,
        SynkSpace.s20,
      ),
      children: [
        Row(
          children: [
            Expanded(
              child: Semantics(
                header: true,
                child: Text(l10n.transferDetails, style: SynkText.caption),
              ),
            ),
            SynkTappable(
              onTap: close,
              semanticLabel: l10n.close,
              child: const SynkIcon(
                SynkGlyph.close,
                color: SynkColors.textMuted,
              ),
            ),
          ],
        ),
        Padding(
          padding: const EdgeInsetsDirectional.only(end: SynkSpace.s12),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              for (var i = 0; i < children.length; i++) ...[
                if (i > 0) const SizedBox(height: SynkSpace.s14),
                children[i],
              ],
            ],
          ),
        ),
      ],
    );
  }

  /// Big percent and bytes while moving or paused; Held with its deadline;
  /// Waiting for Wi-Fi; the final word once finished.
  List<Widget> _state(
    AppLocalizations l10n,
    Transfer t,
    TransferDetails? d,
    DateTime now,
  ) {
    final status = t.status;
    final phase = status.phase;
    if (status.isFinished) {
      final state = fileStateOf(phase);
      final word = switch (phase) {
        TransferPhase.delivered => l10n.fileDelivered,
        TransferPhase.saved => l10n.fileSaved,
        TransferPhase.expired => l10n.fileExpired,
        TransferPhase.failed => l10n.fileFailed,
        _ => l10n.fileCancelled,
      };
      return [
        Row(
          crossAxisAlignment: CrossAxisAlignment.baseline,
          textBaseline: TextBaseline.alphabetic,
          children: [
            Text(
              word,
              style: SynkText.titleSmall.copyWith(color: state.tone.color),
            ),
            const SizedBox(width: SynkSpace.s8),
            Text(formatBytes(l10n, t.totalBytes), style: SynkText.monoSmall),
          ],
        ),
      ];
    }
    if (phase == TransferPhase.held) {
      final expires = d?.heldExpiresAt;
      return [
        Text(
          l10n.fileHeld(status.heldHoursLeft ?? 0),
          style: SynkText.titleSmall.copyWith(color: SynkColors.amber),
        ),
        if (expires != null)
          Text(
            l10n.heldDeleteBy(_deadline(expires, now)),
            style: SynkText.caption,
          ),
      ];
    }
    final percent = t.totalBytes <= 0
        ? 0
        : (t.doneBytes * 100 / t.totalBytes).floor().clamp(0, 100);
    final value = t.totalBytes <= 0 ? 0.0 : t.doneBytes / t.totalBytes;
    return [
      if (t.waitsForWifi)
        Text(
          l10n.fileWaitingForWifi,
          style: SynkText.body.copyWith(color: SynkColors.amber),
        ),
      Row(
        crossAxisAlignment: CrossAxisAlignment.baseline,
        textBaseline: TextBaseline.alphabetic,
        children: [
          Text(l10n.percent(percent), style: SynkText.monoDisplay),
          const SizedBox(width: SynkSpace.s8),
          Flexible(
            child: Text(
              formatProgress(l10n, t.doneBytes, t.totalBytes),
              style: SynkText.body.copyWith(color: SynkColors.textMuted),
            ),
          ),
        ],
      ),
      if (t.isMoving || phase == TransferPhase.paused)
        SynkProgressBar(value: value, paused: phase == TransferPhase.paused),
    ];
  }

  static String _deadline(DateTime at, DateTime now) {
    final sameDay =
        at.year == now.year && at.month == now.month && at.day == now.day;
    return sameDay
        ? DateFormat.Hm().format(at)
        : '${DateFormat.E().format(at)} ${DateFormat.Hm().format(at)}';
  }

  List<(String, String)> _grid(
    AppLocalizations l10n,
    Transfer t,
    TransferDetails? d, {
    required bool wifi,
  }) {
    final took = _took(l10n, t, d);
    if (d == null) return [?took];
    final speed = d.speedBytesPerSecond;
    final left = d.timeLeft;
    final raw = d.rawBytes;
    final wire = d.wireBytes;
    final holdDone = d.holdDoneBytes;
    final holdTotal = d.holdTotalBytes;
    final moving = t.isMoving;
    return [
      ?took,
      if (moving && speed != null && speed > 0)
        (l10n.detailsSpeed, l10n.speed(formatBytes(l10n, speed.round()))),
      if (moving && left != null)
        (
          l10n.detailsTimeLeft,
          [
            ?_routeWord(l10n, d.route),
            formatDuration(l10n, left),
          ].join(l10n.statusSeparator),
        ),
      if (_route(l10n, d.route, wifi: wifi) case final route?)
        (l10n.detailsRoute, route),
      if (raw != null && wire != null && raw > 0)
        (l10n.detailsCompression, _compression(l10n, raw, wire)),
      if (d.totalParts > 0)
        (
          l10n.detailsVerified,
          l10n.partsProgress(d.verifiedParts, d.totalParts),
        ),
      if (holdDone != null && holdTotal != null && holdTotal > 0)
        (
          l10n.detailsViaServer,
          t.isOutgoing
              ? l10n.uploadedProgress(formatProgress(l10n, holdDone, holdTotal))
              : l10n.downloadedProgress(
                  formatProgress(l10n, holdDone, holdTotal),
                ),
        ),
    ];
  }

  /// "Took" and "Average speed" of a finished send or receive. Speed uses the
  /// sending stage when the engine measured it (it leaves out waiting and
  /// paused time), else the time from start to finish.
  static (String, String)? _took(
    AppLocalizations l10n,
    Transfer t,
    TransferDetails? d,
  ) {
    final end = t.finishedAt;
    final done =
        t.status.phase == TransferPhase.delivered ||
        t.status.phase == TransferPhase.saved;
    if (!done || end == null) return null;
    final elapsed = end.difference(t.createdAt);
    if (elapsed <= Duration.zero) return null;
    final timed = d?.sending != null && d!.sending! > Duration.zero
        ? d.sending!
        : elapsed;
    final bps = t.totalBytes / (timed.inMilliseconds / 1000);
    return (
      l10n.detailsTook,
      [
        _exactDuration(l10n, elapsed),
        if (t.totalBytes > 0) l10n.averageSpeed(formatBytes(l10n, bps.round())),
      ].join(l10n.statusSeparator),
    );
  }

  /// "1 h 20 min", "3 min 12 s", "45 s" (formatDuration rounds up).
  static String _exactDuration(AppLocalizations l10n, Duration d) {
    final s = d.inSeconds;
    if (s < 60) return l10n.durationSeconds(s < 1 ? 1 : s);
    if (s < 3600) {
      final sec = s % 60;
      return [
        l10n.durationMinutes(s ~/ 60),
        if (sec > 0) l10n.durationSeconds(sec),
      ].join(' ');
    }
    final min = (s % 3600) ~/ 60;
    return [
      l10n.durationHours(s ~/ 3600),
      if (min > 0) l10n.durationMinutes(min),
    ].join(' ');
  }

  /// "Direct" ("Direct · Wi-Fi" while this device is on Wi-Fi), "Relayed",
  /// "Held on server".
  static String? _route(
    AppLocalizations l10n,
    TransferRoute route, {
    required bool wifi,
  }) => switch (route) {
    TransferRoute.direct =>
      wifi
          ? [l10n.routeDirect, l10n.networkWifi].join(l10n.statusSeparator)
          : l10n.routeDirect,
    TransferRoute.relayed => l10n.routeRelayed,
    TransferRoute.held => l10n.routeHeld,
    TransferRoute.unknown => null,
  };

  /// The route beside the time left ("Relayed · 4 h" explains itself).
  static String? _routeWord(AppLocalizations l10n, TransferRoute route) =>
      switch (route) {
        TransferRoute.direct => l10n.routeDirect,
        TransferRoute.relayed => l10n.routeRelayed,
        TransferRoute.held => l10n.routeHeld,
        TransferRoute.unknown => null,
      };

  static String _compression(AppLocalizations l10n, int raw, int wire) {
    final saved = ((raw - wire) * 100 / raw).round();
    return saved > 0 ? l10n.compressionSmaller(saved) : l10n.notCompressed;
  }

  /// Where a received file was saved; why a send failed.
  /// [published]: where Android published the file ("Download/Synk/…").
  List<Widget> _outcome(
    AppLocalizations l10n,
    Transfer t,
    int? index,
    String? published,
  ) {
    final saved = savedPathOf(t, index);
    final path = published != null && published.isNotEmpty ? published : saved;
    final status = t.status;
    String? error;
    if (status.phase == TransferPhase.failed) {
      error = status.errorMessage;
      if (error == null && index != null && index < t.files.length) {
        error = t.files[index].errorMessage;
      }
    }
    return [
      if (path != null) Text(l10n.savedTo(path), style: SynkText.monoSmall),
      if (error != null && error.isNotEmpty)
        Text(
          errorSentence(error),
          style: SynkText.body.copyWith(color: SynkColors.rose),
        ),
    ];
  }

  Widget? _actions(
    BuildContext context,
    WidgetRef ref,
    AppLocalizations l10n,
    Transfer t,
    int? index,
    FileActions files,
    void Function(Future<void> Function()) run,
  ) {
    final transfers = ref.read(transfersRepositoryProvider);
    final phase = t.status.phase;
    if (!t.status.isFinished) {
      final (String label, Future<void> Function() call) primary;
      if (t.waitsForWifi) {
        primary = (l10n.downloadNow, () => transfers.accept(t.id));
      } else if (phase == TransferPhase.paused) {
        primary = (l10n.resume, () => transfers.resume(t.id));
      } else {
        primary = (l10n.pause, () => transfers.pause(t.id));
      }
      return _pair(
        SecondaryButton(
          label: l10n.cancel,
          onPressed: () => run(() => transfers.cancel(t.id)),
        ),
        PrimaryButton(label: primary.$1, onPressed: () => run(primary.$2)),
      );
    }
    final path = savedPathOf(t, index);
    if (path != null) {
      final second = files.canReveal
          ? SecondaryButton(
              label: l10n.showInFolder,
              onPressed: () => run(() => files.reveal(path)),
            )
          : null;
      if (files.canOpen) {
        final open = PrimaryButton(
          label: l10n.open,
          onPressed: () => run(() => files.open(path)),
        );
        return second == null ? open : _pair(second, open);
      }
      if (files.canShare) {
        return PrimaryButton(
          label: l10n.share,
          onPressed: () => run(() => files.share(path)),
        );
      }
      return second;
    }
    if (t.offersSendAgain) {
      return PrimaryButton(
        label: l10n.sendAgain,
        onPressed: () {
          if (onClose == null) Navigator.of(context).pop();
          sendAgainOrPick(
            context,
            ref,
            t,
            openConversation: !isDesktopWidth(context),
          );
        },
      );
    }
    if (phase == TransferPhase.failed && !t.isOutgoing) {
      return PrimaryButton(
        label: l10n.retry,
        onPressed: () => run(() => transfers.retry(t.id)),
      );
    }
    return null;
  }

  /// Full-width buttons, the primary one first.
  static Widget _pair(Widget secondary, Widget primary) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      primary,
      const SizedBox(height: SynkSpace.s8),
      secondary,
    ],
  );
}

/// The send's word for a list row ("Held · 21 h left", "Paused", …) and its
/// colour.
({String text, SynkTone tone}) transferStateWord(
  AppLocalizations l10n,
  Transfer t,
) {
  if (t.waitsForWifi) {
    return (text: l10n.fileWaitingForWifi, tone: SynkTone.waiting);
  }
  final phase = t.status.phase;
  final state = fileStateOf(phase, heldHoursLeft: t.status.heldHoursLeft);
  final text = switch (phase) {
    TransferPhase.sending => l10n.fileSending,
    TransferPhase.receiving => l10n.fileReceiving,
    TransferPhase.paused => l10n.filePaused,
    TransferPhase.held => l10n.fileHeld(t.status.heldHoursLeft ?? 0),
    TransferPhase.delivered => l10n.fileDelivered,
    TransferPhase.saved => l10n.fileSaved,
    TransferPhase.expired => l10n.fileExpired,
    TransferPhase.failed => l10n.fileFailed,
    TransferPhase.cancelled => l10n.fileCancelled,
  };
  return (text: text, tone: state.tone);
}
