import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../engine/engine_backend.dart';
import '../engine/models.dart';
import '../engine/providers.dart';
import '../engine/repositories.dart';
import 'clock.dart';
import 'platform_info.dart';

/// "Receive from anyone" is offered here (SPEC §4 "Guest receive"): the Mac
/// app first.
final guestReceiveEnabledProvider = Provider<bool>(
  (ref) => ref.watch(isMacOSProvider),
);

/// Why the link could not be made.
enum GuestProblem {
  /// No Wi-Fi or Ethernet address: "Connect to Wi-Fi to receive from anyone".
  noNetwork,

  /// Anything else; the sheet shows the engine's sentence.
  failed,
}

/// The guest link as the receive sheet and the approval prompt see it. The
/// engine owns the truth; this follows its link answer and events.
@immutable
class GuestReceiveState {
  const GuestReceiveState({
    this.link,
    this.endsAt,
    this.offers = const [],
    this.starting = false,
    this.problem,
    this.problemText,
    this.ended = false,
    this.declined,
  });

  /// The running link (a secret: shown to the owner only, never logged).
  final GuestLink? link;

  /// When new batches stop being accepted.
  final DateTime? endsAt;

  /// Batches waiting for Allow or Decline, oldest first.
  final List<GuestOffer> offers;
  final bool starting;
  final GuestProblem? problem;
  final String? problemText;

  /// The link ended by itself (window over, network lost): "This link has
  /// expired".
  final bool ended;

  /// The batch the owner declined last, until a new link or a new offer.
  final GuestOffer? declined;

  GuestReceiveState copyWith({
    GuestLink? link,
    bool clearLink = false,
    DateTime? endsAt,
    List<GuestOffer>? offers,
    bool? starting,
    GuestProblem? problem,
    String? problemText,
    bool clearProblem = false,
    bool? ended,
    GuestOffer? declined,
    bool clearDeclined = false,
  }) => GuestReceiveState(
    link: clearLink ? null : link ?? this.link,
    endsAt: clearLink ? null : endsAt ?? this.endsAt,
    offers: offers ?? this.offers,
    starting: starting ?? this.starting,
    problem: clearProblem ? null : problem ?? this.problem,
    problemText: clearProblem ? null : problemText ?? this.problemText,
    ended: ended ?? this.ended,
    declined: clearDeclined ? null : declined ?? this.declined,
  );

  /// The window is over (or the link ended): no new files can be started.
  bool expiredAt(DateTime now) =>
      ended || (endsAt != null && !now.isBefore(endsAt!));
}

class GuestReceiveNotifier extends Notifier<GuestReceiveState> {
  StreamSubscription<EngineEvent>? _sub;

  GuestRepository get _repo => ref.read(guestRepositoryProvider);

  @override
  GuestReceiveState build() {
    _sub = ref.watch(guestRepositoryProvider).events.listen(_onEvent);
    ref.onDispose(() => _sub?.cancel());
    // A re-attached isolate asks the engine what is running.
    Future.microtask(_restore);
    return const GuestReceiveState();
  }

  Future<void> _restore() async {
    try {
      final status = await _repo.status();
      final link = status.link;
      if (link == null || state.link != null) return;
      state = state.copyWith(
        link: link,
        endsAt: ref.read(clockProvider)().add(link.windowLeft),
        offers: status.waiting,
      );
    } on EngineError {
      // Nothing running, or the engine is not up yet.
    }
  }

  void _onEvent(EngineEvent e) {
    switch (e) {
      case GuestWaiting(:final offer):
        final rest = state.offers.where((o) => o.batch != offer.batch);
        state = state.copyWith(offers: [...rest, offer], clearDeclined: true);
      case GuestGone(:final batch):
        state = state.copyWith(
          offers: state.offers.where((o) => o.batch != batch).toList(),
        );
      case GuestEnded():
        state = state.copyWith(
          clearLink: true,
          offers: const [],
          ended: true,
          starting: false,
        );
      default:
        break;
    }
  }

  /// Starts the link (the receive sheet opens).
  Future<void> start() async {
    if (state.starting) return;
    state = state.copyWith(
      starting: true,
      clearProblem: true,
      ended: false,
      clearDeclined: true,
    );
    try {
      final link = await _repo.start();
      state = state.copyWith(
        link: link,
        endsAt: ref.read(clockProvider)().add(link.windowLeft),
        starting: false,
      );
    } on EngineError catch (e) {
      state = state.copyWith(
        starting: false,
        problem: e.code == EngineErrorCode.noLocalNetwork
            ? GuestProblem.noNetwork
            : GuestProblem.failed,
        problemText: e.message,
      );
    }
  }

  /// Stop: the link ends and the page shows that.
  Future<void> stop() async {
    state = state.copyWith(
      clearLink: true,
      offers: const [],
      ended: false,
      starting: false,
      clearProblem: true,
      clearDeclined: true,
    );
    try {
      await _repo.stop();
    } on EngineError {
      // Already gone.
    }
  }

  /// Allow. Null on success; the engine's error when it fails (the batch
  /// stays waiting, e.g. `storageFull`).
  Future<EngineError?> allow(GuestOffer offer) async {
    try {
      await _repo.allow(offer.batch);
    } on EngineError catch (e) {
      if (e.code == EngineErrorCode.notAllowed ||
          e.code == EngineErrorCode.unknownTransfer) {
        _drop(offer);
      }
      return e;
    }
    _drop(offer);
    return null;
  }

  Future<void> decline(GuestOffer offer) async {
    try {
      await _repo.decline(offer.batch);
    } on EngineError {
      // Already gone.
    }
    state = state.copyWith(
      offers: state.offers.where((o) => o.batch != offer.batch).toList(),
      declined: offer,
    );
  }

  void _drop(GuestOffer offer) {
    state = state.copyWith(
      offers: state.offers.where((o) => o.batch != offer.batch).toList(),
    );
  }
}

final guestReceiveProvider =
    NotifierProvider<GuestReceiveNotifier, GuestReceiveState>(
      GuestReceiveNotifier.new,
    );

/// The guest's sends of this run, oldest first, at most [maxGuestEntries]
/// (SPEC §4: the newest ten are kept under People). A guest from an earlier
/// run is not shown: the guest lives for the app session only.
const maxGuestEntries = 10;

final guestTransfersProvider = Provider<List<Transfer>>((ref) {
  final all = ref.watch(transfersProvider);
  final guests = [
    for (final t in all)
      if (t.isGuest && t.live) t,
  ];
  return guests.length <= maxGuestEntries
      ? guests
      : guests.sublist(guests.length - maxGuestEntries);
});

/// The key the guest conversation goes by where a username would: `#` is not
/// a username character.
const guestKey = '#guest';

/// The Guest conversation: [guestTransfersProvider] as the conversation
/// provider's shape.
final guestConversationProvider = guestTransfersProvider;
