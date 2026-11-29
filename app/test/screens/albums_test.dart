import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/engine/fake_engine.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/platform/file_picker.dart';
import 'package:synk/screens/album_screen.dart';

import '../support/album_fixtures.dart';
import '../support/app_host.dart';
import '../support/conversation_fixtures.dart';
import '../support/fixtures.dart';
import '../support/screen_helpers.dart';

void main() {
  group('name order', () {
    test('natural and case-insensitive', () {
      final names = ['IMG_10.jpg', 'img_2.jpg', 'Zed', 'apple', 'IMG_1.jpg'];
      names.sort(compareFileNames);
      expect(names, ['apple', 'IMG_1.jpg', 'img_2.jpg', 'IMG_10.jpg', 'Zed']);
    });

    test('albumFiles ignores date and sender, and merges fan-out copies', () {
      final state = EngineState(transfers: familyFiles());
      final rows = state.albumFiles('fam');
      expect(
        [for (final r in rows) r.file.name],
        [
          'Apple_pie.txt',
          'birthday.mp4', // once, though sent to two people
          'IMG_2.jpg',
          'IMG_10.jpg',
          'Recipe.pdf',
        ],
      );
      expect(rows[1].sender, isNull);
      expect(rows[2].sender, 'mum');
    });

    test('a copy still moving wins over a finished one', () {
      final moving = send16(
        'm',
        'dad',
        direction: TransferDirection.outgoing,
        phase: TransferPhase.sending,
        files: [('a.txt', 10)],
        at: testNow,
        albumId: 'fam',
        albumOnly: true,
      );
      final done = send16(
        'd',
        'mum',
        direction: TransferDirection.outgoing,
        phase: TransferPhase.delivered,
        files: [('a.txt', 10)],
        at: testNow,
        albumId: 'fam',
      );
      final rows = EngineState(transfers: [done, moving]).albumFiles('fam');
      expect(rows, hasLength(1));
      expect(rows.single.file.phase, TransferPhase.sending);
    });
  });

  group('Chats', () {
    testWidgets('pinned albums join My devices, others get Albums', (
      tester,
    ) async {
      await pumpApp(tester, albumsEngine());
      expect(find.text('MY DEVICES'), findsOneWidget);
      expect(find.text('ALBUMS'), findsOneWidget);
      expect(find.text('Family'), findsOneWidget);
      expect(find.text('3 people · 0 files'), findsNWidgets(2));
      expect(find.text('2 people · 0 files'), findsOneWidget);
      final y = (String t) => tester.getTopLeft(find.text(t)).dy;
      expect(y('@sam.mac'), lessThan(y('Family')));
      expect(y('Trip to Lisbon'), lessThan(y('ALBUMS')));
      expect(y('ALBUMS'), lessThan(y('Recipes')));
      expect(y('Recipes'), lessThan(y('PEOPLE')));
      expect(find.text('Pinned'), findsNWidgets(2));
      expect(find.text('New album'), findsOneWidget);
    });

    testWidgets('no albums: only the New album row', (tester) async {
      await pumpApp(tester, sampleEngine());
      expect(find.text('ALBUMS'), findsOneWidget);
      expect(find.text('New album'), findsOneWidget);
    });

    testWidgets('a third pin is refused with a message', (tester) async {
      final engine = albumsEngine();
      await pumpApp(tester, engine);
      await tester.longPress(find.text('Recipes'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Pin'));
      await tester.pumpAndSettle();
      expect(find.text('You can pin up to 2 albums'), findsOneWidget);
      expect(engine.state.album('rec')!.pinned, isFalse);
    });

    testWidgets('unpin, then the other can be pinned', (tester) async {
      final engine = albumsEngine();
      await pumpApp(tester, engine);
      await tester.longPress(find.text('Family'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Unpin'));
      await tester.pumpAndSettle();
      await tester.longPress(find.text('Recipes'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Pin'));
      await tester.pumpAndSettle();
      expect(engine.state.album('rec')!.pinned, isTrue);
      expect(engine.state.album('fam')!.pinned, isFalse);
    });

    testWidgets('the owner sees Delete for everyone', (tester) async {
      final engine = albumsEngine();
      await pumpApp(tester, engine);
      await tester.longPress(find.text('Recipes'));
      await tester.pumpAndSettle();
      expect(find.text('Leave album'), findsNothing);
      await tester.tap(find.text('Delete for everyone'));
      await tester.pumpAndSettle();
      expect(engine.state.albums.map((a) => a.id), isNot(contains('rec')));
    });

    testWidgets('a member sees Leave album', (tester) async {
      final engine = registeredEngine(
        contacts: [FakeEngine.contact('mum')],
        albums: [
          album('x', 'Mum’s album', ['mum'], owner: 'mum'),
        ],
      );
      await pumpApp(tester, engine);
      await tester.longPress(find.text('Mum’s album'));
      await tester.pumpAndSettle();
      expect(find.text('Delete for everyone'), findsNothing);
      expect(find.text('Rename'), findsNothing);
      expect(find.text('Leave album'), findsOneWidget);
    });

    testWidgets('New album: name, people, Create', (tester) async {
      final engine = albumsEngine();
      await pumpApp(tester, engine);
      await tester.tap(find.text('New album'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(EditableText), 'Weekend');
      await tester.pumpAndSettle();
      await tester.tap(find.text('@dad').last);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Create'));
      await tester.pumpAndSettle();
      final created = engine.state.albums.last;
      expect(created.name, 'Weekend');
      expect(created.members, ['sam.pixel', 'dad']);
    });

    testWidgets('Create is off until the album has a name', (tester) async {
      final engine = albumsEngine();
      await pumpApp(tester, engine);
      await tester.tap(find.text('New album'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Create'));
      await tester.pumpAndSettle();
      expect(engine.calls, isNot(contains(startsWith('createAlbum'))));
    });
  });

  group('Album screen', () {
    testWidgets('empty', (tester) async {
      await pumpApp(tester, albumsEngine());
      await tester.tap(find.text('Family'));
      await tester.pumpAndSettle();
      expect(find.byType(AlbumScreen), findsOneWidget);
      expect(find.text('3 people'), findsOneWidget);
      expect(find.text('No files yet'), findsOneWidget);
      expect(find.text('Add files'), findsOneWidget);
    });

    testWidgets('files A to Z, once each, from whom and state', (tester) async {
      await pumpApp(tester, albumsEngine(transfers: familyFiles()));
      expect(find.text('3 people · 5 files'), findsOneWidget);
      await tester.tap(find.text('Family'));
      await tester.pumpAndSettle();
      double y(String t) => tester.getTopLeft(find.text(t)).dy;
      final order = [
        'Apple_pie.txt',
        'birthday.mp4',
        'IMG_2.jpg',
        'IMG_10.jpg',
        'Recipe.pdf',
      ];
      for (var i = 0; i < order.length - 1; i++) {
        expect(y(order[i]), lessThan(y(order[i + 1])), reason: order[i]);
      }
      expect(find.text('birthday.mp4'), findsOneWidget);
      expect(find.textContaining('from you · Delivered'), findsOneWidget);
      expect(find.textContaining('from @mum · Saved'), findsNWidgets(3));
      expect(find.textContaining('from @dad · Receiving'), findsOneWidget);
    });

    testWidgets('Add files sends into the album', (tester) async {
      final engine = albumsEngine();
      final harness = await pumpApp(tester, engine);
      await tester.tap(find.text('Family'));
      await tester.pumpAndSettle();
      harness.nextPick = const [
        PickedFile(path: '/p/Zoo.jpg', name: 'Zoo.jpg', size: 5000),
      ];
      await tester.tap(find.text('Add files'));
      await tester.pumpAndSettle();
      final rows = engine.state.albumFiles('fam');
      expect([for (final r in rows) r.file.name], ['Zoo.jpg']);
      // Fan-out: a visible send to one member, a hidden copy to the other.
      final copies = engine.state.transfers
          .where((t) => t.albumId == 'fam')
          .toList();
      expect(copies, hasLength(2));
      expect(copies.where((t) => t.albumOnly), hasLength(1));
    });

    testWidgets('desktop: opens in the right pane', (tester) async {
      await pumpApp(tester, albumsEngine(), size: desktopSize);
      await tester.tap(find.text('Family'));
      await tester.pumpAndSettle();
      expect(find.byType(AlbumScreen), findsOneWidget);
      expect(find.text('3 people'), findsOneWidget);
    });
  });

  group('Composer chip', () {
    final pick = [
      const PickedFile(path: '/p/a.jpg', name: 'a.jpg', size: 4000),
    ];

    testWidgets('only when an album is shared with the person', (tester) async {
      final harness = await pumpApp(tester, albumsEngine());
      // Dad shares Family; Ada shares Trip and Recipes; sam.mac shares none.
      await openChatWith(tester, 'sam.mac');
      harness.nextPick = pick;
      await tester.tap(find.bySemanticsLabel('Attach files'));
      await tester.pumpAndSettle();
      expect(find.text('Add a note'), findsOneWidget);
      expect(find.text('Add to album'), findsNothing);
    });

    testWidgets('choose, show, clear, send with the album', (tester) async {
      final engine = albumsEngine();
      final harness = await pumpApp(tester, engine);
      await openChatWith(tester, 'dad');
      harness.nextPick = pick;
      await tester.tap(find.bySemanticsLabel('Attach files'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Add to album'));
      await tester.pumpAndSettle();
      expect(find.text('Trip to Lisbon'), findsNothing); // Dad is not in it
      await tester.tap(find.text('Family'));
      await tester.pumpAndSettle();
      expect(find.text('Album: Family'), findsOneWidget);

      await tester.tap(find.bySemanticsLabel('Remove album'));
      await tester.pumpAndSettle();
      expect(find.text('Add to album'), findsOneWidget);

      await tester.tap(find.text('Add to album'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Family'));
      await tester.pumpAndSettle();
      await tester.tap(find.bySemanticsLabel('Send'));
      await tester.pumpAndSettle();
      final sent = engine.state.transfers.where((t) => t.albumId == 'fam');
      // Dad's own send plus the hidden copy for Mum.
      expect(sent.map((t) => (t.peer, t.albumOnly)), [
        ('dad', false),
        ('mum', true),
      ]);
    });

    testWidgets('fan-out copies stay out of other conversations', (
      tester,
    ) async {
      final engine = albumsEngine(transfers: familyFiles());
      await pumpApp(tester, engine);
      // The copy to Dad is album-only: Dad's chat shows only his own send.
      expect(engine.state.withPeer('dad').map((t) => t.id), ['f4']);
      await openChatWith(tester, 'dad');
      expect(find.text('Recipe.pdf'), findsOneWidget);
      expect(find.text('birthday.mp4'), findsNothing);
    });
  });
}
