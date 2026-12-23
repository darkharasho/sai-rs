/// A terminal's screen as the computer sends it (docs/link-protocol.md,
/// `term/<id>` and `Run`): parsing, and the phone's copy of the grid with
/// its scrollback. Pure Dart, so frames can be decoded on another isolate.
library;

import 'dart:convert';

import 'package:flutter/foundation.dart';

/// A colour of a run: null is the theme's default, 0-15 an ANSI colour,
/// [rgb] plus `0xrrggbb` a fixed colour.
typedef TermColor = int?;

/// Marks a [TermColor] as `0xrrggbb` rather than an ANSI index.
const rgb = 1 << 24;

TermColor _colour(Object? v) {
  if (v is int) return v >= 0 && v < 16 ? v : null;
  if (v is String && v.length == 7 && v.startsWith('#')) {
    final n = int.tryParse(v.substring(1), radix: 16);
    if (n != null) return rgb | n;
  }
  return null;
}

/// A stretch of a line with one look, covering [cols] cells.
@immutable
class TermRun {
  const TermRun(
    this.text,
    this.cols, {
    this.wide = false,
    this.fg,
    this.bg,
    this.bold = false,
    this.italic = false,
    this.underline = false,
    this.inverse = false,
  });

  final String text;
  final int cols;

  /// Every character takes two cells (CJK and the like).
  final bool wide;
  final TermColor fg;
  final TermColor bg;
  final bool bold;
  final bool italic;
  final bool underline;

  /// Draw with [fg] and [bg] swapped, after filling in the defaults.
  final bool inverse;

  static TermRun? fromJson(Object? j) {
    if (j is! Map) return null;
    final text = j['text'];
    final cols = j['cols'];
    if (text is! String || cols is! int || cols < 0) return null;
    return TermRun(
      text,
      cols,
      wide: j['wide'] == true,
      fg: _colour(j['fg']),
      bg: _colour(j['bg']),
      bold: j['bold'] == true,
      italic: j['italic'] == true,
      underline: j['underline'] == true,
      inverse: j['inverse'] == true,
    );
  }

  @override
  String toString() => 'TermRun($text, $cols)';
}

/// One line: its runs, left to right. A line object is never changed
/// once made, so the painter can cache by identity.
typedef TermLine = List<TermRun>;

const TermLine _blank = [];

TermLine parseLine(Object? j) {
  if (j is! List) return _blank;
  final out = <TermRun>[];
  for (final r in j) {
    final run = TermRun.fromJson(r);
    if (run != null) out.add(run);
  }
  return List.unmodifiable(out);
}

(int, int)? _cursor(Object? j) {
  if (j is List && j.length == 2 && j[0] is int && j[1] is int) {
    return (j[0] as int, j[1] as int);
  }
  return null;
}

/// What one `term/<id>` event says.
sealed class TermFrame {
  const TermFrame();
}

/// The full screen (`snapshot:true`).
class TermSnapshot extends TermFrame {
  const TermSnapshot({
    required this.cols,
    required this.rows,
    required this.lines,
    required this.cursor,
    required this.title,
    required this.desktop,
    required this.exited,
  });

  final int cols;
  final int rows;
  final List<TermLine> lines;
  final (int, int)? cursor;
  final String title;

  /// A desktop terminal: shown at the desktop's size, never resized here.
  final bool desktop;
  final bool exited;
}

/// Changed rows, and lines that scrolled into the history.
class TermUpdate extends TermFrame {
  const TermUpdate({
    required this.rows,
    required this.cursor,
    this.scroll = const [],
    this.title,
    this.exited = false,
  });

  final Map<int, TermLine> rows;
  final (int, int)? cursor;
  final List<TermLine> scroll;
  final String? title;
  final bool exited;
}

/// The terminal is gone (`{"closed":true}`).
class TermClosed extends TermFrame {
  const TermClosed();
}

/// The topic failed (`{"error": ...}`).
class TermFailed extends TermFrame {
  const TermFailed(this.error);

  final String error;
}

/// Parse an event's `data`; null if it isn't one.
TermFrame? parseFrame(Object? j, {required bool snapshot}) {
  if (j is! Map) return null;
  if (j['error'] is String) return TermFailed(j['error'] as String);
  if (j['closed'] == true) return const TermClosed();
  if (snapshot) {
    final cols = j['cols'];
    final rows = j['rows'];
    final lines = j['lines'];
    if (cols is! int || rows is! int || lines is! List) return null;
    return TermSnapshot(
      cols: cols,
      rows: rows,
      lines: [for (final l in lines) parseLine(l)],
      cursor: _cursor(j['cursor']),
      title: j['title'] is String ? j['title'] as String : 'Terminal',
      desktop: j['owner'] == 'desktop',
      exited: j['exited'] == true,
    );
  }
  final rows = <int, TermLine>{};
  final r = j['rows'];
  if (r is Map) {
    for (final e in r.entries) {
      final i = int.tryParse('${e.key}');
      if (i != null && i >= 0) rows[i] = parseLine(e.value);
    }
  }
  final scroll = j['scroll'];
  return TermUpdate(
    rows: rows,
    cursor: _cursor(j['cursor']),
    scroll: scroll is List ? [for (final l in scroll) parseLine(l)] : const [],
    title: j['title'] is String ? j['title'] as String : null,
    exited: j['exited'] == true,
  );
}

/// Decode an event's JSON text and parse it: what runs on a helper
/// isolate for big events.
TermFrame? decodeFrame((String, bool) e) {
  final Object? j;
  try {
    j = jsonDecode(e.$1);
  } on FormatException {
    return null;
  }
  return parseFrame(j, snapshot: e.$2);
}

/// The phone's copy of a terminal: the screen's lines, the scrollback
/// that built up while watching, the cursor. Listeners hear every change
/// (the painter repaints from it; widgets don't rebuild).
class TermScreen extends ChangeNotifier {
  /// Lines kept above the screen; older ones are dropped.
  static const maxScrollback = 5000;

  int cols = 0;
  int rows = 0;
  List<TermLine> lines = const [];
  final List<TermLine> scrollback = [];
  (int, int)? cursor;
  String title = 'Terminal';
  bool desktop = false;
  bool exited = false;
  bool loaded = false;

  /// Bumped on every change.
  int rev = 0;

  /// Lines dropped off the top of the scrollback so far (a view scrolled
  /// up moves with them).
  int dropped = 0;

  /// Lines added to the scrollback so far.
  int added = 0;

  /// The widest line seen, in cells: older lines from before a resize
  /// may be wider than the screen (the view pans to them).
  int widest = 0;

  /// What goes between the history from before a reconnect and the
  /// screen after it.
  static const separator = '── reconnected ──';

  int get totalLines => scrollback.length + lines.length;

  /// Line [i] of scrollback then screen.
  TermLine line(int i) {
    final s = scrollback.length;
    if (i < s) return scrollback[i];
    final j = i - s;
    return j < lines.length ? lines[j] : _blank;
  }

  /// Apply [f]. A snapshot replaces the screen; the scrollback seen so far
  /// stays (the protocol sends no history, and what was seen is still
  /// what scrolled by). [resumed]: the snapshot came after a reconnect,
  /// so lines may be missing; a faint separator marks the gap.
  void apply(TermFrame f, {bool resumed = false}) {
    switch (f) {
      case TermSnapshot():
        if (resumed && loaded && scrollback.isNotEmpty) {
          _push([
            const [TermRun(separator, separator.length, fg: 8)],
          ]);
        }
        cols = f.cols;
        if (f.cols > widest) widest = f.cols;
        rows = f.rows;
        lines = List.generate(
          f.rows,
          (i) => i < f.lines.length ? f.lines[i] : _blank,
        );
        cursor = f.cursor;
        title = f.title;
        desktop = f.desktop;
        exited = f.exited;
        loaded = true;
      case TermUpdate():
        if (f.scroll.isNotEmpty) _push(f.scroll);
        if (f.rows.isNotEmpty) {
          final next = List.of(lines);
          for (final e in f.rows.entries) {
            if (e.key < next.length) next[e.key] = e.value;
          }
          lines = next;
        }
        cursor = f.cursor;
        if (f.title != null) title = f.title!;
        if (f.exited) exited = true;
      case TermClosed() || TermFailed():
        return;
    }
    rev++;
    notifyListeners();
  }

  void _push(List<TermLine> more) {
    for (final l in more) {
      var w = 0;
      for (final r in l) {
        w += r.cols;
      }
      if (w > widest) widest = w;
    }
    scrollback.addAll(more);
    added += more.length;
    final over = scrollback.length - maxScrollback;
    if (over > 0) {
      scrollback.removeRange(0, over);
      dropped += over;
    }
  }
}
