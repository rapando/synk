import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';

import 'app_host.dart';
import 'conversation_fixtures.dart';

final _at = DateTime(2026, 11, 14, 9);

Album album(
  String id,
  String name,
  List<String> members, {
  bool pinned = false,
  String owner = 'sam.pixel',
}) => Album(
  id: id,
  name: name,
  owner: owner,
  members: ['sam.pixel', ...members],
  pinned: pinned,
  createdAt: _at,
);

/// Me (@sam.pixel), my Mac, Mum, Dad and Ada, with Family and Trip pinned
/// and Recipes not.
FakeEngine albumsEngine({List<Transfer> transfers = const []}) =>
    registeredEngine(
      contacts: [
        FakeEngine.contact('sam.mac', isMine: true),
        FakeEngine.contact('mum'),
        FakeEngine.contact('dad', online: false),
        FakeEngine.contact('ada'),
      ],
      albums: [
        album('fam', 'Family', ['mum', 'dad'], pinned: true),
        album('trip', 'Trip to Lisbon', ['mum', 'ada'], pinned: true),
        album('rec', 'Recipes', ['ada']),
      ],
      transfers: [
        send16(
          'a1',
          'mum',
          direction: TransferDirection.incoming,
          phase: TransferPhase.saved,
          files: [('IMG_0412.jpg', 4 * mb)],
          at: DateTime(2026, 11, 14, 14, 2),
        ),
        ...transfers,
      ],
    );

/// Files in the Family album: names out of order, in different cases and
/// numbers, one sent by me to two people (a visible send and a fan-out copy).
List<Transfer> familyFiles() => [
  send16(
    'f1',
    'mum',
    direction: TransferDirection.incoming,
    phase: TransferPhase.saved,
    files: [('IMG_10.jpg', 3 * mb), ('IMG_2.jpg', 3 * mb)],
    at: DateTime(2026, 11, 14, 10),
    albumId: 'fam',
  ),
  send16(
    'f2',
    'mum',
    direction: TransferDirection.outgoing,
    phase: TransferPhase.delivered,
    files: [('birthday.mp4', 220 * mb)],
    at: DateTime(2026, 11, 14, 11),
    albumId: 'fam',
  ),
  send16(
    'f3',
    'dad',
    direction: TransferDirection.outgoing,
    phase: TransferPhase.delivered,
    files: [('birthday.mp4', 220 * mb)],
    at: DateTime(2026, 11, 14, 11),
    albumId: 'fam',
    albumOnly: true,
  ),
  send16(
    'f4',
    'dad',
    direction: TransferDirection.incoming,
    phase: TransferPhase.receiving,
    files: [('Recipe.pdf', 2 * mb)],
    doneBytes: 1 * mb,
    at: DateTime(2026, 11, 14, 12),
    albumId: 'fam',
  ),
  send16(
    'f5',
    'mum',
    direction: TransferDirection.incoming,
    phase: TransferPhase.saved,
    files: [('Apple_pie.txt', 1 * mb)],
    at: DateTime(2026, 11, 14, 13),
    albumId: 'fam',
  ),
];
