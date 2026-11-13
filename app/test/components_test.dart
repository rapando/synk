import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/components/components.dart';
import 'package:synk/gallery/gallery_samples.dart';
import 'package:synk/gallery/gallery_screen.dart';
import 'package:synk/theme/tokens.dart';

import 'support/host.dart';

void main() {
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
          find.byType(SynkProgressBar),
          key.state.showsProgress ? findsOneWidget : findsNothing,
        );
      });
    }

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
}
