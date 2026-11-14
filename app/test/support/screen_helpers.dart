import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/app.dart';
import 'package:synk/components/components.dart';

/// Opens the chat with [username] from Chats.
Future<void> openChatWith(WidgetTester tester, String username) async {
  await tester.tap(find.text('@$username').first);
  await tester.pumpAndSettle();
}

Finder bubbleOf(String name) =>
    find.ancestor(of: find.text(name), matching: find.byType(FileBubble));

Finder trayFile(String name) =>
    find.byWidgetPredicate((w) => w is MiddleEllipsisText && w.text == name);

ProviderContainer containerOf(WidgetTester tester) =>
    ProviderScope.containerOf(tester.element(find.byType(SynkApp)));
