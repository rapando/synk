import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../engine/models.dart';
import '../engine/providers.dart';

/// The link shown on Add a person. The server returns an invite's link only
/// when it is created, so the current one is kept for this run of the app
/// (in memory: it carries the bearer token) and a new one is created on the
/// first open after a start or a reset.
class ActiveInvite extends AsyncNotifier<Invite> {
  @override
  Future<Invite> build() {
    // A new identity gets a new link.
    ref.watch(identityProvider.select((i) => i.username));
    return ref.read(contactsRepositoryProvider).createInvite();
  }

  /// "Cancel link": the current link stops working and a new one replaces it.
  Future<void> cancelLink() async {
    final current = state.value;
    state = const AsyncLoading();
    state = await AsyncValue.guard(() async {
      final contacts = ref.read(contactsRepositoryProvider);
      if (current != null) await contacts.cancelInvite(current.id);
      return contacts.createInvite();
    });
  }
}

final activeInviteProvider = AsyncNotifierProvider<ActiveInvite, Invite>(
  ActiveInvite.new,
  retry: (_, _) => null,
);

/// A fresh invite for the "Show code" sheet (one per opening).
final codeInviteProvider = FutureProvider.autoDispose<Invite>(
  (ref) => ref.read(contactsRepositoryProvider).createInvite(),
  retry: (_, _) => null,
);

/// What an invite link connects to.
final invitePreviewProvider = FutureProvider.autoDispose
    .family<InvitePreview, String>(
      (ref, link) => ref.read(contactsRepositoryProvider).previewInvite(link),
      retry: (_, _) => null,
    );

/// An invite link waiting to be shown: the root shows the Invite confirmation
/// once the engine is up and this device is registered (after Set up). Links
/// are opened with `openInvite` (`screens/navigation.dart`).
class PendingInvite extends Notifier<String?> {
  @override
  String? build() => null;

  void open(String link) => state = link.trim();

  /// The confirmation was shown.
  String? take() {
    final link = state;
    state = null;
    return link;
  }
}

final pendingInviteProvider = NotifierProvider<PendingInvite, String?>(
  PendingInvite.new,
);
