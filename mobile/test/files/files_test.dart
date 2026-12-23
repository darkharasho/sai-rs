import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/files/editor_view.dart';
import 'package:sai_rs/files/files_data.dart';
import 'package:sai_rs/files/files_slots.dart';
import 'package:sai_rs/kit/kit.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/layout/views.dart';
import 'package:sai_rs/link/link_api.dart';
import 'package:sai_rs/theme/tokens.g.dart';

import '../support/fake_link_api.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

const root = '/home/u/code/app';

final fixtures = Directory('../crates/link/fixtures/v1');

Map<String, Object?> fixture(String name) =>
    (jsonDecode(File('${fixtures.path}/$name.json').readAsStringSync())
            as Map<String, Object?>)['data']!
        as Map<String, Object?>;

Map<String, Object?> entry(String name, String kind, {int size = 0}) => {
  'name': name,
  'kind': kind,
  'size': size,
  'modified': 1766400000,
};

String bufferTopic(String path) => 'buffer/$root/$path';

/// A buffer snapshot of [text].
Map<String, Object?> bufferSnap(
  String text, {
  int version = 1,
  String language = 'Rust',
}) => {
  'path': '$root/x',
  'version': version,
  'lines': '\n'.allMatches(text).length + 1,
  'language': language,
  'text': text,
};

/// Spans as the desktop gives them: every line's first 2 chars a keyword.
Object? spansFor(Object? args, int version) {
  final a = args! as Map;
  final from = a['from'] as int;
  final to = a['to'] as int;
  return {
    'version': version,
    'lines': [
      for (var i = from; i < to; i++)
        [
          [0, 2, 'keyword'],
        ],
    ],
  };
}

/// Desktop `d1` with project [root]; [setup] runs on each fresh link.
class FilesDesk {
  FilesDesk({void Function(FakeLink)? setup}) {
    desks = FakeDesktops(api)
      ..add('d1', 'studio', [
        wsJson(root, [chatJson('c1', 'fix the build')]),
      ])
      ..setup = (id, link) {
        link.reply('fs.list', {'entries': <Object?>[]});
        link.reply('canvas.list', {'canvases': <Object?>[]});
        setup?.call(link);
      };
  }

  final api = FakeLinkApi();
  late final FakeDesktops desks;

  FakeLink get link => api.link('d1');
}

ProviderContainer container(WidgetTester tester) =>
    ProviderScope.containerOf(tester.element(find.byKey(ShellKeys.root)));

/// The app on a phone with project [root] open.
Future<void> openProject(WidgetTester tester, FilesDesk desk) async {
  usePhone(tester);
  await tester.pumpWidget(shellApp(desk.api));
  await tester.pumpAndSettle();
  container(tester).read(shellProvider.notifier).openProject('d1', root);
  await tester.pumpAndSettle();
}

Future<void> openFile(WidgetTester tester, FilesDesk desk, String path) async {
  await openProject(tester, desk);
  container(tester).read(shellProvider.notifier).openFile(path);
  await tester.pumpAndSettle();
}

ScrollPosition editorScroll(WidgetTester tester) => tester
    .state<ScrollableState>(
      find
          .descendant(
            of: find.byKey(FilesKeys.editorScroll),
            matching: find.byType(Scrollable),
          )
          .first,
    )
    .position;

/// Let throttled span requests go out.
Future<void> settle(WidgetTester tester) async {
  await tester.pump(const Duration(milliseconds: 100));
  await tester.pumpAndSettle();
}

String big(int lines) =>
    List.generate(lines, (i) => 'fn line_$i() {}').join('\n');

void main() {
  test('spans_map_char_columns_past_emoji', () {
    // "😀" is one char but two UTF-16 units.
    const line = 'a😀 fn x';
    final runs = highlightRuns(line, const [
      HighlightSpan(0, 1, SaiHighlight.string),
      HighlightSpan(3, 5, SaiHighlight.keyword),
      HighlightSpan(6, 99, SaiHighlight.variable),
    ]);
    expect(
      [for (final (a, b, h) in runs) (line.substring(a, b), h)],
      [
        ('a', SaiHighlight.string),
        ('😀 ', null),
        ('fn', SaiHighlight.keyword),
        (' ', null),
        ('x', SaiHighlight.variable),
      ],
    );
  });

  testWidgets('tree_lazy_loads_folder', (tester) async {
    final desk = FilesDesk(
      setup: (link) => link.on('fs.list', (args) {
        final path = (args! as Map)['path'] as String? ?? '';
        return {
          'entries': switch (path) {
            '' => [entry('src', 'dir'), entry('Cargo.toml', 'file')],
            'src' => [entry('bin', 'dir'), entry('main.rs', 'file')],
            _ => <Object?>[],
          },
        };
      }),
    );
    await openProject(tester, desk);
    container(tester).read(shellProvider.notifier).setView(SaiView.files);
    await tester.pumpAndSettle();
    // Only the root is listed until a folder is opened.
    expect(desk.link.sent('fs.list').map((r) => (r.args! as Map)['path']), [
      '',
    ]);
    expect((desk.link.sent('fs.list').first.args! as Map)['root'], root);
    expect(find.text('src'), findsOneWidget);
    expect(find.text('Cargo.toml'), findsOneWidget);
    expect(find.text('main.rs'), findsNothing);

    await tester.tap(find.text('src'));
    await tester.pumpAndSettle();
    expect(desk.link.sent('fs.list').map((r) => (r.args! as Map)['path']), [
      '',
      'src',
    ]);
    expect(find.text('main.rs'), findsOneWidget);
    expect(find.text('bin'), findsOneWidget);

    // Closing hides the children; opening again shows them at once.
    await tester.tap(find.text('src'));
    await tester.pumpAndSettle();
    expect(find.text('main.rs'), findsNothing);
    await tester.tap(find.text('src'));
    await tester.pump();
    expect(find.text('main.rs'), findsOneWidget);
    await tester.pumpAndSettle();

    await tester.tap(find.text('main.rs'));
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).file, 'src/main.rs');
  });

  testWidgets('buffer_event_updates_text', (tester) async {
    final desk = FilesDesk(
      setup: (link) {
        link
            .topic(bufferTopic('src/main.rs'))
            .snapshotOnSubscribe(fixture('ev_buffer_snapshot'));
        link.on('buffer.spans', (a) => fixture('res_buffer_spans'));
      },
    );
    await openFile(tester, desk, 'src/main.rs');
    final key = FileKey('d1', root, 'src/main.rs');
    var s = container(tester).read(bufferProvider(key));
    expect(s.version, 12);
    expect(s.language, 'Rust');
    expect(s.text!.line(1), '    run("hi");');
    expect(find.text('RUST'), findsOneWidget);

    desk.link
        .topic(bufferTopic('src/main.rs'))
        .event(fixture('ev_buffer_edits'));
    await tester.pumpAndSettle();
    s = container(tester).read(bufferProvider(key));
    expect(s.version, 13);
    expect(s.text!.line(1), '    run("there");');
    expect(EditorPainter.debugLastLines, contains('    run("there");'));

    // An edit that can't apply asks for a fresh snapshot.
    desk.link
        .topic(bufferTopic('src/main.rs'))
        .snapshotOnSubscribe(bufferSnap('fresh\n', version: 20));
    desk.link.topic(bufferTopic('src/main.rs')).event({
      'version': 14,
      'edits': [
        {
          'range': [900, 901],
          'text': 'x',
        },
      ],
    });
    await tester.pumpAndSettle();
    s = container(tester).read(bufferProvider(key));
    expect(desk.link.topic(bufferTopic('src/main.rs')).subscribes.length, 2);
    expect(s.version, 20);
    expect(s.text!.line(0), 'fresh');
  });

  testWidgets('too_large_message', (tester) async {
    final desk = FilesDesk(
      setup: (link) {
        link
            .topic(bufferTopic('data/dump.sql'))
            .snapshotOnSubscribe(fixture('ev_buffer_too_large'));
        link.on('buffer.spans', (a) => throw StateError('no spans'));
      },
    );
    await openFile(tester, desk, 'data/dump.sql');
    expect(
      find.text('Too large to show here. Open it on the computer.'),
      findsOneWidget,
    );
    expect(desk.link.sent('buffer.spans'), isEmpty);
  });

  testWidgets('outside_project_stops_following', (tester) async {
    final desk = FilesDesk(
      setup: (link) {
        link
            .topic(bufferTopic('a.rs'))
            .snapshotOnSubscribe(bufferSnap('fn a() {}'));
        link.on('buffer.spans', (a) => spansFor(a, 1));
      },
    );
    await openFile(tester, desk, 'a.rs');
    final topic = desk.link.topic(bufferTopic('a.rs'));
    topic.event({'error': 'outside project'});
    await tester.pumpAndSettle();
    expect(topic.unsubscribes, 1);
    expect(topic.isLive, isFalse);
    expect(find.text('This file is outside the project now.'), findsOneWidget);
    await tester.pump(const Duration(seconds: 5));
    expect(topic.subscribes.length, 1);
  });

  testWidgets('paints_only_visible_lines', (tester) async {
    final desk = FilesDesk(
      setup: (link) {
        link
            .topic(bufferTopic('big.rs'))
            .snapshotOnSubscribe(bufferSnap(big(50000)));
        link.on('buffer.spans', (a) => spansFor(a, 1));
      },
    );
    await openFile(tester, desk, 'big.rs');
    final box = tester.getSize(find.byKey(FilesKeys.editorScroll));
    final lineH = EditorPainter.debugLineHeight;
    final screen = (box.height / lineH).ceil();
    expect(screen, greaterThan(10));
    var p = EditorPainter.debugLastPaint!;
    expect(p.first, 0);
    expect(p.count, lessThanOrEqualTo(screen * 3));
    expect(p.count, greaterThanOrEqualTo(screen - 1));

    // Far down the file: still only about a screen.
    editorScroll(tester).jumpTo(30000 * lineH);
    await tester.pumpAndSettle();
    p = EditorPainter.debugLastPaint!;
    expect(p.first, inInclusiveRange(29999, 30001));
    expect(p.count, lessThanOrEqualTo(screen * 3));
    expect(EditorPainter.debugLastLines.first, startsWith('fn line_30000'));

    // A fling scrolls it natively.
    await tester.fling(
      find.byKey(FilesKeys.editorScroll),
      const Offset(0, -600),
      3000,
    );
    await tester.pumpAndSettle();
    expect(EditorPainter.debugLastPaint!.first, greaterThan(30000));
  });

  testWidgets('spans_requested_in_400_line_chunks', (tester) async {
    var version = 1;
    final desk = FilesDesk(
      setup: (link) {
        link
            .topic(bufferTopic('big.rs'))
            .snapshotOnSubscribe(bufferSnap(big(50000)));
        link.on('buffer.spans', (a) => spansFor(a, version));
      },
    );
    await openFile(tester, desk, 'big.rs');
    List<(int, int)> asked() => [
      for (final r in desk.link.sent('buffer.spans'))
        ((r.args! as Map)['from'] as int, (r.args! as Map)['to'] as int),
    ];
    expect(asked(), [(0, 400)]);
    final a0 = desk.link.sent('buffer.spans').single.args! as Map;
    expect(a0['root'], root);
    expect(a0['path'], 'big.rs');
    final key = FileKey('d1', root, 'big.rs');
    expect(container(tester).read(bufferProvider(key)).spansAt(5), isNotEmpty);

    final lineH = EditorPainter.debugLineHeight;
    editorScroll(tester).jumpTo(10000 * lineH);
    await settle(tester);
    expect(asked().last, (10000, 10400));
    // Across a chunk boundary: both chunks, once each.
    editorScroll(tester).jumpTo(10390 * lineH);
    await settle(tester);
    expect(asked().last, (10400, 10800));
    // Dragging the scrollbar through the file asks for where it stops,
    // not every chunk on the way.
    final before = asked().length;
    for (var l = 11000; l <= 30000; l += 500) {
      editorScroll(tester).jumpTo(l * lineH);
      await tester.pump(const Duration(milliseconds: 5));
    }
    await settle(tester);
    expect(asked().length - before, lessThan(10));
    expect(asked().last, (30000, 30400));
    editorScroll(tester).jumpTo(10390 * lineH);
    await settle(tester);
    // Back to the top: cached.
    editorScroll(tester).jumpTo(0);
    await settle(tester);
    final n = asked().length;
    expect(
      asked(),
      everyElement(
        predicate<(int, int)>((r) {
          return r.$2 - r.$1 <= 400 && r.$1 % 400 == 0;
        }),
      ),
    );
    expect(asked().toSet().length, n);

    // A new version drops the cache: the visible chunk is asked again,
    // and an answer for an older version is ignored.
    version = 2;
    desk.link.topic(bufferTopic('big.rs')).event({
      'version': 2,
      'edits': [
        {
          'range': [0, 0],
          'text': '// hi\n',
        },
      ],
    });
    // Spans wait a moment after an edit (typing on the computer).
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    expect(asked().length, n + 1);
    expect(asked().last, (0, 400));
    expect(container(tester).read(bufferProvider(key)).version, 2);
  });

  testWidgets('stale_spans_are_asked_again', (tester) async {
    var answer = 1;
    final desk = FilesDesk(
      setup: (link) {
        link
            .topic(bufferTopic('a.rs'))
            .snapshotOnSubscribe(bufferSnap('ab\ncd\n', version: 2));
        // The first answer is for an older text.
        link.on('buffer.spans', (a) => spansFor(a, answer++));
      },
    );
    await openFile(tester, desk, 'a.rs');
    await tester.pump(const Duration(seconds: 1));
    await tester.pumpAndSettle();
    final key = FileKey('d1', root, 'a.rs');
    expect(desk.link.sent('buffer.spans').length, 2);
    expect(container(tester).read(bufferProvider(key)).spansAt(0), isNotEmpty);
  });

  testWidgets('long_press_selects_and_copies', (tester) async {
    final copied = <String>[];
    final desk = FilesDesk(
      setup: (link) {
        link
            .topic(bufferTopic('a.rs'))
            .snapshotOnSubscribe(bufferSnap('first line\nsecond line\n'));
        link.on('buffer.spans', (a) => spansFor(a, 1));
      },
    );
    await openFile(tester, desk, 'a.rs');
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'Clipboard.setData') {
          copied.add((call.arguments as Map)['text'] as String);
        }
        return null;
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      ),
    );
    final origin = tester.getTopLeft(find.byKey(FilesKeys.editorScroll));
    final lineH = EditorPainter.debugLineHeight;
    // Long-press the second line's text.
    await tester.longPressAt(
      origin + Offset(EditorPainter.debugTextLeft + 20, lineH * 1.5),
    );
    await tester.pumpAndSettle();
    expect(find.text('COPY'), findsOneWidget);
    // The menu is one row, not stretched down the screen.
    final button = find
        .ancestor(of: find.text('COPY'), matching: find.byType(SaiPressable))
        .first;
    expect(tester.getSize(button).height, lessThanOrEqualTo(SaiKit.minTouch));
    await tester.tap(find.text('COPY'));
    await tester.pumpAndSettle();
    expect(copied, ['second']);
    expect(find.text('COPY'), findsNothing);

    // SELECT ALL copies the whole text.
    await tester.longPressAt(
      origin + Offset(EditorPainter.debugTextLeft + 4, lineH * 0.5),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text('SELECT ALL'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('COPY'));
    await tester.pumpAndSettle();
    expect(copied.last, 'first line\nsecond line\n');
  });

  testWidgets('older_desktop_says_update_instead_of_files', (tester) async {
    final desk = FilesDesk(
      setup: (link) => link.hostInfo = const HostInfo(
        name: 'studio',
        appVersion: '0.8.0',
        features: ['chat', 'workspaces', 'notify'],
      ),
    );
    await openProject(tester, desk);
    container(tester).read(shellProvider.notifier).setView(SaiView.files);
    await tester.pumpAndSettle();
    expect(
      find.text('Update sai-rs on studio to browse files here.'),
      findsOneWidget,
    );
    expect(desk.link.sent('fs.list'), isEmpty);
    container(tester).read(shellProvider.notifier).setView(SaiView.canvas);
    await tester.pumpAndSettle();
    expect(
      find.text('Update sai-rs on studio to see canvases here.'),
      findsOneWidget,
    );
    expect(desk.link.sent('canvas.list'), isEmpty);
    // A file asked for anyway (say, from a link) isn't opened either.
    container(tester).read(shellProvider.notifier).openFile('a.rs');
    await tester.pumpAndSettle();
    expect(
      find.text('Update sai-rs on studio to open files here.'),
      findsOneWidget,
    );
    expect(desk.link.topic(bufferTopic('a.rs')).subscribes, isEmpty);
  });

  testWidgets('canvas_tick_sends_toggle', (tester) async {
    final desk = FilesDesk(
      setup: (link) {
        link.reply('canvas.list', {
          'canvases': [
            {'name': 'plan', 'modified': 1766400000},
            {'name': 'notes', 'modified': 1766300000},
          ],
        });
        link.topic('canvas/$root/plan').snapshotOnSubscribe({
          'text': '# Plan\n- [x] one\n- [ ] two\n  - [!] blocked\n',
        });
        link.reply('canvas.toggle', <String, Object?>{});
      },
    );
    await openProject(tester, desk);
    container(tester).read(shellProvider.notifier).setView(SaiView.canvas);
    await tester.pumpAndSettle();
    expect(desk.link.sent('canvas.list').single.args, {'root': root});
    expect(find.text('plan'), findsOneWidget);
    expect(find.text('notes'), findsOneWidget);
    await tester.tap(find.text('plan'));
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).canvas, 'plan');
    expect(find.textContaining('Plan', findRichText: true), findsWidgets);

    await tester.tap(find.byKey(const ValueKey('canvas-task-2')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('canvas.toggle').single.args, {
      'root': root,
      'name': 'plan',
      'line': 2,
      'checked': true,
      'text': 'two',
    });
    // The request is the fixture's shape (docs/link-protocol.md).
    final req = jsonDecode(
      File('${fixtures.path}/req_canvas_toggle.json').readAsStringSync(),
    ) as Map<String, Object?>;
    expect(desk.link.sent('canvas.toggle').single.args, req['args']);
    // `[!]` counts as ticked: tapping it unticks.
    await tester.tap(find.byKey(const ValueKey('canvas-task-3')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('canvas.toggle').last.args, {
      'root': root,
      'name': 'plan',
      'line': 3,
      'checked': false,
      'text': 'blocked',
    });

    // The computer's new text comes in live.
    desk.link.topic('canvas/$root/plan').event(fixture('ev_canvas'));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('canvas-task-3')), findsNothing);
    expect(
      tester
          .widget<CanvasTask>(find.byKey(const ValueKey('canvas-task-1')))
          .checked,
      isTrue,
    );
    expect(
      tester
          .widget<CanvasTask>(find.byKey(const ValueKey('canvas-task-2')))
          .checked,
      isFalse,
    );
  });

  testWidgets('canvas_toggle_failure_shows_and_reverts', (tester) async {
    final desk = FilesDesk(
      setup: (link) {
        link.topic('canvas/$root/plan').snapshotOnSubscribe({
          'text': '- [ ] two\n',
        });
        link.on(
          'canvas.toggle',
          (_) => throw const LinkError(
            LinkErrorKind.failed,
            'line 0 is not a task',
          ),
        );
      },
    );
    await openProject(tester, desk);
    container(tester).read(shellProvider.notifier).openCanvas('plan');
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('canvas-task-0')));
    await tester.pumpAndSettle();
    expect(find.text('line 0 is not a task'), findsOneWidget);
    expect(
      tester
          .widget<CanvasTask>(find.byKey(const ValueKey('canvas-task-0')))
          .checked,
      isFalse,
    );
  });

  testWidgets('canvas_changed_refreshes_and_notes', (tester) async {
    final changed = jsonDecode(
      File('${fixtures.path}/res_error_canvas_changed.json').readAsStringSync(),
    ) as Map<String, Object?>;
    final desk = FilesDesk(
      setup: (link) {
        link.topic('canvas/$root/plan').snapshotOnSubscribe({
          'text': '- [ ] two\n',
        });
        link.on(
          'canvas.toggle',
          (_) => throw LinkError(
            LinkErrorKind.failed,
            changed['error']! as String,
          ),
        );
      },
    );
    await openProject(tester, desk);
    container(tester).read(shellProvider.notifier).openCanvas('plan');
    await tester.pumpAndSettle();
    final topic = desk.link.topic('canvas/$root/plan');
    expect(topic.subscribes, hasLength(1));
    // The computer's canvas moved on before the tap reached it.
    topic.snapshotOnSubscribe({'text': '- [ ] new\n- [ ] two\n'});
    await tester.tap(find.byKey(const ValueKey('canvas-task-0')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('canvas.toggle').single.args, {
      'root': root,
      'name': 'plan',
      'line': 0,
      'checked': true,
      'text': 'two',
    });
    // Subscribed again for the latest text, with a short note.
    expect(topic.subscribes, hasLength(2));
    expect(
      find.text(
        'The canvas changed on the computer. This is the latest; tap again.',
      ),
      findsOneWidget,
    );
    expect(find.text('the canvas changed'), findsNothing);
    final first = tester.widget<CanvasTask>(
      find.byKey(const ValueKey('canvas-task-0')),
    );
    expect((first.text, first.checked), ('new', false));
    expect(find.byKey(const ValueKey('canvas-task-1')), findsOneWidget);
  });

  testWidgets('transport_error_retries_spans_chunk', (tester) async {
    var calls = 0;
    final desk = FilesDesk(
      setup: (link) {
        link.topic(bufferTopic('a.rs')).snapshotOnSubscribe(bufferSnap('ab\n'));
        link.on('buffer.spans', (a) {
          calls++;
          if (calls == 1) {
            throw const LinkError(LinkErrorKind.offline, 'connection lost');
          }
          return spansFor(a, 1);
        });
      },
    );
    await openFile(tester, desk, 'a.rs');
    final key = FileKey('d1', root, 'a.rs');
    expect(calls, 1);
    expect(container(tester).read(bufferProvider(key)).spansAt(0), isEmpty);
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpAndSettle();
    expect(calls, 2);
    expect(container(tester).read(bufferProvider(key)).spansAt(0), isNotEmpty);
  });

  testWidgets('desktop_error_on_spans_is_not_asked_again', (tester) async {
    var calls = 0;
    final desk = FilesDesk(
      setup: (link) {
        link.topic(bufferTopic('a.rs')).snapshotOnSubscribe(bufferSnap('ab\n'));
        link.on('buffer.spans', (a) {
          calls++;
          throw const LinkError(LinkErrorKind.failed, 'too large: a.rs');
        });
      },
    );
    await openFile(tester, desk, 'a.rs');
    await tester.pump(const Duration(seconds: 5));
    await tester.pumpAndSettle();
    expect(calls, 1);
  });

  testWidgets('older_fs_list_answer_cannot_overwrite_newer', (tester) async {
    final answers = <Completer<Object?>>[];
    final desk = FilesDesk(
      setup: (link) => link.on('fs.list', (args) {
        final path = (args! as Map)['path'] as String? ?? '';
        if (path == '') {
          return {
            'entries': [entry('src', 'dir')],
          };
        }
        final c = Completer<Object?>();
        answers.add(c);
        return c.future;
      }),
    );
    await openProject(tester, desk);
    container(tester).read(shellProvider.notifier).setView(SaiView.files);
    await tester.pumpAndSettle();
    // Open (listing 1), close, open again (listing 2).
    for (var i = 0; i < 3; i++) {
      await tester.tap(find.text('src'));
      await tester.pump();
    }
    expect(answers.length, 2);
    answers[1].complete({
      'entries': [entry('new.rs', 'file')],
    });
    await tester.pumpAndSettle();
    answers[0].complete({
      'entries': [entry('old.rs', 'file')],
    });
    await tester.pumpAndSettle();
    expect(find.text('new.rs'), findsOneWidget);
    expect(find.text('old.rs'), findsNothing);
  });

  testWidgets('tree_scroll_survives_view_switch', (tester) async {
    final desk = FilesDesk(
      setup: (link) => link.reply('fs.list', {
        'entries': [for (var i = 0; i < 80; i++) entry('f$i.rs', 'file')],
      }),
    );
    await openProject(tester, desk);
    final shell = container(tester).read(shellProvider.notifier);
    shell.setView(SaiView.files);
    await tester.pumpAndSettle();
    final list = find.byKey(FilesKeys.tree);
    tester
        .state<ScrollableState>(
          find.descendant(of: list, matching: find.byType(Scrollable)),
        )
        .position
        .jumpTo(600);
    await tester.pumpAndSettle();
    shell.setView(SaiView.chat);
    await tester.pumpAndSettle();
    shell.setView(SaiView.files);
    await tester.pumpAndSettle();
    expect(
      tester
          .state<ScrollableState>(
            find.descendant(
              of: find.byKey(FilesKeys.tree),
              matching: find.byType(Scrollable),
            ),
          )
          .position
          .pixels,
      600,
    );
  });

  testWidgets('selection_menu_follows_scroll', (tester) async {
    final desk = FilesDesk(
      setup: (link) {
        link
            .topic(bufferTopic('a.rs'))
            .snapshotOnSubscribe(bufferSnap(big(200)));
        link.on('buffer.spans', (a) => spansFor(a, 1));
      },
    );
    await openFile(tester, desk, 'a.rs');
    final origin = tester.getTopLeft(find.byKey(FilesKeys.editorScroll));
    final lineH = EditorPainter.debugLineHeight;
    await tester.longPressAt(
      origin + Offset(EditorPainter.debugTextLeft + 4, lineH * 10.5),
    );
    await tester.pumpAndSettle();
    Rect menu() => tester.getRect(
      find.ancestor(of: find.text('COPY'), matching: find.byType(Row)).first,
    );
    // Above the selected line, not over it.
    final lineTop = origin.dy + lineH * 10;
    expect(menu().bottom, lessThanOrEqualTo(lineTop));
    final before = menu().top;
    editorScroll(tester).jumpTo(lineH * 3);
    await tester.pumpAndSettle();
    expect(menu().top, closeTo(before - lineH * 3, 0.5));
    // Scrolled out of view: hidden.
    editorScroll(tester).jumpTo(lineH * 100);
    await tester.pumpAndSettle();
    expect(find.text('COPY'), findsNothing);
    // At the top of the editor there's no room above: below the line.
    editorScroll(tester).jumpTo(lineH * 10);
    await tester.pumpAndSettle();
    expect(menu().top, greaterThanOrEqualTo(origin.dy + lineH));
  });
}
