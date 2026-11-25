import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../engine/error_text.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../engine/ui_mapping.dart';
import '../l10n/app_localizations.dart';
import '../platform/file_actions.dart';
import '../platform/file_picker.dart';
import '../platform/synk_platform.dart';
import '../state/platform_info.dart';
import '../state/drafts.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'navigation.dart';

/// Runs one engine call for a send; an engine error becomes a toast with the
/// engine's own words.
Future<void> runTransferCall(
  BuildContext context,
  Future<void> Function() call,
) async {
  try {
    await call();
  } on EngineError catch (e) {
    if (context.mounted) showSynkToast(context, errorSentence(e.message));
  }
}

/// Opens the file picker and puts the chosen files in [username]'s composer
/// tray.
Future<void> pickFilesInto(WidgetRef ref, String username) async {
  final files = await ref.read(filePickerProvider)();
  if (files.isEmpty) return;
  ref.read(draftProvider(username).notifier).addFiles(files);
}

/// The attach button: on a phone a choice between "Photos and videos" and
/// "Files"; elsewhere the file picker at once.
Future<void> attachInto(
  BuildContext context,
  WidgetRef ref,
  String username,
) async {
  if (!ref.read(photoPickerEnabledProvider)) {
    return pickFilesInto(ref, username);
  }
  final choice = await showSynkSheet<bool>(context, (sheet) {
    final l10n = AppLocalizations.of(sheet);
    Widget row(String label, bool photos) => SynkTappable(
      onTap: () => Navigator.of(sheet).pop(photos),
      alignment: AlignmentDirectional.centerStart,
      child: SizedBox(
        height: SynkSizes.tapTarget,
        child: Align(
          alignment: AlignmentDirectional.centerStart,
          child: Text(label, style: SynkText.body),
        ),
      ),
    );
    return SynkSheet(
      children: [
        row(l10n.attachPhotosAndVideos, true),
        row(l10n.attachFilesChoice, false),
      ],
    );
  });
  if (choice == null) return;
  if (!context.mounted) return;
  if (choice) {
    await pickMediaInto(context, ref, username);
  } else {
    await pickFilesInto(ref, username);
  }
}

/// The system photo picker. While the picked originals are staged (a large
/// video takes a while) a "Preparing" sheet with Cancel stays up.
Future<void> pickMediaInto(
  BuildContext context,
  WidgetRef ref,
  String username,
) async {
  final platform = ref.read(synkPlatformProvider);
  final l10n = AppLocalizations.of(context);
  final navigator = Navigator.of(context, rootNavigator: true);
  var open = false;
  var closedByUs = false;
  final sub = platform.mediaPreparing.listen((on) {
    if (on && !open && context.mounted) {
      open = true;
      showSynkSheet<void>(context, (sheet) {
        final l = AppLocalizations.of(sheet);
        return SynkSheet(
          children: [
            Text(l.preparing, style: SynkText.titleSmall),
            Text(l.preparingBody, style: SynkText.caption),
            SynkTappable(
              onTap: () => Navigator.of(sheet).pop(),
              child: Text(
                l.cancel,
                style: SynkText.body.copyWith(color: SynkColors.textMuted),
              ),
            ),
          ],
        );
      }).whenComplete(() {
        // Cancel, swipe down or back: the same as Cancel.
        if (!closedByUs) unawaited(platform.cancelPick());
        open = false;
      });
    } else if (!on && open) {
      closedByUs = true;
      navigator.pop();
    }
  });
  final MediaPick pick;
  try {
    pick = await platform.pickMedia();
  } finally {
    await sub.cancel();
    if (open && !closedByUs) navigator.pop();
  }
  if (pick.problem == MediaProblem.lowSpace && context.mounted) {
    showSynkToast(context, l10n.notEnoughSpaceForMedia);
  }
  if (pick.files.isEmpty) return;
  ref.read(draftProvider(username).notifier).addFiles(pick.files);
}

/// "Send again": a new send with the same files when the engine still knows
/// them; otherwise the person picks them again ([openConversation] first
/// opens the chat, e.g. from Transfers).
Future<void> sendAgainOrPick(
  BuildContext context,
  WidgetRef ref,
  Transfer t, {
  bool openConversation = false,
}) async {
  final peer = t.peer;
  if (t.canSendAgain) {
    await runTransferCall(
      context,
      () => ref.read(transfersRepositoryProvider).sendAgain(t.id),
    );
    return;
  }
  if (peer == null) return;
  showSynkToast(context, AppLocalizations.of(context).pickAgain);
  if (openConversation) openChat(context, ref, peer);
  await pickFilesInto(ref, peer);
}

/// Asks before deleting a finished send from the history.
Future<void> confirmDeleteHistory(
  BuildContext context,
  WidgetRef ref,
  Transfer t,
) => showSynkSheet<void>(context, (sheet) {
  final l10n = AppLocalizations.of(sheet);
  return SynkSheet(
    children: [
      Text(l10n.deleteFromHistoryTitle, style: SynkText.titleSmall),
      if (!t.isOutgoing)
        Text(l10n.deleteFromHistoryBody, style: SynkText.caption),
      PrimaryButton(
        label: l10n.delete,
        onPressed: () {
          Navigator.of(sheet).pop();
          runTransferCall(
            context,
            () => ref.read(transfersRepositoryProvider).deleteHistory([t.id]),
          );
        },
      ),
      SynkTappable(
        onTap: () => Navigator.of(sheet).pop(),
        child: Text(
          l10n.cancel,
          style: SynkText.body.copyWith(color: SynkColors.textMuted),
        ),
      ),
    ],
  );
});

/// The saved path of file [index] (or the only/first saved file).
String? savedPathOf(Transfer t, int? index) {
  if (t.isOutgoing) return null;
  if (index != null && index < t.files.length) {
    final f = t.files[index];
    return f.phase == TransferPhase.saved ? f.savedPath : null;
  }
  for (final f in t.files) {
    if (f.phase == TransferPhase.saved && f.savedPath != null) {
      return f.savedPath;
    }
  }
  return null;
}

/// Long press / secondary click on a file: Open, Show in folder or Share
/// (saved files), Pause/Resume, Download now, Cancel, Send again, Delete
/// from history.
Future<void> showTransferMenu(
  BuildContext context,
  WidgetRef ref,
  Transfer t, {
  int? fileIndex,
}) => showSynkSheet<void>(context, (sheet) {
  final l10n = AppLocalizations.of(sheet);
  final repo = ref.read(transfersRepositoryProvider);
  final files = ref.read(fileActionsProvider);
  final path = savedPathOf(t, fileIndex);
  final phase = t.status.phase;
  final finished = t.status.isFinished;

  void run(Future<void> Function() call) {
    Navigator.of(sheet).pop();
    runTransferCall(context, call);
  }

  Widget item(String label, VoidCallback onTap, {SynkTone? tone}) =>
      SynkListRow(title: label, titleTone: tone ?? SynkTone.high, onTap: onTap);

  final name = fileIndex != null && fileIndex < t.files.length
      ? t.files[fileIndex].name
      : transferTitle(l10n, t);
  return SynkSheet(
    children: [
      Text(
        name,
        style: SynkText.bodyStrong,
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
      ),
      Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (path != null && files.canOpen)
            item(l10n.open, () => run(() => files.open(path))),
          if (path != null && files.canReveal)
            item(l10n.showInFolder, () => run(() => files.reveal(path))),
          if (path != null && files.canShare)
            item(l10n.share, () => run(() => files.share(path))),
          // A guest's files cannot be paused, resumed or cancelled here: the
          // page must stay open (SPEC §4).
          if (!t.isGuest) ...[
            if (t.waitsForWifi)
              item(l10n.downloadNow, () => run(() => repo.accept(t.id)))
            else if (t.isMoving || phase == TransferPhase.held)
              item(l10n.pause, () => run(() => repo.pause(t.id)))
            else if (phase == TransferPhase.paused)
              item(l10n.resume, () => run(() => repo.resume(t.id))),
          ],
          if (!finished && !t.isGuest)
            item(l10n.cancel, () => run(() => repo.cancel(t.id))),
          if (t.offersSendAgain)
            item(l10n.sendAgain, () {
              Navigator.of(sheet).pop();
              sendAgainOrPick(context, ref, t);
            }),
          if (finished)
            item(l10n.deleteFromHistory, () {
              Navigator.of(sheet).pop();
              confirmDeleteHistory(context, ref, t);
            }, tone: SynkTone.failed),
        ],
      ),
    ],
  );
});

/// A send's name in lists: the file name, or "3 files".
String transferTitle(AppLocalizations l10n, Transfer t) => switch (t.files) {
  [final only] => only.name,
  [] => l10n.fileCount(0),
  final files => l10n.fileCount(files.length),
};

/// "To @x" / "From @x".
String peerLabel(AppLocalizations l10n, Transfer t) {
  if (t.isGuest) return l10n.guestPeerLabel;
  final peer = t.peer ?? '';
  return t.isOutgoing ? l10n.toUser(peer) : l10n.fromUser(peer);
}
