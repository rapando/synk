import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../l10n/app_localizations.dart';
import '../platform/file_picker.dart';
import '../state/drafts.dart';
import '../theme/typography.dart';
import 'chats_screen.dart';
import 'navigation.dart';

/// "Send with Synk" (Android share target): pick a contact from the Chats
/// rows; the shared files go into that conversation's tray and the
/// conversation opens. Nothing is sent until the person taps Send there.
class ShareTargetSheet extends ConsumerWidget {
  const ShareTargetSheet({super.key, required this.files, this.onPicked});

  final List<PickedFile> files;

  /// Called with the chosen username after the sheet closed (opens the
  /// conversation).
  final void Function(String username)? onPicked;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = AppLocalizations.of(context);
    final what = files.length == 1
        ? files.first.name
        : l10n.fileCount(files.length);
    return SynkSheet(
      children: [
        Text(l10n.sendTo, style: SynkText.titleSmall),
        Text(
          what,
          style: SynkText.caption,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        ),
        ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: MediaQuery.sizeOf(context).height * 0.6,
          ),
          child: ChatList(
            shrinkWrap: true,
            onSelect: (username) {
              ref.read(draftProvider(username).notifier).addFiles(files);
              Navigator.of(context).pop();
              onPicked?.call(username);
            },
          ),
        ),
      ],
    );
  }
}

/// Shows [ShareTargetSheet] for [files] over [context] and opens the chosen
/// conversation with the tray filled.
Future<void> showShareTarget(
  BuildContext context,
  WidgetRef ref,
  List<PickedFile> files,
) => showSynkSheet<void>(
  context,
  (_) => ShareTargetSheet(
    files: files,
    onPicked: (username) {
      if (context.mounted) openChat(context, ref, username);
    },
  ),
);
