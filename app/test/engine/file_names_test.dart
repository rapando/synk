import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/file_names.dart';
import 'package:synk/platform/file_picker.dart';
import 'package:synk/state/pending_sends.dart';

void main() {
  test('names split at the last dot like the engine', () {
    expect(splitFileName('Holiday.jpg'), (stem: 'Holiday', extension: '.jpg'));
    expect(splitFileName('a.tar.gz'), (stem: 'a.tar', extension: '.gz'));
    expect(splitFileName('Makefile'), (stem: 'Makefile', extension: ''));
    expect(splitFileName('.bashrc'), (stem: '', extension: '.bashrc'));
  });

  test('stems are checked', () {
    expect(checkFileNameStem('Holiday', '.jpg'), isNull);
    expect(checkFileNameStem('  Holiday ', '.jpg'), isNull);
    expect(checkFileNameStem('', '.jpg'), FileNameProblem.empty);
    expect(checkFileNameStem('   ', '.jpg'), FileNameProblem.empty);
    expect(checkFileNameStem('a/b', '.jpg'), FileNameProblem.invalid);
    expect(checkFileNameStem(r'a\b', '.jpg'), FileNameProblem.invalid);
    expect(checkFileNameStem('a\nb', '.jpg'), FileNameProblem.invalid);
    expect(checkFileNameStem('a\u0000b', ''), FileNameProblem.invalid);
    expect(checkFileNameStem('..', ''), FileNameProblem.invalid);
    expect(checkFileNameStem('..', '.jpg'), isNull);
    // 255 bytes in all is fine, 256 is not; multi-byte characters count by
    // their bytes.
    expect(checkFileNameStem('a' * 251, '.jpg'), isNull);
    expect(checkFileNameStem('a' * 252, '.jpg'), FileNameProblem.tooLong);
    expect(checkFileNameStem('é' * 126, '.jpg'), FileNameProblem.tooLong);
  });

  test('a picked file keeps its extension when renamed', () {
    const f = PickedFile(path: '/p/IMG_1.jpg', name: 'IMG_1.jpg', size: 3);
    expect(f.sendNameOrNull, isNull);
    final r = f.renamed(' Holiday ');
    expect(r.sendName, 'Holiday.jpg');
    expect(r.sendNameOrNull, 'Holiday.jpg');
    expect(r.extension, '.jpg');
    expect(r.problem, isNull);
    expect(f.renamed('IMG_1').sendNameOrNull, isNull);
    expect(f.renamed('').problem, FileNameProblem.empty);
  });

  test('a send waiting for Wi-Fi keeps the chosen names', () {
    final send = PendingSend(
      peer: 'bob',
      paths: const ['/p/IMG_1.jpg', '/p/b.txt'],
      names: const ['Holiday.jpg', 'b.txt'],
      sendAs: const ['Holiday.jpg', null],
      totalBytes: 9,
      queuedAt: DateTime.fromMillisecondsSinceEpoch(5),
    );
    final back = PendingSend.fromJson(send.toJson())!;
    expect(back.sendAs, ['Holiday.jpg', null]);
    expect(back.names, ['Holiday.jpg', 'b.txt']);
  });
}
