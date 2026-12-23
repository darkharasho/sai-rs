import 'dart:convert';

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
