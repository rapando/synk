import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../engine/ui_mapping.dart';
import '../l10n/app_localizations.dart';
import '../state/clock.dart';
import '../state/pending_sends.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'navigation.dart';
import 'transfer_actions.dart';
import 'transfer_details.dart';

/// The Transfers tab (screen 5): Active with the total speed, Waiting
/// (paused, held, waiting for Wi-Fi), Done today, and one Pause all / Resume
/// all control. On desktop it fills the right pane and opens Transfer details
/// as a panel.
class TransfersScreen extends ConsumerStatefulWidget {
  const TransfersScreen({super.key});

  @override
  ConsumerState<TransfersScreen> createState() => _TransfersScreenState();
}

class _TransfersScreenState extends ConsumerState<TransfersScreen> {
  String? _detailsId;

  void _open(String id) {
    if (isDesktopWidth(context)) {
      setState(() => _detailsId = id);
    } else {
      showTransferDetailsSheet(context, id);
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final now = ref.watch(clockProvider)();
    final groups = ref.watch(
      transfersProvider.select((all) => TransferGroups.of(all, now)),
    );
    final pending = ref.watch(pendingSendsProvider).value ?? const [];
    final repo = ref.read(transfersRepositoryProvider);
    final desktop = isDesktopWidth(context);

    final String? control = groups.active.isNotEmpty
        ? l10n.pauseAll
        : groups.anyUserPaused
        ? l10n.resumeAll
        : null;

    final empty =
        groups.active.isEmpty &&
        groups.waiting.isEmpty &&
        groups.done.isEmpty &&
        pending.isEmpty;

    final list = empty
        ? Center(
            child: Text(
              l10n.nothingMoving,
              style: SynkText.body.copyWith(color: SynkColors.textMuted),
            ),
          )
        : ListView(
            padding: const EdgeInsets.fromLTRB(
              SynkSpace.gutter,
              0,
              SynkSpace.gutter,
              SynkSpace.gutter,
            ),
            children: [
              if (groups.active.isNotEmpty) ...[
                _ActiveLabel(ids: groups.active),
                for (final id in groups.active)
                  _TransferRow(key: ValueKey(id), id: id, onTap: _open),
              ],
              if (groups.waiting.isNotEmpty || pending.isNotEmpty) ...[
                SectionLabel(l10n.sectionWaiting, first: groups.active.isEmpty),
                for (final id in groups.waiting)
                  _TransferRow(key: ValueKey(id), id: id, onTap: _open),
                for (final p in pending) _PendingRow(send: p),
              ],
              if (groups.done.isNotEmpty) ...[
                SectionLabel(
                  l10n.sectionDoneToday,
                  first:
                      groups.active.isEmpty &&
                      groups.waiting.isEmpty &&
                      pending.isEmpty,
                ),
                for (final id in groups.done)
                  _TransferRow(key: ValueKey(id), id: id, onTap: _open),
              ],
            ],
          );

    final detailsId = _detailsId;
    return ColoredBox(
      color: SynkColors.canvas,
      child: SafeArea(
        bottom: false,
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  SynkScreenTitle(
                    title: l10n.tabTransfers,
                    actions: [
                      if (control != null)
                        SynkRowAction(
                          label: control,
                          tone: SynkTone.motion,
                          onTap: () => runTransferCall(
                            context,
                            groups.active.isNotEmpty
                                ? repo.pauseAll
                                : repo.resumeAll,
                          ),
                        ),
                    ],
                  ),
                  Expanded(child: list),
                ],
              ),
            ),
            if (desktop && detailsId != null)
              TransferDetailsPanel(
                key: ValueKey(detailsId),
                id: detailsId,
                onClose: () => setState(() => _detailsId = null),
              ),
          ],
        ),
      ),
    );
  }
}

/// Send ids by section. Changes only when a send changes section, so progress
/// does not rebuild the list.
@immutable
class TransferGroups {
  const TransferGroups({
    required this.active,
    required this.waiting,
    required this.done,
    required this.anyUserPaused,
  });

  factory TransferGroups.of(List<Transfer> all, DateTime now) {
    final active = <String>[];
    final waiting = <String>[];
    final done = <Transfer>[];
    var userPaused = false;
    final today = DateTime(now.year, now.month, now.day);
    for (final t in all) {
      final status = t.status;
      if (status.isFinished) {
        final at = t.finishedAt ?? t.updatedAt;
        if (!at.isBefore(today)) done.add(t);
      } else if (t.isMoving) {
        active.add(t.id);
      } else {
        waiting.add(t.id);
        if (status.phase == TransferPhase.paused &&
            status.pause == PauseKind.user) {
          userPaused = true;
        }
      }
    }
    // Newest first.
    done.sort(
      (a, b) =>
          (b.finishedAt ?? b.updatedAt).compareTo(a.finishedAt ?? a.updatedAt),
    );
    return TransferGroups(
      active: active,
      waiting: waiting,
      done: [for (final t in done) t.id],
      anyUserPaused: userPaused,
    );
  }

  final List<String> active;
  final List<String> waiting;
  final List<String> done;

  /// Something the person paused: "Resume all" brings it back.
  final bool anyUserPaused;

  @override
  bool operator ==(Object other) =>
      other is TransferGroups &&
      listEquals(other.active, active) &&
      listEquals(other.waiting, waiting) &&
      listEquals(other.done, done) &&
      other.anyUserPaused == anyUserPaused;

  @override
  int get hashCode => Object.hash(
    Object.hashAll(active),
    Object.hashAll(waiting),
    Object.hashAll(done),
    anyUserPaused,
  );
}

/// "ACTIVE · 94 MB/s": the sum of the active sends' speeds.
class _ActiveLabel extends ConsumerWidget {
  const _ActiveLabel({required this.ids});

  final List<String> ids;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    var speed = 0.0;
    for (final id in ids) {
      speed +=
          ref.watch(
            transferDetailsProvider(id)
                .select((d) => d.value?.speedBytesPerSecond),
          ) ??
          0;
    }
    return Padding(
      padding: const EdgeInsets.only(top: SynkSpace.s6),
      child: Semantics(
        header: true,
        child: Text.rich(
          TextSpan(
            children: [
              TextSpan(text: l10n.sectionActive.toUpperCase()),
              if (speed > 0) ...[
                TextSpan(text: l10n.statusSeparator),
                TextSpan(
                  text: l10n.speed(formatBytes(l10n, speed.round())),
                  style: SynkText.monoSmall.copyWith(
                    fontWeight: FontWeight.w500,
                  ),
                ),
              ],
            ],
          ),
          style: SynkText.sectionLabel,
        ),
      ),
    );
  }
}

/// One send: icon, name, one line ("To @x · 41% · 3 min left"), and a
/// progress bar while it moves.
class _TransferRow extends ConsumerWidget {
  const _TransferRow({super.key, required this.id, required this.onTap});

  final String id;
  final ValueChanged<String> onTap;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final t = ref.watch(transferProvider(id));
    if (t == null) return const SizedBox.shrink();
    final moving = t.isMoving;
    final timeLeft = moving
        ? ref.watch(
            transferDetailsProvider(id).select((d) => d.value?.timeLeft),
          )
        : null;
    final status = t.status;
    final phase = status.phase;
    final percent = t.totalBytes <= 0
        ? 0
        : (t.doneBytes * 100 / t.totalBytes).floor().clamp(0, 100);
    final word = transferStateWord(l10n, t);

    final List<String> parts;
    final SynkTone tone;
    final Widget leading;
    final first = t.files.isEmpty ? '' : t.files.first.name;
    final value = t.totalBytes <= 0 ? 0.0 : t.doneBytes / t.totalBytes;
    if (moving) {
      parts = [
        l10n.percent(percent),
        if (timeLeft != null) l10n.timeLeft(formatDuration(l10n, timeLeft)),
      ];
      tone = SynkTone.muted;
      leading = SynkFileTile(name: first, progress: value);
    } else if (!status.isFinished) {
      final paused = phase == TransferPhase.paused && !t.waitsForWifi;
      parts = [word.text, if (paused) l10n.percent(percent)];
      tone = SynkTone.waiting;
      leading = paused
          ? SynkFileTile(
              name: first,
              progress: value,
              paused: true,
              centre: const SynkIcon(SynkGlyph.pause, color: SynkColors.amber),
            )
          : SynkFileTile(
              name: first,
              glyph: SynkGlyph.clock,
              glyphColor: SynkColors.amber,
            );
    } else if (phase == TransferPhase.delivered ||
        phase == TransferPhase.saved) {
      parts = [formatBytes(l10n, t.totalBytes)];
      tone = SynkTone.muted;
      leading = SynkFileTile(
        name: first,
        glyph: SynkGlyph.check,
        glyphColor: SynkColors.emerald,
      );
    } else {
      parts = [word.text];
      tone = word.tone;
      leading = SynkFileTile(name: first);
    }

    return GestureDetector(
      onLongPress: () => showTransferMenu(context, ref, t),
      onSecondaryTap: () => showTransferMenu(context, ref, t),
      child: SynkListRow(
        leading: leading,
        title: transferTitle(l10n, t),
        subtitle: [peerLabel(l10n, t), ...parts].join(l10n.statusSeparator),
        subtitleTone: tone,
        onTap: () => onTap(id),
      ),
    );
  }
}

/// A send waiting in the app for Wi-Fi ("Wait for Wi-Fi"); the engine has not
/// seen it yet.
class _PendingRow extends StatelessWidget {
  const _PendingRow({required this.send});

  final PendingSend send;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final title = send.names.length == 1
        ? send.names.first
        : l10n.fileCount(send.paths.length);
    return SynkListRow(
      leading: const SynkFileTile(
        name: '',
        glyph: SynkGlyph.clock,
        glyphColor: SynkColors.amber,
      ),
      title: title,
      subtitle: [
        l10n.toUser(send.peer),
        l10n.fileWaitingForWifi,
      ].join(l10n.statusSeparator),
      subtitleTone: SynkTone.waiting,
    );
  }
}
