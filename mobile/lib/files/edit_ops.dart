import 'dart:convert';
import 'dart:isolate';
import 'dart:math' as math;
import 'dart:typed_data';

import 'buffer_text.dart';

/// What [e] does to the text's UTF-8 length.
int editDelta(BufferEdit e) => utf8Length(e.text) - (e.end - e.start);

BufferEdit _shift(BufferEdit e, int by) =>
    by == 0 ? e : BufferEdit(e.start + by, e.end + by, e.text);

/// Two lists of edits made against the same text, each applied in order
/// (docs/link-protocol.md, `buffer.edit`): [remote], the computer's, and
/// [local], the phone's own. Returns the computer's moved past the
/// phone's (to apply to the phone's text) and the phone's moved past the
/// computer's (to send against the computer's new text), or null when
/// any two overlap.
///
/// The rule is the desktop's rebase, so the phone's guess is what the
/// desktop will do: an edit of the computer's that ends at or before one
/// of the phone's starts comes before it (two insertions at one place
/// keep the computer's first), one that starts at or after it ends comes
/// after it, and anything else overlaps.
({List<BufferEdit> remote, List<BufferEdit> local})? transformEdits(
  List<BufferEdit> remote,
  List<BufferEdit> local,
) {
  var cur = local;
  final out = <BufferEdit>[];
  for (var r in remote) {
    final next = <BufferEdit>[];
    for (final l in cur) {
      if (r.end <= l.start) {
        next.add(_shift(l, editDelta(r)));
      } else if (r.start >= l.end) {
        next.add(l);
        r = _shift(r, editDelta(l));
      } else {
        return null;
      }
    }
    out.add(r);
    cur = next;
  }
  return (remote: out, local: cur);
}

/// Offset [o] of a text after [edits] apply: past an edit before it,
/// at the end of one that replaced it, unmoved by an insertion right at
/// it.
int shiftOffset(int o, List<BufferEdit> edits) {
  for (final e in edits) {
    if (o <= e.start) continue;
    if (o >= e.end) {
      o += editDelta(e);
    } else {
      o = e.start + utf8Length(e.text);
    }
  }
  return o;
}

/// Whether two edit lists are the same edits.
bool sameEdits(List<BufferEdit> a, List<BufferEdit> b) {
  if (a.length != b.length) return false;
  for (var i = 0; i < a.length; i++) {
    if (a[i].start != b[i].start ||
        a[i].end != b[i].end ||
        a[i].text != b[i].text) {
      return false;
    }
  }
  return true;
}

/// One edit turning [from] into [to] (what differs between their common
/// start and common end), or null when they're equal. Never splits a
/// surrogate pair.
BufferEdit? diffEdit(String from, String to) {
  if (from == to) return null;
  final max = from.length < to.length ? from.length : to.length;
  var p = 0;
  while (p < max && from.codeUnitAt(p) == to.codeUnitAt(p)) {
    p++;
  }
  if (p > 0 && (from.codeUnitAt(p - 1) & 0xFC00) == 0xD800) p--;
  var s = 0;
  while (s < max - p &&
      from.codeUnitAt(from.length - 1 - s) ==
          to.codeUnitAt(to.length - 1 - s)) {
    s++;
  }
  if (s > 0 && (from.codeUnitAt(from.length - s) & 0xFC00) == 0xDC00) s--;
  final start = utf8Length(from, p);
  final end = utf8Length(from, from.length - s);
  return BufferEdit(start, end, to.substring(p, to.length - s));
}

/// [next] folded into [last] when it continues it (typing on at the end
/// of what [last] put in, or backspacing over it), else null. Both are
/// in order: [next] applies to the text [last] left.
BufferEdit? mergeEdits(BufferEdit last, BufferEdit next) {
  final put = utf8Length(last.text);
  final tail = last.start + put;
  // Typing on.
  if (next.start == next.end && next.start == tail) {
    return BufferEdit(last.start, last.end, last.text + next.text);
  }
  // Backspacing over what was put in.
  if (next.text.isEmpty && next.end == tail && next.start >= last.start) {
    final bytes = utf8.encode(last.text);
    final keep = next.start - last.start;
    try {
      final kept = utf8.decode(bytes.sublist(0, keep));
      return BufferEdit(last.start, last.end, kept);
    } on FormatException {
      return null;
    }
  }
  return null;
}

/// How much [edits] change: bytes taken out plus bytes put in.
int editCost(List<BufferEdit> edits) =>
    edits.fold(0, (n, e) => n + (e.end - e.start) + utf8Length(e.text));

/// The edits turning [from] into [to], a line at a time (each against
/// the text as the one before it left it, first to last), so changes far
/// apart stay apart: an edit made between them doesn't overlap either.
/// Each run of changed lines is trimmed to the characters that differ.
/// One edit covering everything (as [diffEdit]) when they differ in too
/// many places to work out cheaply. Empty when they're equal.
List<BufferEdit> diffEdits(String from, String to) {
  if (from == to) return const [];
  final a = _lines(from);
  final b = _lines(to);
  var p = 0;
  while (p < a.length && p < b.length && a[p] == b[p]) {
    p++;
  }
  var s = 0;
  while (s < a.length - p &&
      s < b.length - p &&
      a[a.length - 1 - s] == b[b.length - 1 - s]) {
    s++;
  }
  final n = a.length - p - s;
  final m = b.length - p - s;
  final hunks = _myers(a, b, p, n, m);
  if (hunks == null) return [diffEdit(from, to)!];
  // Byte offsets of the old lines.
  final at = List<int>.filled(a.length + 1, 0);
  for (var i = 0; i < a.length; i++) {
    at[i + 1] = at[i] + utf8Length(a[i]);
  }
  final out = <BufferEdit>[];
  var moved = 0;
  for (final (x0, x1, y0, y1) in hunks) {
    // Within the changed lines, only what differs: an edit next to
    // another on the same line stays apart from it.
    final e = diffEdit(
      a.sublist(p + x0, p + x1).join(),
      b.sublist(p + y0, p + y1).join(),
    );
    if (e == null) continue;
    final base = at[p + x0] + moved;
    final edit = BufferEdit(base + e.start, base + e.end, e.text);
    out.add(edit);
    moved += editDelta(edit);
  }
  return out;
}

/// [diffEdits] from each of [from] to [to], on another isolate (big
/// texts: the UI isolate stays free).
Future<List<List<BufferEdit>>> diffInBackground(List<String> from, String to) =>
    Isolate.run(() => [for (final f in from) diffEdits(f, to)]);

/// [s] cut after each line feed (joined, they give [s] back).
List<String> _lines(String s) {
  final out = <String>[];
  var i = 0;
  while (i < s.length) {
    final nl = s.indexOf('\n', i);
    final end = nl < 0 ? s.length : nl + 1;
    out.add(s.substring(i, end));
    i = end;
  }
  return out;
}

/// Myers' diff of lines `a[p, p+n)` and `b[p, p+m)`: the changed runs as
/// `(aStart, aEnd, bStart, bEnd)` relative to [p], in order. Null when
/// it would take more than a bounded amount of work.
List<(int, int, int, int)>? _myers(
  List<String> a,
  List<String> b,
  int p,
  int n,
  int m,
) {
  if (n == 0 && m == 0) return const [];
  if (n == 0 || m == 0) return [(0, n, 0, m)];
  // About two million steps at most.
  final maxD = math.min(n + m, math.max(16, 2000000 ~/ (n + m)));
  final size = 2 * maxD + 3;
  int ix(int k) => k + maxD + 1;
  final v = Int32List(size);
  final trace = <Int32List>[];
  var found = -1;
  for (var d = 0; d <= maxD && found < 0; d++) {
    trace.add(Int32List.fromList(v));
    for (var k = -d; k <= d; k += 2) {
      var x = (k == -d || (k != d && v[ix(k - 1)] < v[ix(k + 1)]))
          ? v[ix(k + 1)]
          : v[ix(k - 1)] + 1;
      var y = x - k;
      while (x < n && y < m && a[p + x] == b[p + y]) {
        x++;
        y++;
      }
      v[ix(k)] = x;
      if (x >= n && y >= m) {
        found = d;
        break;
      }
    }
  }
  if (found < 0) return null;
  // Walk back: each step a deleted or an inserted line.
  final moves = <(int, int, bool)>[];
  var x = n;
  var y = m;
  for (var d = found; d > 0; d--) {
    final vd = trace[d];
    final k = x - y;
    final pk = (k == -d || (k != d && vd[ix(k - 1)] < vd[ix(k + 1)]))
        ? k + 1
        : k - 1;
    final px = vd[ix(pk)];
    final py = px - pk;
    while (x > px && y > py) {
      x--;
      y--;
    }
    // From (px, py): an inserted line (x unchanged) or a deleted one.
    moves.add((px, py, x == px));
    x = px;
    y = py;
  }
  final out = <(int, int, int, int)>[];
  for (final (mx, my, ins) in moves.reversed) {
    final nx = ins ? mx : mx + 1;
    final ny = ins ? my + 1 : my;
    if (out.isNotEmpty && out.last.$2 == mx && out.last.$4 == my) {
      final l = out.removeLast();
      out.add((l.$1, nx, l.$3, ny));
    } else {
      out.add((mx, nx, my, ny));
    }
  }
  return out;
}
