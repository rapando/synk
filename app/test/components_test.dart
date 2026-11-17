import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/components/components.dart';
import 'package:synk/gallery/gallery_samples.dart';
import 'package:synk/gallery/gallery_screen.dart';
import 'package:synk/theme/tokens.dart';

import 'support/host.dart';

void main() {
  restyleUnitTests();
  group('FileBubble wording', () {
    final cases = <FileItem, String>{
      GallerySamples.receiving: '115 of 180 MB · Receiving · 2 s left',
      GallerySamples.sending: '0.9 of 2.1 GB · Sending · 3 min left',
      GallerySamples.paused: '310 of 815 MB · Paused',
      GallerySamples.held: '2.1 MB · Held · 21 h left',
      GallerySamples.delivered: '420 MB · Delivered',
      GallerySamples.saved: '1.4 GB · Saved',
      GallerySamples.expired: '48 MB · Expired',
      GallerySamples.failed: '3.4 MB · Failed',
    };
    for (final MapEntry(:key, :value) in cases.entries) {
      testWidgets(key.state.runtimeType.toString(), (t) async {
        await t.pumpWidget(themed(Scaffold(body: GallerySamples.bubble(key))));
        expect(find.text(value, findRichText: true), findsOneWidget);
        expect(
          find.byWidgetPredicate(
            (w) => w is SynkFileTile && w.progress != null,
          ),
          key.state.showsProgress ? findsOneWidget : findsNothing,
        );
      });
    }

    testWidgets('a narrow bubble shortens the name, never the state', (
      t,
    ) async {
      const item = FileItem(
        name: 'e2e-9470-a-rather-long-file-name-from-the-test-run.bin',
        direction: FileDirection.outgoing,
        state: FileState.delivered,
        totalBytes: 52428800,
      );
      for (final width in [240.0, 140.0]) {
        await t.pumpWidget(
          themed(
            Scaffold(
              body: Center(
                child: SizedBox(
                  width: width,
                  child: FileBubble(item: item),
                ),
              ),
            ),
          ),
        );
        expect(t.takeException(), isNull);
        final name = t.widget<Text>(find.textContaining('…'));
        expect(name.data, startsWith('e2e'));
        expect(name.data, contains('…'));
        expect(name.data, endsWith('bin'));
        // The whole state word is laid out.
        final state = find.textContaining('Delivered', findRichText: true);
        expect(state, findsOneWidget);
        final paragraph = t.renderObject<RenderParagraph>(state);
        expect(paragraph.didExceedMaxLines, isFalse);
        expect(
          t.getSize(find.byType(FileBubble)).width,
          lessThanOrEqualTo(width),
        );
      }
    });

    testWidgets('a pane too narrow for the state word does not overflow', (
      t,
    ) async {
      await t.pumpWidget(
        themed(
          const Scaffold(
            body: Center(
              child: SizedBox(
                width: 90,
                child: FileBubble(
                  item: FileItem(
                    name: 'report.pdf',
                    direction: FileDirection.incoming,
                    state: FileState.delivered,
                    totalBytes: 1000,
                  ),
                ),
              ),
            ),
          ),
        ),
      );
      expect(t.takeException(), isNull);
    });

    testWidgets('expired offers Send again, failed offers Retry', (t) async {
      var sent = 0;
      var retried = 0;
      await t.pumpWidget(
        themed(
          Scaffold(
            body: Column(
              children: [
                FileBubble(
                  item: GallerySamples.expired,
                  onSendAgain: () => sent++,
                ),
                FileBubble(
                  item: GallerySamples.failed,
                  onRetry: () => retried++,
                ),
              ],
            ),
          ),
        ),
      );
      await t.tap(find.text('Send again'));
      await t.tap(find.text('Retry'));
      expect((sent, retried), (1, 1));
    });

    testWidgets('pause and resume controls are labelled', (t) async {
      await t.pumpWidget(
        themed(
          Scaffold(
            body: Column(
              children: [
                GallerySamples.bubble(GallerySamples.receiving),
                GallerySamples.bubble(GallerySamples.paused),
              ],
            ),
          ),
        ),
      );
      expect(find.bySemanticsLabel('Pause'), findsOneWidget);
      expect(find.bySemanticsLabel('Resume'), findsOneWidget);
    });
  });

  group('Gallery', () {
    for (final (name, size) in [
      ('phone', const Size(400, 900)),
      ('desktop', const Size(1280, 900)),
    ]) {
      testWidgets('meets tap-target and label guidelines at $name width', (
        t,
      ) async {
        t.view.physicalSize = size;
        t.view.devicePixelRatio = 1;
        addTearDown(t.view.reset);
        final handle = t.ensureSemantics();
        await t.pumpWidget(themed(const GalleryScreen()));
        await t.pumpAndSettle();
        await expectLater(t, meetsGuideline(iOSTapTargetGuideline));
        await expectLater(t, meetsGuideline(labeledTapTargetGuideline));
        handle.dispose();
      });
    }

    testWidgets('scaffold switches layout at the breakpoint', (t) async {
      Widget at(double width) => themed(
        Center(
          child: SizedBox(
            width: width,
            height: 400,
            child: SynkScaffold(
              currentTab: SynkTab.chats,
              onTabSelected: (_) {},
              chats: const Text('chats body'),
              transfers: const Text('transfers body'),
              you: const Text('you body'),
              sidebar: const Text('sidebar'),
            ),
          ),
        ),
      );
      t.view.physicalSize = const Size(1000, 600);
      t.view.devicePixelRatio = 1;
      addTearDown(t.view.reset);

      await t.pumpWidget(at(SynkSizes.desktopBreakpoint - 1));
      expect(find.text('sidebar'), findsNothing);
      expect(find.text('Transfers'), findsOneWidget);

      await t.pumpWidget(at(SynkSizes.desktopBreakpoint));
      expect(find.text('sidebar'), findsOneWidget);
      expect(find.text('chats body'), findsOneWidget);
      expect(find.text('Transfers'), findsNothing);
    });
  });

  test('middleEllipsis keeps the start and the end', () {
    const style = TextStyle(fontSize: 10);
    const name = 'Lisbon_2026_very_long_file_name_final.jpg';
    expect(middleEllipsis(name, style, 10000), name);
    final short = middleEllipsis(name, style, 120);
    expect(short, contains('…'));
    expect(short, startsWith('Lisbon'));
    expect(short, endsWith('.jpg'));
    expect(textWidth(short, style), lessThanOrEqualTo(120));
    expect(middleEllipsis(name, style, 0), '…');
  });
}

void restyleUnitTests() {
  group('restyle helpers', () {
    test('file extension labels', () {
      expect(fileExtensionLabel('Cinematic_Roll_04.mov'), 'MOV');
      expect(fileExtensionLabel('archive.tar.gz'), 'GZ');
      expect(fileExtensionLabel('README'), isNull);
      expect(fileExtensionLabel('notes.markdown'), isNull);
      expect(fileExtensionLabel('.hidden'), isNull);
    });

    test('an avatar tint is stable per name and ignores the @', () {
      expect(SynkAvatar.tintOf('elena.lens'), SynkAvatar.tintOf('@elena.lens'));
      expect(SynkColors.avatarTints, contains(SynkAvatar.tintOf('amina.k')));
    });
  });
}
