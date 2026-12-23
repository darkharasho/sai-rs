import 'dart:convert';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/chat/chat_screen.dart';
import 'package:sai_rs/chat/transcript.dart';
import 'package:sai_rs/chat/working.dart';

import '../support/harness.dart';
import 'chat_test.dart' show ChatDesk, batch, item, openChat, snap;

Map<String, Object?> tool(
  String id,
  String name,
  Map<String, Object?> input, {
  String status = 'running',
}) => item('tool', {
  'id': id,
  'name': name,
  'input': input,
  'output': '',
  'status': status,
});

/// A snapshot of a running turn, [elapsedMs] into it (null: an older
/// desktop that doesn't say).
Map<String, Object?> busySnap(
  List<Map<String, Object?>> items, {
  int? elapsedMs,
  List<String> queued = const [],
}) => {
  ...snap(items, working: true, queued: queued),
  'busy': true,
  'turn_elapsed_ms': ?elapsedMs,
};

void main() {
  test('tool_verbs_match_the_desktop_fixture', () {
    final fx = jsonDecode(
      File('../crates/app/fixtures/tool_verbs.json').readAsStringSync(),
    ) as Map<String, Object?>;
    final cases = fx['cases']! as List<Object?>;
    expect(cases.length, greaterThanOrEqualTo(20));
    for (final c in cases.cast<Map<String, Object?>>()) {
      final name = c['name']! as String;
      expect(
        toolVerb(name, toolSummary(name, c['input'])),
        c['verb'],
        reason: '$c',
      );
    }
  });

  test('working_line_verbs', () {
    List<Item> items(List<Map<String, Object?>> j) => Item.listFrom(j);
    String verb(List<Map<String, Object?>> j) =>
        turnStatus(items(j), firstIndex: 0, chatId: 'c1').verb;
    final user = item('user', 'fix the build');
    expect(
      verb([
        user,
        tool('t1', 'Read', {'file_path': 'src/main.rs'}),
      ]),
      'Reading src/main.rs…',
    );
    expect(verb([user, item('thinking', 'hmm')]), 'Thinking…');
    expect(verb([user, item('assistant', 'Looking')]), 'Writing…');
    expect(
      verb([
        user,
        item('approval', {
          'id': 'a1',
          'title': 'Edit main.rs',
          'detail': '',
          'state': 'pending',
        }),
      ]),
      'Waiting for your approval…',
    );
    expect(
      verb([
        user,
        item('question', {
          'id': 'q1',
          'questions': <Object?>[],
          'answers': null,
          'reply': null,
        }),
      ]),
      'Waiting for your answer…',
    );
    // Nothing yet this turn, or a finished tool: an idle word, picked the
    // desktop's way (chat id bytes + where the turn starts).
    const idle = [
      'Pondering…',
      'Tinkering…',
      'Percolating…',
      'Noodling…',
      'Brewing…',
      'Mulling…',
    ];
    // 'c1' is 99 + 49; the turn starts at 1: 149 % 6 = 5.
    expect(verb([user]), idle[5]);
    expect(
      verb([
        user,
        tool('t1', 'Bash', {'command': 'ls'}, status: 'done'),
      ]),
      idle[5],
    );
    // The turn start counts from the whole chat (first_index).
    expect(
      turnStatus(items([user]), firstIndex: 4, chatId: 'c1').verb,
      idle[(148 + 5) % 6],
    );
    // Tools of this turn only.
    final s = turnStatus(
      items([
        tool('t0', 'Bash', {'command': 'old'}, status: 'done'),
        user,
        tool('t1', 'Bash', {'command': 'ls'}, status: 'done'),
        tool('t2', 'Grep', {'pattern': 'fn main'}),
      ]),
      firstIndex: 0,
      chatId: 'c1',
    );
    expect(s.tools, 2);
    expect(s.verb, 'Searching fn main…');
  });

  test('spinner_steps_like_the_desktop', () {
    int at(int ms) => spinnerStep(Duration(milliseconds: ms));
    expect(
      [for (var i = 0; i <= 12; i++) at(i * 120)],
      [
        0, 1, 2, 3, 4, 5, 4, 3, 2, 1, 0, 1, 2, //
      ],
    );
    expect(at(119), 0);
    expect(spinnerFrames, ['·', '✢', '✳', '✶', '✻', '✽']);
    expect(fmtDuration(const Duration(seconds: 12)), '12s');
    expect(fmtDuration(const Duration(seconds: 72)), '1m 12s');
  });

  testWidgets('working_line_shows_the_verb_in_the_transcript', (tester) async {
    final desk = ChatDesk(
      busySnap([
        item('user', 'fix the build'),
        tool('t1', 'Read', {'file_path': 'src/main.rs'}),
      ], elapsedMs: 3000),
    );
    await openChat(tester, desk);
    final line = find.byKey(ChatKeys.working);
    expect(line, findsOneWidget);
    expect(
      find.descendant(of: line, matching: find.text('Reading src/main.rs…')),
      findsOneWidget,
    );
    // Fixed between the transcript and the composer, not in the list.
    final transcript = tester.getRect(find.byKey(ChatKeys.transcript));
    expect(
      find.descendant(of: find.byKey(ChatKeys.transcript), matching: line),
      findsNothing,
    );
    expect(tester.getRect(line).top, greaterThanOrEqualTo(transcript.bottom));
    expect(
      tester.getRect(line).bottom,
      lessThanOrEqualTo(tester.getRect(find.byKey(ChatKeys.composer)).top),
    );
    // The next event moves it on.
    desk.topic.event(
      batch([
        {
          'kind': 'tool_end',
          'id': 't1',
          'output': 'fn main() {}',
          'is_error': false,
        },
        {'kind': 'thinking_delta', 'text': 'so the import'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(
      find.descendant(of: line, matching: find.text('Thinking…')),
      findsOneWidget,
    );
    expect(
      find.descendant(of: line, matching: find.text('(3s · 1 tool)')),
      findsOneWidget,
    );
  });

  testWidgets('working_line_elapsed_from_turn_elapsed_ms', (tester) async {
    final desk = ChatDesk(
      busySnap([
        item('user', 'fix the build'),
        tool('t1', 'Bash', {'command': 'cargo build'}, status: 'done'),
        tool('t2', 'Bash', {'command': 'cargo test'}, status: 'done'),
        tool('t3', 'Read', {'file_path': 'src/main.rs'}),
      ], elapsedMs: 34000),
    );
    await openChat(tester, desk);
    expect(find.text('(34s · 3 tools)'), findsOneWidget);
    await tester.pump(const Duration(seconds: 1));
    expect(find.text('(35s · 3 tools)'), findsOneWidget);
    // Reconnecting picks the desktop's clock up again.
    desk.topic.snapshotOnSubscribe(
      busySnap([
        item('user', 'fix the build'),
        tool('t3', 'Read', {'file_path': 'src/main.rs'}),
      ], elapsedMs: 90000),
    );
    desk.topic.lose();
    // It resubscribes 2 s after the loss; a second on, 91 s.
    await tester.pump(const Duration(seconds: 3));
    await tester.pump();
    expect(find.text('(1m 31s · 1 tool)'), findsOneWidget);
  });

  testWidgets('working_line_times_from_now_without_turn_elapsed_ms', (
    tester,
  ) async {
    final desk = ChatDesk(
      busySnap([
        item('user', 'fix the build'),
        tool('t1', 'Read', {'file_path': 'src/main.rs'}),
      ]),
    );
    await openChat(tester, desk);
    expect(find.text('(0s · 1 tool)'), findsOneWidget);
    await tester.pump(const Duration(seconds: 5));
    expect(find.text('(5s · 1 tool)'), findsOneWidget);
  });

  testWidgets('worked_for_after_turn', (tester) async {
    final desk = ChatDesk(
      busySnap([
        item('user', 'fix the build'),
        item('assistant', 'Fixed.'),
      ], elapsedMs: 71000),
    );
    await openChat(tester, desk);
    expect(find.byKey(ChatKeys.working), findsOneWidget);
    expect(find.byKey(ChatKeys.worked), findsNothing);
    desk.topic.event(
      batch([
        {'kind': 'turn_done'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.working), findsNothing);
    expect(find.byKey(ChatKeys.worked), findsOneWidget);
    expect(find.text('Worked for 1m 11s'), findsOneWidget);
    // The next turn starts the clock again.
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': 'and the tests'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.worked), findsNothing);
    expect(find.byKey(ChatKeys.working), findsOneWidget);
  });

  testWidgets('spinner_glyphs_render', (tester) async {
    // The frames are drawn, not typeset: Lilex lacks ✢ ✳ ✶ ✻ ✽ and a
    // missing glyph would show as a box. Each frame paints something,
    // and each looks different.
    final keys = [for (var i = 0; i < spinnerFrames.length; i++) GlobalKey()];
    await tester.pumpWidget(
      wrap(
        Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            for (var i = 0; i < spinnerFrames.length; i++)
              RepaintBoundary(
                key: keys[i],
                child: SpinnerGlyph(
                  frame: i,
                  color: const Color(0xFFFFFFFF),
                  size: 16,
                ),
              ),
          ],
        ),
      ),
    );
    final painted = <int>[];
    final shapes = <String>{};
    await tester.runAsync(() async {
      for (final k in keys) {
        final b =
            k.currentContext!.findRenderObject()! as RenderRepaintBoundary;
        final image = await b.toImage(pixelRatio: 3);
        final bytes = (await image.toByteData(
          format: ui.ImageByteFormat.rawRgba,
        ))!.buffer.asUint8List();
        image.dispose();
        var lit = 0;
        final mask = StringBuffer();
        for (var i = 3; i < bytes.length; i += 4) {
          final on = bytes[i] > 128;
          if (on) lit++;
          mask.write(on ? '1' : '0');
        }
        painted.add(lit);
        shapes.add(mask.toString());
      }
    });
    for (final (i, n) in painted.indexed) {
      expect(n, greaterThan(0), reason: 'frame $i (${spinnerFrames[i]})');
    }
    expect(shapes.length, spinnerFrames.length, reason: 'frames differ');
    // The dot is the smallest, the last frame the fullest.
    expect(painted.first, lessThan(painted.last));
    // No frame is set as text anywhere.
    for (final t in tester.widgetList<Text>(find.byType(Text))) {
      for (final g in spinnerFrames.skip(1)) {
        expect(t.data ?? '', isNot(contains(g)));
      }
    }
  });

  testWidgets('working_line_is_sticky_while_scrolled_up', (tester) async {
    final desk = ChatDesk(
      busySnap([
        item('user', 'fix the build'),
        for (var i = 0; i < 60; i++) item('notice', 'step $i'),
        tool('t1', 'Read', {'file_path': 'src/main.rs'}),
      ], elapsedMs: 3000),
    );
    await openChat(tester, desk);
    final line = find.byKey(ChatKeys.working);
    final before = tester.getRect(line);
    await tester.drag(find.byKey(ChatKeys.transcript), const Offset(0, 600));
    await tester.pumpAndSettle();
    // Scrolled back: the newest items are off screen, the line isn't.
    expect(find.text('— step 59'), findsNothing);
    expect(line, findsOneWidget);
    expect(tester.getRect(line), before);
    expect(
      find.descendant(of: line, matching: find.text('Reading src/main.rs…')),
      findsOneWidget,
    );
  });
}
