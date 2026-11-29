import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:intl/intl.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../engine/ui_mapping.dart';
import '../l10n/app_localizations.dart';
import '../state/clock.dart';
import '../state/guest_receive.dart';
import '../theme/glyphs.dart';
import '../theme/platform_style.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'album_sheets.dart';
import 'navigation.dart';

/// Chats (mockup screen 2) on a phone: header with search and Add a person,
/// "My devices" then "People", or the empty state.
class ChatsScreen extends ConsumerStatefulWidget {
  const ChatsScreen({super.key});

  @override
  ConsumerState<ChatsScreen> createState() => _ChatsScreenState();
}

class _ChatsScreenState extends ConsumerState<ChatsScreen> {
  final _search = TextEditingController();
  bool _searching = false;

  @override
  void dispose() {
    _search.dispose();
    super.dispose();
  }

  void _toggleSearch() => setState(() {
    _searching = !_searching;
    if (!_searching) _search.clear();
  });

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final empty =
        ref.watch(contactsProvider.select((c) => c.contacts.isEmpty)) &&
        ref.watch(guestTransfersProvider).isEmpty;
    return ColoredBox(
      color: SynkColors.canvas,
      child: SafeArea(
        bottom: false,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SynkScreenTitle(
              title: l10n.tabChats,
              actions: [
                if (!empty && !context.isIOS)
                  IconCircleButton(
                    glyph: SynkGlyph.search,
                    semanticLabel: l10n.search,
                    onPressed: _toggleSearch,
                  ),
                IconCircleButton(
                  glyph: SynkGlyph.plus,
                  semanticLabel: l10n.addPerson,
                  onPressed: () => openAddPerson(context, ref),
                  filled: true,
                ),
              ],
            ),
            if (context.isIOS && !empty)
              Padding(
                padding: const EdgeInsets.fromLTRB(
                  SynkSpace.gutter,
                  SynkSpace.s4,
                  SynkSpace.gutter,
                  SynkSpace.s4,
                ),
                child: SynkSearchField(
                  controller: _search,
                  hintText: l10n.search,
                  semanticLabel: l10n.search,
                  onChanged: (_) => setState(() {}),
                ),
              ),
            if (_searching && !empty && !context.isIOS)
              Padding(
                padding: const EdgeInsets.fromLTRB(
                  SynkSpace.gutter,
                  SynkSpace.s4,
                  SynkSpace.gutter,
                  SynkSpace.s4,
                ),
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
                  ? const ChatsEmpty()
                  : ChatList(
                      query: _search.text,
                      padding: const EdgeInsets.fromLTRB(
                        SynkSpace.gutter,
                        SynkSpace.s4,
                        SynkSpace.gutter,
                        SynkSpace.gutter,
                      ),
                    ),
            ),
          ],
        ),
      ),
    );
  }
}

/// "No one here yet" with Add a person.
class ChatsEmpty extends ConsumerWidget {
  const ChatsEmpty({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(SynkSpace.gutter),
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: SynkSizes.formColumn),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                l10n.chatsEmptyTitle,
                textAlign: TextAlign.center,
                style: SynkText.titleSmall,
              ),
              const SizedBox(height: SynkSpace.s6),
              Text(
                l10n.chatsEmptyBody,
                textAlign: TextAlign.center,
                style: SynkText.caption,
              ),
              const SizedBox(height: SynkSpace.s24),
              PrimaryButton(
                label: l10n.addPerson,
                onPressed: () => openAddPerson(context, ref),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// The two sections of chat rows. [compact] is the desktop sidebar form
/// (small avatars, inset rows, [selected] highlighted).
class ChatList extends ConsumerWidget {
  const ChatList({
    super.key,
    this.query = '',
    this.compact = false,
    this.selected,
    this.padding = EdgeInsets.zero,
    this.onSelect,
    this.shrinkWrap = false,
    this.selectedAlbum,
  });

  /// Id of the open album (desktop).
  final String? selectedAlbum;

  /// Picker mode ("Send with Synk"): a tap calls this instead of opening the
  /// chat, and only contacts that can be sent to are listed.
  final void Function(String username)? onSelect;

  /// Size to the rows (inside a sheet).
  final bool shrinkWrap;

  /// Filters by username.
  final String query;
  final bool compact;

  /// Username of the open conversation (desktop).
  final String? selected;
  final EdgeInsetsGeometry padding;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final contacts = ref.watch(contactsProvider);
    final transfers = ref.watch(transfersProvider);
    final guestSends = ref.watch(guestTransfersProvider);

    // The newest send per contact (transfers are oldest first).
    final last = <String, Transfer>{};
    for (final t in transfers) {
      final peer = t.peer;
      if (peer != null && !t.albumOnly) last[peer] = t;
    }

    var q = query.trim().toLowerCase();
    if (q.startsWith('@')) q = q.substring(1);
    final picking = onSelect != null;
    bool matches(Contact c) =>
        (q.isEmpty || c.username.contains(q)) && (!picking || c.canSend);

    DateTime activity(Contact c) => last[c.username]?.updatedAt ?? c.since;
    final devices = [
      for (final c in contacts.myDevices)
        if (matches(c)) c,
    ]..sort((a, b) => a.username.compareTo(b.username));
    final people = [
      for (final c in contacts.people)
        if (matches(c)) c,
    ]..sort((a, b) => activity(b).compareTo(activity(a)));

    Widget row(Contact c, {required bool end}) => ChatRow(
      contact: c,
      divider: !compact && !end,
      last: last[c.username],
      compact: compact,
      selected: c.username == selected,
      onTap: switch (onSelect) {
        final select? => () => select(c.username),
        null => null,
      },
    );

    // The Guest row (SPEC §4): not in the contact picker, and only for what
    // arrived in this run.
    final showGuest =
        !picking &&
        guestSends.isNotEmpty &&
        (q.isEmpty || l10n.guestRow.toLowerCase().contains(q));
    final guestRow = showGuest
        ? GuestRow(
            last: guestSends.last,
            compact: compact,
            selected: selected == guestKey,
            divider: false,
          )
        : null;

    // Albums (not in the contact picker): up to two pinned ones sit on top
    // with My devices, the rest in their own section above People.
    final albums = picking
        ? const <Album>[]
        : [
            for (final a in ref.watch(albumsProvider))
              if (q.isEmpty || a.name.toLowerCase().contains(q)) a,
          ];
    final pinned = [
      for (final a in albums)
        if (a.pinned) a,
    ];
    final others = [
      for (final a in albums)
        if (!a.pinned) a,
    ];
    final showNewAlbum = !picking && q.isEmpty && contacts.people.isNotEmpty;
    Widget albumRow(Album a, {required bool end}) => AlbumRow(
      album: a,
      files: ref.watch(albumFilesProvider(a.id)).length,
      divider: !compact && !end,
      compact: compact,
      selected: a.id == selectedAlbum,
    );
    var firstShown = false;
    bool first() {
      final v = !firstShown;
      firstShown = true;
      return v;
    }

    return ListView(
      padding: padding,
      shrinkWrap: shrinkWrap,
      children: [
        if (devices.isNotEmpty || pinned.isNotEmpty) ...[
          SectionLabel(l10n.myDevices, first: first(), inset: compact),
          for (var i = 0; i < devices.length; i++)
            row(devices[i], end: i == devices.length - 1 && pinned.isEmpty),
          for (var i = 0; i < pinned.length; i++)
            albumRow(pinned[i], end: i == pinned.length - 1),
        ],
        if (others.isNotEmpty || showNewAlbum) ...[
          SectionLabel(l10n.albums, first: first(), inset: compact),
          for (var i = 0; i < others.length; i++)
            albumRow(others[i], end: i == others.length - 1 && !showNewAlbum),
          if (showNewAlbum) NewAlbumRow(compact: compact),
        ],
        if (people.isNotEmpty || guestRow != null) ...[
          SectionLabel(l10n.people, first: first(), inset: compact),
          for (var i = 0; i < people.length; i++)
            row(people[i], end: i == people.length - 1 && guestRow == null),
          ?guestRow,
        ],
      ],
    );
  }
}

/// One album: name, "N people · M files", a "Pinned" mark when pinned. Opens
/// the album; long press or secondary click opens its menu.
class AlbumRow extends ConsumerWidget {
  const AlbumRow({
    super.key,
    required this.album,
    required this.files,
    this.compact = false,
    this.selected = false,
    this.divider = false,
  });

  final Album album;
  final int files;
  final bool compact;
  final bool selected;
  final bool divider;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final text = l10n.albumSubtitle(
      l10n.albumPeople(album.members.length),
      l10n.fileCount(files),
    );
    void open() => openAlbum(context, ref, album.id);
    void menu() => showAlbumMenu(context, ref, album);
    final size = compact ? SynkAvatarSize.compact : SynkAvatarSize.row;
    final avatar = SynkAvatar.device(glyph: SynkGlyph.file, size: size);
    return GestureDetector(
      onLongPress: menu,
      onSecondaryTap: menu,
      child: compact
          ? SynkListRow(
              inset: true,
              selected: selected,
              leading: avatar,
              title: album.name,
              subtitle: text,
              trailing: album.pinned ? SynkRowTime(l10n.pinnedAlbum) : null,
              onTap: open,
            )
          : _PhoneChatRow(
              avatar: avatar,
              title: album.name,
              line: (
                text: text,
                tone: SynkTone.muted,
                presence: null,
                stateFrom: null,
                stateTo: null,
              ),
              time: album.pinned ? l10n.pinnedAlbum : null,
              divider: divider,
              onTap: open,
            ),
    );
  }
}

/// "New album" at the end of the Albums section: a plain row, not a button.
class NewAlbumRow extends ConsumerWidget {
  const NewAlbumRow({super.key, this.compact = false});

  final bool compact;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    return SynkTappable(
      onTap: () => showNewAlbumSheet(context, ref),
      alignment: AlignmentDirectional.centerStart,
      child: Padding(
        padding: EdgeInsetsDirectional.only(start: compact ? SynkSpace.s8 : 0),
        child: SizedBox(
          height: SynkSizes.tapTarget,
          child: Row(
            children: [
              const SynkIcon(SynkGlyph.plus, color: SynkColors.textMuted),
              const SizedBox(width: SynkSpace.s12),
              Text(
                l10n.newAlbum,
                style: SynkText.body.copyWith(color: SynkColors.textMuted),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// One contact: avatar, @username, last file and its state (or presence),
/// time. Long press or secondary click: Mark as my device / Unmark, Remove.
class ChatRow extends ConsumerWidget {
  const ChatRow({
    super.key,
    required this.contact,
    this.last,
    this.compact = false,
    this.selected = false,
    this.divider = false,
    this.onTap,
  });

  final Contact contact;

  /// A hairline under the row (phone rows; not the last of a section).
  final bool divider;

  /// Instead of opening the chat (contact picker).
  final VoidCallback? onTap;

  /// The newest send with this contact.
  final Transfer? last;
  final bool compact;
  final bool selected;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final now = ref.watch(clockProvider)();
    final line = chatLine(l10n, contact, last);
    final size = compact ? SynkAvatarSize.compact : SynkAvatarSize.regular;
    final sent = last;
    final open = onTap ?? () => openChat(context, ref, contact.username);
    return GestureDetector(
      onLongPress: onTap == null
          ? () => showChatMenu(context, ref, contact)
          : null,
      onSecondaryTap: onTap == null
          ? () => showChatMenu(context, ref, contact)
          : null,
      child: compact
          ? SynkListRow(
              inset: true,
              selected: selected,
              leading: contact.isMine
                  ? SynkAvatar.device(glyph: SynkGlyph.phone, size: size)
                  : SynkAvatar(name: contact.username, size: size),
              title: '@${contact.username}',
              titleMono: true,
              subtitle: line.text,
              subtitleTone: line.tone,
              subtitlePresence: line.presence,
              onTap: open,
            )
          : _PhoneChatRow(
              avatar: contact.isMine
                  ? const SynkAvatar.device(
                      glyph: SynkGlyph.phone,
                      size: SynkAvatarSize.row,
                    )
                  : SynkAvatar(
                      name: contact.username,
                      size: SynkAvatarSize.row,
                    ),
              title: '@${contact.username}',
              line: line,
              time: sent == null ? null : rowTime(l10n, sent.updatedAt, now),
              divider: divider,
              onTap: open,
            ),
    );
  }
}

/// The Guest row under People: a sender without Synk, "Not verified" (SPEC §4
/// "Guest receive"). Opens the Guest conversation.
class GuestRow extends ConsumerWidget {
  const GuestRow({
    super.key,
    required this.last,
    this.compact = false,
    this.selected = false,
    this.divider = false,
  });

  final Transfer? last;
  final bool compact;
  final bool selected;
  final bool divider;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final now = ref.watch(clockProvider)();
    final line = guestChatLine(l10n, last);
    final sent = last;
    void open() => openChat(context, ref, guestKey);
    if (compact) {
      return SynkListRow(
        inset: true,
        selected: selected,
        leading: const SynkAvatar.device(
          glyph: SynkGlyph.user,
          size: SynkAvatarSize.compact,
        ),
        title: l10n.guestRow,
        titleMono: true,
        subtitle: line.text,
        subtitleTone: line.tone,
        onTap: open,
      );
    }
    return _PhoneChatRow(
      avatar: const SynkAvatar.device(
        glyph: SynkGlyph.user,
        size: SynkAvatarSize.row,
      ),
      title: l10n.guestRow,
      line: line,
      time: sent == null ? null : rowTime(l10n, sent.updatedAt, now),
      divider: divider,
      onTap: open,
    );
  }
}

/// A phone chat row (56 px): 48 px avatar, name, one muted line with a small
/// coloured state word, time on the right, and a hairline that starts past
/// the avatar.
class _PhoneChatRow extends StatelessWidget {
  const _PhoneChatRow({
    required this.avatar,
    required this.title,
    required this.line,
    required this.time,
    required this.divider,
    required this.onTap,
  });

  final Widget avatar;
  final String title;
  final ChatLine line;
  final String? time;
  final bool divider;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final from = line.stateFrom;
    final to = line.stateTo;
    final text = line.text;
    final sub = from == null || to == null
        ? TextSpan(text: text)
        : TextSpan(
            children: [
              TextSpan(text: text.substring(0, from)),
              TextSpan(
                text: text.substring(from, to),
                style: TextStyle(color: line.tone.color),
              ),
              TextSpan(text: text.substring(to)),
            ],
          );
    final presence = line.presence;
    return SynkTappable(
      onTap: onTap,
      alignment: AlignmentDirectional.centerStart,
      child: Container(
        constraints: const BoxConstraints(minHeight: SynkSizes.chatRow),
        decoration: divider
            ? const BoxDecoration(
                border: BorderDirectional(
                  bottom: BorderSide(
                    color: SynkColors.line,
                    width: SynkSizes.hairline,
                  ),
                ),
              )
            : null,
        child: Row(
          children: [
            avatar,
            const SizedBox(width: SynkSpace.s12),
            Expanded(
              child: Padding(
                padding: const EdgeInsets.symmetric(vertical: SynkSpace.s4),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Row(
                      children: [
                        Expanded(
                          child: Text(
                            title,
                            style: SynkText.chatName,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                        if (time != null) ...[
                          const SizedBox(width: SynkSpace.s8),
                          SynkRowTime(time!),
                        ],
                      ],
                    ),
                    Row(
                      children: [
                        if (presence != null) ...[
                          StatusDot(presence),
                          const SizedBox(width: SynkSpace.s6),
                        ],
                        Expanded(
                          child: Text.rich(
                            sub,
                            style: SynkText.caption,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                      ],
                    ),
                  ],
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// A chat row's subtitle.
///
/// [stateFrom]..[stateTo] is the part of [text] (the state word) that takes
/// the [tone] colour; the rest of the line stays muted. Null: no part.
typedef ChatLine = ({
  String text,
  SynkTone tone,
  Presence? presence,
  int? stateFrom,
  int? stateTo,
});

/// Key change first; else the newest send ("name · state"); else presence.
ChatLine chatLine(AppLocalizations l10n, Contact contact, Transfer? last) {
  if (contact.status == ContactStatus.keyChanged) {
    return (
      text: l10n.keyChanged(contact.username),
      tone: SynkTone.failed,
      presence: null,
      stateFrom: null,
      stateTo: null,
    );
  }
  final presence = contact.online ? Presence.online : Presence.offline;
  if (last == null || last.files.isEmpty) {
    return (
      text: contact.online ? l10n.statusOnline : l10n.statusOffline,
      tone: SynkTone.muted,
      presence: presence,
      stateFrom: null,
      stateTo: null,
    );
  }
  return _sendLine(
    l10n,
    last,
    presence: contact.isMine && contact.online ? Presence.online : null,
    prefix: '',
  );
}

/// Guest row: "Not verified · name · state" (or just "Not verified" before
/// anything arrived). Guests are never matched to a contact (SPEC §4).
ChatLine guestChatLine(AppLocalizations l10n, Transfer? last) {
  if (last == null || last.files.isEmpty) {
    return (
      text: l10n.guestNotVerified,
      tone: SynkTone.muted,
      presence: null,
      stateFrom: null,
      stateTo: null,
    );
  }
  return _sendLine(
    l10n,
    last,
    presence: null,
    prefix: l10n.guestNotVerified + l10n.statusSeparator,
  );
}

ChatLine _sendLine(
  AppLocalizations l10n,
  Transfer last, {
  required Presence? presence,
  required String prefix,
}) {
  final status = last.status;
  final what = last.files.length == 1
      ? last.files.first.name
      : l10n.fileCount(last.files.length);
  final word = switch (status.phase) {
    TransferPhase.sending => l10n.fileSending,
    TransferPhase.receiving => l10n.fileReceiving,
    TransferPhase.paused => l10n.filePaused,
    TransferPhase.held => l10n.fileHeld(status.heldHoursLeft ?? 0),
    TransferPhase.delivered => l10n.fileDelivered,
    TransferPhase.saved => l10n.fileSaved,
    TransferPhase.expired => l10n.fileExpired,
    TransferPhase.failed => l10n.fileFailed,
    TransferPhase.cancelled => l10n.fileCancelled,
  };
  final moving =
      status.phase == TransferPhase.sending ||
      status.phase == TransferPhase.receiving ||
      status.phase == TransferPhase.paused;
  final parts = [
    what,
    word,
    if (moving && last.totalBytes > 0)
      l10n.percent((last.doneBytes * 100 / last.totalBytes).floor()),
  ];
  final from = prefix.length + what.length + l10n.statusSeparator.length;
  return (
    text: prefix + parts.join(l10n.statusSeparator),
    tone: fileStateOf(status.phase).tone,
    presence: presence,
    stateFrom: from,
    stateTo: from + word.length,
  );
}

/// "now", "14:02" (today), "Tue" (this week), "Nov 3" (older).
///
/// Uses intl's built-in default (en_US) date symbols; a second app language
/// needs `initializeDateFormatting` at start and the locale passed here.
String rowTime(AppLocalizations l10n, DateTime at, DateTime now) {
  final age = now.difference(at);
  if (age < const Duration(minutes: 1)) return l10n.timeNow;
  final today = DateTime(now.year, now.month, now.day);
  if (!at.isBefore(today)) return DateFormat.Hm().format(at);
  if (today.difference(at) < const Duration(days: 6)) {
    return DateFormat.E().format(at);
  }
  return DateFormat.MMMd().format(at);
}

/// Mark as my device / Unmark, Remove.
Future<void> showChatMenu(
  BuildContext context,
  WidgetRef ref,
  Contact contact,
) => showSynkSheet<void>(context, (sheet) {
  final l10n = AppLocalizations.of(sheet);
  final contacts = ref.read(contactsRepositoryProvider);
  Future<void> run(Future<void> Function() action) async {
    Navigator.of(sheet).pop();
    try {
      await action();
    } on EngineError catch (e) {
      if (context.mounted) showSynkToast(context, errorSentence(e.message));
    }
  }

  return SynkSheet(
    children: [
      Text('@${contact.username}', style: SynkText.monoLarge),
      Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (contact.canSend)
            SynkListRow(
              title: contact.isMine ? l10n.unmarkMyDevice : l10n.markMyDevice,
              onTap: () => run(
                () => contacts.setMyDevice(
                  contact.username,
                  mine: !contact.isMine,
                ),
              ),
            ),
          SynkListRow(
            title: l10n.remove,
            titleTone: SynkTone.failed,
            onTap: () => run(() => contacts.remove(contact.username)),
          ),
        ],
      ),
    ],
  );
});
