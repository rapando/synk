import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';

/// The words for an album error; null when it is not one.
String? albumErrorText(AppLocalizations l10n, EngineError e) =>
    switch (e.code) {
      EngineErrorCode.albumPinLimit => l10n.pinLimit,
      EngineErrorCode.albumNotAllowed => l10n.albumNotAllowed,
      EngineErrorCode.invalidAlbumName => l10n.albumNameTaken,
      EngineErrorCode.unknownAlbum => l10n.albumUnknown,
      _ => null,
    };

Future<void> _run(BuildContext context, Future<void> Function() action) async {
  final l10n = AppLocalizations.of(context);
  try {
    await action();
  } on EngineError catch (e) {
    if (context.mounted) {
      showSynkToast(context, albumErrorText(l10n, e) ?? e.message);
    }
  }
}

/// A multi-select row: avatar, @name, and a check when chosen.
class _PersonRow extends StatelessWidget {
  const _PersonRow({
    required this.username,
    required this.chosen,
    required this.onTap,
  });

  final String username;
  final bool chosen;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) => SynkTappable(
    onTap: onTap,
    toggled: chosen,
    alignment: AlignmentDirectional.centerStart,
    child: SizedBox(
      height: SynkSizes.tapTarget,
      child: Row(
        children: [
          SynkAvatar(name: username, size: SynkAvatarSize.compact),
          const SizedBox(width: SynkSpace.s12),
          Expanded(child: Text('@$username', style: SynkText.mono)),
          if (chosen) const SynkIcon(SynkGlyph.check, color: SynkColors.cyan),
        ],
      ),
    ),
  );
}

/// New album: a name, the people who share it, and Create.
Future<void> showNewAlbumSheet(BuildContext context, WidgetRef ref) =>
    showSynkSheet<void>(
      context,
      (_) => UncontrolledProviderScope(
        container: ProviderScope.containerOf(context),
        child: const NewAlbumSheet(),
      ),
    );

class NewAlbumSheet extends ConsumerStatefulWidget {
  const NewAlbumSheet({super.key});

  @override
  ConsumerState<NewAlbumSheet> createState() => _NewAlbumSheetState();
}

class _NewAlbumSheetState extends ConsumerState<NewAlbumSheet> {
  final _name = TextEditingController();
  final _chosen = <String>{};

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  Future<void> _create() async {
    final repo = ref.read(albumsRepositoryProvider);
    final navigator = Navigator.of(context);
    final name = _name.text;
    final members = _chosen.toList();
    await _run(context, () => repo.create(name, members));
    if (navigator.mounted) navigator.pop();
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final people = [
      for (final c in ref.watch(contactsProvider).people)
        if (c.canSend) c,
    ];
    return Padding(
      padding: EdgeInsets.only(bottom: MediaQuery.viewInsetsOf(context).bottom),
      child: SynkSheet(
        children: [
          Text(l10n.newAlbum, style: SynkText.titleSmall),
          SynkTextField(
            controller: _name,
            hintText: l10n.albumName,
            semanticLabel: l10n.albumName,
            autofocus: true,
            onChanged: (_) => setState(() {}),
          ),
          if (people.isEmpty)
            Text(l10n.albumNoContacts, style: SynkText.caption)
          else
            ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: SynkSizes.trayList),
              child: ListView(
                shrinkWrap: true,
                padding: EdgeInsets.zero,
                children: [
                  for (final c in people)
                    _PersonRow(
                      username: c.username,
                      chosen: _chosen.contains(c.username),
                      onTap: () => setState(() {
                        if (!_chosen.remove(c.username)) {
                          _chosen.add(c.username);
                        }
                      }),
                    ),
                ],
              ),
            ),
          PrimaryButton(
            label: l10n.createAlbum,
            onPressed: _name.text.trim().isEmpty ? null : _create,
          ),
        ],
      ),
    );
  }
}

/// Rename: one field and Save.
Future<void> showRenameAlbumSheet(
  BuildContext context,
  WidgetRef ref,
  Album album,
) {
  final name = TextEditingController(text: album.name);
  final repo = ref.read(albumsRepositoryProvider);
  return showSynkSheet<void>(context, (sheet) {
    final l10n = AppLocalizations.of(sheet);
    Future<void> save() async {
      final navigator = Navigator.of(sheet);
      await _run(sheet, () => repo.rename(album.id, name.text));
      if (navigator.mounted) navigator.pop();
    }

    return Padding(
      padding: EdgeInsets.only(bottom: MediaQuery.viewInsetsOf(sheet).bottom),
      child: SynkSheet(
        children: [
          Text(l10n.renameAlbum, style: SynkText.titleSmall),
          SynkTextField(
            controller: name,
            hintText: l10n.albumName,
            semanticLabel: l10n.albumName,
            autofocus: true,
            onSubmitted: (_) => save(),
          ),
          PrimaryButton(label: l10n.albumSave, onPressed: save),
        ],
      ),
    );
  }).whenComplete(name.dispose);
}

/// People in an album: the owner picks who is in it; others only see it.
Future<void> showAlbumPeopleSheet(
  BuildContext context,
  WidgetRef ref,
  Album album,
) => showSynkSheet<void>(
  context,
  (_) => UncontrolledProviderScope(
    container: ProviderScope.containerOf(context),
    child: _AlbumPeopleSheet(albumId: album.id),
  ),
);

class _AlbumPeopleSheet extends ConsumerStatefulWidget {
  const _AlbumPeopleSheet({required this.albumId});

  final String albumId;

  @override
  ConsumerState<_AlbumPeopleSheet> createState() => _AlbumPeopleState();
}

class _AlbumPeopleState extends ConsumerState<_AlbumPeopleSheet> {
  Set<String>? _chosen;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final album = ref.watch(
      albumsProvider.select(
        (list) => list.where((a) => a.id == widget.albumId).firstOrNull,
      ),
    );
    if (album == null) return const SizedBox.shrink();
    final me = ref.watch(identityProvider).username;
    final isOwner = album.owner == me;
    final chosen = _chosen ??= {...album.members};
    final candidates = {
      for (final c in ref.watch(contactsProvider).people)
        if (c.canSend) c.username,
      ...album.members,
    }..remove(album.owner);
    return SynkSheet(
      children: [
        Text(l10n.albumMembers, style: SynkText.titleSmall),
        ConstrainedBox(
          constraints: const BoxConstraints(maxHeight: SynkSizes.trayList),
          child: ListView(
            shrinkWrap: true,
            padding: EdgeInsets.zero,
            children: [
              _PersonRow(username: album.owner, chosen: true, onTap: () {}),
              for (final u in candidates.toList()..sort())
                _PersonRow(
                  username: u,
                  chosen: chosen.contains(u),
                  onTap: !isOwner
                      ? () {}
                      : () => setState(() {
                          if (!chosen.remove(u)) chosen.add(u);
                        }),
                ),
            ],
          ),
        ),
        if (isOwner)
          PrimaryButton(
            label: l10n.albumSave,
            onPressed: () async {
              final navigator = Navigator.of(context);
              final repo = ref.read(albumsRepositoryProvider);
              await _run(
                context,
                () => repo.setMembers(album.id, chosen.toList()),
              );
              if (navigator.mounted) navigator.pop();
            },
          ),
      ],
    );
  }
}

/// The actions for one album (long press or secondary click on its row):
/// Pin / Unpin, Rename, People, Leave album (the owner: Delete for everyone).
Future<void> showAlbumMenu(BuildContext context, WidgetRef ref, Album album) =>
    showSynkSheet<void>(context, (sheet) {
      final l10n = AppLocalizations.of(sheet);
      final repo = ref.read(albumsRepositoryProvider);
      final owner = album.owner == ref.read(identityProvider).username;

      Future<void> run(Future<void> Function() action) async {
        Navigator.of(sheet).pop();
        await _run(context, action);
      }

      return SynkSheet(
        children: [
          Text(album.name, style: SynkText.titleSmall),
          Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              SynkListRow(
                title: album.pinned ? l10n.unpinAlbum : l10n.pinAlbum,
                onTap: () => run(() => repo.setPinned(album.id, !album.pinned)),
              ),
              if (owner)
                SynkListRow(
                  title: l10n.renameAlbum,
                  onTap: () {
                    Navigator.of(sheet).pop();
                    showRenameAlbumSheet(context, ref, album);
                  },
                ),
              SynkListRow(
                title: l10n.albumMembers,
                onTap: () {
                  Navigator.of(sheet).pop();
                  showAlbumPeopleSheet(context, ref, album);
                },
              ),
              SynkListRow(
                title: owner ? l10n.deleteForEveryone : l10n.leaveAlbum,
                titleTone: SynkTone.failed,
                onTap: () => run(() => repo.leave(album.id)),
              ),
            ],
          ),
        ],
      );
    });

/// The albums both I and [username] are in, for "Add to album".
List<Album> sharedAlbums(WidgetRef ref, String username) {
  final me = ref.watch(identityProvider).username;
  return [
    for (final a in ref.watch(albumsProvider))
      if (me != null && a.members.contains(me) && a.members.contains(username))
        a,
  ];
}

/// "Add to album": picks one of [albums]; returns its id.
Future<String?> showAlbumPicker(BuildContext context, List<Album> albums) =>
    showSynkSheet<String>(context, (sheet) {
      final l10n = AppLocalizations.of(sheet);
      return SynkSheet(
        children: [
          Text(l10n.addToAlbum, style: SynkText.titleSmall),
          Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              for (final a in albums)
                SynkListRow(
                  title: a.name,
                  subtitle: l10n.albumPeople(a.members.length),
                  onTap: () => Navigator.of(sheet).pop(a.id),
                ),
            ],
          ),
        ],
      );
    });
