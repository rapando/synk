import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/platform/send_sources.dart';

import '../support/app_host.dart';
import '../support/conversation_fixtures.dart';
import '../support/fake_platform.dart';

void main() {
  setUp(() => SharedPreferences.setMockInitialValues({}));

  Transfer sent(String id, TransferPhase phase, {bool again = false}) => send16(
    id,
    'elena.lens',
    direction: TransferDirection.outgoing,
    phase: phase,
    files: const [('a.mov', 10)],
    canSendAgain: again,
    at: testNow,
  );

  test('macOS: bookmarks are kept per send and resolved at start', () async {
    final platform = FakeSynkPlatform();
    final sources = SendSources(platform: platform, macOS: true);
    await sources.sent('t1', ['/Users/sam/Movies/a.mov']);
    await sources.sentAgain('t1', 't2');

    // A new run: the stored bookmarks are resolved before the engine starts.
    final restarted = SendSources(platform: platform, macOS: true);
    expect(await restarted.restoreAccess(), 1);
    expect(platform.resolved, ['bm:/Users/sam/Movies/a.mov']);
    expect(platform.prunes, isEmpty);
  });

  test('entries end with the send, unless it can be sent again', () async {
    var now = testNow;
    final platform = FakeSynkPlatform();
    final sources = SendSources(
      platform: platform,
      macOS: false,
      clock: () => now,
    );
    await sources.sent('done', ['/c/1/a']);
    await sources.sent('failed', ['/c/2/b']);
    await sources.sent('young', ['/c/3/c']);
    await sources.record(SendSources.pendingKey(testNow), ['/c/4/d']);

    now = testNow.add(const Duration(hours: 1));
    await sources.sent('young', ['/c/3/c']);
    await sources.prune(
      [
        sent('done', TransferPhase.delivered),
        sent('failed', TransferPhase.failed, again: true),
      ],
      {SendSources.pendingKey(testNow)},
    );
    expect(await sources.snapshot(), {
      'failed': ['/c/2/b'],
      'young': ['/c/3/c'],
      SendSources.pendingKey(testNow): ['/c/4/d'],
    });
    expect(platform.prunes.single.release, {'/c/1/a'});
    expect(platform.prunes.single.keep, {'/c/2/b', '/c/3/c', '/c/4/d'});
  });
}
