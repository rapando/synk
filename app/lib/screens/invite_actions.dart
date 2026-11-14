import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../l10n/app_localizations.dart';
import '../state/platform_info.dart';

/// Copies an invite link and says so.
Future<void> copyInviteLink(BuildContext context, String link) async {
  await Clipboard.setData(ClipboardData(text: link));
  if (context.mounted) {
    showSynkToast(context, AppLocalizations.of(context).linkCopied);
  }
}

/// The system share sheet on Android; on macOS the link is copied instead.
Future<void> shareInviteLink(
  BuildContext context,
  WidgetRef ref,
  String link,
) async {
  if (ref.read(isMacOSProvider)) return copyInviteLink(context, link);
  await ref.read(shareTextProvider)(link);
}
