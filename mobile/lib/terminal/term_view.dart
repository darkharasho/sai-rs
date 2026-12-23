import 'dart:async';
import 'dart:collection';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../kit/kit.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'term_data.dart';
import 'term_keys.dart';
import 'term_model.dart';

/// Keys of the terminal views, for tests.
abstract final class TermKeys {
  static const list = ValueKey('term-list');
  static const newTerminal = ValueKey('term-new');
  static ValueKey<String> row(String id) => ValueKey('term-row-$id');
  static ValueKey<String> closeRow(String id) => ValueKey('term-close-$id');
  static const screen = ValueKey('term-screen');
  static const grid = ValueKey('term-grid');
  static const keyRow = ValueKey('term-key-row');
  static ValueKey<String> key(String name) => ValueKey('term-key-$name');
  static const keyboard = ValueKey('term-keyboard');
  static const close = ValueKey('term-close');
  static const banner = ValueKey('term-banner');
}

/// The terminal's cell size for a theme: Lilex at the body size.
@immutable
class TermMetrics {
  factory TermMetrics(SaiThemeData t) {
    final tp = TextPainter(
      text: TextSpan(
        text: 'M',
        style: TextStyle(fontFamily: SaiFonts.mono, fontSize: t.type.sm),
      ),
      textDirection: TextDirection.ltr,
    )..layout();
    final cell = tp.width;
    tp.dispose();
    return TermMetrics._(
      cell: cell,
      lineHeight: t.type.bodyLine,
      fontSize: t.type.sm,
    );
  }

  const TermMetrics._({
    required this.cell,
    required this.lineHeight,
    required this.fontSize,
  });

  /// Air left and right of the grid.
  static const pad = SaiSpace.xs;

  final double cell;
  final double lineHeight;
  final double fontSize;

  /// The cells that fit [size] (the protocol's limits applied).
  (int, int) fit(Size size) => (
    ((size.width - 2 * pad) / cell).floor().clamp(2, 400),
    (size.height / lineHeight).floor().clamp(2, 200),
  );

  @override
  bool operator ==(Object other) =>
      other is TermMetrics &&
      other.cell == cell &&
      other.lineHeight == lineHeight &&
      other.fontSize == fontSize;

  @override
  int get hashCode => Object.hash(cell, lineHeight, fontSize);
}

/// A run's colours on screen: the theme's defaults filled in, then
/// swapped for reverse video. A null background is the terminal's own.
(Color, Color?) runColours(TermRun r, SaiColors c) {
  Color? of(TermColor v) => v == null
      ? null
      : v & rgb != 0
      ? Color(0xff000000 | (v & 0xffffff))
      : c.ansi[v];
  final fg = of(r.fg) ?? c.fg;
  final bg = of(r.bg);
  if (r.inverse) return (bg ?? c.bg, fg);
  return (fg, bg);
}

/// Zero-width characters: they join the character before them.
bool _zeroWidth(int r) =>
    (r >= 0x300 && r <= 0x36f) ||
    (r >= 0x1ab0 && r <= 0x1aff) ||
    (r >= 0x1dc0 && r <= 0x1dff) ||
    (r >= 0x20d0 && r <= 0x20ff) ||
    (r >= 0xfe20 && r <= 0xfe2f) ||
    (r >= 0xfe00 && r <= 0xfe0f) ||
    (r >= 0xe0100 && r <= 0xe01ef) ||
    r == 0x200d ||
    r == 0x200c;

/// [text] as the characters that each take a cell (or two), with their
/// zero-width marks.
List<String> _cells(String text) {
  final out = <String>[];
  final b = StringBuffer();
  var joining = false;
  for (final r in text.runes) {
    if (b.isNotEmpty && (_zeroWidth(r) || joining)) {
      b.writeCharCode(r);
      joining = r == 0x200d;
      continue;
    }
    if (b.isNotEmpty) out.add(b.toString());
    b
      ..clear()
      ..writeCharCode(r);
    joining = false;
  }
  if (b.isNotEmpty) out.add(b.toString());
  return out;
}

/// What a recorded row drew, for tests.
@immutable
class DrawnRun {
  const DrawnRun(this.text, this.x, this.fg, this.bg, {this.bold = false});

  final String text;
  final double x;
  final Color fg;
  final Color? bg;
  final bool bold;

  @override
  String toString() => 'DrawnRun($text @$x $fg/$bg)';
}

/// Each line drawn once into a picture and kept while it's on screen: a
/// changed row (a new line object) is the only one drawn again.
class TermRowCache {
  final _rows = HashMap<TermLine, ui.Picture>.identity();
  SaiColors? _colors;
  TermMetrics? _metrics;
  var _used = HashSet<TermLine>.identity();

  /// Rows recorded so far (tests check only changed rows are).
  static int debugRecorded = 0;

  /// The runs of every row recorded since the last clear.
  static final debugDrawn = <DrawnRun>[];

  void _check(SaiColors c, TermMetrics m) {
    if (_colors == c && _metrics == m) return;
    clear();
    _colors = c;
    _metrics = m;
  }

  ui.Picture row(TermLine line, SaiColors c, TermMetrics m) {
    _check(c, m);
    _used.add(line);
    return _rows[line] ??= _record(line, c, m);
  }

  /// Drop pictures of lines not drawn since the last trim.
  void trim() {
    if (_rows.length > 2 * _used.length + 64) {
      _rows.removeWhere((line, p) {
        if (_used.contains(line)) return false;
        p.dispose();
        return true;
      });
    }
    _used = HashSet<TermLine>.identity();
  }

  void clear() {
    for (final p in _rows.values) {
      p.dispose();
    }
    _rows.clear();
  }

  static ui.Picture _record(TermLine line, SaiColors c, TermMetrics m) {
    debugRecorded++;
    final rec = ui.PictureRecorder();
    final canvas = Canvas(rec);
    final lh = m.lineHeight;
    var col = 0;
    for (final r in line) {
      final (fg, bg) = runColours(r, c);
      final x = TermMetrics.pad + col * m.cell;
      final w = r.cols * m.cell;
      assert(() {
        debugDrawn.add(DrawnRun(r.text, x, fg, bg, bold: r.bold));
        return true;
      }());
      if (bg != null) {
        canvas.drawRect(Rect.fromLTWH(x, 0, w, lh), Paint()..color = bg);
      }
      col += r.cols;
      if (r.text.trim().isEmpty && !r.underline) continue;
      _text(canvas, r, fg, x, m);
    }
    return rec.endRecording();
  }

  static const _noLigatures = [
    FontFeature.disable('liga'),
    FontFeature.disable('calt'),
    FontFeature.disable('dlig'),
  ];

  static ui.Paragraph _para(String text, TermRun r, Color fg, TermMetrics m) {
    final b =
        ui.ParagraphBuilder(
            ui.ParagraphStyle(
              fontFamily: SaiFonts.mono,
              fontSize: m.fontSize,
              maxLines: 1,
            ),
          )
          ..pushStyle(
            ui.TextStyle(
              color: fg,
              fontFamily: SaiFonts.mono,
              fontSize: m.fontSize,
              fontWeight: r.bold ? FontWeight.bold : FontWeight.normal,
              fontStyle: r.italic ? FontStyle.italic : FontStyle.normal,
              decoration: r.underline ? TextDecoration.underline : null,
              decorationColor: fg,
              // One glyph per cell: no ligatures (Lilex joins `->`).
              fontFeatures: _noLigatures,
            ),
          )
          ..addText(text);
    return b.build()
      ..layout(const ui.ParagraphConstraints(width: double.infinity));
  }

  /// A run's text on its cells: in one go while the font's advance is the
  /// cell, else character by character (wide runs, and characters the
  /// font lacks).
  static void _text(
    Canvas canvas,
    TermRun r,
    Color fg,
    double x,
    TermMetrics m,
  ) {
    final lh = m.lineHeight;
    if (!r.wide) {
      final p = _para(r.text, r, fg, m);
      if ((p.maxIntrinsicWidth - r.cols * m.cell).abs() < 0.5) {
        canvas.drawParagraph(p, Offset(x, (lh - p.height) / 2));
        p.dispose();
        return;
      }
      p.dispose();
    }
    final step = r.wide ? 2 * m.cell : m.cell;
    var at = x;
    for (final ch in _cells(r.text)) {
      final p = _para(ch, r, fg, m);
      final w = math.min(p.maxIntrinsicWidth, step);
      canvas.drawParagraph(p, Offset(at + (step - w) / 2, (lh - p.height) / 2));
      p.dispose();
      at += step;
    }
  }
}

/// Paints the lines in view from the row cache, and the cursor. Repaints
/// on scrolling and on every screen change, without a rebuild.
class TerminalPainter extends CustomPainter {
  TerminalPainter({
    required this.screen,
    required this.colors,
    required this.metrics,
    required this.vertical,
    required this.horizontal,
    required this.cache,
    required this.follow,
    required this.focused,
  }) : super(repaint: Listenable.merge([screen, vertical, horizontal]));

  final TermScreen screen;
  final SaiColors colors;
  final TermMetrics metrics;
  final ScrollController vertical;
  final ScrollController horizontal;
  final TermRowCache cache;

  /// Pinned to the bottom: drawn at the newest lines even before the
  /// scroll view catches up with them.
  final bool Function() follow;
  final bool focused;

  /// The last paint's first line and line count.
  static ({int first, int count})? debugLastPaint;

  static double _offset(ScrollController c) =>
      c.hasClients && c.positions.length == 1 ? c.offset : 0;

  /// The last paint's cursor box (local to the grid), for tests.
  static Rect? debugCursor;

  /// Where a view [height] tall that follows the output starts: at the
  /// newest lines, or higher if the cursor's row would be above them (a
  /// tall screen under the keyboard), so the cursor stays in view.
  static double followTop(TermScreen s, double lh, double height) {
    final bottom = math.max(0.0, s.totalLines * lh - height);
    final cur = s.cursor;
    if (cur == null) return bottom;
    final y = (s.scrollback.length + cur.$1) * lh;
    return y < bottom ? math.max(0.0, y + lh - height) : bottom;
  }

  /// Where the view starts, in pixels from the top of the scrollback.
  double top(double height) {
    final lh = metrics.lineHeight;
    if (follow()) return followTop(screen, lh, height);
    final bottom = math.max(0.0, screen.totalLines * lh - height);
    return math.min(_offset(vertical), bottom);
  }

  /// Cells the character at the cursor takes: two on a wide one.
  int _cursorCells((int, int) cur) {
    if (cur.$1 >= screen.lines.length) return 1;
    var col = 0;
    for (final r in screen.lines[cur.$1]) {
      if (cur.$2 < col + r.cols) return r.wide ? 2 : 1;
      col += r.cols;
    }
    return 1;
  }

  @override
  void paint(Canvas canvas, Size size) {
    final lh = metrics.lineHeight;
    final y0 = top(size.height);
    final x0 = _offset(horizontal);
    final total = screen.totalLines;
    final first = (y0 / lh).floor().clamp(0, total);
    final end = ((y0 + size.height) / lh).ceil().clamp(first, total);
    canvas.save();
    canvas.clipRect(Offset.zero & size);
    for (var i = first; i < end; i++) {
      canvas.save();
      canvas.translate(-x0, i * lh - y0);
      canvas.drawPicture(cache.row(screen.line(i), colors, metrics));
      canvas.restore();
    }
    final cur = screen.cursor;
    if (cur != null && !screen.exited) {
      final i = screen.scrollback.length + cur.$1;
      final rect = Rect.fromLTWH(
        TermMetrics.pad + cur.$2 * metrics.cell - x0,
        i * lh - y0,
        metrics.cell * _cursorCells(cur),
        lh,
      );
      debugCursor = rect;
      if (focused) {
        canvas.drawRect(
          rect,
          Paint()..color = colors.accent.withValues(alpha: 0.55),
        );
      } else {
        canvas.drawRect(
          rect.deflate(0.5),
          Paint()
            ..color = colors.accent
            ..style = PaintingStyle.stroke,
        );
      }
    }
    canvas.restore();
    cache.trim();
    debugLastPaint = (first: first, count: end - first);
  }

  @override
  bool shouldRepaint(TerminalPainter old) =>
      !identical(old.screen, screen) ||
      old.colors != colors ||
      old.metrics != metrics ||
      old.focused != focused;
}

/// What the soft keyboard holds while typing into a terminal: two
/// invisible characters, so a backspace has something to delete.
const termInputBase = '​​';

/// A terminal's grid: scrolled through its scrollback (and panned, when
/// the desktop's size is wider than the view), typed into through the
/// keyboard and the key row. A device's terminal is resized to fit the
/// view; a desktop's keeps its size.
class TerminalView extends ConsumerStatefulWidget {
  const TerminalView({
    super.key,
    required this.term,
    required this.focus,
    required this.ctrl,
    required this.alt,
  });

  final TermKey term;

  /// Shared with the screen's keyboard button.
  final FocusNode focus;

  /// Sticky modifiers, shared with the key row: they apply to the next
  /// key.
  final ValueNotifier<bool> ctrl;
  final ValueNotifier<bool> alt;

  /// Builds so far, for tests: events must not rebuild it.
  @visibleForTesting
  static int builds = 0;

  @override
  ConsumerState<TerminalView> createState() => TerminalViewState();
}

class TerminalViewState extends ConsumerState<TerminalView>
    with TextInputClient {
  late final ScrollController _v;
  late final ScrollController _h;
  final _cache = TermRowCache();
  FocusNode get _focus => widget.focus;
  TextInputConnection? _conn;
  TextEditingValue _value = const TextEditingValue(
    text: termInputBase,
    selection: TextSelection.collapsed(offset: termInputBase.length),
  );
  bool _follow = true;

  /// The content's size in lines and cells: only this rebuilds per event
  /// (when the scrollback grows or the size changes).
  final _extent = ValueNotifier<(int, int)>((0, 0));
  int _dropped = 0;
  Size? _box;
  TermMetrics? _m;
  bool _keyboardUp = false;

  /// The last size asked for, and for which view size.
  (Size, (int, int))? _asked;

  ValueNotifier<bool> get ctrl => widget.ctrl;
  ValueNotifier<bool> get alt => widget.alt;

  late final TermController _ctrl;

  @override
  void initState() {
    super.initState();
    final c = _ctrl = ref.read(termProvider(widget.term).notifier);
    _follow = c.scrollY.isInfinite;
    _v = ScrollController(
      initialScrollOffset: c.scrollY.isInfinite ? 0 : c.scrollY,
    );
    _h = ScrollController(initialScrollOffset: c.scrollX)
      ..addListener(() {
        if (_h.hasClients) _ctrl.scrollX = _h.offset;
      });
    _focus.addListener(_focusChanged);
    c.screen.addListener(_screenChanged);
    c.toBottom.addListener(_toBottom);
    _dropped = c.screen.dropped;
    _extent.value = (c.screen.totalLines, c.screen.widest);
    ref.listenManual(termProvider(widget.term), (prev, s) {
      // Typing stops when the shell exits or the terminal goes.
      if (!_canType) _closeInput();
      // Fit once the size is known, and again if it changed under us.
      if (prev?.loaded != s.loaded ||
          prev?.cols != s.cols ||
          prev?.rows != s.rows) {
        SchedulerBinding.instance.addPostFrameCallback((_) {
          if (mounted) _fitTo(_box);
        });
      }
    });
  }

  @override
  void dispose() {
    final c = _ctrl;
    c.screen.removeListener(_screenChanged);
    c.toBottom.removeListener(_toBottom);
    c.scrollY = _follow || !_v.hasClients ? double.infinity : _v.offset;
    _closeInput();
    _focus.removeListener(_focusChanged);
    _v.dispose();
    _h.dispose();
    _extent.dispose();
    _cache.clear();
    super.dispose();
  }

  // -- Screen and scrolling.

  void _screenChanged() {
    final s = _ctrl.screen;
    final lh = _m?.lineHeight ?? 16;
    // Lines dropped off the scrollback's top: a view scrolled up stays on
    // the same text.
    final gone = s.dropped - _dropped;
    _dropped = s.dropped;
    if (!_follow && gone > 0 && _v.hasClients) {
      _v.jumpTo(math.max(0, _v.offset - gone * lh));
    }
    final next = (s.totalLines, s.widest);
    if (next != _extent.value) {
      _extent.value = next;
      if (_follow) _jumpBottomAfterLayout();
    }
  }

  /// Where following the output puts the scroll view.
  double _followTarget() {
    final p = _v.position;
    final t = TerminalPainter.followTop(
      _ctrl.screen,
      _m?.lineHeight ?? 16,
      p.viewportDimension,
    );
    return t.clamp(p.minScrollExtent, p.maxScrollExtent);
  }

  void _jumpBottomAfterLayout() {
    SchedulerBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_follow || !_v.hasClients) return;
      final t = _followTarget();
      if (_v.offset != t) _v.jumpTo(t);
    });
  }

  void _toBottom() {
    _follow = true;
    if (_v.hasClients) _v.jumpTo(_followTarget());
    _jumpBottomAfterLayout();
  }

  bool _onScroll(ScrollNotification n) {
    if (n.metrics.axis != Axis.vertical) return false;
    final user =
        (n is ScrollUpdateNotification && n.dragDetails != null) ||
        n is UserScrollNotification ||
        (n is ScrollEndNotification);
    if (user && _v.hasClients) {
      final lh = _m?.lineHeight ?? 16;
      _follow = (n.metrics.pixels - _followTarget()).abs() <= lh / 2;
    }
    return false;
  }

  /// Fit a device's terminal to the view after a real change of size
  /// (rotating, a split), and keep the cursor in view.
  void _layout(Size size) {
    if (_box == size) return;
    _box = size;
    if (_follow) _jumpBottomAfterLayout();
    SchedulerBinding.instance.addPostFrameCallback((_) {
      if (mounted && _box == size) _fitTo(size);
    });
  }

  void _fitTo(Size? size) {
    final m = _m;
    if (size == null || m == null) return;
    final s = ref.read(termProvider(widget.term));
    if (!s.loaded || s.desktop || s.closed || s.exited || s.error != null) {
      return;
    }
    final fitted = m.fit(size);
    // The keyboard coming or going isn't a resize: with it up the rows
    // stay and the view scrolls to keep the cursor's row above the key
    // row (a resize would cost the computer a snapshot, and the history
    // that scrolled meanwhile).
    final want = _keyboardUp ? (fitted.$1, s.rows) : fitted;
    // Asked once per view size: a computer that settles on another size
    // isn't asked again until the view changes.
    if (_asked == (size, want)) return;
    _asked = (size, want);
    if (want != (s.cols, s.rows)) unawaited(_ctrl.fit(want.$1, want.$2));
  }

  // -- Typing.

  bool get _canType {
    final s = ref.read(termProvider(widget.term));
    return s.loaded && !s.closed && !s.exited && s.error == null;
  }

  void _focusChanged() {
    if (_focus.hasFocus) {
      _openInput();
    } else {
      _closeInput();
    }
    if (mounted) setState(() {});
  }

  void _openInput() {
    if (!_canType) return;
    if (_conn == null || !_conn!.attached) {
      final dark = SaiTheme.of(context).colors.isDark;
      _conn = TextInput.attach(
        this,
        TextInputConfiguration(
          viewId: View.of(context).viewId,
          inputType: TextInputType.multiline,
          inputAction: TextInputAction.newline,
          autocorrect: false,
          enableSuggestions: false,
          enableIMEPersonalizedLearning: false,
          smartDashesType: SmartDashesType.disabled,
          smartQuotesType: SmartQuotesType.disabled,
          keyboardAppearance: dark ? Brightness.dark : Brightness.light,
        ),
      );
      _reset();
    }
    _conn!.show();
  }

  void _closeInput() {
    _conn?.close();
    _conn = null;
  }

  /// Show the keyboard (a tap on the grid, or the keyboard button).
  void showKeyboard() {
    if (!_canType) return;
    if (_focus.hasFocus) {
      _openInput();
    } else {
      _focus.requestFocus();
    }
  }

  void hideKeyboard() => _focus.unfocus();

  bool get keyboardShown => _focus.hasFocus && (_conn?.attached ?? false);

  void _reset() {
    _value = const TextEditingValue(
      text: termInputBase,
      selection: TextSelection.collapsed(offset: termInputBase.length),
    );
    _conn?.setEditingState(_value);
  }

  /// Type [text] with the sticky modifiers, which then let go.
  void type(String text) {
    if (!_canType || text.isEmpty) return;
    final c = ctrl.value;
    final a = alt.value;
    if (c || a) {
      final first = String.fromCharCodes([text.runes.first]);
      final rest = text.substring(first.length);
      _ctrl.send(withMods(first, ctrl: c, alt: a) + rest);
      ctrl.value = false;
      alt.value = false;
    } else {
      _ctrl.send(text);
    }
  }

  /// A key-row key.
  void key(String name) {
    if (!_canType) return;
    HapticFeedback.selectionClick();
    switch (name) {
      case 'ctrl':
        ctrl.value = !ctrl.value;
      case 'alt':
        alt.value = !alt.value;
      case 'esc' || 'tab' || 'left' || 'up' || 'down' || 'right':
        _ctrl.send(keyRowBytes(name, ctrl: ctrl.value, alt: alt.value));
        ctrl.value = false;
        alt.value = false;
      default:
        type(name);
    }
  }

  KeyEventResult _onKey(FocusNode node, KeyEvent e) {
    if (!_canType) return KeyEventResult.ignored;
    final hw = HardwareKeyboard.instance;
    final bytes = hardwareKeyBytes(
      e,
      ctrl: hw.isControlPressed || ctrl.value,
      alt: alt.value,
      option: hw.isAltPressed,
      shift: hw.isShiftPressed,
      meta: hw.isMetaPressed,
    );
    if (bytes == null) return KeyEventResult.ignored;
    _ctrl.send(bytes);
    ctrl.value = false;
    alt.value = false;
    return KeyEventResult.handled;
  }

  @override
  TextEditingValue? get currentTextEditingValue => _value;

  @override
  AutofillScope? get currentAutofillScope => null;

  @override
  void updateEditingValue(TextEditingValue value) {
    // An input method still composing: wait for what it settles on.
    if (value.composing.isValid && !value.composing.isCollapsed) {
      _value = value;
      return;
    }
    final base = termInputBase;
    final text = value.text;
    if (text == base) {
      // Only the caret moved (the space-bar trackpad): put it back at the
      // end, so the next key lands where it's expected.
      _reset();
      return;
    }
    // What changed between the same start and the same end: the caret
    // may have been moved before the edit.
    var head = 0;
    final n = math.min(base.length, text.length);
    while (head < n && base.codeUnitAt(head) == text.codeUnitAt(head)) {
      head++;
    }
    var tail = 0;
    while (tail < n - head &&
        base.codeUnitAt(base.length - 1 - tail) ==
            text.codeUnitAt(text.length - 1 - tail)) {
      tail++;
    }
    final deleted = base.length - head - tail;
    final added = text
        .substring(head, text.length - tail)
        .replaceAll('\u200b', '')
        .replaceAll('\n', '\r');
    final out = StringBuffer();
    for (var i = 0; i < deleted; i++) {
      out.write('\x7f');
    }
    if (out.isNotEmpty) _ctrl.send(out.toString());
    if (added.isNotEmpty) type(added);
    _reset();
  }

  @override
  void performAction(TextInputAction action) {
    // A multiline keyboard puts its return in the text.
    if (action == TextInputAction.newline) return;
    type('\r');
  }

  @override
  void updateFloatingCursor(RawFloatingCursorPoint point) {}

  @override
  void showAutocorrectionPromptRect(int start, int end) {}

  @override
  void connectionClosed() {
    _conn = null;
    if (_focus.hasFocus) _focus.unfocus();
  }

  @override
  void performPrivateCommand(String action, Map<String, dynamic> data) {}

  @override
  void insertTextPlaceholder(Size size) {}

  @override
  void removeTextPlaceholder() {}

  @override
  void showToolbar() {}

  @override
  void didChangeInputControl(
    TextInputControl? oldControl,
    TextInputControl? newControl,
  ) {}

  @override
  void performSelector(String selectorName) {}

  @override
  void insertContent(KeyboardInsertedContent content) {}

  // -- Building.

  @override
  Widget build(BuildContext context) {
    assert(() {
      TerminalView.builds++;
      return true;
    }());
    final t = SaiTheme.of(context);
    final c = t.colors;
    final m = _m = TermMetrics(t);
    _keyboardUp = MediaQuery.viewInsetsOf(context).bottom > 0;
    // Rebuilt when the status changes (typing allowed or not).
    ref.watch(termProvider(widget.term));
    final screen = _ctrl.screen;
    final painter = TerminalPainter(
      screen: screen,
      colors: c,
      metrics: m,
      vertical: _v,
      horizontal: _h,
      cache: _cache,
      follow: () => _follow,
      focused: _focus.hasFocus,
    );
    return Focus(
      focusNode: _focus,
      onKeyEvent: _onKey,
      child: GestureDetector(
        key: TermKeys.grid,
        behavior: HitTestBehavior.opaque,
        onTap: showKeyboard,
        child: ColoredBox(
          color: c.bg,
          child: LayoutBuilder(
            builder: (context, box) {
              final size = box.biggest;
              _layout(size);
              return Stack(
                fit: StackFit.expand,
                children: [
                  RepaintBoundary(child: CustomPaint(painter: painter)),
                  NotificationListener<ScrollNotification>(
                    onNotification: _onScroll,
                    child: RawScrollbar(
                      controller: _v,
                      thumbColor: c.lineStrong,
                      thickness: 4,
                      radius: const Radius.circular(SaiSpace.radius),
                      child: SingleChildScrollView(
                        controller: _v,
                        child: SingleChildScrollView(
                          controller: _h,
                          scrollDirection: Axis.horizontal,
                          child: ValueListenableBuilder<(int, int)>(
                            valueListenable: _extent,
                            builder: (context, e, _) {
                              // As wide as the widest line (a desktop's
                              // terminal, or history from before a
                              // resize): wider than the view pans.
                              final w = math.max(
                                size.width,
                                2 * TermMetrics.pad + e.$2 * m.cell,
                              );
                              return SizedBox(
                                width: w,
                                height: math.max(
                                  size.height,
                                  e.$1 * m.lineHeight,
                                ),
                              );
                            },
                          ),
                        ),
                      ),
                    ),
                  ),
                ],
              );
            },
          ),
        ),
      ),
    );
  }
}

/// The keys a phone keyboard lacks: esc, sticky ctrl and alt, tab, the
/// arrows and `| ~ / -`.
class TermKeyRow extends StatelessWidget {
  const TermKeyRow({
    super.key,
    required this.onKey,
    required this.ctrl,
    required this.alt,
    this.enabled = true,
  });

  final ValueChanged<String> onKey;
  final ValueListenable<bool> ctrl;
  final ValueListenable<bool> alt;
  final bool enabled;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    Widget face(String name, Color ink) => switch (name) {
      'left' => SaiIcon(SaiIcons.arrowLeft, color: ink, label: 'Left'),
      'right' => SaiIcon(SaiIcons.arrowRight, color: ink, label: 'Right'),
      'up' => SaiIcon(SaiIcons.arrowUp, color: ink, label: 'Up'),
      'down' => SaiIcon(SaiIcons.arrowDown, color: ink, label: 'Down'),
      'esc' || 'ctrl' || 'alt' || 'tab' => SaiLabel(name, color: ink),
      _ => Text(name, style: t.body.copyWith(color: ink)),
    };
    Widget key(String name) {
      final sticky = name == 'ctrl'
          ? ctrl
          : name == 'alt'
          ? alt
          : null;
      Widget cell(bool on) => SaiPressable(
        key: TermKeys.key(name),
        onTap: enabled ? () => onKey(name) : null,
        selected: on,
        label: sticky != null ? name : null,
        builder: (context, pressed) => Padding(
          padding: const EdgeInsets.symmetric(
            horizontal: SaiSpace.xxs,
            vertical: SaiSpace.xs,
          ),
          child: DecoratedBox(
            decoration: BoxDecoration(
              color: on ? c.fg : (pressed ? c.highlight : null),
              borderRadius: BorderRadius.circular(SaiSpace.radius),
            ),
            child: SizedBox(
              width: double.infinity,
              height: double.infinity,
              child: Center(
                child: face(
                  name,
                  !enabled
                      ? c.faint
                      : on
                      ? c.bg
                      : c.body,
                ),
              ),
            ),
          ),
        ),
      );
      if (sticky == null) return cell(false);
      return ValueListenableBuilder<bool>(
        valueListenable: sticky,
        builder: (context, on, _) => cell(on),
      );
    }

    return DecoratedBox(
      key: TermKeys.keyRow,
      decoration: BoxDecoration(
        color: c.surface,
        border: Border(top: BorderSide(color: c.line)),
      ),
      child: SizedBox(
        height: SaiKit.minTouch,
        child: LayoutBuilder(
          builder: (context, box) {
            final n = termKeyNames.length;
            // Full touch targets; the row scrolls sideways where they
            // don't all fit.
            const w = SaiKit.minTouch;
            final keys = [
              for (final name in termKeyNames)
                SizedBox(width: w, height: SaiKit.minTouch, child: key(name)),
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
}
