import 'package:flutter/foundation.dart';

/// One edit of a `buffer/...` event: UTF-8 byte range `[start, end)` of
/// the text as it is when the edit applies, replaced by [text].
@immutable
class BufferEdit {
  const BufferEdit(this.start, this.end, this.text);

  final int start;
  final int end;
  final String text;

  static BufferEdit? from(Object? j) {
    if (j is! Map) return null;
    final r = j['range'];
    final t = j['text'];
    if (r is! List || r.length != 2 || t is! String) return null;
    final s = r[0];
    final e = r[1];
    if (s is! int || e is! int) return null;
    return BufferEdit(s, e, t);
  }

  /// The edits of an event, or null if any is malformed.
  static List<BufferEdit>? listFrom(Object? j) {
    if (j is! List) return null;
    final out = <BufferEdit>[];
    for (final e in j) {
      final edit = from(e);
      if (edit == null) return null;
      out.add(edit);
    }
    return out;
  }

  @override
  String toString() => 'BufferEdit($start, $end, ${text.length} units)';
}

/// What an edit did to the lines: [removed] lines from [first] became
/// [added] lines.
@immutable
class LineChange {
  const LineChange(this.first, this.removed, this.added);

  final int first;
  final int removed;
  final int added;
}

/// The UTF-8 length of [s] (of its first [end] UTF-16 units) without
/// encoding it.
int utf8Length(String s, [int? end]) {
  var n = 0;
  final len = end ?? s.length;
  for (var i = 0; i < len; i++) {
    final u = s.codeUnitAt(i);
    if (u < 0x80) {
      n += 1;
    } else if (u < 0x800) {
      n += 2;
    } else if (u >= 0xD800 &&
        u <= 0xDBFF &&
        i + 1 < s.length &&
        (s.codeUnitAt(i + 1) & 0xFC00) == 0xDC00) {
      n += 4;
      i++;
    } else {
      // The BMP rest; a lone surrogate encodes as U+FFFD (3 bytes).
      n += 3;
    }
  }
  return n;
}

/// The UTF-16 index of char (Unicode scalar) column [col] of [line]: the
/// desktop's spans count chars, Dart strings count UTF-16 units, and the
/// two differ after an astral char (emoji). Clamped to the line's end.
int charToUtf16(String line, int col) {
  final len = line.length;
  var i = 0;
  var chars = 0;
  while (chars < col && i < len) {
    final u = line.codeUnitAt(i);
    if ((u & 0xFC00) == 0xD800 &&
        i + 1 < len &&
        (line.codeUnitAt(i + 1) & 0xFC00) == 0xDC00) {
      i += 2;
    } else {
      i += 1;
    }
    chars++;
  }
  return i;
}

/// A text as lines, with each line's UTF-8 start so byte-range edits
/// (the desktop's and the phone's own) apply without scanning the whole
/// text.
///
/// An edit re-reads only the lines it touches; the starts of the lines
/// after it shift by one integer add each.
class BufferText {
  BufferText(String text) {
    _lines = text.split('\n');
    _lineBytes = List<int>.generate(
      _lines.length,
      (i) => utf8Length(_lines[i]),
    );
    _starts = List<int>.filled(_lines.length, 0, growable: true);
    var at = 0;
    for (var i = 0; i < _lines.length; i++) {
      _starts[i] = at;
      at += _lineBytes[i] + 1;
    }
    _maxLength = 0;
    for (final l in _lines) {
      if (l.length > _maxLength) _maxLength = l.length;
    }
  }

  late List<String> _lines;

  /// UTF-8 length of each line, without its line feed.
  late List<int> _lineBytes;

  /// UTF-8 offset of each line's start.
  late List<int> _starts;
  late int _maxLength;

  /// Line feeds + 1, as the protocol counts lines.
  int get lineCount => _lines.length;

  /// Line [i] without its line feed (a CR of a CRLF stays).
  String line(int i) => _lines[i];

  /// The longest line's length in UTF-16 units, for the horizontal
  /// scroll extent. It only grows between whole replacements.
  int get maxLineLength => _maxLength;

  int get byteLength => _starts.last + _lineBytes.last;

  /// The whole text (built on demand: copying it out).
  String get text => _lines.join('\n');

  /// A copy that edits don't share.
  BufferText copy() => BufferText._copy(this);

  BufferText._copy(BufferText o) {
    _lines = List.of(o._lines);
    _lineBytes = List.of(o._lineBytes);
    _starts = List.of(o._starts);
    _maxLength = o._maxLength;
  }

  /// The UTF-8 offset of line [line], UTF-16 column [col] (both clamped
  /// into the text; a column inside a surrogate pair moves before it).
  int offsetAt((int, int) p) {
    final l = p.$1.clamp(0, _lines.length - 1);
    final s = _lines[l];
    var c = p.$2.clamp(0, s.length);
    if (c > 0 &&
        c < s.length &&
        (s.codeUnitAt(c) & 0xFC00) == 0xDC00 &&
        (s.codeUnitAt(c - 1) & 0xFC00) == 0xD800) {
      c--;
    }
    return _starts[l] + utf8Length(s, c);
  }

  /// The line and UTF-16 column of UTF-8 offset [b], clamped into the
  /// text (an offset inside a char moves to its start).
  (int, int) positionAt(int b) {
    final at = b.clamp(0, byteLength);
    for (var back = 0; back < 4; back++) {
      final p = _locate(at - back);
      if (p != null) return p;
    }
    return (0, 0);
  }

  /// The text of UTF-8 range [start, end), or null when it isn't on char
  /// boundaries inside the text.
  String? slice(int start, int end) {
    if (end < start) return null;
    final a = _locate(start);
    final b = _locate(end);
    if (a == null || b == null) return null;
    final (l0, c0) = a;
    final (l1, c1) = b;
    if (l0 == l1) return _lines[l0].substring(c0, c1);
    final out = StringBuffer(_lines[l0].substring(c0));
    for (var i = l0 + 1; i < l1; i++) {
      out
        ..write('\n')
        ..write(_lines[i]);
    }
    out
      ..write('\n')
      ..write(_lines[l1].substring(0, c1));
    return out.toString();
  }

  /// The line holding byte [b] and the UTF-16 column there, or null when
  /// [b] is past the end or inside a char.
  (int, int)? _locate(int b) {
    if (b < 0 || b > byteLength) return null;
    // The last line starting at or before b.
    var lo = 0;
    var hi = _starts.length - 1;
    while (lo < hi) {
      final mid = (lo + hi + 1) >> 1;
      if (_starts[mid] <= b) {
        lo = mid;
      } else {
        hi = mid - 1;
      }
    }
    final s = _lines[lo];
    var want = b - _starts[lo];
    if (want > _lineBytes[lo]) return null;
    var i = 0;
    final len = s.length;
    while (want > 0 && i < len) {
      final u = s.codeUnitAt(i);
      int n;
      var units = 1;
      if (u < 0x80) {
        n = 1;
      } else if (u < 0x800) {
        n = 2;
      } else if ((u & 0xFC00) == 0xD800 &&
          i + 1 < len &&
          (s.codeUnitAt(i + 1) & 0xFC00) == 0xDC00) {
        n = 4;
        units = 2;
      } else {
        n = 3;
      }
      if (n > want) return null;
      want -= n;
      i += units;
    }
    return want == 0 ? (lo, i) : null;
  }

  /// Apply [edits] in order. False if one doesn't fit the text (out of
  /// bounds, inside a char): that edit and the ones after it are not
  /// applied, and the caller should get a fresh snapshot.
  bool apply(List<BufferEdit> edits, {void Function(LineChange)? onChange}) {
    for (final e in edits) {
      if (e.end < e.start) return false;
      final a = _locate(e.start);
      final b = _locate(e.end);
      if (a == null || b == null) return false;
      final (l0, c0) = a;
      final (l1, c1) = b;
      final joined =
          _lines[l0].substring(0, c0) + e.text + _lines[l1].substring(c1);
      final fresh = joined.split('\n');
      final freshBytes = [for (final l in fresh) utf8Length(l)];
      var oldSpan = 0;
      for (var i = l0; i <= l1; i++) {
        oldSpan += _lineBytes[i] + 1;
      }
      var newSpan = 0;
      for (final n in freshBytes) {
        newSpan += n + 1;
      }
      final whole = l0 == 0 && l1 == _lines.length - 1;
      _lines.replaceRange(l0, l1 + 1, fresh);
      _lineBytes.replaceRange(l0, l1 + 1, freshBytes);
      final starts = List<int>.filled(fresh.length, 0);
      var at = _starts[l0];
      for (var i = 0; i < fresh.length; i++) {
        starts[i] = at;
        at += freshBytes[i] + 1;
      }
      _starts.replaceRange(l0, l1 + 1, starts);
      final delta = newSpan - oldSpan;
      if (delta != 0) {
        for (var i = l0 + fresh.length; i < _starts.length; i++) {
          _starts[i] += delta;
        }
      }
      if (whole) {
        _maxLength = 0;
        for (final l in _lines) {
          if (l.length > _maxLength) _maxLength = l.length;
        }
      } else {
        for (final l in fresh) {
          if (l.length > _maxLength) _maxLength = l.length;
        }
      }
      onChange?.call(LineChange(l0, l1 - l0 + 1, fresh.length));
    }
    return true;
  }
}
