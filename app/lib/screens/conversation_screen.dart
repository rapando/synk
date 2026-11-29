import 'dart:async';

import 'package:desktop_drop/desktop_drop.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:intl/intl.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../engine/ui_mapping.dart';
import '../l10n/app_localizations.dart';
import '../platform/file_picker.dart';
import '../state/clock.dart';
import '../state/drafts.dart';
import '../state/guest_receive.dart';
import '../state/pending_sends.dart';
import '../state/platform_info.dart';
import '../theme/glyphs.dart';
import '../theme/platform_style.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'album_sheets.dart';
import 'navigation.dart';
import 'transfer_actions.dart';
import 'transfer_details.dart';

/// The conversation with one contact (screen 3): header with the username and
/// one word (Direct, Relayed, Offline), the connection and key-change
/// banners, this contact's files oldest to newest with day separators, and
/// the composer with its tray of picked files and the note.
///
/// Desktop: Transfer details open as a right-hand panel, files can be dropped
/// anywhere on the pane (they go to the tray), and ⌘O opens the picker.
class ConversationScreen extends ConsumerStatefulWidget {
  const ConversationScreen({super.key, required this.username, this.onBack});

  /// Without `@`.
  final String username;

  /// Back arrow (phone); null in the desktop pane.
  final VoidCallback? onBack;

  @override
  ConsumerState<ConversationScreen> createState() => _ConversationState();
}

enum _MobileDataChoice { sendNow, wait }

class _ConversationState extends ConsumerState<ConversationScreen> {
  final _scroll = ScrollController();
  final _columnKey = GlobalKey(debugLabel: 'conversation');
  late final TextEditingController _note;
  String? _detailsId;
  int? _detailsFile;
  bool _dragging = false;
  bool _sending = false;

  String get _username => widget.username;

  /// The Guest conversation (receive only; SPEC §4 "Guest receive").
  bool get _guest => widget.username == guestKey;

  @override
  void initState() {
    super.initState();
    _note = TextEditingController(text: ref.read(draftProvider(_username)).note)
      ..addListener(_noteChanged);
  }

  @override
  void dispose() {
    _note.dispose();
    _scroll.dispose();
    super.dispose();
  }

  void _noteChanged() {
    final notifier = ref.read(draftProvider(_username).notifier);
    if (ref.read(draftProvider(_username)).note != _note.text) {
      notifier.setNote(_note.text);
    }
  }

  Future<void> _pick() => attachInto(context, ref, _username);

  void _openDetails(String id, int index) {
    if (isDesktopWidth(context)) {
      setState(() {
        _detailsId = id;
        _detailsFile = index;
      });
    } else {
      showTransferDetailsSheet(context, id, fileIndex: index);
    }
  }

  Future<void> _send() async {
    final draft = ref.read(draftProvider(_username));
    if (draft.files.isEmpty || _sending || draft.hasInvalidName) return;
    final l10n = AppLocalizations.of(context);
    final trimmed = draft.note.trim();
    final note = trimmed.isEmpty ? null : trimmed;
    final paths = [for (final f in draft.files) f.path];
    final sendAs = [for (final f in draft.files) f.sendNameOrNull];
    final notifier = ref.read(draftProvider(_username).notifier);

    if (ref.read(meteredProvider) && draft.totalBytes > mobileDataPromptBytes) {
      final choice = await _askMobileData(draft.totalBytes);
      if (choice == null || !mounted) return;
      if (choice == _MobileDataChoice.wait) {
        await ref
            .read(pendingSendsProvider.notifier)
            .add(
              PendingSend(
                peer: _username,
                paths: paths,
                names: [for (final f in draft.files) f.sendName],
                sendAs: sendAs,
                totalBytes: draft.totalBytes,
                note: note,
                albumId: draft.albumId,
                queuedAt: ref.read(clockProvider)(),
              ),
            );
        notifier.clear();
        if (mounted) showSynkToast(context, l10n.sendsOnWifi);
        return;
      }
    }

    setState(() => _sending = true);
    try {
      await ref
          .read(transfersRepositoryProvider)
          .send(
            _username,
            paths,
            names: sendAs,
            note: note,
            albumId: draft.albumId,
          );
      notifier.clear();
    } on EngineError catch (e) {
      if (mounted) showSynkToast(context, errorSentence(e.message));
    } finally {
      if (mounted) setState(() => _sending = false);
    }
  }

  Future<_MobileDataChoice?> _askMobileData(int bytes) {
    final l10n = AppLocalizations.of(context);
    return showSynkDialog<_MobileDataChoice>(
      context,
      title: l10n.mobileDataTitle(formatBytes(l10n, bytes)),
      body: l10n.mobileDataWarning,
      actions: [
        SynkDialogAction(
          label: l10n.waitForWifi,
          value: _MobileDataChoice.wait,
        ),
        SynkDialogAction(
          label: l10n.sendNow,
          value: _MobileDataChoice.sendNow,
          emphasised: true,
        ),
      ],
    );
  }

  Future<void> _dropped(DropDoneDetails details) async {
    setState(() => _dragging = false);
    final files = await droppedFiles(details.files);
    if (files.isEmpty) return;
    ref.read(draftProvider(_username).notifier).addFiles(files);
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final desktop = isDesktopWidth(context);
    final contact = ref.watch(
      contactsProvider.select((c) => c.byUsername(_username)),
    );
    final linkOffline = ref.watch(
      linkInfoProvider.select((l) => l.connection == LinkConnection.offline),
    );
    final route = ref.watch(
      (_guest ? guestConversationProvider : conversationProvider(_username))
          .select(_liveRoute),
    );
    final keyChanged = contact?.status == ContactStatus.keyChanged;
    final canSend = contact?.canSend ?? false;
    final draft = ref.watch(draftProvider(_username));
    final dropEnabled = desktop && canSend && ref.watch(dropEnabledProvider);
    final macOS = ref.watch(isMacOSProvider);

    ref.listen(draftProvider(_username).select((d) => d.note), (_, note) {
      if (_note.text != note) _note.text = note;
    });

    final online = !linkOffline && (contact?.online ?? false);
    final (String word, Presence presence, Color? dotColor) = _guest
        ? (l10n.routeDirect, Presence.online, null)
        : !online
        ? (l10n.statusOffline, Presence.offline, null)
        : route == TransferRoute.relayed
        ? (l10n.routeRelayed, Presence.online, SynkColors.cyan)
        : (l10n.routeDirect, Presence.online, null);

    final routeLine = Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        StatusDot(presence, color: dotColor),
        const SizedBox(width: SynkSpace.s5),
        Text(
          _guest
              ? [l10n.guestNotVerified, word].join(l10n.statusSeparator)
              : word,
          style: SynkText.status,
        ),
      ],
    );
    final title = _guest ? l10n.guestRow : '@$_username';
    const guestAvatar = SynkAvatar.device(
      glyph: SynkGlyph.user,
      size: SynkAvatarSize.header,
    );
    final titleStyle = SynkText.monoLarge.copyWith(fontWeight: FontWeight.w500);
    final header = DecoratedBox(
      decoration: const BoxDecoration(
        color: SynkColors.surface1,
        border: Border(
          bottom: BorderSide(color: SynkColors.line, width: SynkSizes.hairline),
        ),
      ),
      child: context.isIOS
          ? SynkCenteredTopBar(
              title: title,
              titleStyle: titleStyle,
              onBack: widget.onBack,
              avatar: _guest
                  ? guestAvatar
                  : contact?.isMine ?? false
                  ? const SynkAvatar.device(
                      glyph: SynkGlyph.phone,
                      size: SynkAvatarSize.header,
                    )
                  : SynkAvatar(name: _username, size: SynkAvatarSize.header),
              subtitle: routeLine,
            )
          : SynkTopBar(
              title: title,
              titleStyle: titleStyle,
              onBack: widget.onBack,
              subtitle: routeLine,
            ),
    );

    final banners = [
      if (linkOffline) const ConnectionBanner(),
      if (keyChanged)
        NoticeBanner(text: l10n.keyChanged(_username), tone: SynkTone.failed),
    ];

    final shared = _guest ? const <Album>[] : sharedAlbums(ref, _username);
    final chosenAlbum = shared.where((a) => a.id == draft.albumId).firstOrNull;
    final draftNotifier = ref.read(draftProvider(_username).notifier);
    final composer = Composer(
      recipient: _username,
      enabled: canSend,
      onAttach: _pick,
      onTapField: _pick,
      onSend: draft.files.isNotEmpty && !_sending && !draft.hasInvalidName
          ? _send
          : null,
      tray: draft.files.isEmpty
          ? null
          : ComposerTray(
              files: [
                for (final f in draft.files)
                  TrayFile(
                    id: f.path,
                    name: f.sendName,
                    size: f.size,
                    stem: f.stem,
                    extension: f.extension,
                    problem: f.problem,
                  ),
              ],
              onRemove: ref.read(draftProvider(_username).notifier).removeAt,
              onRename: ref.read(draftProvider(_username).notifier).rename,
              note: _note,
              albumName: chosenAlbum?.name,
              onPickAlbum: shared.isEmpty
                  ? null
                  : () async {
                      final id = await showAlbumPicker(context, shared);
                      if (id != null) draftNotifier.setAlbum(id);
                    },
              onClearAlbum: () => draftNotifier.setAlbum(null),
            ),
    );

    final column = Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        header,
        for (final b in banners)
          Padding(
            padding: const EdgeInsets.fromLTRB(
              SynkSpace.gutter,
              SynkSpace.s10,
              SynkSpace.gutter,
              0,
            ),
            child: b,
          ),
        Expanded(
          child: _Messages(
            username: _username,
            controller: _scroll,
            desktop: desktop,
            onOpenDetails: _openDetails,
          ),
        ),
        if (!_guest) SafeArea(top: false, child: composer),
      ],
    );

    final detailsId = _detailsId;
    final conversation = KeyedSubtree(key: _columnKey, child: column);
    Widget body = conversation;
    if (desktop && detailsId != null) {
      void close() => setState(() => _detailsId = null);
      final panel = TransferDetailsPanel(
        key: ValueKey(detailsId),
        id: detailsId,
        fileIndex: _detailsFile,
        onClose: close,
      );
      body = LayoutBuilder(
        builder: (context, constraints) {
          // A third column only while the conversation keeps its minimum
          // width; otherwise details cover the conversation as a sheet.
          final besides =
              constraints.maxWidth - SynkSizes.detailsPanel >=
              SynkSizes.conversationMin;
          if (besides) {
            return Row(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Expanded(child: conversation),
                panel,
              ],
            );
          }
          return Stack(
            children: [
              Positioned.fill(child: conversation),
              Positioned.fill(
                child: ModalBarrier(
                  color: SynkColors.scrim,
                  onDismiss: close,
                  semanticsLabel: l10n.close,
                ),
              ),
              PositionedDirectional(top: 0, bottom: 0, end: 0, child: panel),
            ],
          );
        },
      );
    }

    if (dropEnabled) {
      body = DropTarget(
        onDragEntered: (_) => setState(() => _dragging = true),
        onDragExited: (_) => setState(() => _dragging = false),
        onDragDone: _dropped,
        child: Stack(
          children: [
            Positioned.fill(child: body),
            if (_dragging)
              Positioned.fill(
                child: IgnorePointer(
                  child: DropOverlay(label: l10n.dropToSend(_username)),
                ),
              ),
          ],
        ),
      );
    }

    if (desktop && canSend) {
      body = CallbackShortcuts(
        bindings: {
          SingleActivator(
            LogicalKeyboardKey.keyO,
            meta: macOS,
            control: !macOS,
          ): () =>
              unawaited(_pick()),
        },
        child: Focus(autofocus: true, child: body),
      );
    }

    return Scaffold(
      backgroundColor: SynkColors.canvas,
      body: SafeArea(bottom: false, child: body),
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

/// One line in the conversation: a day separator or one file of a send.
@immutable
sealed class _Entry {
  const _Entry();
}

final class _DayEntry extends _Entry {
  const _DayEntry(this.day);
  final DateTime day;

  @override
  bool operator ==(Object other) => other is _DayEntry && other.day == day;

  @override
  int get hashCode => day.hashCode;
}

final class _FileEntry extends _Entry {
  const _FileEntry(this.id, this.index);
  final String id;
  final int index;

  @override
  bool operator ==(Object other) =>
      other is _FileEntry && other.id == id && other.index == index;

  @override
  int get hashCode => Object.hash(id, index);
}

/// The conversation's lines, oldest first. Changes only when a send is added
/// or removed, so progress does not rebuild the list (each bubble watches its
/// own send).
@immutable
class _Lines {
  const _Lines(this.entries);

  factory _Lines.of(List<Transfer> sends) {
    final entries = <_Entry>[];
    DateTime? last;
    for (final t in sends) {
      final at = t.createdAt;
      final day = DateTime(at.year, at.month, at.day);
      if (day != last) {
        entries.add(_DayEntry(day));
        last = day;
      }
      for (var i = 0; i < t.files.length; i++) {
        entries.add(_FileEntry(t.id, i));
      }
    }
    return _Lines(entries);
  }

  final List<_Entry> entries;

  @override
  bool operator ==(Object other) =>
      other is _Lines && listEquals(other.entries, entries);

  @override
  int get hashCode => Object.hashAll(entries);
}

class _Messages extends ConsumerWidget {
  const _Messages({
    required this.username,
    required this.controller,
    required this.desktop,
    required this.onOpenDetails,
  });

  final String username;
  final ScrollController controller;
  final bool desktop;
  final void Function(String id, int index) onOpenDetails;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final lines = ref.watch(
      (username == guestKey
              ? guestConversationProvider
              : conversationProvider(username))
          .select(_Lines.of),
    );
    final entries = lines.entries;
    // Newest at the bottom: a reversed list stays at the newest line as
    // lines arrive, and keeps its place when the person has scrolled up. The
    // shrink-wrapped list sits at the top while it is shorter than the pane.
    return Align(
      alignment: Alignment.topCenter,
      child: ListView.builder(
        controller: controller,
        reverse: true,
        shrinkWrap: true,
        padding: const EdgeInsets.symmetric(
          vertical: SynkSpace.s14,
          horizontal: SynkSpace.gutter,
        ),
        itemCount: entries.length,
        itemBuilder: (context, i) {
          final entry = entries[entries.length - 1 - i];
          final next = i == 0 ? null : entries[entries.length - i];
          final gap = next == null ? 0.0 : SynkSpace.s10;
          final Widget child = switch (entry) {
            _DayEntry(:final day) => _DaySeparator(day: day),
            _FileEntry(:final id, :final index) => _BubbleTile(
              key: ValueKey('$id/$index'),
              id: id,
              index: index,
              desktop: desktop,
              onOpenDetails: onOpenDetails,
            ),
          };
          return Padding(
            padding: EdgeInsets.only(bottom: gap),
            child: child,
          );
        },
      ),
    );
  }
}

/// "Today", "Yesterday", "Tue 12 Nov".
class _DaySeparator extends ConsumerWidget {
  const _DaySeparator({required this.day});

  final DateTime day;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final now = ref.watch(clockProvider)();
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: SynkSpace.s4),
      child: Center(
        child: Container(
          padding: const EdgeInsets.symmetric(
            vertical: SynkSpace.s4,
            horizontal: SynkSpace.s12,
          ),
          decoration: BoxDecoration(
            color: SynkColors.surface1,
            borderRadius: BorderRadius.circular(SynkRadii.full),
          ),
          child: Text(dayLabel(l10n, day, now), style: SynkText.micro),
        ),
      ),
    );
  }
}

/// A conversation day separator: "Today", "Yesterday", "Tue 12 Nov" (with the
/// year when it is not this year).
String dayLabel(AppLocalizations l10n, DateTime day, DateTime now) {
  final today = DateTime(now.year, now.month, now.day);
  final d = DateTime(day.year, day.month, day.day);
  if (d == today) return l10n.dayToday;
  if (d == DateTime(today.year, today.month, today.day - 1)) {
    return l10n.dayYesterday;
  }
  final pattern = d.year == today.year ? 'EEE d MMM' : 'EEE d MMM y';
  return DateFormat(pattern).format(d);
}

/// One file of one send. Watches only its send.
class _BubbleTile extends ConsumerWidget {
  const _BubbleTile({
    super.key,
    required this.id,
    required this.index,
    required this.desktop,
    required this.onOpenDetails,
  });

  final String id;
  final int index;
  final bool desktop;
  final void Function(String id, int index) onOpenDetails;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = ref.watch(transferProvider(id));
    if (t == null || index >= t.files.length) return const SizedBox.shrink();
    final moving = t.isMoving;
    final timeLeft = moving
        ? ref.watch(
            transferDetailsProvider(id).select((d) => d.value?.timeLeft),
          )
        : null;
    final item = t.fileItem(index, timeLeft: timeLeft);
    final last = index == t.files.length - 1;
    final repo = ref.read(transfersRepositoryProvider);
    void run(Future<void> Function() call) => runTransferCall(context, call);
    final guest = t.isGuest;
    final paused =
        !guest && t.status.phase == TransferPhase.paused && !t.waitsForWifi;
    return FileBubble(
      item: item,
      widthFraction: desktop
          ? SynkSizes.bubbleFractionDesktop
          : SynkSizes.bubbleFraction,
      onTap: () => onOpenDetails(id, index),
      onMenu: () => showTransferMenu(context, ref, t, fileIndex: index),
      onPause: moving && !guest ? () => run(() => repo.pause(id)) : null,
      onResume: paused ? () => run(() => repo.resume(id)) : null,
      onSendAgain: last && t.offersSendAgain
          ? () => sendAgainOrPick(context, ref, t)
          : null,
      onRetry:
          last &&
              !guest &&
              !t.isOutgoing &&
              t.status.phase == TransferPhase.failed
          ? () => run(() => repo.retry(id))
          : null,
      onDownloadNow: last && t.waitsForWifi
          ? () => run(() => repo.accept(id))
          : null,
    );
  }
}
