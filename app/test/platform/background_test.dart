import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' show Locale;
import 'package:synk/engine/models.dart';
import 'package:synk/l10n/app_localizations.dart';
import 'package:synk/platform/background.dart';
import 'package:synk/platform/synk_platform.dart';

import '../support/app_host.dart';
import '../support/conversation_fixtures.dart';

void main() {
  final l10n = lookupAppLocalizations(const Locale('en'));
  const out = TransferDirection.outgoing;
  const into = TransferDirection.incoming;

  Transfer t(
    String id,
    TransferDirection d,
    TransferPhase phase, {
    List<(String, int)> files = const [('a.bin', 100 * mb)],
    int? done,
    PauseKind pause = PauseKind.none,
    TransferRoute route = TransferRoute.direct,
  }) => send16(
    id,
    'elena.lens',
    direction: d,
    phase: phase,
    files: files,
    doneBytes: done,
    pause: pause,
    route: route,
    at: testNow,
  );

  test('only moving sends and waiting held downloads keep it alive', () {
    expect(keepsBackgroundAlive(t('1', out, TransferPhase.sending)), isTrue);
    expect(keepsBackgroundAlive(t('2', into, TransferPhase.receiving)), isTrue);
    expect(
      keepsBackgroundAlive(
        t(
          '3',
          into,
          TransferPhase.paused,
          pause: PauseKind.offline,
          route: TransferRoute.held,
        ),
      ),
      isTrue,
    );
    expect(
      keepsBackgroundAlive(
        t(
          '4',
          into,
          TransferPhase.paused,
          pause: PauseKind.user,
          route: TransferRoute.held,
        ),
      ),
      isFalse,
    );
    expect(
      keepsBackgroundAlive(
        t('5', out, TransferPhase.paused, pause: PauseKind.offline),
      ),
      isFalse,
    );
    expect(keepsBackgroundAlive(t('6', out, TransferPhase.held)), isFalse);
    expect(keepsBackgroundAlive(t('7', into, TransferPhase.saved)), isFalse);
  });

  test('idle when nothing moves', () {
    expect(
      backgroundStatusOf(l10n, [t('1', into, TransferPhase.saved)]),
      BackgroundStatus.idle,
    );
  });

  test('notification and menu-bar text', () {
    final s = backgroundStatusOf(l10n, [
      t(
        '1',
        out,
        TransferPhase.sending,
        files: [('a', 50 * mb), ('b', 50 * mb)],
        done: 41 * mb,
      ),
      t('2', into, TransferPhase.receiving, done: 12 * mb),
    ], speed: 94 * mb.toDouble());
    expect(s.active, isTrue);
    expect(s.title, 'Sending 2 files · 41%');
    expect(s.text, 'Receiving 1 file · 12%');
    expect(s.progress, 26);
    expect(s.menuTitle, '2 active · 94 MB/s');
    expect(s.labels.pauseAll, 'Pause all');
    expect(s.labels.open, 'Open Synk');
  });

  test('receiving only: one line, no speed when unknown', () {
    final s = backgroundStatusOf(l10n, [
      t('2', into, TransferPhase.receiving, done: 30 * mb),
    ]);
    expect(s.title, 'Receiving 1 file · 30%');
    expect(s.text, '');
    expect(s.menuTitle, '1 active');
  });

  test('the menu bar counts only moving sends', () {
    final held = t(
      '3',
      into,
      TransferPhase.paused,
      pause: PauseKind.offline,
      route: TransferRoute.held,
    );
    final paused = t('4', out, TransferPhase.paused, pause: PauseKind.user);
    final heldOut = t('5', out, TransferPhase.held);
    var s = backgroundStatusOf(l10n, [
      t('1', out, TransferPhase.sending),
      held,
      paused,
      heldOut,
    ]);
    expect(s.menuTitle, '1 active');
    // Nothing moving: a held download still keeps the exemption.
    s = backgroundStatusOf(l10n, [held, paused, heldOut]);
    expect(s.active, isTrue);
    expect(s.menuTitle, '3 waiting');
  });
}
