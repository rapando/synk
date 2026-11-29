import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/platform/file_picker.dart';

import 'app_host.dart';

const int mb = 1000 * 1000;

/// A send for screen tests. One phase for the send and all its files; a
/// single file carries [doneBytes].
Transfer send16(
  String id,
  String peer, {
  required TransferDirection direction,
  required TransferPhase phase,
  required List<(String, int)> files,
  required DateTime at,
  int? doneBytes,
  int? heldHoursLeft,
  String? note,
  PauseKind pause = PauseKind.none,
  bool needsDecision = false,
  bool canSendAgain = false,
  String? errorMessage,
  TransferRoute route = TransferRoute.direct,
  Duration took = Duration.zero,
  String? albumId,
  bool albumOnly = false,
}) {
  final total = files.fold<int>(0, (sum, f) => sum + f.$2);
  final done = doneBytes ?? (phase.isFinished ? total : 0);
  final incoming = direction == TransferDirection.incoming;
  return Transfer(
    id: id,
    peer: peer,
    direction: direction,
    status: TransferStatus(
      phase: phase,
      pause: pause,
      heldHoursLeft: heldHoursLeft,
      needsDecision: needsDecision,
      errorCode: errorMessage == null ? null : 'interrupted',
      errorMessage: errorMessage,
    ),
    files: [
      for (var i = 0; i < files.length; i++)
        TransferFile(
          index: i,
          name: files[i].$1,
          size: files[i].$2,
          phase: phase,
          heldHoursLeft: heldHoursLeft,
          doneBytes: files.length == 1 ? done : files[i].$2,
          savedPath: incoming && phase == TransferPhase.saved
              ? '/Users/sam/Downloads/Synk/${files[i].$1}'
              : null,
        ),
    ],
    note: note,
    route: route,
    doneBytes: done,
    totalBytes: total,
    createdAt: at,
    updatedAt: at,
    finishedAt: phase.isFinished ? at.add(took) : null,
    live: !phase.isFinished,
    canSendAgain: canSendAgain,
    albumId: albumId,
    albumOnly: albumOnly,
  );
}

const _out = TransferDirection.outgoing;
const _in = TransferDirection.incoming;

/// Screen 3, left: both online, Saved / Delivered with a note / Receiving.
FakeEngine onlineConversation() {
  final engine = registeredEngine(
    contacts: [
      FakeEngine.contact('sam.mac', isMine: true),
      FakeEngine.contact('elena.lens'),
      FakeEngine.contact('amina.k', online: false),
    ],
    transfers: [
      send16(
        'c1',
        'elena.lens',
        direction: _in,
        phase: TransferPhase.saved,
        files: [('Cinematic_Roll_04.mov', 1400 * mb)],
        at: DateTime(2026, 11, 13, 18, 20),
      ),
      send16(
        'c2',
        'elena.lens',
        direction: _out,
        phase: TransferPhase.delivered,
        files: [('Iceland_RAWs.tar.gz', 420 * mb)],
        note: 'Raw frames from day 2, as promised.',
        at: DateTime(2026, 11, 14, 11, 5),
      ),
      send16(
        'c3',
        'elena.lens',
        direction: _in,
        phase: TransferPhase.receiving,
        files: [('Design_System_v3.fig', 180 * mb)],
        doneBytes: 115 * mb,
        at: DateTime(2026, 11, 14, 14, 58),
      ),
    ],
  );
  engine
    ..simulateSpeed('c3', 42.5 * mb, timeLeft: const Duration(seconds: 2))
    ..simulateCompression('c3', 100 * mb, 66 * mb);
  return engine;
}

/// Screen 3, right: the receiver and this device are offline: Held, Paused,
/// Expired with Send again.
FakeEngine offlineConversation() {
  final engine = registeredEngine(
    contacts: [
      FakeEngine.contact('elena.lens'),
      FakeEngine.contact('amina.k', online: false),
    ],
    transfers: [
      send16(
        'o1',
        'amina.k',
        direction: _out,
        phase: TransferPhase.expired,
        files: [('Old_plans.dwg', 48 * mb)],
        canSendAgain: true,
        at: DateTime(2026, 11, 10, 9, 30),
      ),
      send16(
        'o2',
        'amina.k',
        direction: _out,
        phase: TransferPhase.held,
        heldHoursLeft: 21,
        route: TransferRoute.held,
        files: [('Contract_draft.pdf', 2100 * 1000)],
        doneBytes: 2100 * 1000,
        at: DateTime(2026, 11, 14, 12),
      ),
      send16(
        'o3',
        'amina.k',
        direction: _out,
        phase: TransferPhase.paused,
        pause: PauseKind.offline,
        files: [('Site_survey.zip', 815 * mb)],
        doneBytes: 310 * mb,
        at: DateTime(2026, 11, 14, 14),
      ),
    ],
  );
  engine
    ..setLink(
      const LinkInfo(
        connection: LinkConnection.offline,
        relay: RelayConnection.connecting,
        engineRunning: true,
      ),
    )
    ..simulateHeld('o2', hoursLeft: 21);
  return engine;
}

/// Every file state, with notes, in one conversation with @elena.lens.
FakeEngine allStatesConversation() => registeredEngine(
  contacts: [FakeEngine.contact('elena.lens')],
  transfers: [
    send16(
      's1',
      'elena.lens',
      direction: _out,
      phase: TransferPhase.delivered,
      files: [('a_delivered.pdf', 3 * mb)],
      note: 'Note on the delivered one',
      at: DateTime(2026, 11, 10, 10),
    ),
    send16(
      's2',
      'elena.lens',
      direction: _in,
      phase: TransferPhase.saved,
      files: [('b_saved.jpg', 2 * mb), ('b_saved_2.jpg', 2 * mb)],
      note: 'Two photos',
      at: DateTime(2026, 11, 13, 10),
    ),
    send16(
      's3',
      'elena.lens',
      direction: _out,
      phase: TransferPhase.expired,
      files: [('c_expired.zip', 48 * mb)],
      canSendAgain: true,
      at: DateTime(2026, 11, 13, 11),
    ),
    send16(
      's4',
      'elena.lens',
      direction: _out,
      phase: TransferPhase.failed,
      files: [('d_failed.mov', 6000 * mb)],
      errorMessage: FakeEngine.quotaExceededMessage,
      at: DateTime(2026, 11, 13, 12),
    ),
    send16(
      's5',
      'elena.lens',
      direction: _out,
      phase: TransferPhase.cancelled,
      files: [('e_cancelled.key', 12 * mb)],
      canSendAgain: true,
      at: DateTime(2026, 11, 14, 9),
    ),
    send16(
      's6',
      'elena.lens',
      direction: _out,
      phase: TransferPhase.held,
      heldHoursLeft: 21,
      route: TransferRoute.held,
      files: [('f_held.pdf', 2 * mb)],
      doneBytes: 2 * mb,
      at: DateTime(2026, 11, 14, 10),
    ),
    send16(
      's7',
      'elena.lens',
      direction: _out,
      phase: TransferPhase.paused,
      pause: PauseKind.user,
      files: [('g_paused.zip', 815 * mb)],
      doneBytes: 310 * mb,
      at: DateTime(2026, 11, 14, 11),
    ),
    send16(
      's8',
      'elena.lens',
      direction: _in,
      phase: TransferPhase.paused,
      pause: PauseKind.waitingForWifi,
      needsDecision: true,
      files: [('h_waiting.mp4', 900 * mb)],
      note: 'Big one, take it on Wi-Fi',
      at: DateTime(2026, 11, 14, 12),
    ),
    send16(
      's9',
      'elena.lens',
      direction: _out,
      phase: TransferPhase.sending,
      files: [('i_sending.fig', 180 * mb)],
      doneBytes: 40 * mb,
      at: DateTime(2026, 11, 14, 13),
    ),
    send16(
      's10',
      'elena.lens',
      direction: _in,
      phase: TransferPhase.receiving,
      files: [('j_receiving.mov', 180 * mb)],
      doneBytes: 115 * mb,
      at: DateTime(2026, 11, 14, 14),
    ),
  ],
);

/// Screen 5: Active (two), Waiting (held), Done today (two), plus older
/// history that is not shown.
FakeEngine transfersEngine() {
  final engine = registeredEngine(
    contacts: [
      FakeEngine.contact('sam.mac', isMine: true),
      FakeEngine.contact('elena.lens'),
      FakeEngine.contact('amina.k', online: false),
    ],
    transfers: [
      send16(
        'x0',
        'elena.lens',
        direction: _out,
        phase: TransferPhase.delivered,
        files: [('Older.pdf', 1 * mb)],
        at: DateTime(2026, 11, 12, 9),
      ),
      send16(
        'x1',
        'elena.lens',
        direction: _out,
        phase: TransferPhase.delivered,
        files: [('Iceland_RAWs.tar.gz', 420 * mb)],
        at: DateTime(2026, 11, 14, 11, 5),
      ),
      send16(
        'x2',
        'elena.lens',
        direction: _in,
        phase: TransferPhase.saved,
        files: [('Cinematic_Roll_04.mov', 1400 * mb)],
        at: DateTime(2026, 11, 14, 12, 40),
      ),
      send16(
        'x3',
        'amina.k',
        direction: _out,
        phase: TransferPhase.held,
        heldHoursLeft: 21,
        route: TransferRoute.held,
        files: [('Contract_draft.pdf', 2100 * 1000)],
        doneBytes: 2100 * 1000,
        at: DateTime(2026, 11, 14, 12),
      ),
      send16(
        'x4',
        'sam.mac',
        direction: _out,
        phase: TransferPhase.sending,
        files: [('4K_Drone_Footage_B-Roll.mov', 2400 * mb)],
        doneBytes: 984 * mb,
        at: DateTime(2026, 11, 14, 14, 50),
      ),
      send16(
        'x5',
        'elena.lens',
        direction: _in,
        phase: TransferPhase.receiving,
        files: [('Design_System_v3.fig', 180 * mb)],
        doneBytes: 115 * mb,
        at: DateTime(2026, 11, 14, 14, 58),
      ),
    ],
  );
  engine
    ..simulateSpeed('x4', 51.5 * mb, timeLeft: const Duration(minutes: 3))
    ..simulateSpeed('x5', 42.5 * mb, timeLeft: const Duration(seconds: 2));
  return engine;
}

/// Files the fake picker returns in screen tests.
abstract final class PickedFileFixture {
  static const PickedFile photo = PickedFile(
    path: '/Users/sam/Pictures/Lisbon_2026_very_long_file_name_final.jpg',
    name: 'Lisbon_2026_very_long_file_name_final.jpg',
    size: 4200 * 1000,
  );
  static const PickedFile video = PickedFile(
    path: '/Users/sam/Movies/Day2.mov',
    name: 'Day2.mov',
    size: 1400 * mb,
  );
}
