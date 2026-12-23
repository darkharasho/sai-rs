import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/layout/sections.dart';
import 'package:sai_rs/layout/shell_state.dart';

import '../chat/chat_test.dart' show container, root;
import '../support/fake_link_api.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

FakeLinkApi _desk() {
  final api = FakeLinkApi();
  FakeDesktops(api)
    ..add('d1', 'studio', [
      wsJson(root, [chatJson('c1', 'fix the build'), chatJson('c2', 'docs')]),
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
Future<void> _openDrawer(WidgetTester tester, MemoryUiPrefs prefs) async {
  usePhone(tester);
  await tester.pumpWidget(const SizedBox());
  await tester.pumpWidget(shellApp(_desk(), prefs: prefs));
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
}
