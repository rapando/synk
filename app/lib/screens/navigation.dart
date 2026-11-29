import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show ProviderListenable;
import 'package:material_ui/material_ui.dart';

import '../engine/providers.dart';
import '../state/invites.dart';
import '../state/shell.dart';
import '../theme/tokens.dart';
import 'add_person_screen.dart';
import 'album_screen.dart';
import 'conversation_screen.dart';
import 'invite_confirmation_screen.dart';

/// The app's navigator (`MaterialApp.navigatorKey`).
final synkNavigatorKey = GlobalKey<NavigatorState>(debugLabel: 'synk');

/// The Invite confirmation for [link] as a full-screen route. [mine] starts
/// with "This is my device" on (a code scanned from the person's other
/// device); they still confirm.
Route<void> inviteRoute(String link, {bool mine = false}) =>
    MaterialPageRoute<void>(
      builder: (_) => InviteConfirmationScreen(link: link, initialMine: mine),
    );

/// A provider reader: `ref.read` (widgets) or `container.read` (outside the
/// tree, e.g. task 17's deep-link handler).
typedef ProviderReader = T Function<T>(ProviderListenable<T> provider);

/// Opens the Invite confirmation for [link] (`synk://i/<token>` or
/// `https://<domain>/i/<token>`): on top of whatever is showing when this
/// device is registered (and approved) and the app is up; otherwise it waits,
/// and the root shows it after the engine start, Set up, and the approval.
///
/// ```dart
/// openInvite(ref.read, link);        // in a widget
/// openInvite(container.read, link);  // deep-link handler
/// ```
void openInvite(ProviderReader read, String link) {
  final trimmed = link.trim();
  if (trimmed.isEmpty) return;
  final navigator = synkNavigatorKey.currentState;
  final ready = read(engineBootProvider).hasValue;
  if (ready && navigator != null && read(identityProvider).canUseApp) {
    navigator.push(inviteRoute(trimmed));
  } else {
    read(pendingInviteProvider.notifier).open(trimmed);
  }
}

/// Two-column desktop layout at this window width.
bool isDesktopWidth(BuildContext context) =>
    MediaQuery.sizeOf(context).width >= SynkSizes.desktopBreakpoint;

/// Opens the conversation with [username]: in the right pane on desktop,
/// as a pushed screen on a phone.
void openChat(BuildContext context, WidgetRef ref, String username) {
  if (isDesktopWidth(context)) {
    ref.read(shellProvider.notifier).showPane(ChatPane(username));
  } else {
    Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (context) => ConversationScreen(
          username: username,
          onBack: () => Navigator.of(context).pop(),
        ),
      ),
    );
  }
}

/// Opens Add a person: in the right pane on desktop, pushed on a phone.
void openAddPerson(BuildContext context, WidgetRef ref) {
  if (isDesktopWidth(context)) {
    ref.read(shellProvider.notifier).showPane(const AddPersonPane());
  } else {
    Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (context) =>
            AddPersonScreen(onBack: () => Navigator.of(context).pop()),
      ),
    );
  }
}

/// Opens album [id]: in the right pane on desktop, pushed on a phone.
void openAlbum(BuildContext context, WidgetRef ref, String id) {
  if (isDesktopWidth(context)) {
    ref.read(shellProvider.notifier).showPane(AlbumPane(id));
  } else {
    Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (context) =>
            AlbumScreen(albumId: id, onBack: () => Navigator.of(context).pop()),
      ),
    );
  }
}
