import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../kit/kit.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'files_data.dart';

/// Keys of the files and canvas views, for tests.
abstract final class FilesKeys {
  static const editor = ValueKey('files-editor');
  static const editorScroll = ValueKey('files-editor-scroll');
  static const tree = ValueKey('files-tree');
  static const canvasList = ValueKey('canvas-list');
  static const canvas = ValueKey('canvas-view');
  static const selectionMenu = ValueKey('files-selection-menu');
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
  }) : super(repaint: Listenable.merge([vertical, horizontal]));

  final BufferState state;
  final SaiThemeData theme;
  final EditorMetrics metrics;
  final ScrollController vertical;
  final ScrollController horizontal;
  final LineCache cache;

  /// The last paint's first line and line count (tests check that only
  /// the lines in view are drawn).
  static ({int first, int count})? debugLastPaint;

  /// The text of the lines last painted.
  static List<String> debugLastLines = const [];
  static double debugLineHeight = 16;
  static double debugTextLeft = 0;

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
      old.metrics.gutter != metrics.gutter;
}

/// A file, read-only: virtualised (only the lines in view are drawn),
/// scrolled natively both ways, live while the computer edits it, with a
/// long-press selection and COPY.
class EditorView extends ConsumerStatefulWidget {
  const EditorView({super.key, required this.file});

  final FileKey file;

  @override
  ConsumerState<EditorView> createState() => _EditorViewState();
}

class _EditorViewState extends ConsumerState<EditorView> {
  late final ScrollController _v;
  late final ScrollController _h;
  final _cache = LineCache();
  final _menu = OverlayPortalController();
  final _box = GlobalKey();
  EditorPainter? _painter;

  /// The word the long press started on: the selection grows from it.
  (int, int, int)? _anchor;

  BufferController get _ctrl => ref.read(bufferProvider(widget.file).notifier);

  @override
  void initState() {
    super.initState();
    final c = _ctrl;
    _v = ScrollController(initialScrollOffset: c.scrollY)..addListener(_moved);
    _h = ScrollController(initialScrollOffset: c.scrollX)
      ..addListener(() {
        if (_h.hasClients) _ctrl.scrollX = _h.offset;
      });
  }

  @override
  void dispose() {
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
    final s = ref.read(bufferProvider(widget.file));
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

  void _longPressStart(LongPressStartDetails d) {
    final p = _painter?.hit(d.localPosition);
    if (p == null) return;
    final w = _painter!.wordAt(p);
    _anchor = w;
    HapticFeedback.selectionClick();
    _ctrl.select(EditorSelection((w.$1, w.$2), (w.$1, w.$3)));
    _menu.hide();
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
    if (ref.read(bufferProvider(widget.file)).selection != null) _menu.show();
  }

  void _clear() {
    _menu.hide();
    _ctrl.select(null);
  }

  Future<void> _copy() async {
    final text = _ctrl.selectedText();
    _clear();
    if (text != null) await Clipboard.setData(ClipboardData(text: text));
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
    final s = ref.read(bufferProvider(widget.file));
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
        ContextMenuButtonItem(
          type: ContextMenuButtonType.copy,
          onPressed: () => unawaited(_copy()),
        ),
        ContextMenuButtonItem(
          type: ContextMenuButtonType.selectAll,
          onPressed: _ctrl.selectAll,
        ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final s = ref.watch(bufferProvider(widget.file));
    if (!s.loaded) {
      return s.error != null
          ? _message(t, s.error!, color: c.red)
          : _message(t, 'Opening…', color: c.faint);
    }
    if (s.tooLarge) {
      return _message(t, 'Too large to show here. Open it on the computer.');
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
    );
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _report();
    });
    final editor = OverlayPortal(
      controller: _menu,
      overlayChildBuilder: _menuOverlay,
      child: GestureDetector(
        key: FilesKeys.editorScroll,
        behavior: HitTestBehavior.opaque,
        onTap: s.selection == null ? null : _clear,
        onLongPressStart: _longPressStart,
        onLongPressMoveUpdate: _longPressMove,
        onLongPressEnd: _longPressEnd,
        child: ColoredBox(
          color: c.bg,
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
            ],
          ),
        ),
      ),
    );
    return Column(
      key: FilesKeys.editor,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (s.error != null)
          _Banner(text: s.error!, color: c.red)
        else if (s.reconnecting)
          _Banner(text: 'Reconnecting…', color: c.faint),
        Expanded(child: editor),
      ],
    );
  }
}

class _Banner extends StatelessWidget {
  const _Banner({required this.text, required this.color});

  final String text;
  final Color color;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: t.colors.line)),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(
          horizontal: SaiSpace.m,
          vertical: SaiSpace.xs,
        ),
        child: Text(text, style: t.caption.copyWith(color: color)),
      ),
    );
  }
}
