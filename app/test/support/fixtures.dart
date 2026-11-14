import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';

import 'app_host.dart';

const int _mb = 1000 * 1000;

Transfer _send(
  String id,
  String peer, {
  required TransferDirection direction,
  required TransferPhase phase,
  required List<(String, int)> files,
  int? doneBytes,
  int? heldHoursLeft,
  required DateTime at,
  TransferRoute route = TransferRoute.direct,
}) {
  final total = files.fold<int>(0, (sum, f) => sum + f.$2);
  final done = doneBytes ?? total;
  return Transfer(
    id: id,
    peer: peer,
    direction: direction,
    status: TransferStatus(phase: phase, heldHoursLeft: heldHoursLeft),
    files: [
      for (var i = 0; i < files.length; i++)
        TransferFile(
          index: i,
          name: files[i].$1,
          size: files[i].$2,
          phase: phase,
          heldHoursLeft: heldHoursLeft,
          doneBytes: files.length == 1 ? done : files[i].$2,
        ),
    ],
    route: route,
    doneBytes: done,
    totalBytes: total,
    createdAt: at,
    updatedAt: at,
    live: !phase.isFinished,
  );
}

/// The mockup's Chats: two saved devices, three people with recent files, and
/// one contact whose key changed.
List<Contact> sampleContacts() => [
  FakeEngine.contact('sam.mac', isMine: true),
  FakeEngine.contact('sam.iphone', isMine: true, online: false),
  FakeEngine.contact('elena.lens'),
  FakeEngine.contact('amina.k', online: false),
  FakeEngine.contact('chen'),
  FakeEngine.contact('noor', status: ContactStatus.keyChanged, online: false),
];

List<Transfer> sampleTransfers() => [
  _send(
    't1',
    'chen',
    direction: TransferDirection.outgoing,
    phase: TransferPhase.delivered,
    files: [('build_v4.2.apk', 48 * _mb)],
    at: DateTime(2026, 11, 10, 9, 30),
  ),
  _send(
    't2',
    'amina.k',
    direction: TransferDirection.outgoing,
    phase: TransferPhase.held,
    heldHoursLeft: 21,
    route: TransferRoute.held,
    files: [
      ('Contract_draft.pdf', 2 * _mb),
      ('Floor_plan.dwg', 12 * _mb),
      ('Photos.zip', 80 * _mb),
    ],
    at: DateTime(2026, 11, 14, 14, 2),
  ),
  _send(
    't3',
    'elena.lens',
    direction: TransferDirection.incoming,
    phase: TransferPhase.receiving,
    files: [('Design_System_v3.fig', 180 * _mb)],
    doneBytes: 115 * _mb,
    at: testNow,
  ),
];

FakeEngine sampleEngine() =>
    registeredEngine(contacts: sampleContacts(), transfers: sampleTransfers());
