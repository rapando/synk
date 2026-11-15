import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:synk/components/file_bubble.dart';
import 'package:synk/components/file_item.dart';
import 'package:synk/l10n/app_localizations.dart';
import 'package:synk/engine/models.dart';
import 'package:synk/engine/native_engine.dart';
import 'package:synk/engine/ui_mapping.dart';

Transfer _transfer(List<TransferFile> files, {String? note}) => Transfer(
  id: 't',
  peer: 'bob',
  direction: TransferDirection.incoming,
  status: const TransferStatus(phase: TransferPhase.receiving),
  files: files,
  note: note,
  doneBytes: 0,
  totalBytes: 0,
  createdAt: DateTime(2026),
  updatedAt: DateTime(2026),
  live: true,
);

TransferFile _file(int i, TransferPhase phase, {int done = 0, int? held}) =>
    TransferFile(
      index: i,
      name: 'f$i',
      size: 100,
      phase: phase,
      doneBytes: done,
      heldHoursLeft: held,
    );

void main() {
  test('Held shows the engine hours, and "< 1 h left" under half an hour', () {
    final l10n = lookupAppLocalizations(const Locale('en'));
    String label(int hours) => FileBubble.stateLabel(
      l10n,
      FileItem(
        name: 'a',
        direction: FileDirection.outgoing,
        state: FileState.held(hours),
        totalBytes: 1,
      ),
    );
    // The hours come from synk_core::held_hours_left (at most 24).
    expect(label(24), 'Held · 24 h left');
    expect(label(1), 'Held · 1 h left');
    expect(label(0), 'Held · < 1 h left');
  });

  test('every engine phase maps to the SPEC component state', () {
    expect(fileStateOf(TransferPhase.sending), FileState.sending);
    expect(fileStateOf(TransferPhase.receiving), FileState.receiving);
    expect(fileStateOf(TransferPhase.paused), FileState.paused);
    expect(
      fileStateOf(TransferPhase.held, heldHoursLeft: 21),
      const FileState.held(21),
    );
    expect(fileStateOf(TransferPhase.delivered), FileState.delivered);
    expect(fileStateOf(TransferPhase.saved), FileState.saved);
    expect(fileStateOf(TransferPhase.expired), FileState.expired);
    expect(fileStateOf(TransferPhase.failed), FileState.failed);
    expect(fileStateOf(TransferPhase.cancelled), FileState.cancelled);
  });

  test('a send becomes one file item per file', () {
    final t = _transfer([
      _file(0, TransferPhase.saved, done: 100),
      _file(1, TransferPhase.receiving, done: 40),
      _file(2, TransferPhase.cancelled),
    ], note: 'hi');
    final items = t.toFileItems(timeLeft: const Duration(seconds: 3));
    expect(items, hasLength(3));
    expect(items[0].state, FileState.saved);
    expect(items[0].note, isNull);
    expect(items[0].timeLeft, isNull);
    expect(items[1].direction, FileDirection.incoming);
    expect(items[1].progress, closeTo(0.4, 1e-9));
    expect(items[1].timeLeft, const Duration(seconds: 3));
    expect(items[1].note, isNull);
    // The note goes under the last file of the send.
    expect(items[2].state, FileState.cancelled);
    expect(items[2].note, 'hi');
  });

  test('generated bridge enums map onto the Dart models by name', () {
    for (final check in nativeEnumChecks.entries) {
      expect(check.value, returnsNormally, reason: check.key);
    }
  });
}
