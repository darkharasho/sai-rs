import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/layout/screen.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/layout/views.dart';
import 'package:sai_rs/link/link_api.dart';
import 'package:sai_rs/terminal/term_data.dart';
import 'package:sai_rs/terminal/term_keys.dart';
import 'package:sai_rs/terminal/term_model.dart';
import 'package:sai_rs/terminal/term_view.dart';
import 'package:sai_rs/theme/sai_theme.dart';

import '../support/fake_link_api.dart';
import '../support/fonts.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

const root = '/home/u/code/app';

final fixtures = Directory('../crates/link/fixtures/v1');

Map<String, Object?> fixture(String name) =>
    jsonDecode(File('${fixtures.path}/$name.json').readAsStringSync())
        as Map<String, Object?>;

/// A run as the desktop sends it.
Map<String, Object?> run(
  String text, {
  int? cols,
  Object? fg,
  Object? bg,
  bool bold = false,
  bool inverse = false,
  bool wide = false,
}) => {
  'text': text,
  'cols': cols ?? text.length * (wide ? 2 : 1),
  'fg': ?fg,
  'bg': ?bg,
  if (bold) 'bold': true,
  if (inverse) 'inverse': true,
  if (wide) 'wide': true,
};

/// A line of [cols] cells: [runs], padded with spaces.
List<Object?> lineOf(int cols, [List<Map<String, Object?>> runs = const []]) {
  final used = runs.fold<int>(0, (n, r) => n + (r['cols']! as int));
  return [...runs, if (used < cols) run(' ' * (cols - used))];
}

Map<String, Object?> snap(
  String id,
  int cols,
  int rows, {
  List<List<Object?>>? lines,
  List<int>? cursor = const [0, 2],
  String title = 'sh',
  String owner = 'device',
  bool exited = false,
}) => {
  'id': id,
  'cols': cols,
  'rows': rows,
  'title': title,
  'cursor': cursor,
  'lines': lines ?? [for (var i = 0; i < rows; i++) lineOf(cols)],
  'owner': owner,
  if (exited) 'exited': true,
};

/// Desktop `d1` serving terminals for project [root].
class TermDesk {
  TermDesk({
    List<Map<String, Object?>>? terminals,
    this.features = const [...FakeLink.allFeatures, 'term'],
    void Function(FakeLink)? setup,
  }) : terminals =
           terminals ??
           [
             {'id': 't3', 'title': 'sh', 'owner': 'device'},
           ] {
    desks = FakeDesktops(api)
      ..add('d1', 'studio', [
        wsJson(root, [chatJson('c1', 'fix the build')]),
      ])
      ..setup = (id, link) {
        link.hostInfo = HostInfo(
          name: 'studio',
          appVersion: '0.9.0',
          features: features,
        );
        link.reply('fs.list', {'entries': <Object?>[]});
        link.reply('canvas.list', {'canvases': <Object?>[]});
        link.on('term.list', (_) => this.terminals);
        link.on('term.create', (args) {
          final a = args! as Map;
          final cols = a['cols'] as int;
          final rows = a['rows'] as int;
          this.terminals.add({
            'id': 't9',
            'title': 'Terminal',
            'owner': 'device',
          });
          link.topic('term/t9').snapshotOnSubscribe(snap('t9', cols, rows));
          return {'id': 't9'};
        });
        link.reply('term.input', <String, Object?>{});
        link.on('term.resize', (args) {
          final a = args! as Map;
          final id = a['id'] as String;
          final s = snap(id, a['cols'] as int, a['rows'] as int);
          link.topic('term/$id')
            ..snapshotOnSubscribe(s)
            ..snapshot(s);
          return <String, Object?>{};
        });
        link.on('term.close', (args) {
          final id = (args! as Map)['id'];
          this.terminals.removeWhere((t) => t['id'] == id);
          return <String, Object?>{};
        });
        link.topic('term/t3').snapshotOnSubscribe(snap('t3', 40, 12));
        setup?.call(link);
      };
  }

  final api = FakeLinkApi();
  late final FakeDesktops desks;
  final List<Map<String, Object?>> terminals;
  final List<String> features;

  FakeLink get link => api.link('d1');

  /// Everything typed, in order.
  String typed() => [
    for (final r in link.sent('term.input'))
      utf8.decode(base64Decode((r.args! as Map)['data'] as String)),
  ].join();
}

ProviderContainer container(WidgetTester tester) =>
    ProviderScope.containerOf(tester.element(find.byKey(ShellKeys.root)));

Future<void> openApp(
  WidgetTester tester,
  TermDesk desk, {
  List<Override> overrides = const [],
}) async {
  await tester.pumpWidget(shellApp(desk.api, overrides: overrides));
  await tester.pumpAndSettle();
  container(tester).read(shellProvider.notifier).openProject('d1', root);
  await tester.pumpAndSettle();
}

/// The terminal list on a phone.
Future<void> openList(WidgetTester tester, TermDesk desk) async {
  usePhone(tester);
  await openApp(tester, desk);
  container(tester).read(shellProvider.notifier).setView(SaiView.terminal);
  await tester.pumpAndSettle();
}

/// Terminal [id] open on a phone.
Future<void> openTerm(WidgetTester tester, TermDesk desk, String id) async {
  await openList(tester, desk);
  container(tester).read(shellProvider.notifier).openTerminal(id);
  await tester.pumpAndSettle();
}

TermMetrics metricsOf(WidgetTester tester) =>
    TermMetrics(SaiTheme.of(tester.element(find.byKey(TermKeys.grid))));

/// Type [text] on the soft keyboard.
Future<void> ime(WidgetTester tester, String text) async {
  tester.testTextInput.updateEditingValue(
    TextEditingValue(
      text: termInputBase + text,
      selection: TextSelection.collapsed(
        offset: termInputBase.length + text.length,
      ),
    ),
  );
  await tester.pump();
}

Future<void> tapKey(WidgetTester tester, String name) async {
  // The row scrolls sideways where its keys don't all fit.
  await tester.ensureVisible(find.byKey(TermKeys.key(name)));
  await tester.pump();
  await tester.tap(find.byKey(TermKeys.key(name)));
  await tester.pump();
}

class _DuoScreen extends NativeScreenNotifier {
  @override
  NativeScreen build() => const NativeScreen(
    statusBar: Rect.fromLTWH(407, 0, 59, 230),
    safeArea: EdgeInsets.fromLTRB(0, 0, 59, 21),
  );
}

/// The Duo's cover screen with its trailing rail.
void useDuo(WidgetTester tester) {
  useScreen(tester, const Size(466, 678));
  const pad = FakeViewPadding(right: 59 * 3, bottom: 21 * 3);
  tester.view.padding = pad;
  tester.view.viewPadding = pad;
  addTearDown(tester.view.resetPadding);
  addTearDown(tester.view.resetViewPadding);
  addTearDown(tester.view.resetViewInsets);
}

void main() {
  // Real fonts: the cell is Lilex's, and the frame budget is measured
  // with real text.
  setUpAll(loadAppFonts);

  test('fixtures_parse_and_apply', () {
    final s = TermScreen()
      ..apply(parseFrame(fixture('ev_term_snapshot')['data'], snapshot: true)!);
    expect(s.cols, 8);
    expect(s.rows, 2);
    expect(s.desktop, isFalse);
    expect(s.cursor, (1, 0));
    expect(s.lines[0].first.fg, 2);
    expect(s.lines[1].first.fg, rgb | 0x5fafff);
    s.apply(parseFrame(fixture('ev_term_rows')['data'], snapshot: false)!);
    expect(s.title, 'sh');
    expect(s.cursor, (1, 7));
    expect(s.scrollback.single.first.text, r'$ ls');
    final row = s.lines[1];
    expect(row.map((r) => r.cols).reduce((a, b) => a + b), 8);
    final wide = row[1];
    expect((wide.text, wide.cols, wide.wide), ('日本', 4, true));
    // The é is e and a combining acute: one cell.
    expect(row[2].text.runes.toList(), [0x65, 0x301]);
    expect(row[2].cols, 1);
    expect(row[3].inverse, isTrue);
  });

  testWidgets('renders_runs_with_ansi_colours', (tester) async {
    final desk = TermDesk(
      setup: (link) => link
          .topic('term/t3')
          .snapshotOnSubscribe(
            snap(
              't3',
              20,
              3,
              lines: [
                lineOf(20, [
                  run('err', fg: 1, bold: true),
                  run('ok', fg: '#5fafff', bg: 2),
                  run('inv', inverse: true),
                  run('日本', wide: true),
                  run('x', fg: 9),
                ]),
                lineOf(20, [run('ét', cols: 2, fg: 3)]),
                lineOf(20),
              ],
            ),
          ),
    );
    TermRowCache.debugDrawn.clear();
    await openTerm(tester, desk, 't3');
    final c = SaiTheme.of(tester.element(find.byKey(TermKeys.grid))).colors;
    final m = metricsOf(tester);
    DrawnRun drawn(String text) =>
        TermRowCache.debugDrawn.lastWhere((d) => d.text == text);
    const pad = TermMetrics.pad;
    expect(drawn('err').fg, c.ansi[1]);
    expect(drawn('err').bold, isTrue);
    expect(drawn('err').bg, isNull);
    expect(drawn('err').x, pad);
    expect(drawn('ok').fg, const Color(0xff5fafff));
    expect(drawn('ok').bg, c.ansi[2]);
    expect(drawn('ok').x, pad + 3 * m.cell);
    // Reverse video on the defaults.
    expect(drawn('inv').fg, c.bg);
    expect(drawn('inv').bg, c.fg);
    // Laid out by cells: the wide run takes four, so x lands on cell 12.
    expect(drawn('日本').x, pad + 8 * m.cell);
    expect(drawn('x').x, pad + 12 * m.cell);
    expect(drawn('x').fg, c.ansi[9]);
    expect(drawn('ét').fg, c.ansi[3]);
    expect(find.text('sh'), findsOneWidget);
  });

  testWidgets('key_row_sends_control_codes', (tester) async {
    final desk = TermDesk();
    await openTerm(tester, desk, 't3');
    for (final name in termKeyNames) {
      expect(find.byKey(TermKeys.key(name)), findsOneWidget, reason: name);
    }
    await tester.tap(find.byKey(TermKeys.grid));
    await tester.pump();
    expect(tester.testTextInput.isVisible, isTrue);

    await tapKey(tester, 'ctrl');
    await ime(tester, 'c');
    await tester.pumpAndSettle();
    expect(desk.typed(), '\x03');
    // Ctrl let go after one key.
    await ime(tester, 'c');
    await tapKey(tester, 'esc');
    await tapKey(tester, 'up');
    await tapKey(tester, 'tab');
    await tapKey(tester, '|');
    await tapKey(tester, '~');
    await tapKey(tester, '/');
    await tapKey(tester, '-');
    await tapKey(tester, 'ctrl');
    await tapKey(tester, 'left');
    await tapKey(tester, 'alt');
    await ime(tester, 'x');
    // Backspace and return on the soft keyboard.
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '​',
        selection: TextSelection.collapsed(offset: 1),
      ),
    );
    await tester.pump();
    await ime(tester, '\n');
    await tester.pumpAndSettle();
    expect(desk.typed(), '\x03c\x1b\x1b[A\t|~/-\x1b[1;5D\x1bx\x7f\r');

    // A hardware keyboard (iPad): ctrl-c and the arrows.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyC);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(desk.typed(), endsWith('\r\x03\x1b[B\x1b'));
    // Each key went out as the computer's bytes, base64 with padding.
    final arg = desk.link.sent('term.input').first.args! as Map;
    expect(arg['id'], 't3');
    expect(arg['data'], 'Aw==');
  });

  testWidgets('new_terminal_sized_to_view', (tester) async {
    final desk = TermDesk(terminals: []);
    await openList(tester, desk);
    expect(find.text('No terminals yet.'), findsOneWidget);
    await tester.tap(find.byKey(TermKeys.newTerminal));
    await tester.pumpAndSettle();
    final create = desk.link.sent('term.create').single.args! as Map;
    expect(create['root'], root);
    expect(container(tester).read(shellProvider).terminal, 't9');
    expect(desk.link.topic('term/t9').subscribes, hasLength(1));
    // Exactly the cells the grid has room for: no resize needed.
    final grid = tester.getRect(find.byKey(TermKeys.grid));
    expect(metricsOf(tester).fit(grid.size), (create['cols'], create['rows']));
    expect(create['cols'], greaterThan(20));
    expect(create['rows'], greaterThan(20));
    expect(desk.link.sent('term.resize'), isEmpty);

    // Turned sideways: resized to the new room.
    useScreen(tester, const Size(844, 390));
    await tester.pumpAndSettle();
    final grid2 = tester.getRect(find.byKey(TermKeys.grid));
    final resize = desk.link.sent('term.resize').last.args! as Map;
    expect(resize['id'], 't9');
    expect(metricsOf(tester).fit(grid2.size), (resize['cols'], resize['rows']));
    expect(resize['cols'], greaterThan(create['cols'] as int));
    // The computer's new snapshot settles it: no more asks.
    final asks = desk.link.sent('term.resize').length;
    await tester.pump(const Duration(seconds: 1));
    await tester.pumpAndSettle();
    expect(desk.link.sent('term.resize'), hasLength(asks));
  });

  testWidgets('desktop_terminal_pans_not_resizes', (tester) async {
    final desk = TermDesk(
      terminals: [
        {'id': 't1', 'title': 'cargo', 'owner': 'desktop'},
      ],
      setup: (link) => link
          .topic('term/t1')
          .snapshotOnSubscribe(
            snap(
              't1',
              160,
              50,
              owner: 'desktop',
              title: 'cargo',
              lines: [
                for (var i = 0; i < 50; i++)
                  lineOf(160, [run('line $i ${'=' * 100} end', fg: 2)]),
              ],
            ),
          ),
    );
    await openList(tester, desk);
    expect(find.text('desktop'), findsOneWidget);
    await tester.tap(find.byKey(TermKeys.row('t1')));
    await tester.pumpAndSettle();
    expect(find.text('160×50'), findsOneWidget);
    expect(desk.link.sent('term.resize'), isEmpty);
    // Wider than the phone: it pans sideways.
    final h = tester
        .stateList<ScrollableState>(
          find.descendant(
            of: find.byKey(TermKeys.grid),
            matching: find.byType(Scrollable),
          ),
        )
        .firstWhere((s) => s.position.axis == Axis.horizontal)
        .position;
    expect(h.maxScrollExtent, greaterThan(500));
    await tester.drag(find.byKey(TermKeys.grid), const Offset(-300, 0));
    await tester.pumpAndSettle();
    expect(h.pixels, greaterThan(100));
    // Turning the phone doesn't resize it either.
    useScreen(tester, const Size(844, 390));
    await tester.pumpAndSettle();
    expect(desk.link.sent('term.resize'), isEmpty);
    // But it can be typed into.
    await tester.tap(find.byKey(TermKeys.grid));
    await tester.pump();
    await ime(tester, 'q');
    await tester.pumpAndSettle();
    expect(desk.typed(), 'q');
  });

  testWidgets('heavy_output_stays_responsive', (tester) async {
    final desk = TermDesk();
    await openList(tester, desk);
    // Start a terminal the size of the view.
    container(tester)
        .read(shellProvider.notifier)
        .openTerminal(ShellState.newTerminal);
    await tester.pumpAndSettle();
    final create = desk.link.sent('term.create').single.args! as Map;
    final cols = create['cols'] as int;
    final rows = create['rows'] as int;
    final topic = desk.link.topic('term/t9');
    await tester.pumpAndSettle();

    final builds = TerminalView.builds;
    final recordedBefore = TermRowCache.debugRecorded;
    final times = <int>[];
    final sw = Stopwatch();
    // 30 events a second for 5 s: every row rewritten in colour and three
    // lines scrolled each time (a busy build log).
    const events = 150;
    for (var e = 0; e < events; e++) {
      List<Object?> logLine(int i) => lineOf(cols, [
        run('[${(e * rows + i) % 10000}]'.padRight(8), fg: (i + e) % 16),
        run('compiling ', fg: 2, bold: true),
        run('crate_${i % 37}', fg: '#5fafff'),
        run(' v0.$e.$i ', bg: 8),
      ]);
      topic.event({
        'rows': {for (var i = 0; i < rows; i++) '$i': logLine(i)},
        'cursor': [rows - 1, 4],
        'scroll': [for (var i = 0; i < 3; i++) logLine(100 + i)],
      });
      sw
        ..reset()
        ..start();
      await tester.pump(const Duration(milliseconds: 33));
      sw.stop();
      times.add(sw.elapsedMicroseconds);
    }
    await tester.pumpAndSettle();
    final screen = container(tester)
        .read(termProvider(const TermKey('d1', 't9')).notifier)
        .screen;
    expect(screen.scrollback, hasLength(events * 3));
    expect(
      screen.lines.first[2].text,
      'crate_0',
      reason: 'the last event shows',
    );
    // The frame budget holds (measured: event in, build, layout, paint).
    times.sort();
    final p90 = times[(times.length * 0.9).floor()] / 1000;
    final median = times[times.length ~/ 2] / 1000;
    // ignore: avoid_print
    print(
      'terminal frame ms: median $median, p90 $p90, max ${times.last / 1000}',
    );
    // Applied outside the build: the grid's widgets never rebuilt.
    expect(TerminalView.builds - builds, lessThanOrEqualTo(1));
    // Only the changed rows were drawn again: at most a screen's worth per
    // event, not the scrollback.
    // (A screen's rows, and the sliver of the scrollback above them.)
    final recorded = TermRowCache.debugRecorded - recordedBefore;
    expect(recorded, lessThanOrEqualTo((events + 1) * (rows + 1)));
    // Wall time on shared CI runners varies a lot: a frame budget at
    // 60 fps, not a tight bound. The checks above are the real guard.
    expect(median, lessThan(16.7), reason: 'median frame $median ms');
    expect(p90, lessThan(33.4), reason: 'p90 frame $p90 ms');
  });

  testWidgets('reconnecting_shows_then_resumes_with_snapshot', (tester) async {
    final desk = TermDesk();
    await openTerm(tester, desk, 't3');
    final topic = desk.link.topic('term/t3');
    final screen = container(tester)
        .read(termProvider(const TermKey('d1', 't3')).notifier)
        .screen;
    final rows = screen.rows;
    topic.event({
      'rows': <String, Object?>{},
      'cursor': [0, 2],
      'scroll': [
        lineOf(40, [run('seen before')]),
      ],
    });
    await tester.pumpAndSettle();
    expect(find.byKey(TermKeys.banner), findsNothing);
    topic.lose();
    await tester.pump();
    await tester.pump();
    expect(find.text('Reconnecting…'), findsOneWidget);
    topic.snapshotOnSubscribe(
      snap(
        't3',
        40,
        rows,
        title: 'back',
        lines: [
          for (var i = 0; i < rows; i++) lineOf(40, [run('new $i')]),
        ],
      ),
    );
    await tester.pump(TermController.resubscribeAfter);
    await tester.pumpAndSettle();
    expect(topic.subscribes, hasLength(2));
    expect(find.text('Reconnecting…'), findsNothing);
    expect(find.text('back'), findsOneWidget);
    // The screen is the snapshot's; the history seen stays, with a faint
    // line where lines may be missing.
    expect(screen.lines.first.first.text, 'new 0');
    expect(screen.scrollback.map((l) => l.first.text), [
      'seen before',
      TermScreen.separator,
    ]);
    expect(screen.scrollback.last.first.fg, 8);
  });

  testWidgets('terminal_entry_follows_the_feature', (tester) async {
    final desk = TermDesk();
    usePhone(tester);
    await openApp(tester, desk);
    await tester.tap(
      find.descendant(
        of: find.byKey(ShellKeys.bottomStrip),
        matching: find.text('TERMINAL'),
      ),
    );
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).view, SaiView.terminal);
    expect(find.byKey(TermKeys.list), findsOneWidget);
    expect(find.byKey(TermKeys.row('t3')), findsOneWidget);
  });

  testWidgets('terminal_entry_disabled_on_older_desktop', (tester) async {
    final desk = TermDesk(features: FakeLink.allFeatures);
    usePhone(tester);
    await openApp(tester, desk);
    await tester.tap(
      find.descendant(
        of: find.byKey(ShellKeys.bottomStrip),
        matching: find.text('TERMINAL'),
      ),
    );
    await tester.pump();
    expect(container(tester).read(shellProvider).view, SaiView.chat);
    expect(
      find.text('Update sai-rs on studio to use the terminal here.'),
      findsOneWidget,
    );
    await tester.pumpAndSettle(const Duration(seconds: 4));
  });

  testWidgets('exited_device_terminal_offers_close', (tester) async {
    final desk = TermDesk(
      terminals: [
        {'id': 't3', 'title': 'sh (exited)', 'owner': 'device'},
        {'id': 't1', 'title': 'Terminal (exited)', 'owner': 'desktop'},
      ],
      setup: (link) => link
          .topic('term/t3')
          .snapshotOnSubscribe(snap('t3', 40, 12, exited: true)),
    );
    await openList(tester, desk);
    // Only the device's: a desktop terminal closes on the desktop.
    expect(find.byKey(TermKeys.closeRow('t1')), findsNothing);
    await tester.tap(find.byKey(TermKeys.row('t3')));
    await tester.pumpAndSettle();
    expect(find.text('EXITED'), findsOneWidget);
    // Nothing to type into.
    await tapKey(tester, 'esc');
    expect(desk.link.sent('term.input'), isEmpty);
    await tester.tap(find.byKey(TermKeys.close));
    await tester.pumpAndSettle();
    expect((desk.link.sent('term.close').single.args! as Map)['id'], 't3');
    expect(container(tester).read(shellProvider).terminal, isNull);
    expect(find.byKey(TermKeys.row('t3')), findsNothing);
  });

  testWidgets('terminal_on_duo_cover_keyboard_up', (tester) async {
    useDuo(tester);
    final desk = TermDesk();
    await openApp(
      tester,
      desk,
      overrides: [nativeScreenProvider.overrideWith(_DuoScreen.new)],
    );
    // Short layout with the rail: TERMINAL is in the drawer, and on the
    // rail since the computer serves it.
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    await tester.tap(
      find.descendant(
        of: find.byKey(ShellKeys.drawer),
        matching: find.text('TERMINAL'),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsNothing);
    final tab = find.byKey(ShellKeys.railTab(SaiView.terminal));
    expect(tab, findsOneWidget);
    expect(tester.getRect(tab).top, greaterThanOrEqualTo(230));
    expect(tester.getRect(tab).bottom, lessThanOrEqualTo(678 - 21));
    await tester.tap(find.byKey(TermKeys.row('t3')));
    await tester.pumpAndSettle();
    final resizes = desk.link.sent('term.resize').length;
    final status = container(tester)
        .read(termProvider(const TermKey('d1', 't3')));
    await tester.tap(find.byKey(TermKeys.grid));
    await tester.pump();
    tester.view.viewInsets = const FakeViewPadding(bottom: 300 * 3);
    await tester.pumpAndSettle();
    // The cursor goes to the last row, now under the keyboard's line.
    desk.link.topic('term/t3').event({
      'rows': <String, Object?>{},
      'cursor': [status.rows - 1, 3],
    });
    await tester.pumpAndSettle();
    const kbTop = 678.0 - 300;
    final row = tester.getRect(find.byKey(TermKeys.keyRow));
    expect(row.bottom, lessThanOrEqualTo(kbTop));
    expect(row.bottom, greaterThan(kbTop - 8));
    expect(row.right, lessThanOrEqualTo(407.01));
    // Full 44 pt keys; the row scrolls sideways for the rest.
    for (final name in termKeyNames) {
      final k = find.byKey(TermKeys.key(name));
      expect(k, findsOneWidget, reason: name);
      final r = tester.getRect(k);
      expect(r.height, greaterThanOrEqualTo(44), reason: name);
      expect(r.width, greaterThanOrEqualTo(44), reason: name);
    }
    expect(tester.getRect(find.byKey(TermKeys.key('esc'))).left, row.left);
    final grid = tester.getRect(find.byKey(TermKeys.grid));
    expect(grid.bottom, lessThanOrEqualTo(row.top));
    expect(grid.right, lessThanOrEqualTo(407.01));
    // The keyboard isn't a resize: the rows stay, and the view scrolls
    // so the cursor's row is above the key row.
    expect(desk.link.sent('term.resize'), hasLength(resizes));
    final cur = TerminalPainter.debugCursor!.shift(grid.topLeft);
    expect(cur.top, greaterThanOrEqualTo(grid.top));
    expect(cur.bottom, lessThanOrEqualTo(row.top));
    // Down again: still no resize.
    tester.view.viewInsets = FakeViewPadding.zero;
    await tester.pumpAndSettle();
    expect(desk.link.sent('term.resize'), hasLength(resizes));
  });

  testWidgets('caret_move_resets_input', (tester) async {
    final desk = TermDesk();
    await openTerm(tester, desk, 't3');
    await tester.tap(find.byKey(TermKeys.grid));
    await tester.pump();
    // The space-bar trackpad moves the caret to the start.
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: termInputBase,
        selection: TextSelection.collapsed(offset: 0),
      ),
    );
    await tester.pump();
    expect(
      tester.testTextInput.editingState!['selectionBase'],
      termInputBase.length,
    );
    // A key typed with the caret moved mid-way still types just itself.
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: '\u200ba\u200b',
        selection: TextSelection.collapsed(offset: 2),
      ),
    );
    await tester.pump();
    await ime(tester, 'b');
    await tester.pumpAndSettle();
    expect(desk.typed(), 'ab');
  });

  testWidgets('offline_typing_is_refused_not_queued', (tester) async {
    final desk = TermDesk();
    await openTerm(tester, desk, 't3');
    await tester.tap(find.byKey(TermKeys.grid));
    await tester.pump();
    desk.link.connected = false;
    await ime(tester, 'x');
    await tester.pumpAndSettle();
    expect(desk.link.sent('term.input'), isEmpty);
    expect(find.text("Not connected: that wasn't sent."), findsOneWidget);
    desk.link.connected = true;
    await ime(tester, 'y');
    await tester.pumpAndSettle();
    expect(desk.typed(), 'y');
  });

  testWidgets('hardware_option_shift_tab_and_ctrl_slash', (tester) async {
    final desk = TermDesk();
    await openTerm(tester, desk, 't3');
    await tester.tap(find.byKey(TermKeys.grid));
    await tester.pump();
    // Option-l on a German layout makes `@`: typed as is.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyL, character: '@');
    // Option-b that makes nothing of its own is meta: ESC b; with shift,
    // ESC B.
    await tester.sendKeyEvent(LogicalKeyboardKey.keyB, character: 'b');
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyB, character: 'B');
    await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
    // Shift-tab.
    await tester.sendKeyEvent(LogicalKeyboardKey.tab);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    // Ctrl-/ and ctrl-space.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.slash);
    await tester.sendKeyEvent(LogicalKeyboardKey.space);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.pumpAndSettle();
    expect(desk.typed(), '@\x1bb\x1bB\x1b[Z\x1f\x00');
  });

  testWidgets('cursor_covers_a_wide_character', (tester) async {
    final desk = TermDesk(
      setup: (link) => link
          .topic('term/t3')
          .snapshotOnSubscribe(
            snap(
              't3',
              20,
              3,
              cursor: [0, 2],
              owner: 'desktop',
              lines: [
                lineOf(20, [run(r'$ '), run('日本', wide: true)]),
                lineOf(20),
                lineOf(20),
              ],
            ),
          ),
    );
    await openTerm(tester, desk, 't3');
    final m = metricsOf(tester);
    expect(TerminalPainter.debugCursor!.width, closeTo(2 * m.cell, 0.01));
  });

  testWidgets('big_events_decode_off_the_ui_isolate_in_order', (tester) async {
    final desk = TermDesk();
    await openTerm(tester, desk, 't3');
    final topic = desk.link.topic('term/t3');
    List<Object?> text(String s) => lineOf(40, [run(s)]);
    // Over 64 KiB of JSON: decoded on a helper isolate.
    final big = {
      'rows': {'0': text('A')},
      'cursor': [0, 1],
      'scroll': [for (var i = 0; i < 900; i++) text('big $i ${'x' * 30}')],
    };
    expect(jsonEncode(big).length, greaterThan(TermController.offloadOver));
    topic.event(big);
    // Small ones behind it wait for it.
    topic.event({
      'rows': {'0': text('B')},
      'cursor': [0, 1],
      'scroll': [text('small')],
    });
    await tester.pump();
    await tester.runAsync(
      () => Future<void>.delayed(const Duration(milliseconds: 500)),
    );
    await tester.pumpAndSettle();
    final screen = container(tester)
        .read(termProvider(const TermKey('d1', 't3')).notifier)
        .screen;
    expect(screen.scrollback, hasLength(901));
    expect(screen.scrollback.first.first.text, startsWith('big 0 '));
    expect(screen.scrollback.last.first.text, 'small');
    expect(screen.lines.first.first.text, 'B');
  });
}
