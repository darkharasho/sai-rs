import 'dart:convert';
import 'dart:math';

import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/files/buffer_text.dart';
import 'package:sai_rs/files/edit_ops.dart';

/// Apply [edits] in order to [s] (UTF-8 byte ranges).
String applyAll(String s, List<BufferEdit> edits) {
  final t = BufferText(s);
  expect(t.apply(edits), isTrue, reason: '$edits on ${jsonEncode(s)}');
  return t.text;
}

/// A random edit of [s] on char boundaries.
BufferEdit randomEdit(Random r, String s) {
  final runes = s.runes.toList();
  int byteAt(int i) => utf8.encode(String.fromCharCodes(runes.take(i))).length;
  final a = r.nextInt(runes.length + 1);
  final b = a + r.nextInt(min(4, runes.length - a) + 1);
  const pieces = ['x', 'é', '😀', '\n', 'ab', ''];
  final text = pieces[r.nextInt(pieces.length)];
  return BufferEdit(byteAt(a), byteAt(b), text);
}

void main() {
  test('transform_moves_past_or_refuses', () {
    // The computer inserted before the phone's edit: the phone's moves.
    var t = transformEdits(
      [const BufferEdit(0, 0, 'ab')],
      [const BufferEdit(3, 4, 'X')],
    )!;
    expect(t.local.single.start, 5);
    expect(t.remote.single.start, 0);
    // After it: the computer's moves past the phone's.
    t = transformEdits(
      [const BufferEdit(6, 6, 'ab')],
      [const BufferEdit(1, 3, '')],
    )!;
    expect(t.remote.single.start, 4);
    expect(t.local.single.start, 1);
    // Two insertions at one place keep the computer's first.
    t = transformEdits(
      [const BufferEdit(2, 2, 'C')],
      [const BufferEdit(2, 2, 'P')],
    )!;
    expect(t.remote.single.start, 2);
    expect(applyAll('abCcd', t.local), 'abCPcd');
    // Overlap: refused.
    expect(
      transformEdits(
        [const BufferEdit(1, 3, '')],
        [const BufferEdit(2, 2, 'x')],
      ),
      isNull,
    );
  });

  test('transform_converges_on_random_edits', () {
    final r = Random(7);
    var through = 0;
    for (var i = 0; i < 3000; i++) {
      final base = ['', 'abc', 'é😀\nxy', 'line\nline\n', 'a中b😀c\n'][i % 5];
      final remote = <BufferEdit>[];
      var s1 = base;
      for (var k = r.nextInt(3); k >= 0; k--) {
        final e = randomEdit(r, s1);
        remote.add(e);
        s1 = applyAll(s1, [e]);
      }
      final local = <BufferEdit>[];
      var s2 = base;
      for (var k = r.nextInt(3); k >= 0; k--) {
        final e = randomEdit(r, s2);
        local.add(e);
        s2 = applyAll(s2, [e]);
      }
      final t = transformEdits(remote, local);
      if (t == null) continue;
      through++;
      // Both orders give one text.
      expect(applyAll(s1, t.local), applyAll(s2, t.remote));
    }
    expect(through, greaterThan(500));
  });

  test('diff_edit_and_merge', () {
    expect(diffEdit('abd\n', 'abc!\n')!.start, 2);
    expect(applyAll('abd\n', [diffEdit('abd\n', 'abc!\n')!]), 'abc!\n');
    expect(diffEdit('same', 'same'), isNull);
    // Never splits an emoji.
    final e = diffEdit('a😀b', 'a😁b')!;
    expect(applyAll('a😀b', [e]), 'a😁b');
    expect((e.start, e.end), (1, 5));
    // Typing on, and backspacing over it.
    var m = mergeEdits(
      const BufferEdit(3, 3, 'ab'),
      const BufferEdit(5, 5, 'c'),
    )!;
    expect((m.start, m.end, m.text), (3, 3, 'abc'));
    m = mergeEdits(m, const BufferEdit(5, 6, ''))!;
    expect((m.start, m.end, m.text), (3, 3, 'ab'));
    m = mergeEdits(const BufferEdit(3, 3, 'é'), const BufferEdit(3, 5, ''))!;
    expect(m.text, '');
    expect(
      mergeEdits(const BufferEdit(3, 3, 'ab'), const BufferEdit(9, 9, 'c')),
      isNull,
    );
  });

  test('offsets_and_slices', () {
    final t = BufferText('aé😀b\n中x\nend');
    expect(t.offsetAt((0, 2)), 3);
    // Inside the emoji's pair: before it.
    expect(t.offsetAt((0, 3)), 3);
    expect(t.offsetAt((1, 1)), 12);
    expect(t.positionAt(12), (1, 1));
    expect(t.positionAt(4), (0, 2));
    expect(t.slice(1, 12), 'é😀b\n中');
    expect(t.slice(1, 2), isNull);
    final c = t.copy();
    c.apply([const BufferEdit(0, 1, 'Z')]);
    expect(t.line(0), 'aé😀b');
    expect(c.line(0), 'Zé😀b');
    expect(shiftOffset(5, [const BufferEdit(0, 0, 'ab')]), 7);
    expect(shiftOffset(5, [const BufferEdit(2, 8, 'x')]), 3);
  });

  test('diff_edits_keep_far_changes_apart', () {
    final from = [for (var i = 0; i < 300; i++) 'line $i\n'].join();
    final to = from
        .replaceFirst('line 10\n', 'LINE 10\n')
        .replaceFirst('line 250\n', 'line 250\nnew\n');
    final edits = diffEdits(from, to);
    expect(edits, hasLength(2));
    expect(applyAll(from, edits), to);
    // A phone edit between them moves past both.
    final at = utf8Length(from, from.indexOf('line 200'));
    final tr = transformEdits(edits, [BufferEdit(at, at, 'X')])!;
    expect(applyAll(to, tr.local), to.replaceFirst('line 200', 'Xline 200'));
    expect(diffEdits(from, from), isEmpty);
    // Within a changed line, just the characters that differ.
    final one = diffEdits('${'a' * 50}\nb\n', '${'a' * 20}X${'a' * 30}\nb\n');
    expect(one, hasLength(1));
    expect([one.single.start, one.single.end, one.single.text], [20, 20, 'X']);
    expect(applyAll('', diffEdits('', 'a\nb')), 'a\nb');
    expect(applyAll('a\nb', diffEdits('a\nb', '')), '');
  });

  test('diff_in_background_matches', () async {
    const from = 'a\nb\nc\n';
    const to = 'a\nB\nc\nd\n';
    final r = await diffInBackground([from, 'a\n'], to);
    expect(applyAll(from, r[0]), to);
    expect(applyAll('a\n', r[1]), to);
  });

  test('diff_edits_turn_one_text_into_another', () {
    final r = Random(7);
    const words = ['a\n', 'b\n', 'é\n', '😀\n', 'cc\n', 'd', '\n'];
    String text(int n) =>
        [for (var i = 0; i < n; i++) words[r.nextInt(words.length)]].join();
    for (var i = 0; i < 2000; i++) {
      final a = text(r.nextInt(30));
      final b = r.nextBool() ? text(r.nextInt(30)) : _mutate(r, a);
      expect(applyAll(a, diffEdits(a, b)), b, reason: '$a -> $b');
    }
  });
}

/// [s] with a few lines changed, added or dropped.
String _mutate(Random r, String s) {
  final lines = s.split('\n');
  for (var k = 0; k < 3; k++) {
    final i = r.nextInt(lines.length + 1);
    switch (r.nextInt(3)) {
      case 0:
        lines.insert(i, 'new$k');
      case 1:
        if (i < lines.length) lines.removeAt(i);
      default:
        if (i < lines.length) lines[i] = '${lines[i]}!';
    }
  }
  return lines.join('\n');
}
