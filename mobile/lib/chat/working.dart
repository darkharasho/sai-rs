/// The working line: what the agent is doing right now, as the desktop's
/// status line says it (crates/app/src/chat_view/footer.rs, `live_line`
/// and `tool_verb`), and "Worked for …" once the turn is over.
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:clock/clock.dart';
import 'package:flutter/widgets.dart';

import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'transcript.dart';

/// The spinner's frames, as on the desktop. They're drawn
/// ([SpinnerGlyph]), not set as text: Lilex lacks most of them.
const spinnerFrames = ['·', '✢', '✳', '✶', '✻', '✽'];

/// One spinner step every this long.
const spinnerStepEvery = Duration(milliseconds: 120);

/// The frame [elapsed] into a turn: up through the frames and back down.
int spinnerStep(Duration elapsed) {
  final n = spinnerFrames.length * 2 - 2;
  final step = elapsed.inMilliseconds ~/ spinnerStepEvery.inMilliseconds % n;
  return step < spinnerFrames.length ? step : n - step;
}

/// 12s, 1m 2s.
String fmtDuration(Duration d) {
  final s = d.inSeconds < 0 ? 0 : d.inSeconds;
  return s < 60 ? '${s}s' : '${s ~/ 60}m ${s % 60}s';
}

/// What a running tool is doing, as a status-line verb (`tool_verb`).
/// [summary] is [toolSummary]'s.
String toolVerb(String name, String summary) {
  final short = String.fromCharCodes(summary.runes.take(60));
  final verb = switch (name) {
    'Read' || 'read_file' || 'view' => 'Reading',
    'Edit' ||
    'MultiEdit' ||
    'Write' ||
    'edit_file' ||
    'write_file' ||
    'apply_patch' => 'Editing',
    'Bash' || 'shell' || 'exec_command' || 'run_command' => 'Running',
    'Grep' || 'Glob' || 'search' || 'grep' || 'find' => 'Searching',
    'WebFetch' || 'WebSearch' || 'web_search' || 'fetch' => 'Browsing',
    'Task' || 'Agent' => 'Delegating',
    _ => null,
  };
  if (verb == null) return '$name…';
  return short.isEmpty ? '$verb…' : '$verb $short…';
}

/// Words for a turn with nothing to show yet, picked per chat and turn.
const idleWords = [
  'Pondering',
  'Tinkering',
  'Percolating',
  'Noodling',
  'Brewing',
  'Mulling',
];

/// The running turn as the working line says it.
@immutable
class TurnStatus {
  const TurnStatus(this.verb, this.tools);

  final String verb;

  /// Tool calls so far this turn.
  final int tools;

  @override
  bool operator ==(Object other) =>
      other is TurnStatus && other.verb == verb && other.tools == tools;

  @override
  int get hashCode => Object.hash(verb, tools);
}

/// This turn (everything since the last thing you sent) of [items], whose
/// first is item [firstIndex] of chat [chatId]: the verb from its latest
/// item and its tool count.
TurnStatus turnStatus(
  List<Item> items, {
  required int firstIndex,
  required String chatId,
}) {
  var start = 0;
  for (var i = items.length - 1; i >= 0; i--) {
    if (items[i] is UserItem) {
      start = i + 1;
      break;
    }
  }
  var tools = 0;
  for (var i = start; i < items.length; i++) {
    if (items[i] is ToolItem) tools++;
  }
  final last = start < items.length ? items.last : null;
  final verb = switch (last) {
    ToolItem(status: ToolStatus.running, :final name, :final input) => toolVerb(
      name,
      toolSummary(name, input),
    ),
    ThinkingItem() => 'Thinking…',
    AssistantItem() => 'Writing…',
    ApprovalItem(state: ApprovalState.pending) => 'Waiting for your approval…',
    QuestionItem(pending: true) => 'Waiting for your answer…',
    _ => () {
      // Where the turn starts in the whole chat, as the desktop counts.
      var sum = firstIndex + start;
      for (final b in chatId.codeUnits) {
        sum += b;
      }
      return '${idleWords[sum % idleWords.length]}…';
    }(),
  };
  return TurnStatus(verb, tools);
}

/// The short form of a tool call's input, as the desktop shows it
/// (`summarize_input`): the command, path, pattern, URL… first line only,
/// at most 200 characters.
String toolSummary(String name, Object? input) {
  String? s(String k) {
    final v = input is Map ? input[k] : null;
    return v is String ? v : null;
  }

  var out = switch (name) {
    'Bash' || 'bash' || 'shell' => s('command'),
    'Read' ||
    'Write' ||
    'Edit' ||
    'MultiEdit' ||
    'NotebookEdit' => s('file_path') ?? s('path'),
    'Glob' || 'Grep' => s('pattern'),
    'WebFetch' => s('url'),
    'WebSearch' => s('query'),
    'Task' || 'Agent' => s('description'),
    _ => null,
  };
  if (out == null && input is Map) {
    for (final v in input.values) {
      if (v is String) {
        out = v;
        break;
      }
    }
  }
  // Rust's `lines()`: split at \n, a \r before it dropped.
  var line = (out ?? '').split('\n').first;
  if (line.endsWith('\r')) line = line.substring(0, line.length - 1);
  return String.fromCharCodes(line.runes.take(200));
}

// ---------------------------------------------------------------------------
// Widgets

/// Rebuilds [builder] with the time since [started], once per spinner
/// step and only while it is shown (a [TickerMode] that is off pauses it).
/// One timer per clock: the rest of the screen isn't rebuilt.
class TurnClock extends StatefulWidget {
  const TurnClock({super.key, required this.started, required this.builder});

  final DateTime started;
  final Widget Function(BuildContext context, Duration elapsed) builder;

  @override
  State<TurnClock> createState() => _TurnClockState();
}

class _TurnClockState extends State<TurnClock> {
  Timer? _timer;
  bool _on = true;

  Duration get _elapsed {
    final d = clock.now().difference(widget.started);
    return d.isNegative ? Duration.zero : d;
  }

  void _arm() {
    _timer?.cancel();
    _timer = null;
    if (!_on) return;
    final every = spinnerStepEvery.inMilliseconds;
    final next = every - _elapsed.inMilliseconds % every;
    _timer = Timer(Duration(milliseconds: next), () {
      if (!mounted) return;
      setState(() {});
      _arm();
    });
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _on = TickerMode.valuesOf(context).enabled;
    _arm();
  }

  @override
  void didUpdateWidget(TurnClock old) {
    super.didUpdateWidget(old);
    if (old.started != widget.started) _arm();
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.builder(context, _elapsed);
}

/// The status line at the end of the transcript while a turn runs:
/// `✳ Reading src/main.rs… (34s · 3 tools)`.
class WorkingLine extends StatelessWidget {
  const WorkingLine({super.key, required this.started, required this.status});

  final DateTime started;
  final TurnStatus status;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final tools = status.tools;
    final count = tools == 0
        ? ''
        : tools == 1
        ? ' · 1 tool'
        : ' · $tools tools';
    return TurnClock(
      started: started,
      builder: (context, elapsed) => _StatusRow(
        glyph: SpinnerGlyph(
          frame: spinnerStep(elapsed),
          color: c.accent,
          size: t.type.bodyLine,
        ),
        text: status.verb,
        rest: '(${fmtDuration(elapsed)}$count)',
      ),
    );
  }
}

/// After a turn: `✻ Worked for 1m 12s`, faint.
class WorkedLine extends StatelessWidget {
  const WorkedLine({super.key, required this.took});

  final Duration took;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return _StatusRow(
      glyph: SpinnerGlyph(
        frame: 4,
        color: t.colors.faint,
        size: t.type.bodyLine,
      ),
      text: '',
      rest: 'Worked for ${fmtDuration(took)}',
    );
  }
}

/// The short layout's header part: the spinner and the elapsed time.
class HeaderClock extends StatelessWidget {
  const HeaderClock({super.key, required this.started, this.vertical = false});

  final DateTime started;

  /// The spinner above the time (a side rail), not beside it.
  final bool vertical;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return TurnClock(
      started: started,
      builder: (context, elapsed) {
        final glyph = SpinnerGlyph(
          frame: spinnerStep(elapsed),
          color: c.accent,
          size: t.type.bodyLine,
        );
        final time = Text(
          fmtDuration(elapsed),
          maxLines: 1,
          softWrap: false,
          overflow: TextOverflow.fade,
          style: t.caption.copyWith(color: c.muted),
        );
        if (vertical) {
          return Padding(
            padding: const EdgeInsets.symmetric(vertical: SaiSpace.xs),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                glyph,
                const SizedBox(height: SaiSpace.xxs),
                time,
              ],
            ),
          );
        }
        return Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            glyph,
            const SizedBox(width: SaiSpace.xxs),
            time,
          ],
        );
      },
    );
  }
}

class _StatusRow extends StatelessWidget {
  const _StatusRow({
    required this.glyph,
    required this.text,
    required this.rest,
  });

  final Widget glyph;
  final String text;
  final String rest;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    // A little air above the composer's hairline.
    return SizedBox(
      height: t.type.row + SaiSpace.xs,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(
          SaiSpace.m,
          0,
          SaiSpace.m,
          SaiSpace.xs,
        ),
        child: Row(
          children: [
            glyph,
            const SizedBox(width: SaiSpace.s),
            // The verb gives way first: the time and tool count stay.
            if (text.isNotEmpty) ...[
              Flexible(
                child: Text(
                  text,
                  maxLines: 1,
                  softWrap: false,
                  overflow: TextOverflow.ellipsis,
                  style: t.body.copyWith(color: c.fg),
                ),
              ),
              const SizedBox(width: SaiSpace.s),
            ],
            Text(
              rest,
              maxLines: 1,
              softWrap: false,
              style: t.body.copyWith(color: c.faint),
            ),
          ],
        ),
      ),
    );
  }
}

/// A spinner frame (index into [spinnerFrames]), drawn in a [size] box so
/// it never depends on a font having the glyph.
class SpinnerGlyph extends StatelessWidget {
  const SpinnerGlyph({
    super.key,
    required this.frame,
    required this.color,
    required this.size,
  });

  final int frame;
  final Color color;
  final double size;

  @override
  Widget build(BuildContext context) => Semantics(
    excludeSemantics: true,
    child: CustomPaint(
      size: Size.square(size),
      painter: _SpinnerPainter(frame.clamp(0, spinnerFrames.length - 1), color),
    ),
  );
}

class _SpinnerPainter extends CustomPainter {
  const _SpinnerPainter(this.frame, this.color);

  final int frame;
  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final s = size.shortestSide;
    final paint = Paint()
      ..color = color
      ..isAntiAlias = true;
    canvas.save();
    canvas.translate(size.width / 2, size.height / 2);
    final r = s * 0.40;
    switch (frame) {
      case 0: // ·
        canvas.drawCircle(Offset.zero, s * 0.09, paint);
      case 1: // ✢ four teardrops
        _petals(canvas, paint, 4, r, s * 0.20, 0);
      case 2: // ✳ eight spokes
        final line = Paint()
          ..color = color
          ..strokeWidth = s * 0.10
          ..strokeCap = StrokeCap.round
          ..isAntiAlias = true;
        for (var i = 0; i < 8; i++) {
          final a = i * math.pi / 4;
          canvas.drawLine(
            Offset.zero,
            Offset(math.sin(a) * r, -math.cos(a) * r),
            line,
          );
        }
      case 3: // ✶ six-pointed star
        final path = Path();
        for (var i = 0; i < 12; i++) {
          final a = i * math.pi / 6;
          final d = i.isEven ? r : r * 0.48;
          final p = Offset(math.sin(a) * d, -math.cos(a) * d);
          i == 0 ? path.moveTo(p.dx, p.dy) : path.lineTo(p.dx, p.dy);
        }
        canvas.drawPath(path..close(), paint);
      case 4: // ✻ six teardrops
        _petals(canvas, paint, 6, r, s * 0.22, 0);
      default: // ✽ eight heavy teardrops
        _petals(canvas, paint, 8, r, s * 0.24, math.pi / 8);
    }
    canvas.restore();
  }

  /// [n] teardrops from the centre, [w] wide at their round end.
  static void _petals(
    Canvas canvas,
    Paint paint,
    int n,
    double len,
    double w,
    double turn,
  ) {
    final half = w / 2;
    final petal = Path()
      ..moveTo(0, 0)
      ..lineTo(-half, -(len - half))
      ..arcToPoint(Offset(half, -(len - half)), radius: Radius.circular(half))
      ..close();
    for (var i = 0; i < n; i++) {
      canvas.save();
      canvas.rotate(turn + i * 2 * math.pi / n);
      canvas.drawPath(petal, paint);
      canvas.restore();
    }
  }

  @override
  bool shouldRepaint(_SpinnerPainter old) =>
      old.frame != frame || old.color != color;
}
