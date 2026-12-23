import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/kit/kit.dart';
import 'package:sai_rs/layout/views.dart';
import 'package:sai_rs/layout/sections.dart';
import 'package:sai_rs/layout/shell_state.dart';

import '../chat/chat_test.dart' show container, root;
import '../support/fake_link_api.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

FakeLinkApi _desk({int extraChats = 0}) {
  final api = FakeLinkApi();
  FakeDesktops(api)
    ..add('d1', 'studio', [
      wsJson(root, [
        chatJson('c1', 'fix the build'),
        chatJson('c2', 'docs'),
        for (var i = 0; i < extraChats; i++) chatJson('x$i', 'chat $i'),
      ]),
      wsJson('/home/u/code/site', [chatJson('s1', 'landing')]),
      wsJson('/home/u/notes', []),
    ])
    ..setup = (id, l) => l.reply('fs.list', {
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
}
