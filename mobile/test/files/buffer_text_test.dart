import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/files/buffer_text.dart';

/// The protocol's fixtures (`crates/link/fixtures/v1`), from `mobile/`.
final fixtures = Directory('../crates/link/fixtures/v1');

Map<String, Object?> fixture(String name) =>
    (jsonDecode(File('${fixtures.path}/$name.json').readAsStringSync())
            as Map<String, Object?>)['data']!
        as Map<String, Object?>;

void main() {
  test('fixture_edit_applies', () {
    final snap = fixture('ev_buffer_snapshot');
    final t = BufferText(snap['text']! as String);
    expect(t.lineCount, snap['lines']);
    final edits = BufferEdit.listFrom(fixture('ev_buffer_edits')['edits'])!;
    expect(t.apply(edits), isTrue);
    expect(t.line(1), '    run("there");');
    expect(t.text, 'fn main() {\n    run("there");\n}\n');
    expect(t.lineCount, 4);
  });

  test('byte_offsets_cross_multibyte_chars', () {
    // é is 2 bytes, 😀 is 4 bytes (2 UTF-16 units), 中 is 3.
    final t = BufferText('aé😀b\n中x\nend');
    final bytes = utf8.encode('aé😀b\n中x\nend');
    expect(t.byteLength, bytes.length);
    // Replace "😀b\n中" (bytes 3..12) with "Z".
    expect(t.apply([const BufferEdit(3, 12, 'Z')]), isTrue);
    expect(t.text, 'aéZx\nend');
    expect(t.lineCount, 2);
    expect(t.byteLength, utf8.encode(t.text).length);
    // A range inside a char, or past the end, is refused unchanged.
    expect(t.apply([const BufferEdit(2, 2, '?')]), isFalse);
    expect(t.apply([const BufferEdit(0, 99, '')]), isFalse);
    expect(t.text, 'aéZx\nend');
  });

  test('edits_split_and_join_lines', () {
    final t = BufferText('one\ntwo\nthree\n');
    expect(t.lineCount, 4);
    expect(t.apply([const BufferEdit(4, 7, 'a\nb\nc')]), isTrue);
    expect(t.text, 'one\na\nb\nc\nthree\n');
    expect(t.lineCount, 6);
    // Join: remove the line feeds around "b".
    expect(t.apply([const BufferEdit(5, 8, '')]), isTrue);
    expect(t.text, 'one\nac\nthree\n');
    // Whole replacement, as a disk change sends it.
    expect(t.apply([BufferEdit(0, t.byteLength, 'x')]), isTrue);
    expect(t.text, 'x');
    expect(t.lineCount, 1);
    // Several edits apply in order, each to the text before it.
    expect(
      t.apply(const [BufferEdit(1, 1, '\ny'), BufferEdit(0, 1, 'z')]),
      isTrue,
    );
    expect(t.text, 'z\ny');
  });

  test('edits_report_changed_lines', () {
    final t = BufferText('a\nb\nc\nd');
    final changes = <LineChange>[];
    t.apply([const BufferEdit(2, 3, 'B\nB2')], onChange: changes.add);
    expect(changes.single.first, 1);
    expect(changes.single.removed, 1);
    expect(changes.single.added, 2);
  });

  test('char_columns_to_utf16', () {
    const line = 'a😀b😀c';
    expect(charToUtf16(line, 0), 0);
    expect(charToUtf16(line, 1), 1);
    expect(charToUtf16(line, 2), 3);
    expect(charToUtf16(line, 3), 4);
    expect(charToUtf16(line, 5), 7);
    expect(charToUtf16(line, 99), line.length);
    expect(charToUtf16('plain', 3), 3);
  });

  test('crlf_lines_keep_their_text', () {
    final t = BufferText('a\r\nb\r\n');
    expect(t.lineCount, 3);
    expect(t.line(0), 'a\r');
    expect(t.text, 'a\r\nb\r\n');
  });

  test('big_text_indexes_fast', () {
    final big = List.generate(50000, (i) => 'line $i of the file').join('\n');
    final sw = Stopwatch()..start();
    final t = BufferText(big);
    expect(t.lineCount, 50000);
    // An edit near the end touches only its line.
    final at = t.byteLength - 2;
    expect(t.apply([BufferEdit(at, at, 'X')]), isTrue);
    expect(t.line(49999), 'line 49999 of the fiXle');
    expect(sw.elapsedMilliseconds, lessThan(1000));
  });
}
