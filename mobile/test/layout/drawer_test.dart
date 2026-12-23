import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/chat/chat_data.dart' show updateNoteText;
import 'package:sai_rs/kit/kit.dart';
import 'package:sai_rs/layout/sai_scaffold.dart' show drawerSectionCap;
import 'package:sai_rs/link/link_api.dart';
import 'package:sai_rs/theme/sai_theme.dart';
import 'package:sai_rs/layout/views.dart';
import 'package:sai_rs/layout/sections.dart';
import 'package:sai_rs/layout/shell_state.dart';

import '../chat/chat_test.dart' show container, root;
import '../support/fake_link_api.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

FakeLinkApi _desk({
  int extraChats = 0,
  int extraProjects = 0,
  bool oldDesktop = false,
}) {
  final api = FakeLinkApi();
  FakeDesktops(api)
    ..add('d1', 'studio', [
      for (var i = 0; i < extraProjects; i++) wsJson('/home/u/p$i', []),
      wsJson(root, [
        chatJson('c1', 'fix the build'),
        chatJson('c2', 'docs'),
        for (var i = 0; i < extraChats; i++) chatJson('x$i', 'chat $i'),
      ]),
      wsJson('/home/u/code/site', [chatJson('s1', 'landing')]),
      wsJson('/home/u/notes', []),
    ])
    ..setup = (id, l) => oldDesktop
        ? l.on(
            'fs.list',
            (_) => throw const LinkError(
              LinkErrorKind.failed,
              'unknown op: fs.list',
            ),
          )
        : l.reply('fs.list', {
            'entries': [
              {'name': 'src', 'kind': 'dir', 'size': 0, 'modified': 1},
              {'name': 'Cargo.toml', 'kind': 'file', 'size': 1, 'modified': 1},
            ],
          });
  return api;
}

/// The app on a phone with [prefs] (a relaunch shares them), project
/// [root] open, the drawer open.
Future<void> _openDrawer(
  WidgetTester tester,
  MemoryUiPrefs prefs, {
  int extraChats = 0,
  Map<String, bool>? seed,
}) async {
  usePhone(tester);
  await tester.pumpWidget(const SizedBox());
  await tester.pumpWidget(
    shellApp(
      _desk(extraChats: extraChats),
      prefs: prefs,
      overrides: [
        if (seed != null) sectionsSeedProvider.overrideWithValue(seed),
      ],
    ),
  );
  await tester.pumpAndSettle();
  container(tester).read(shellProvider.notifier).openChat('d1', root, 'c1');
  await tester.pumpAndSettle();
  await tester.tap(find.byKey(ShellKeys.menu));
  await tester.pumpAndSettle();
}

Finder _in(String section, Finder f) =>
    find.descendant(of: find.byKey(ShellKeys.section(section)), matching: f);

double _capOf(double h, {required int open}) =>
    drawerSectionCap(h, headers: 3, headerHeight: 44, open: open);

void main() {
  testWidgets('drawer_sections_collapse_and_persist', (tester) async {
    final prefs = MemoryUiPrefs();
    await _openDrawer(tester, prefs);
    // A project is open: PROJECTS folded, CHATS and FILES open.
    expect(find.text('landing'), findsNothing);
    expect(find.text('site'), findsNothing);
    expect(find.text('docs'), findsOneWidget);
    expect(find.text('Cargo.toml'), findsOneWidget);
    // Fold CHATS, open PROJECTS.
    await tester.tap(find.byKey(ShellKeys.section('chats')));
    await tester.pumpAndSettle();
    expect(find.text('docs'), findsNothing);
    await tester.tap(find.byKey(ShellKeys.section('projects')));
    await tester.pumpAndSettle();
    expect(find.text('site'), findsOneWidget);
    expect(prefs.values, {
      'sections.collapsed.chats': true,
      'sections.collapsed.projects': false,
    });
    // Relaunched: as left.
    await _openDrawer(tester, prefs);
    expect(find.text('docs'), findsNothing);
    expect(find.text('site'), findsOneWidget);
    expect(find.text('Cargo.toml'), findsOneWidget);
    // Folding them all leaves the headers at the top, nothing broken.
    await tester.tap(find.byKey(ShellKeys.section('projects')));
    await tester.tap(find.byKey(ShellKeys.section('files')));
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    expect(find.text('Cargo.toml'), findsNothing);
  });

  testWidgets('collapsed_header_shows_count', (tester) async {
    await _openDrawer(tester, MemoryUiPrefs());
    // Three projects on studio, folded.
    expect(_in('projects', find.text('PROJECTS')), findsOneWidget);
    expect(_in('projects', find.text('3')), findsOneWidget);
    // Open: no count.
    expect(_in('chats', find.text('2')), findsNothing);
    await tester.tap(find.byKey(ShellKeys.section('chats')));
    await tester.pumpAndSettle();
    expect(_in('chats', find.text('2')), findsOneWidget);
    await tester.tap(find.byKey(ShellKeys.section('files')));
    await tester.pumpAndSettle();
    expect(_in('files', find.text('2')), findsOneWidget);
  });

  testWidgets('drawer_sections_take_what_they_need', (tester) async {
    await _openDrawer(tester, MemoryUiPrefs());
    // CHATS holds New chat and two chats: FILES starts right under them.
    final lastChat = find.descendant(
      of: find.byKey(ShellKeys.drawer),
      matching: find.text('docs'),
    );
    final row = tester.getRect(
      find.ancestor(of: lastChat, matching: find.byType(SaiPressable)).first,
    );
    final files = tester.getRect(find.byKey(ShellKeys.section('files')));
    expect(files.top, moreOrLessEquals(row.bottom, epsilon: 1));
    // FILES, the last open one, runs down to the foot.
    expect(find.text('Cargo.toml'), findsOneWidget);
  });

  testWidgets('long_chat_list_scrolls_inside_its_section', (tester) async {
    await _openDrawer(tester, MemoryUiPrefs(), extraChats: 30);
    final drawer = tester.getRect(find.byKey(ShellKeys.drawer));
    final chats = tester.getRect(find.byKey(ShellKeys.sectionBody('chats')));
    expect(chats.height, lessThanOrEqualTo(drawer.height * 0.4 + 1));
    // FILES still shows under it.
    final files = tester.getRect(find.byKey(ShellKeys.section('files')));
    expect(files.top, moreOrLessEquals(chats.bottom, epsilon: 1));
    expect(find.text('Cargo.toml'), findsOneWidget);
    // The list scrolls within.
    expect(find.text('chat 29'), findsNothing);
    await tester.drag(
      find.byKey(ShellKeys.sectionBody('chats')),
      const Offset(0, -3000),
    );
    await tester.pumpAndSettle();
    expect(find.text('chat 29'), findsOneWidget);
    expect(tester.getRect(find.byKey(ShellKeys.section('files'))), files);
  });

  testWidgets('saved_sections_apply_from_the_first_frame', (tester) async {
    usePhone(tester);
    await tester.pumpWidget(
      shellApp(
        _desk(),
        prefs: MemoryUiPrefs(),
        overrides: [
          sectionsSeedProvider.overrideWithValue({
            'sections.collapsed.chats': true,
          }),
        ],
      ),
    );
    // Before any async load: the seed is the state.
    final c = ProviderScope.containerOf(
      tester.element(find.byType(WidgetsApp)),
    );
    expect(c.read(sectionsProvider), {ListSection.chats: true});
  });

  testWidgets('sidebar_canvases_fold_apart_from_files', (tester) async {
    final prefs = MemoryUiPrefs();
    useScreen(tester, const Size(1366, 1024), ratio: 2);
    await tester.pumpWidget(shellApp(_desk(), prefs: prefs));
    await tester.pumpAndSettle();
    final shell = container(tester).read(shellProvider.notifier);
    shell.openChat('d1', root, 'c1');
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.section('files')), findsOneWidget);
    await tester.tap(find.byKey(ShellKeys.section('files')));
    await tester.pumpAndSettle();
    expect(prefs.values, {'sections.collapsed.files': true});
    shell.setView(SaiView.canvas);
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.section('canvases')), findsOneWidget);
    expect(find.byKey(ShellKeys.section('files')), findsNothing);
    // Open: its own state, files stays folded.
    expect(
      Sections.collapsedIn(
        container(tester).read(sectionsProvider),
        ListSection.canvases,
        projectOpen: true,
      ),
      isFalse,
    );
  });

  test('section_caps_leave_room_for_the_last', () {
    // Plenty of room: 40 % of what the headers leave.
    expect(_capOf(1000, open: 3), moreOrLessEquals((1000 - 3 * 44) * 0.4));
    // Short: two capped sections still leave the last three rows.
    final cap = _capOf(400, open: 3);
    expect(400 - 3 * 44 - 2 * cap, greaterThanOrEqualTo(3 * 44 - 0.01));
    // No room at all: nothing, never negative.
    expect(_capOf(100, open: 3), 0);
    // One open section takes all the headers leave.
    expect(_capOf(500, open: 1), 500 - 3 * 44);
  });

  testWidgets('duo_drawer_fits_two_long_sections_and_files', (tester) async {
    useScreen(tester, const Size(466, 678));
    const pad = FakeViewPadding(top: 59 * 3, bottom: 21 * 3);
    tester.view.padding = pad;
    tester.view.viewPadding = pad;
    addTearDown(tester.view.resetPadding);
    addTearDown(tester.view.resetViewPadding);
    final prefs = MemoryUiPrefs()
      ..values['sections.collapsed.projects'] = false;
    await tester.pumpWidget(
      shellApp(_desk(extraChats: 30, extraProjects: 30), prefs: prefs),
    );
    await tester.pumpAndSettle();
    container(tester).read(shellProvider.notifier).openChat('d1', root, 'c1');
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    final drawer = tester.getRect(find.byKey(ShellKeys.drawer));
    final files = tester.getRect(find.byKey(ShellKeys.section('files')));
    expect(files.bottom, lessThan(drawer.bottom));
    // FILES keeps room for its rows.
    expect(find.text('Cargo.toml'), findsOneWidget);
    final row = tester.getRect(find.text('Cargo.toml'));
    expect(row.bottom, lessThan(drawer.bottom));
  });

  testWidgets('update_note_in_files_is_muted', (tester) async {
    usePhone(tester);
    await tester.pumpWidget(
      shellApp(_desk(oldDesktop: true), prefs: MemoryUiPrefs()),
    );
    await tester.pumpAndSettle();
    container(tester).read(shellProvider.notifier).openChat('d1', root, 'c1');
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    final note = tester.widget<Text>(find.text(updateNoteText));
    final colors = SaiTheme.of(tester.element(find.text(updateNoteText)))
        .colors;
    expect(note.style?.color, colors.muted);
    expect(note.style?.color, isNot(colors.red));
  });
}
