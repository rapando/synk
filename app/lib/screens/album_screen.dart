import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../engine/ui_mapping.dart';
import '../l10n/app_localizations.dart';
import '../platform/file_picker.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/typography.dart';
import 'album_sheets.dart';

/// One album: its name and people, then ONE flat list of every file in it
/// (mine included), always A to Z by file name, with Add files.
class AlbumScreen extends ConsumerWidget {
  const AlbumScreen({super.key, required this.albumId, this.onBack});

  final String albumId;

  /// Back arrow (phone); null in the desktop pane.
  final VoidCallback? onBack;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final album = ref.watch(
      albumsProvider.select((l) => l.where((a) => a.id == albumId).firstOrNull),
    );
    final files = ref.watch(albumFilesProvider(albumId));
    final me = ref.watch(identityProvider).username;
    if (album == null) {
      // Left or deleted while open.
      return Scaffold(
        backgroundColor: SynkColors.canvas,
        body: SafeArea(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              SynkTopBar(title: l10n.albums, onBack: onBack),
              Expanded(
                child: Center(
                  child: Text(l10n.albumUnknown, style: SynkText.caption),
                ),
              ),
            ],
          ),
        ),
      );
    }
    final subtitle = Text(
      l10n.albumPeople(album.members.length),
      style: SynkText.status,
    );
    final titleStyle = SynkText.titleSmall;
    Future<void> add() async {
      final picked = await ref.read(filePickerProvider)();
      if (picked.isEmpty) return;
      final to = album.members.firstWhere(
        (m) => m != me,
        orElse: () => album.owner,
      );
      try {
        await ref
            .read(transfersRepositoryProvider)
            .send(
              to,
              [for (final f in picked) f.path],
              names: [for (final f in picked) f.sendNameOrNull],
              albumId: album.id,
            );
      } on EngineError catch (e) {
        if (context.mounted) {
          showSynkToast(context, albumErrorText(l10n, e) ?? e.message);
        }
      }
    }

    return Scaffold(
      backgroundColor: SynkColors.canvas,
      body: SafeArea(
        bottom: false,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SynkTopBar(
              title: album.name,
              titleStyle: titleStyle,
              onBack: onBack,
              subtitle: subtitle,
              actions: [
                IconCircleButton(
                  glyph: SynkGlyph.user,
                  semanticLabel: l10n.albumMembers,
                  onPressed: () => showAlbumPeopleSheet(context, ref, album),
                ),
              ],
            ),
            Expanded(
              child: files.isEmpty
                  ? Center(
                      child: Padding(
                        padding: const EdgeInsets.all(SynkSpace.gutter),
                        child: Column(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            Text(
                              l10n.albumEmptyTitle,
                              style: SynkText.titleSmall,
                            ),
                            const SizedBox(height: SynkSpace.s6),
                            Text(
                              l10n.albumEmptyBody,
                              textAlign: TextAlign.center,
                              style: SynkText.caption,
                            ),
                          ],
                        ),
                      ),
                    )
                  : ListView(
                      padding: const EdgeInsets.symmetric(
                        horizontal: SynkSpace.gutter,
                      ),
                      children: [
                        for (var i = 0; i < files.length; i++)
                          _AlbumFileRow(
                            row: files[i],
                            divider: i < files.length - 1,
                          ),
                      ],
                    ),
            ),
            Padding(
              padding: const EdgeInsets.all(SynkSpace.gutter),
              child: SafeArea(
                top: false,
                child: PrimaryButton(label: l10n.addFiles, onPressed: add),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _AlbumFileRow extends StatelessWidget {
  const _AlbumFileRow({required this.row, required this.divider});

  final AlbumFile row;
  final bool divider;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final file = row.file;
    final word = switch (file.phase) {
      TransferPhase.sending => l10n.fileSending,
      TransferPhase.receiving => l10n.fileReceiving,
      TransferPhase.paused => l10n.filePaused,
      TransferPhase.held => l10n.fileHeld(file.heldHoursLeft ?? 0),
      TransferPhase.delivered => l10n.fileDelivered,
      TransferPhase.saved => l10n.fileSaved,
      TransferPhase.expired => l10n.fileExpired,
      TransferPhase.failed => l10n.fileFailed,
      TransferPhase.cancelled => l10n.fileCancelled,
    };
    final sender = row.sender;
    final from = sender == null
        ? l10n.albumFileFromYou
        : l10n.albumFileFrom(sender);
    final tone = fileStateOf(file.phase).tone;
    return Container(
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
          const SynkIcon(SynkGlyph.file, color: SynkColors.textMuted),
          const SizedBox(width: SynkSpace.s12),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                MiddleEllipsisText(file.name, style: SynkText.body),
                Text.rich(
                  TextSpan(
                    children: [
                      TextSpan(text: from + l10n.statusSeparator),
                      TextSpan(
                        text: word,
                        style: TextStyle(color: tone.color),
                      ),
                    ],
                  ),
                  style: SynkText.caption,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ],
            ),
          ),
          const SizedBox(width: SynkSpace.s8),
          Text(formatBytes(l10n, file.size), style: SynkText.monoSmall),
        ],
      ),
    );
  }
}
