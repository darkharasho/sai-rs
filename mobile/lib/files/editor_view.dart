import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../kit/kit.dart';
import '../layout/above_keyboard.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'buffer_text.dart';
import 'file_reveal.dart';
import 'files_data.dart';

/// Keys of the files and canvas views, for tests.
abstract final class FilesKeys {
  static const editor = ValueKey('files-editor');
  static const editorScroll = ValueKey('files-editor-scroll');
  static const tree = ValueKey('files-tree');
  static const canvasList = ValueKey('canvas-list');
  static const canvas = ValueKey('canvas-view');
  static const selectionMenu = ValueKey('files-selection-menu');
  static const editToggle = ValueKey('files-edit');
  static const save = ValueKey('files-save');
  static const saveSheet = ValueKey('files-save-sheet');
  static const keyRow = ValueKey('files-key-row');
  static const note = ValueKey('files-note');
  static const notSent = ValueKey('files-not-sent');
  static const startHandle = ValueKey('files-handle-start');
  static const endHandle = ValueKey('files-handle-end');

  /// The key row's keys, in order.
  static const keyNames = [
    'tab',
    'braces',
    'parens',
    'brackets',
    'quotes',
    'left',
    'up',
    'down',
    'right',
    'undo',
    'redo',
  ];
  static ValueKey<String> key(String name) => ValueKey('files-key-$name');
}

/// The editor's measures for one theme and line count.
@immutable
class EditorMetrics {
  factory EditorMetrics(SaiThemeData t, int lines) {
    final tp = TextPainter(
      text: TextSpan(text: 'm', style: t.body),
      textDirection: TextDirection.ltr,
    )..layout();
    final cell = tp.width;
    tp.dispose();
    final digits = math.max(3, '${math.max(lines, 1)}'.length);
    // As the desktop: digits plus room for the change marks and padding.
    final gutter = digits * cell + 22;
    return EditorMetrics._(
      lineHeight: t.type.bodyLine,
      cell: cell,
      gutter: gutter,
      textLeft: gutter + padLeft,
    );
  }

  const EditorMetrics._({
    required this.lineHeight,
    required this.cell,
    required this.gutter,
    required this.textLeft,
  });

  /// Text starts this far right of the gutter (the desktop's PAD_LEFT).
  static const padLeft = 14.0;

  /// Lines longer than this are cut when drawn: laying out a minified
  /// megabyte line would stall a frame.
  static const maxDrawn = 4000;

  final double lineHeight;
  final double cell;
  final double gutter;
  final double textLeft;
}

/// Laid-out lines and line numbers, kept across frames (and painters) so
/// scrolling lays out only the lines coming into view.
class LineCache {
  LineCache();

  final _lines = <int, _CachedLine>{};
  final _numbers = <int, TextPainter>{};
  SaiThemeData? _theme;

  void _check(SaiThemeData t) {
    if (identical(_theme, t) || _theme == t) return;
    clear();
    _theme = t;
  }

  TextPainter line(
    SaiThemeData t,
    int i,
    String text,
    List<HighlightSpan> spans,
  ) {
    _check(t);
    final hit = _lines[i];
    if (hit != null &&
        identical(hit.text, text) &&
        identical(hit.spans, spans)) {
      return hit.painter;
    }
    hit?.painter.dispose();
    final tp = TextPainter(
      text: _span(t, text, spans),
      textDirection: TextDirection.ltr,
      maxLines: 1,
    )..layout();
    _lines[i] = _CachedLine(text, spans, tp);
    return tp;
  }

  TextPainter number(SaiThemeData t, int n) {
    _check(t);
    return _numbers[n] ??= TextPainter(
      text: TextSpan(
        text: '$n',
        style: t.body.copyWith(color: t.colors.faint),
      ),
      textDirection: TextDirection.ltr,
    )..layout();
  }

  /// Drop what's far from lines [first]..[last].
  void trim(int first, int last) {
    if (_lines.length < 600 && _numbers.length < 600) return;
    bool far(int i) => i < first - 200 || i > last + 200;
    _lines.removeWhere((i, l) {
      if (!far(i)) return false;
      l.painter.dispose();
      return true;
    });
    _numbers.removeWhere((n, p) {
      if (!far(n - 1)) return false;
      p.dispose();
      return true;
    });
  }

  void clear() {
    for (final l in _lines.values) {
      l.painter.dispose();
    }
    for (final p in _numbers.values) {
      p.dispose();
    }
    _lines.clear();
    _numbers.clear();
  }

  /// The text as drawn: no CR at the end, long lines cut.
  static String shown(String line) {
    var s = line.endsWith('\r') ? line.substring(0, line.length - 1) : line;
    if (s.length > EditorMetrics.maxDrawn) {
      s = '${s.substring(0, EditorMetrics.maxDrawn)}…';
    }
    return s;
  }

  static TextSpan _span(
    SaiThemeData t,
    String line,
    List<HighlightSpan> spans,
  ) {
    final c = t.colors;
    final base = t.body.copyWith(color: c.fg);
    final text = shown(line);
    if (spans.isEmpty) return TextSpan(text: text, style: base);
    final kids = <TextSpan>[
      for (final (a, b, h) in highlightRuns(text, spans))
        TextSpan(
          text: text.substring(a, b),
          style: h == null ? null : TextStyle(color: SaiSyntax.color(c, h)),
        ),
    ];
    return TextSpan(style: base, children: kids);
  }
}

/// [text] cut into runs `(start, end, highlight)` in UTF-16 units, from
/// [spans] in char columns (they differ after an astral char): one walk
/// over the line. Unhighlighted runs have a null highlight; overlapping
/// spans are skipped and spans past the end are cut.
List<(int, int, SaiHighlight?)> highlightRuns(
  String text,
  List<HighlightSpan> spans,
) {
  final out = <(int, int, SaiHighlight?)>[];
  final len = text.length;
  var at = 0;
  var unit = 0;
  var char = 0;
  int toUnit(int col) {
    while (char < col && unit < len) {
      final u = text.codeUnitAt(unit);
      unit +=
          (u & 0xFC00) == 0xD800 &&
              unit + 1 < len &&
              (text.codeUnitAt(unit + 1) & 0xFC00) == 0xDC00
          ? 2
          : 1;
      char++;
    }
    return unit;
  }

  for (final s in spans) {
    if (s.start < char || at >= len) continue;
    final a = toUnit(s.start);
    final b = toUnit(s.end);
    if (a > at) out.add((at, a, null));
    if (b > a) out.add((a, b, s.highlight));
    at = b;
  }
  if (at < len) out.add((at, len, null));
  return out;
}

class _CachedLine {
  _CachedLine(this.text, this.spans, this.painter);

  final String text;
  final List<HighlightSpan> spans;
  final TextPainter painter;
}

/// Paints the lines in view, and nothing else: a gutter with faint line
/// numbers, then the text in Lilex with the desktop's highlight colours.
/// Scrolling repaints it from the scroll controllers.
class EditorPainter extends CustomPainter {
  EditorPainter({
    required this.state,
    required this.theme,
    required this.metrics,
    required this.vertical,
    required this.horizontal,
    required this.cache,
    this.showCaret = false,
  }) : super(repaint: Listenable.merge([vertical, horizontal]));

  final BufferState state;
  final SaiThemeData theme;
  final EditorMetrics metrics;
  final ScrollController vertical;
  final ScrollController horizontal;
  final LineCache cache;

  /// Draw the caret (editing, with the keyboard's focus).
  final bool showCaret;

  /// The last paint's first line and line count (tests check that only
  /// the lines in view are drawn).
  static ({int first, int count})? debugLastPaint;

  /// The text of the lines last painted.
  static List<String> debugLastLines = const [];
  static double debugLineHeight = 16;
  static double debugTextLeft = 0;
  static double debugCell = 8;

  /// The caret as last painted (editor coordinates), or null.
  static Rect? debugCaret;

  /// The lines in view at [offset] for a viewport [height] tall.
  static (int, int) visible(
    double offset,
    double height,
    double lineHeight,
    int lines,
  ) {
    final first = (offset / lineHeight).floor().clamp(0, lines);
    final end = ((offset + height) / lineHeight).ceil().clamp(first, lines);
    return (first, end);
  }

  static double _offset(ScrollController c) =>
      c.hasClients && c.positions.length == 1 ? c.offset : 0;

  @override
  void paint(Canvas canvas, Size size) {
    final text = state.text;
    if (text == null) return;
    final c = theme.colors;
    final m = metrics;
    final lh = m.lineHeight;
    final y0 = _offset(vertical);
    final x0 = _offset(horizontal);
    final (first, end) = visible(y0, size.height, lh, text.lineCount);
    canvas.save();
    canvas.clipRect(Offset.zero & size);

    final sel = state.selection;
    final selPaint = Paint()..color = c.highlight;
    final caretLine = showCaret && sel != null && sel.start == sel.end
        ? sel.start.$1
        : -1;
    Rect? caret;
    final drawn = <String>[];
    for (var i = first; i < end; i++) {
      final y = i * lh - y0;
      final line = text.line(i);
      drawn.add(line);
      final tp = cache.line(theme, i, line, state.spansAt(i));
      canvas.save();
      canvas.clipRect(Rect.fromLTRB(m.gutter, y, size.width, y + lh));
      final dx = m.textLeft - x0;
      if (sel != null && i >= sel.start.$1 && i <= sel.end.$1) {
        final shownLen = tp.plainText.length;
        final a = i == sel.start.$1 ? math.min(sel.start.$2, shownLen) : 0;
        final b = i == sel.end.$1 ? math.min(sel.end.$2, shownLen) : shownLen;
        final boxes = b > a
            ? tp.getBoxesForSelection(
                TextSelection(baseOffset: a, extentOffset: b),
              )
            : const <TextBox>[];
        for (final box in boxes) {
          canvas.drawRect(
            Rect.fromLTRB(box.left + dx, y, box.right + dx, y + lh),
            selPaint,
          );
        }
        // The line feed of a line selected past its end.
        if (i < sel.end.$1) {
          final w = tp.width;
          canvas.drawRect(Rect.fromLTWH(dx + w, y, m.cell / 2, lh), selPaint);
        }
      }
      tp.paint(canvas, Offset(dx, y + (lh - tp.height) / 2));
      if (i == caretLine) {
        final x = dx + _caretX(tp, sel!.start.$2);
        caret = Rect.fromLTWH(x - 1, y, 2, lh);
        canvas.drawRect(caret, Paint()..color = c.accent);
      }
      canvas.restore();

      final n = cache.number(theme, i + 1);
      n.paint(canvas, Offset(m.gutter - 10 - n.width, y + (lh - n.height) / 2));
    }
    // The gutter's hairline.
    canvas.drawRect(
      Rect.fromLTWH(m.gutter - 1, 0, 1, size.height),
      Paint()..color = c.line,
    );
    canvas.restore();
    cache.trim(first, end);
    debugLastPaint = (first: first, count: end - first);
    debugLastLines = drawn;
    debugLineHeight = lh;
    debugTextLeft = m.textLeft;
    debugCell = m.cell;
    debugCaret = caret;
  }

  static double _caretX(TextPainter tp, int col) {
    final n = math.min(col, tp.plainText.length);
    return tp.getOffsetForCaret(TextPosition(offset: n), Rect.zero).dx;
  }

  /// The top left of the caret at [p] (line, UTF-16 column), in editor
  /// coordinates.
  Offset caretAt((int, int) p) {
    final text = state.text!;
    final i = p.$1.clamp(0, text.lineCount - 1);
    final line = text.line(i);
    final tp = cache.line(theme, i, line, state.spansAt(i));
    return Offset(
      metrics.textLeft - _offset(horizontal) + _caretX(tp, p.$2),
      i * metrics.lineHeight - _offset(vertical),
    );
  }

  /// The line and UTF-16 column under [local] (relative to the editor).
  (int, int)? hit(Offset local) {
    final text = state.text;
    if (text == null) return null;
    final lh = metrics.lineHeight;
    final i = ((local.dy + _offset(vertical)) / lh).floor().clamp(
      0,
      text.lineCount - 1,
    );
    final line = text.line(i);
    final tp = cache.line(theme, i, line, state.spansAt(i));
    final x = local.dx - metrics.textLeft + _offset(horizontal);
    final pos = tp.getPositionForOffset(Offset(x, tp.height / 2)).offset;
    return (i, math.min(pos, line.length));
  }

  /// The word (or the char) at [p].
  (int, int, int) wordAt((int, int) p) {
    final text = state.text!;
    final line = text.line(p.$1);
    final tp = cache.line(theme, p.$1, line, state.spansAt(p.$1));
    final shownLen = tp.plainText.length;
    final r = tp.getWordBoundary(
      TextPosition(offset: math.min(p.$2, shownLen)),
    );
    var a = math.min(r.start, line.length);
    var b = math.min(r.end, line.length);
    if (b <= a) {
      a = math.min(p.$2, line.length);
      b = math.min(a + 1, line.length);
    }
    return (p.$1, a, b);
  }

  @override
  bool shouldRepaint(EditorPainter old) =>
      old.state.rev != state.rev ||
      !identical(old.state, state) ||
      old.theme != theme ||
      old.showCaret != showCaret ||
      old.metrics.gutter != metrics.gutter;
}

/// A file: virtualised (only the lines in view are drawn), scrolled
/// natively both ways, live while the computer edits it. Read-only, with
/// a long-press selection and COPY, until the pencil turns editing on:
/// then a tap places the caret and brings the keyboard up (through its
/// own text input client: the keyboard sees the lines round the caret,
/// not the whole file), with the key row above it.
class EditorView extends ConsumerStatefulWidget {
  const EditorView({super.key, required this.file});

  final FileKey file;

  @override
  ConsumerState<EditorView> createState() => _EditorViewState();
}

class _EditorViewState extends ConsumerState<EditorView> with TextInputClient {
  late final ScrollController _v;
  late final ScrollController _h;
  final _cache = LineCache();
  final _menu = OverlayPortalController();
  final _box = GlobalKey();
  final _focus = FocusNode(debugLabel: 'editor');
  EditorPainter? _painter;

  /// The word the long press started on: the selection grows from it.
  (int, int, int)? _anchor;

  /// The keyboard's connection while editing with it up.
  TextInputConnection? _conn;

  /// What the keyboard has: the lines round the selection, from line
  /// [_imeFirst].
  TextEditingValue? _ime;
  int _imeFirst = 0;
  SystemContextMenuController? _sysMenu;
  bool _sysShown = false;
  int _seenRev = -1;

  BufferController get _ctrl => ref.read(bufferProvider(widget.file).notifier);
  BufferState get _state => ref.read(bufferProvider(widget.file));
  bool get _typing => _conn?.attached ?? false;

  @override
  void initState() {
    super.initState();
    final c = _ctrl;
    _v = ScrollController(initialScrollOffset: c.scrollY)..addListener(_moved);
    _h = ScrollController(initialScrollOffset: c.scrollX)
      ..addListener(() {
        if (_h.hasClients) _ctrl.scrollX = _h.offset;
      });
    _focus.addListener(() {
      if (!_focus.hasFocus && _typing) _closeInput();
    });
    // The keyboard follows every change at once (the computer's edits
    // move the lines it has), not a frame later: typing meanwhile would
    // be read against the old lines.
    ref.listenManual(bufferProvider(widget.file), (_, _) {
      if (_typing && !_fromIme) _syncIme();
    });
  }

  /// Set while applying the keyboard's own change.
  bool _fromIme = false;

  @override
  void dispose() {
    _conn?.close();
    _sysMenu?.dispose();
    _focus.dispose();
    _v.dispose();
    _h.dispose();
    _cache.clear();
    super.dispose();
  }

  void _moved() {
    if (!_v.hasClients) return;
    _ctrl.scrollY = _v.offset;
    _report();
  }

  /// Tell the controller which lines are in view (it fetches their
  /// spans).
  void _report() {
    final s = _state;
    final box = _box.currentContext?.findRenderObject();
    if (s.text == null || box is! RenderBox || !box.hasSize) return;
    final lh = SaiTheme.of(context).type.bodyLine;
    final y = _v.hasClients ? _v.offset : _ctrl.scrollY;
    final (first, end) = EditorPainter.visible(
      y,
      box.size.height,
      lh,
      s.text!.lineCount,
    );
    _ctrl.showing(first, math.max(first, end - 1));
  }

  // -------------------------------------------------------------------
  // The keyboard.

  /// The lines round the selection as the keyboard's value: the line
  /// before it too, so a backspace at a line's start has a line feed to
  /// take.
  ({TextEditingValue value, int first}) _window(BufferState s) {
    final t = s.text!;
    final sel = s.selection ?? const EditorSelection((0, 0), (0, 0));
    final first = math.max(0, math.min(sel.start.$1, t.lineCount - 1) - 1);
    final last = math.min(t.lineCount - 1, sel.end.$1 + 1);
    final b = StringBuffer();
    var base = 0;
    var extent = 0;
    var at = 0;
    for (var i = first; i <= last; i++) {
      if (i > first) {
        b.write('\n');
        at++;
      }
      final line = t.line(i);
      if (i == sel.start.$1) base = at + math.min(sel.start.$2, line.length);
      if (i == sel.end.$1) extent = at + math.min(sel.end.$2, line.length);
      b.write(line);
      at += line.length;
    }
    return (
      value: TextEditingValue(
        text: b.toString(),
        selection: TextSelection(baseOffset: base, extentOffset: extent),
      ),
      first: first,
    );
  }

  /// The line and column of [offset] into a window from line [first].
  static (int, int) _docPos(BufferText t, int first, int offset) {
    var i = first;
    var o = offset < 0 ? 0 : offset;
    while (i < t.lineCount - 1 && o > t.line(i).length) {
      o -= t.line(i).length + 1;
      i++;
    }
    return (i, math.min(o, t.line(i).length));
  }

  /// What changed from [old] to [now]: the range of [old] replaced and
  /// the text put there. Where it's ambiguous (typing `a` after `a`), the
  /// change ends at the new caret.
  static (int, int, String) _imeDiff(
    TextEditingValue old,
    TextEditingValue now,
  ) {
    final a = old.text;
    final b = now.text;
    final max = math.min(a.length, b.length);
    var p = 0;
    while (p < max && a.codeUnitAt(p) == b.codeUnitAt(p)) {
      p++;
    }
    final sel = now.selection;
    if (sel.isValid && sel.isCollapsed) {
      final grow = b.length > a.length ? b.length - a.length : 0;
      final limit = sel.start - grow;
      if (limit >= 0 && p > limit) p = limit;
    }
    if (p > 0 && (a.codeUnitAt(p - 1) & 0xFC00) == 0xD800) p--;
    var s = 0;
    while (s < max - p &&
        a.codeUnitAt(a.length - 1 - s) == b.codeUnitAt(b.length - 1 - s)) {
      s++;
    }
    if (s > 0 && (a.codeUnitAt(a.length - s) & 0xFC00) == 0xDC00) s--;
    return (p, a.length - s, b.substring(p, b.length - s));
  }

  @override
  TextEditingValue? get currentTextEditingValue => _ime;

  @override
  AutofillScope? get currentAutofillScope => null;

  @override
  void updateEditingValue(TextEditingValue value) {
    final old = _ime;
    final s = _state;
    final t = s.text;
    if (old == null || t == null || !s.editing) return;
    if (value.text == old.text) {
      _ime = value;
      if (value.selection.isValid && value.selection != old.selection) {
        _fromIme = true;
        try {
          _ctrl.select(
            EditorSelection.between(
              _docPos(t, _imeFirst, value.selection.start),
              _docPos(t, _imeFirst, value.selection.end),
            ),
          );
        } finally {
          _fromIme = false;
        }
        _hideMenu();
        _revealSoon();
      }
      return;
    }
    final (from, to, put) = _imeDiff(old, value);
    final range = EditorSelection.between(
      _docPos(t, _imeFirst, from),
      _docPos(t, _imeFirst, to),
    );
    _ime = value;
    _fromIme = true;
    try {
      _ctrl.edit(range, put, typing: put.length <= 2);
      final now = _state;
      if (value.selection.isValid && now.text != null) {
        final want = EditorSelection.between(
          _docPos(now.text!, _imeFirst, value.selection.start),
          _docPos(now.text!, _imeFirst, value.selection.end),
        );
        if (want != now.selection) _ctrl.select(want);
      }
    } finally {
      _fromIme = false;
    }
    _syncIme(composing: value.composing);
    _hideMenu();
    _revealSoon();
  }

  /// Give the keyboard the lines round the selection, when they differ
  /// from what it has.
  void _syncIme({TextRange composing = TextRange.empty}) {
    final c = _conn;
    final s = _state;
    if (c == null || !c.attached || s.text == null) return;
    final w = _window(s);
    var v = w.value;
    if (w.first == _imeFirst &&
        composing.isValid &&
        composing.end <= v.text.length) {
      v = v.copyWith(composing: composing);
    }
    _imeFirst = w.first;
    final had = _ime;
    if (had != null && had.text == v.text && had.selection == v.selection) {
      return;
    }
    _ime = v;
    c.setEditingState(v);
  }

  /// Tell the platform where the editor and caret are (the iOS edit
  /// menu and autocorrect point at them).
  void _placeInput() {
    final c = _conn;
    final box = _box.currentContext?.findRenderObject();
    final sel = _state.selection;
    if (c == null || !c.attached || box is! RenderBox || !box.hasSize) {
      return;
    }
    c.setEditableSizeAndTransform(box.size, box.getTransformTo(null));
    if (sel != null && _painter != null && _state.text != null) {
      final at = _painter!.caretAt(sel.end);
      c.setCaretRect(
        Rect.fromLTWH(at.dx, at.dy, 2, SaiTheme.of(context).type.bodyLine),
      );
    }
  }

  void _openInput() {
    final s = _state;
    if (!s.editing || s.text == null) return;
    if (!_typing) {
      final c = SaiTheme.of(context).colors;
      _conn = TextInput.attach(
        this,
        TextInputConfiguration(
          viewId: View.of(context).viewId,
          inputType: TextInputType.multiline,
          inputAction: TextInputAction.newline,
          autocorrect: false,
          enableSuggestions: false,
          smartDashesType: SmartDashesType.disabled,
          smartQuotesType: SmartQuotesType.disabled,
          keyboardAppearance: c.isDark ? Brightness.dark : Brightness.light,
        ),
      );
      _ime = null;
      setState(() {});
    }
    _conn!.show();
    _syncIme();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _placeInput();
    });
  }

  void _closeInput() {
    _conn?.close();
    _conn = null;
    _ime = null;
    _hideMenu();
    if (mounted) setState(() {});
  }

  @override
  void connectionClosed() {
    _conn = null;
    _ime = null;
    _focus.unfocus();
    if (mounted) setState(() {});
  }

  @override
  void performAction(TextInputAction action) {}

  @override
  void performPrivateCommand(String action, Map<String, dynamic> data) {}

  @override
  void updateFloatingCursor(RawFloatingCursorPoint point) {}

  @override
  void showAutocorrectionPromptRect(int start, int end) {}

  // -------------------------------------------------------------------
  // Hardware keys and the key row.

  KeyEventResult _onKey(FocusNode node, KeyEvent e) {
    if (e is! KeyDownEvent && e is! KeyRepeatEvent) {
      return KeyEventResult.ignored;
    }
    if (!_state.editing) return KeyEventResult.ignored;
    final kb = HardwareKeyboard.instance;
    final k = e.logicalKey;
    if (kb.isMetaPressed || kb.isControlPressed) {
      if (k == LogicalKeyboardKey.keyZ) {
        kb.isShiftPressed ? _redo() : _undo();
      } else if (k == LogicalKeyboardKey.keyY) {
        _redo();
      } else if (k == LogicalKeyboardKey.keyA) {
        _ctrl.selectAll();
      } else if (k == LogicalKeyboardKey.keyC) {
        unawaited(_copy());
      } else if (k == LogicalKeyboardKey.keyX) {
        unawaited(_cut());
      } else if (k == LogicalKeyboardKey.keyV) {
        unawaited(_paste());
      } else {
        return KeyEventResult.ignored;
      }
      return KeyEventResult.handled;
    }
    if (kb.isAltPressed) return KeyEventResult.ignored;
    if (k == LogicalKeyboardKey.tab) {
      _indent();
    } else if (k == LogicalKeyboardKey.arrowLeft) {
      _move(-1, 0);
    } else if (k == LogicalKeyboardKey.arrowRight) {
      _move(1, 0);
    } else if (k == LogicalKeyboardKey.arrowUp) {
      _move(0, -1);
    } else if (k == LogicalKeyboardKey.arrowDown) {
      _move(0, 1);
    } else {
      return KeyEventResult.ignored;
    }
    return KeyEventResult.handled;
  }

  EditorSelection _sel() =>
      _state.selection ?? const EditorSelection((0, 0), (0, 0));

  void _afterKey() {
    _hideMenu();
    _syncIme();
    _revealSoon();
  }

  void _indent() {
    _ctrl.edit(_sel(), _ctrl.indentUnit());
    _afterKey();
  }

  /// Put [open] and [close] round the selection, or a pair at the caret
  /// with the caret inside.
  void _pair(String open, String close) {
    final sel = _sel();
    final inner = sel.start == sel.end ? '' : (_ctrl.selectedText() ?? '');
    _ctrl.edit(sel, '$open$inner$close', back: close.length);
    _afterKey();
  }

  /// Move the caret a char across or a line up or down (the selection
  /// collapses to its side).
  void _move(int dx, int dy) {
    final t = _state.text;
    if (t == null) return;
    final sel = _sel();
    (int, int) p;
    if (sel.start != sel.end && dy == 0) {
      p = dx < 0 ? sel.start : sel.end;
    } else {
      var (l, c) = dx < 0 || dy < 0 ? sel.start : sel.end;
      final line = t.line(l);
      if (dx < 0) {
        if (c > 0) {
          c -= c > 1 && (line.codeUnitAt(c - 1) & 0xFC00) == 0xDC00 ? 2 : 1;
        } else if (l > 0) {
          l--;
          c = t.line(l).length;
        }
      } else if (dx > 0) {
        if (c < line.length) {
          c += c + 1 < line.length && (line.codeUnitAt(c) & 0xFC00) == 0xD800
              ? 2
              : 1;
        } else if (l < t.lineCount - 1) {
          l++;
          c = 0;
        }
      } else {
        l = (l + dy).clamp(0, t.lineCount - 1);
        c = math.min(c, t.line(l).length);
      }
      p = (l, c);
    }
    _ctrl.select(EditorSelection(p, p));
    _afterKey();
  }

  void _undo() {
    _ctrl.undo();
    _afterKey();
  }

  void _redo() {
    _ctrl.redo();
    _afterKey();
  }

  void _key(String name) {
    HapticFeedback.selectionClick();
    switch (name) {
      case 'tab':
        _indent();
      case 'braces':
        _pair('{', '}');
      case 'parens':
        _pair('(', ')');
      case 'brackets':
        _pair('[', ']');
      case 'quotes':
        _pair('"', '"');
      case 'left':
        _move(-1, 0);
      case 'right':
        _move(1, 0);
      case 'up':
        _move(0, -1);
      case 'down':
        _move(0, 1);
      case 'undo':
        _undo();
      case 'redo':
        _redo();
    }
  }

  // -------------------------------------------------------------------
  // Scrolling the caret into view.

  void _revealSoon() => WidgetsBinding.instance.addPostFrameCallback((_) {
    if (mounted) _reveal();
  });

  /// Scroll so the caret (the selection's end) is in view.
  void _reveal() {
    final s = _state;
    final sel = s.selection;
    final box = _box.currentContext?.findRenderObject();
    final painter = _painter;
    if (sel == null ||
        painter == null ||
        s.text == null ||
        box is! RenderBox ||
        !box.hasSize ||
        !_v.hasClients) {
      return;
    }
    final lh = SaiTheme.of(context).type.bodyLine;
    final h = box.size.height;
    final y = sel.end.$1 * lh;
    var off = _v.offset;
    if (y < off) {
      off = y;
    } else if (y + lh > off + h) {
      off = y + lh - h;
    }
    off = off.clamp(0.0, _v.position.maxScrollExtent);
    if (off != _v.offset) _v.jumpTo(off);
    if (_h.hasClients) {
      final m = painter.metrics;
      final x = painter.caretAt(sel.end).dx + _h.offset - m.textLeft;
      final w = box.size.width - m.textLeft - m.cell * 2;
      var hx = _h.offset;
      if (x < hx) {
        hx = x;
      } else if (w > 0 && x > hx + w) {
        hx = x - w;
      }
      hx = hx.clamp(0.0, _h.position.maxScrollExtent);
      if (hx != _h.offset) _h.jumpTo(hx);
    }
    _placeInput();
  }

  // -------------------------------------------------------------------
  // Touch.

  void _tapUp(TapUpDetails d) {
    final p = _painter?.hit(d.localPosition);
    if (p == null) return;
    final sel = _state.selection;
    final again = _typing && sel != null && sel.start == p && sel.end == p;
    _ctrl.select(EditorSelection(p, p));
    _focus.requestFocus();
    _openInput();
    if (again) {
      _showMenu();
    } else {
      _hideMenu();
    }
  }

  /// Scroll to [r] and select it (a search result opened here).
  void _revealPlace(FileReveal r) {
    ref.read(fileRevealProvider.notifier).clear();
    final s = ref.read(bufferProvider(widget.file));
    final text = s.text;
    final box = _box.currentContext?.findRenderObject();
    if (text == null || box is! RenderBox || !box.hasSize) return;
    final m = EditorMetrics(SaiTheme.of(context), text.lineCount);
    final int line = r.line.clamp(0, math.max(0, text.lineCount - 1));
    final src = text.line(line);
    final a = charToUtf16(src, r.col);
    final b = charToUtf16(src, r.col + r.length);
    _ctrl.select(EditorSelection((line, a), (line, b)));
    final h = box.size.height;
    final y = line * m.lineHeight - h / 3;
    if (_v.hasClients) {
      _v.jumpTo(y.clamp(0.0, _v.position.maxScrollExtent));
    }
    final painter = _painter;
    if (_h.hasClients && painter != null) {
      // Where the match starts and ends in the text, as the painter lays
      // it out (wide and astral characters included).
      final xa = painter.caretAt((line, a)).dx + _h.offset - m.textLeft;
      final xb = painter.caretAt((line, b)).dx + _h.offset - m.textLeft;
      final w = box.size.width - m.textLeft - m.cell * 2;
      if (w > 0 && (xa < _h.offset || xb > _h.offset + w)) {
        _h.jumpTo((xa - w / 3).clamp(0.0, _h.position.maxScrollExtent));
      }
    }
    _hideMenu();
    // While typing, the keyboard's window follows the new selection.
    if (_typing) _placeInput();
  }

  void _longPressStart(LongPressStartDetails d) {
    final p = _painter?.hit(d.localPosition);
    if (p == null) return;
    final w = _painter!.wordAt(p);
    _anchor = w;
    HapticFeedback.selectionClick();
    _ctrl.select(EditorSelection((w.$1, w.$2), (w.$1, w.$3)));
    _hideMenu();
  }

  void _longPressMove(LongPressMoveUpdateDetails d) {
    final a = _anchor;
    final p = _painter?.hit(d.localPosition);
    if (a == null || p == null) return;
    final before = p.$1 < a.$1 || (p.$1 == a.$1 && p.$2 < a.$2);
    _ctrl.select(
      before
          ? EditorSelection.between(p, (a.$1, a.$3))
          : EditorSelection.between((a.$1, a.$2), p),
    );
  }

  void _longPressEnd(LongPressEndDetails d) {
    if (_state.selection == null) return;
    if (_state.editing) {
      _focus.requestFocus();
      _openInput();
    }
    _showMenu();
  }

  /// A selection handle dragged to [global]: [start] moves the
  /// selection's start, else its end (they swap when they cross).
  void _dragHandle(bool start, Offset global) {
    final box = _box.currentContext?.findRenderObject();
    final sel = _state.selection;
    if (box is! RenderBox || sel == null) return;
    final p = _painter?.hit(box.globalToLocal(global));
    if (p == null) return;
    _ctrl.select(EditorSelection.between(p, start ? sel.end : sel.start));
    _syncIme();
  }

  void _clear() {
    _hideMenu();
    _ctrl.select(null);
  }

  Future<void> _copy() async {
    final text = _ctrl.selectedText();
    if (_state.editing) {
      _hideMenu();
    } else {
      _clear();
    }
    if (text != null && text.isNotEmpty) {
      await Clipboard.setData(ClipboardData(text: text));
    }
  }

  Future<void> _cut() async {
    final sel = _sel();
    final text = _ctrl.selectedText();
    if (sel.start == sel.end || text == null) return;
    await Clipboard.setData(ClipboardData(text: text));
    if (!mounted) return;
    _ctrl.edit(sel, '');
    _afterKey();
  }

  Future<void> _paste() async {
    final data = await Clipboard.getData(Clipboard.kTextPlain);
    final text = data?.text;
    if (!mounted || text == null || text.isEmpty) return;
    final bytes = utf8Length(text);
    if (bytes > BufferController.maxEditBytes) {
      _hideMenu();
      final mb = (bytes / (1024 * 1024)).toStringAsFixed(1);
      _ctrl.showNote(
        "Too big to paste: $mb MB, and one edit can carry 1.5 MB. "
        'Paste it in parts.',
      );
      return;
    }
    _ctrl.edit(_sel(), text);
    _afterKey();
  }

  // -------------------------------------------------------------------
  // The edit menu: iOS's own while editing with the keyboard up, else
  // sai-rs's.

  void _showMenu() {
    final s = _state;
    if (s.editing &&
        _typing &&
        SystemContextMenu.isSupported(context) &&
        s.selection != null) {
      final rect = _selectionRect();
      if (rect != null) {
        final collapsed = s.selection!.start == s.selection!.end;
        _sysMenu ??= SystemContextMenuController(
          onSystemHide: () => _sysShown = false,
        );
        _sysShown = true;
        unawaited(
          _sysMenu!.showWithItems(rect, [
            if (!collapsed)
              IOSSystemContextMenuItemDataCustom(
                title: 'Cut',
                onPressed: () => unawaited(_cut()),
              ),
            if (!collapsed)
              IOSSystemContextMenuItemDataCustom(
                title: 'Copy',
                onPressed: () => unawaited(_copy()),
              ),
            IOSSystemContextMenuItemDataCustom(
              title: 'Paste',
              onPressed: () => unawaited(_paste()),
            ),
            IOSSystemContextMenuItemDataCustom(
              title: 'Select All',
              onPressed: _ctrl.selectAll,
            ),
          ]),
        );
        return;
      }
    }
    _menu.show();
  }

  void _hideMenu() {
    if (_menu.isShowing) _menu.hide();
    if (_sysShown) {
      _sysShown = false;
      unawaited(_sysMenu?.hide());
    }
  }

  /// The selection's box on screen.
  Rect? _selectionRect() {
    final box = _box.currentContext?.findRenderObject();
    final sel = _state.selection;
    final painter = _painter;
    if (box is! RenderBox || sel == null || painter == null) return null;
    final lh = SaiTheme.of(context).type.bodyLine;
    final a = painter.caretAt(sel.start);
    final b = painter.caretAt(sel.end);
    final r = sel.start.$1 == sel.end.$1
        ? Rect.fromLTRB(a.dx, a.dy, math.max(a.dx + 2, b.dx), a.dy + lh)
        : Rect.fromLTRB(0, a.dy, box.size.width, b.dy + lh);
    return MatrixUtils.transformRect(box.getTransformTo(null), r);
  }

  Widget _message(SaiThemeData t, String text, {Color? color}) => Center(
    child: Padding(
      padding: const EdgeInsets.all(SaiSpace.m),
      child: Text(
        text,
        textAlign: TextAlign.center,
        style: t.body.copyWith(color: color ?? t.colors.muted),
      ),
    ),
  );

  /// The menu follows the scroll: rebuilt whenever either axis moves.
  Widget _menuOverlay(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([_v, _h]),
    builder: (context, _) => _menuAt(context),
  );

  /// Above the selection, or below it when there's no room above (the
  /// layout delegate decides), never over it. Hidden while the selection
  /// is scrolled out of view.
  Widget _menuAt(BuildContext context) {
    final s = _state;
    final box = _box.currentContext?.findRenderObject();
    final sel = s.selection;
    if (sel == null || box is! RenderBox || !box.hasSize) {
      return const SizedBox.shrink();
    }
    final lh = SaiTheme.of(context).type.bodyLine;
    final y0 = _v.hasClients ? _v.offset : 0.0;
    final top = sel.start.$1 * lh - y0;
    final bottom = (sel.end.$1 + 1) * lh - y0;
    if (bottom <= 0 || top >= box.size.height) {
      return const SizedBox.shrink();
    }
    final x = box.size.width / 2;
    const gap = SaiSpace.xs;
    // Room above means inside the editor: over the file's header or the
    // top bar counts as no room, and the menu goes below the selection.
    final above = top - gap - SaiKit.minTouch >= 0;
    final collapsed = sel.start == sel.end;
    return SaiSelectionMenu(
      key: FilesKeys.selectionMenu,
      anchors: TextSelectionToolbarAnchors(
        primaryAnchor: above
            ? box.localToGlobal(Offset(x, top - gap))
            : Offset(box.localToGlobal(Offset(x, 0)).dx, 0),
        secondaryAnchor: box.localToGlobal(
          Offset(x, math.min(box.size.height, bottom) + gap),
        ),
      ),
      items: [
        if (s.editing && !collapsed)
          ContextMenuButtonItem(
            type: ContextMenuButtonType.cut,
            onPressed: () => unawaited(_cut()),
          ),
        if (!collapsed)
          ContextMenuButtonItem(
            type: ContextMenuButtonType.copy,
            onPressed: () => unawaited(_copy()),
          ),
        if (s.editing)
          ContextMenuButtonItem(
            type: ContextMenuButtonType.paste,
            onPressed: () => unawaited(_paste()),
          ),
        ContextMenuButtonItem(
          type: ContextMenuButtonType.selectAll,
          onPressed: _ctrl.selectAll,
        ),
      ],
    );
  }

  /// The selection's handles, while editing: dragged to change it.
  Widget _handles(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([_v, _h]),
    builder: (context, _) {
      final s = _state;
      final sel = s.selection;
      final painter = _painter;
      if (!s.editing ||
          sel == null ||
          sel.start == sel.end ||
          painter == null ||
          s.text == null) {
        return const SizedBox.shrink();
      }
      final lh = SaiTheme.of(context).type.bodyLine;
      final a = painter.caretAt(sel.start);
      final b = painter.caretAt(sel.end);
      const w = SaiKit.minTouch;
      return Stack(
        children: [
          Positioned(
            left: a.dx - w / 2,
            top: a.dy - w + lh,
            width: w,
            height: w,
            child: _Handle(
              key: FilesKeys.startHandle,
              start: true,
              lineHeight: lh,
              onDrag: (g) => _dragHandle(true, g),
            ),
          ),
          Positioned(
            left: b.dx - w / 2,
            top: b.dy,
            width: w,
            height: w,
            child: _Handle(
              key: FilesKeys.endHandle,
              start: false,
              lineHeight: lh,
              onDrag: (g) => _dragHandle(false, g),
            ),
          ),
        ],
      );
    },
  );

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final s = ref.watch(bufferProvider(widget.file));
    if ((!s.loaded && s.error != null) || s.tooLarge) {
      // Nothing to reveal in: a waiting search result goes.
      if (ref.watch(fileRevealProvider)?.file == widget.file) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) ref.read(fileRevealProvider.notifier).clear();
        });
      }
    }
    if (!s.loaded) {
      return s.error != null
          ? _message(t, s.error!, color: c.red)
          : _message(t, 'Opening…', color: c.faint);
    }
    if (s.tooLarge) {
      return _message(t, 'Too large to show here. Open it on the computer.');
    }
    if (!s.editing && _typing) {
      // The pencil went off.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) return;
        _closeInput();
        _focus.unfocus();
      });
    }
    final text = s.text!;
    final m = EditorMetrics(t, text.lineCount);
    final contentW =
        m.textLeft +
        math.min(text.maxLineLength, EditorMetrics.maxDrawn + 1) * m.cell +
        m.cell * 2;
    final contentH = text.lineCount * m.lineHeight + m.lineHeight;
    final painter = _painter = EditorPainter(
      state: s,
      theme: t,
      metrics: m,
      vertical: _v,
      horizontal: _h,
      cache: _cache,
      showCaret: s.editing && _typing,
    );
    final changed = s.rev != _seenRev;
    _seenRev = s.rev;
    final reveal = ref.watch(fileRevealProvider);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      if (reveal != null && reveal.file == widget.file) _revealPlace(reveal);
      _report();
      if (changed && _typing) _placeInput();
    });
    final editor = OverlayPortal(
      controller: _menu,
      overlayChildBuilder: _menuOverlay,
      child: GestureDetector(
        key: FilesKeys.editorScroll,
        behavior: HitTestBehavior.opaque,
        onTapUp: s.editing ? _tapUp : null,
        onTap: !s.editing && s.selection != null ? _clear : null,
        onLongPressStart: _longPressStart,
        onLongPressMoveUpdate: _longPressMove,
        onLongPressEnd: _longPressEnd,
        child: ColoredBox(
          color: c.bg,
          child: NotificationListener<SizeChangedLayoutNotification>(
            onNotification: (_) {
              // The keyboard came up (or went): keep the caret in view.
              if (_typing) _revealSoon();
              return true;
            },
            child: SizeChangedLayoutNotifier(
              child: Stack(
                key: _box,
                fit: StackFit.expand,
                children: [
                  RepaintBoundary(child: CustomPaint(painter: painter)),
                  RawScrollbar(
                    controller: _v,
                    thumbColor: c.lineStrong,
                    thickness: 4,
                    radius: const Radius.circular(SaiSpace.radius),
                    interactive: true,
                    child: SingleChildScrollView(
                      controller: _v,
                      child: SingleChildScrollView(
                        controller: _h,
                        scrollDirection: Axis.horizontal,
                        child: SizedBox(width: contentW, height: contentH),
                      ),
                    ),
                  ),
                  if (s.editing) Positioned.fill(child: _handles(context)),
                ],
              ),
            ),
          ),
        ),
      ),
    );
    return AboveKeyboard(
      child: Focus(
        focusNode: _focus,
        onKeyEvent: _onKey,
        child: Column(
          key: FilesKeys.editor,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (s.error != null)
              _Banner(text: s.error!, color: c.red)
            else if (s.reconnecting)
              _Banner(text: 'Reconnecting…', color: c.faint),
            if (s.note != null)
              _Banner(
                key: FilesKeys.note,
                text: s.note!,
                color: c.muted,
                onClose: _ctrl.clearNote,
              ),
            Expanded(child: editor),
            if (s.editing && _typing)
              KeyRow(canUndo: s.canUndo, canRedo: s.canRedo, onKey: _key),
          ],
        ),
      ),
    );
  }
}

/// A selection handle: the iOS shape (a bar the line's height, a dot at
/// its outer end) in the accent colour, in a touch-sized box.
class _Handle extends StatelessWidget {
  const _Handle({
    super.key,
    required this.start,
    required this.lineHeight,
    required this.onDrag,
  });

  final bool start;
  final double lineHeight;
  final ValueChanged<Offset> onDrag;

  @override
  Widget build(BuildContext context) {
    final accent = SaiTheme.of(context).colors.accent;
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onPanUpdate: (d) => onDrag(
        // Aim at the line's middle, not the finger's spot on the knob.
        d.globalPosition +
            Offset(0, start ? lineHeight / 2 : -SaiKit.minTouch + lineHeight),
      ),
      child: CustomPaint(painter: _HandlePainter(accent, start, lineHeight)),
    );
  }
}

class _HandlePainter extends CustomPainter {
  _HandlePainter(this.color, this.start, this.lineHeight);

  final Color color;
  final bool start;
  final double lineHeight;

  @override
  void paint(Canvas canvas, Size size) {
    final p = Paint()..color = color;
    final x = size.width / 2;
    // The start's bar ends at the box's foot; the end's starts at its top.
    final top = start ? size.height - lineHeight : 0.0;
    canvas.drawRect(Rect.fromLTWH(x - 1, top, 2, lineHeight), p);
    final dot = start ? Offset(x, top - 3) : Offset(x, top + lineHeight + 3);
    canvas.drawCircle(dot, 4, p);
  }

  @override
  bool shouldRepaint(_HandlePainter old) =>
      old.color != color || old.start != start || old.lineHeight != lineHeight;
}

/// The row above the keyboard: indent, pairs, the caret's arrows, undo
/// and redo. Every key is a touch target tall and as wide as a share of
/// the row allows (see [minKey]).
class KeyRow extends StatelessWidget {
  const KeyRow({
    super.key,
    required this.onKey,
    this.canUndo = false,
    this.canRedo = false,
  });

  final ValueChanged<String> onKey;
  final bool canUndo;
  final bool canRedo;

  /// The narrowest a key gets: the system keyboard's letter keys.
  static const minKey = 32.0;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    Widget key(String name) {
      final enabled = switch (name) {
        'undo' => canUndo,
        'redo' => canRedo,
        _ => true,
      };
      final ink = enabled ? c.body : c.faint;
      final Widget face = switch (name) {
        'tab' => SaiIcon(SaiIcons.tab, color: ink, label: 'Tab'),
        'braces' => _pairText(t, '{}', ink),
        'parens' => _pairText(t, '()', ink),
        'brackets' => _pairText(t, '[]', ink),
        'quotes' => _pairText(t, '""', ink),
        'left' => SaiIcon(SaiIcons.left, color: ink, label: 'Left'),
        'right' => SaiIcon(SaiIcons.right, color: ink, label: 'Right'),
        'up' => SaiIcon(SaiIcons.up, color: ink, label: 'Up'),
        'down' => SaiIcon(SaiIcons.down, color: ink, label: 'Down'),
        'undo' => SaiIcon(SaiIcons.undo, color: ink, label: 'Undo'),
        _ => SaiIcon(SaiIcons.redo, color: ink, label: 'Redo'),
      };
      return SaiPressable(
        key: FilesKeys.key(name),
        onTap: enabled ? () => onKey(name) : null,
        builder: (context, pressed) => ColoredBox(
          color: pressed ? c.highlight : const Color(0x00000000),
          child: SizedBox(
            width: double.infinity,
            height: SaiKit.minTouch,
            child: Center(child: face),
          ),
        ),
      );
    }

    return DecoratedBox(
      key: FilesKeys.keyRow,
      decoration: BoxDecoration(
        color: c.surface,
        border: Border(top: BorderSide(color: c.line)),
      ),
      child: SizedBox(
        height: SaiKit.minTouch,
        child: LayoutBuilder(
          builder: (context, box) {
            final n = FilesKeys.keyNames.length;
            // Each key a full share of the row: as wide as a touch target
            // where there's room, else as narrow as the keyboard's own
            // keys, and scrolling sideways below that.
            final w = (box.maxWidth / n).clamp(minKey, SaiKit.minTouch);
            final keys = [
              for (final name in FilesKeys.keyNames)
                SizedBox(width: w, child: key(name)),
            ];
            if (w * n <= box.maxWidth) {
              return Row(
                mainAxisAlignment: MainAxisAlignment.spaceEvenly,
                children: keys,
              );
            }
            return SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: Row(children: keys),
            );
          },
        ),
      ),
    );
  }

  static Widget _pairText(SaiThemeData t, String s, Color ink) =>
      Text(s, style: t.body.copyWith(color: ink));
}

class _Banner extends StatelessWidget {
  const _Banner({
    super.key,
    required this.text,
    required this.color,
    this.onClose,
  });

  final String text;
  final Color color;
  final VoidCallback? onClose;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final label = Text(text, style: t.caption.copyWith(color: color));
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: t.colors.line)),
      ),
      child: Padding(
        padding: EdgeInsets.only(
          left: SaiSpace.m,
          right: onClose == null ? SaiSpace.m : 0,
          top: onClose == null ? SaiSpace.xs : 0,
          bottom: onClose == null ? SaiSpace.xs : 0,
        ),
        child: onClose == null
            ? label
            : Row(
                children: [
                  Expanded(child: label),
                  SaiPressable(
                    onTap: onClose,
                    label: 'Dismiss',
                    builder: (context, pressed) => SizedBox(
                      width: SaiKit.minTouch,
                      child: Center(
                        child: SaiIcon(
                          SaiIcons.close,
                          color: pressed ? t.colors.fg : t.colors.faint,
                        ),
                      ),
                    ),
                  ),
                ],
              ),
      ),
    );
  }
}
