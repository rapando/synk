import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../screens/navigation.dart';
import 'file_picker.dart';
import 'ios_app.dart';
import 'synk_platform.dart';

/// True for the two invite link forms (SPEC §5): `synk://i/<token>` and
/// `https://<domain>/i/<token>`. Anything else the OS hands over is ignored.
bool isInviteLink(String link) {
  final uri = Uri.tryParse(link.trim());
  if (uri == null) return false;
  if (uri.scheme == 'synk') {
    return uri.host == 'i' &&
        uri.pathSegments.length == 1 &&
        uri.pathSegments.first.isNotEmpty;
  }
  if (uri.scheme == 'https') {
    return uri.host.isNotEmpty &&
        uri.pathSegments.length == 2 &&
        uri.pathSegments.first == 'i' &&
        uri.pathSegments[1].isNotEmpty;
  }
  return false;
}

/// Files shared to "Send with Synk", waiting for the contact picker. The
/// root shows the picker once the engine is up and this device is
/// registered.
class PendingShare extends Notifier<List<PickedFile>?> {
  @override
  List<PickedFile>? build() => null;

  /// More files while the picker is not shown yet join the same send.
  void open(List<PickedFile> files) {
    if (files.isEmpty) return;
    state = [...?state, ...files];
  }

  /// The picker is shown.
  List<PickedFile>? take() {
    final files = state;
    state = null;
    return files;
  }
}

final pendingShareProvider = NotifierProvider<PendingShare, List<PickedFile>?>(
  PendingShare.new,
);

/// Hands one entry to the app: an invite link to [openInvite], shared files
/// to [pendingShareProvider].
void routeEntry(ProviderReader read, PlatformEntry entry) {
  switch (entry) {
    case InviteLinkEntry(:final link):
      if (isInviteLink(link)) openInvite(read, link);
    case SharedFilesEntry(:final files):
      read(pendingShareProvider.notifier).open(files);
  }
}

/// Listens for links and shares from the OS for the app's lifetime (watched
/// by the root from the first frame, before the engine is up). On iOS the
/// `synk://` links come through [iosAppProvider] and take the same route.
final platformEntriesProvider = Provider<void>((ref) {
  final platform = ref.watch(synkPlatformProvider);
  final ios = ref.watch(iosAppProvider);
  void route(PlatformEntry e) => routeEntry(ref.read, e);
  void follow(
    Stream<PlatformEntry> entries,
    Future<List<PlatformEntry>> Function() take,
  ) {
    final sub = entries.listen(route);
    ref.onDispose(sub.cancel);
    unawaited(
      take().then((list) {
        for (final e in list) {
          route(e);
        }
      }),
    );
  }

  follow(platform.entries, platform.takeEntries);
  if (ios != null) follow(ios.entries, ios.takeEntries);
});
