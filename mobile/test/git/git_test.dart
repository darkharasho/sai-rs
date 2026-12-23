import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/git/git_data.dart';
import 'package:sai_rs/git/git_view.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/layout/views.dart';
import 'package:sai_rs/link/link_api.dart';
import 'package:sai_rs/theme/sai_theme.dart';

import '../support/fake_link_api.dart';
import '../support/fonts.dart';
import '../support/git_desk.dart';
import '../support/link_harness.dart';

/// A status with a file in every group (and one in two).
Map<String, Object?> statusOf({String? branch = 'main'}) => {
  'repo': true,
  'branch': branch,
  'upstream': 'origin/main',
  'ahead': 2,
  'behind': 1,
  'files': [
    {'path': 'a.txt', 'staged': null, 'unstaged': 'modified'},
    {'path': 'c.txt', 'staged': 'added', 'unstaged': null},
    {'path': 'both.rs', 'staged': 'modified', 'unstaged': 'modified'},
    {'path': 'gone.txt', 'staged': null, 'unstaged': 'deleted'},
    {'path': 'merge.txt', 'staged': null, 'unstaged': 'conflicted'},
    {'path': 'odd.txt', 'staged': null, 'unstaged': 'something-new'},
    {'path': 'src/b.rs', 'staged': null, 'unstaged': 'untracked'},
  ],
};

/// The git view on a phone.
Future<void> openGit(WidgetTester tester, GitDesk desk) async {
  usePhone(tester);
  await openApp(tester, desk);
  container(tester).read(shellProvider.notifier).setView(SaiView.git);
  await tester.pumpAndSettle();
}

Iterable<String> rowsIn(WidgetTester tester, GitGroup g) => [
  for (final e in tester.allElements)
    if (e.widget.key case ValueKey<String>(:final value)
        when value.startsWith('git-row-${g.name}-'))
      value.substring('git-row-${g.name}-'.length),
];

void main() {
  setUpAll(loadAppFonts);

  test('fixtures_parse', () {
    final s = GitStatus.from(fixtureData('ev_git_snapshot'))!;
    expect(s.repo, isTrue);
    expect(s.branch, 'main');
    expect(s.inGroup(GitGroup.changes).map((f) => f.path), ['a.txt']);
    expect(s.inGroup(GitGroup.staged).map((f) => f.path), ['c.txt']);
    expect(s.inGroup(GitGroup.untracked).map((f) => f.path), ['src/b.rs']);
    final d = GitDiff.from(fixtureData('res_git_diff'))!;
    expect(d.hunks.single.header, '@@ -1,3 +1,3 @@');
    expect(d.hunks.single.lines.map((l) => l.kind), [
      DiffKind.context,
      DiffKind.removed,
      DiffKind.added,
      DiffKind.context,
    ]);
    expect(d.hunks.single.lines[1].old, 2);
    expect(d.hunks.single.lines[1].neu, isNull);
  });

  testWidgets('git_status_groups', (tester) async {
    final desk = GitDesk(status: statusOf());
    await openGit(tester, desk);
    expect(find.byKey(GitKeys.status), findsOneWidget);
    expect(desk.link.topic('git/$root').subscribes, hasLength(1));
    expect(rowsIn(tester, GitGroup.staged), ['c.txt', 'both.rs']);
    // Unknown kinds count as changed; conflicts are changes too.
    expect(rowsIn(tester, GitGroup.changes), [
      'a.txt',
      'both.rs',
      'gone.txt',
      'merge.txt',
      'odd.txt',
    ]);
    expect(rowsIn(tester, GitGroup.untracked), ['src/b.rs']);
    expect(find.text('STAGED 2'), findsOneWidget);
    expect(find.text('CHANGES 5'), findsOneWidget);
    expect(find.text('UNTRACKED 1'), findsOneWidget);
    // The branch, with where it stands against its upstream.
    expect(
      find.descendant(
        of: find.byKey(GitKeys.branch),
        matching: find.text('main'),
      ),
      findsOneWidget,
    );
    expect(find.text('↑2 ↓1'), findsOneWidget);

    // A fresh snapshot replaces the list.
    desk.link.topic('git/$root').snapshot({
      'repo': true,
      'branch': 'main',
      'upstream': null,
      'ahead': 0,
      'behind': 0,
      'files': <Object?>[],
    });
    await tester.pumpAndSettle();
    expect(rowsIn(tester, GitGroup.changes), isEmpty);
    expect(find.text('No changes.'), findsOneWidget);
  });

  testWidgets('not_a_repo_says_so', (tester) async {
    final desk = GitDesk(status: {'repo': false});
    await openGit(tester, desk);
    expect(
      find.text('This project isn\'t in a git repository.'),
      findsOneWidget,
    );
  });

  testWidgets('stage_and_commit', (tester) async {
    final desk = GitDesk(status: statusOf());
    await openGit(tester, desk);
    await tester.tap(find.byKey(GitKeys.toggle(GitGroup.changes, 'a.txt')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('git.stage').single.args, {
      'root': root,
      'paths': ['a.txt'],
    });
    await tester.tap(
      find.byKey(GitKeys.toggle(GitGroup.untracked, 'src/b.rs')),
    );
    await tester.pumpAndSettle();
    // The fixture's shape.
    final want = fixtureData('req_git_stage')! as Map;
    expect((desk.link.sent('git.stage').last.args! as Map).keys, want.keys);
    await tester.tap(find.byKey(GitKeys.toggle(GitGroup.staged, 'c.txt')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('git.unstage').single.args, {
      'root': root,
      'paths': ['c.txt'],
    });

    // Commit waits for a message.
    await tester.tap(find.byKey(GitKeys.commit));
    await tester.pumpAndSettle();
    expect(desk.link.sent('git.commit'), isEmpty);
    await tester.enterText(find.byKey(GitKeys.message), 'Fix the parser');
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(GitKeys.commit));
    await tester.pumpAndSettle();
    expect(
      desk.link.sent('git.commit').single.args,
      fixtureData('req_git_commit'),
    );
    expect(find.text('[main 3f2a1c9] Fix the parser'), findsOneWidget);
    // The box empties after a commit.
    final field = tester.widget<EditableText>(
      find.descendant(
        of: find.byKey(GitKeys.message),
        matching: find.byType(EditableText),
      ),
    );
    expect(field.controller.text, isEmpty);
  });

  testWidgets('diff_view_colours', (tester) async {
    final desk = GitDesk(status: statusOf());
    await openGit(tester, desk);
    await tester.tap(find.byKey(GitKeys.row(GitGroup.changes, 'a.txt')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('git.diff').single.args, fixtureData('req_git_diff'));
    expect(container(tester).read(shellProvider).gitPath, 'a.txt');
    expect(find.byKey(GitKeys.diff), findsOneWidget);
    expect(find.text('@@ -1,3 +1,3 @@'), findsOneWidget);
    final c = SaiTheme.of(tester.element(find.byKey(GitKeys.diff))).colors;
    Color? fill(int line) {
      final box = tester.widget<ColoredBox>(
        find
            .descendant(
              of: find.byKey(GitKeys.diffLine(0, line)),
              matching: find.byType(ColoredBox),
            )
            .first,
      );
      return box.color;
    }

    expect(fill(1), c.diffDelBg);
    expect(fill(2), c.diffAddBg);
    expect(fill(0), isNot(anyOf(c.diffAddBg, c.diffDelBg)));
    // The staged side of a file asks for the index.
    container(tester).read(shellProvider.notifier).closeDiff();
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(GitKeys.row(GitGroup.staged, 'both.rs')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('git.diff').last.args, {
      'root': root,
      'path': 'both.rs',
      'staged': true,
    });
  });

  testWidgets('push_error_shown', (tester) async {
    final gate = Completer<void>();
    final desk = GitDesk(
      status: statusOf(),
      setup: (link) {
        link.on('git.push', (_) async {
          await gate.future;
          throw LinkError(
            LinkErrorKind.failed,
            (fixture('res_error_git')['error'])! as String,
          );
        });
        link.on(
          'git.pull',
          (_) => throw LinkError(
            LinkErrorKind.failed,
            fixture('res_error_git_busy')['error']! as String,
          ),
        );
      },
    );
    await openGit(tester, desk);
    await tester.tap(find.byKey(GitKeys.push));
    await tester.pump();
    expect(find.byKey(GitKeys.progress), findsOneWidget);
    expect(find.text('Pushing…'), findsOneWidget);
    // One at a time.
    await tester.tap(find.byKey(GitKeys.pull));
    await tester.pump();
    expect(desk.link.sent('git.pull'), isEmpty);
    gate.complete();
    await tester.pumpAndSettle();
    expect(find.byKey(GitKeys.progress), findsNothing);
    expect(find.text('No configured push destination.'), findsOneWidget);
    await tester.tap(find.byKey(GitKeys.pull));
    await tester.pumpAndSettle();
    expect(find.text('git is busy'), findsOneWidget);
  });

  testWidgets('switch_branch_confirms_then_shows_refusal', (tester) async {
    final desk = GitDesk(
      status: statusOf(),
      setup: (link) => link.on(
        'git.switch',
        (_) => throw const LinkError(
          LinkErrorKind.failed,
          'Your local changes to the following files would be overwritten '
          'by checkout:',
        ),
      ),
    );
    await openGit(tester, desk);
    await tester.tap(find.byKey(GitKeys.branch));
    await tester.pumpAndSettle();
    expect(desk.link.sent('git.branches'), hasLength(1));
    await tester.tap(find.byKey(GitKeys.branchRow('feature/login')));
    await tester.pumpAndSettle();
    // Changes in the tree: asked first.
    expect(desk.link.sent('git.switch'), isEmpty);
    await tester.tap(find.byKey(GitKeys.confirmSwitch));
    await tester.pumpAndSettle();
    expect(desk.link.sent('git.switch').single.args, {
      'root': root,
      'branch': 'feature/login',
    });
    expect(
      find.textContaining('Your local changes to the following files'),
      findsOneWidget,
    );
  });

  testWidgets('views_hidden_without_features', (tester) async {
    final desk = GitDesk(features: [...FakeLink.allFeatures, 'term']);
    usePhone(tester);
    await openApp(tester, desk);
    for (final (label, note) in [
      ('GIT', 'Update sai-rs on studio to use git here.'),
      ('SEARCH', 'Update sai-rs on studio to search the project here.'),
    ]) {
      await tester.tap(
        find.descendant(
          of: find.byKey(ShellKeys.bottomStrip),
          matching: find.text(label),
        ),
      );
      await tester.pump();
      expect(container(tester).read(shellProvider).view, SaiView.chat);
      expect(find.text(note), findsOneWidget);
      await tester.pumpAndSettle(const Duration(seconds: 4));
    }
    expect(desk.link.topic('git/$root').subscribes, isEmpty);
  });

  testWidgets('views_shown_with_features', (tester) async {
    final desk = GitDesk();
    usePhone(tester);
    await openApp(tester, desk);
    await tester.tap(
      find.descendant(
        of: find.byKey(ShellKeys.bottomStrip),
        matching: find.text('GIT'),
      ),
    );
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).view, SaiView.git);
    expect(find.byKey(GitKeys.status), findsOneWidget);
    await tester.tap(
      find.descendant(
        of: find.byKey(ShellKeys.bottomStrip),
        matching: find.text('SEARCH'),
      ),
    );
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).view, SaiView.search);
  });

  testWidgets('git_on_duo_cover_with_rail', (tester) async {
    useDuo(tester);
    final desk = GitDesk(status: statusOf());
    await openApp(tester, desk, overrides: [duoScreen]);
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    await tester.tap(
      find.descendant(
        of: find.byKey(ShellKeys.drawer),
        matching: find.text('GIT'),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(GitKeys.status), findsOneWidget);
    for (final k in [
      GitKeys.pull,
      GitKeys.push,
      GitKeys.branch,
      GitKeys.toggle(GitGroup.changes, 'a.txt'),
    ]) {
      final r = tester.getRect(find.byKey(k));
      expect(r.right, lessThanOrEqualTo(407.01), reason: '$k');
      expect(r.height, greaterThanOrEqualTo(44), reason: '$k');
      expect(r.width, greaterThanOrEqualTo(44), reason: '$k');
    }
    // The commit box rides on the keyboard.
    await tester.tap(find.byKey(GitKeys.message));
    await tester.pump();
    tester.view.viewInsets = const FakeViewPadding(bottom: 300 * 3);
    await tester.pumpAndSettle();
    final commit = tester.getRect(find.byKey(GitKeys.commit));
    expect(commit.bottom, lessThanOrEqualTo(678.0 - 300 + 0.01));
    expect(commit.right, lessThanOrEqualTo(407.01));
  });

  testWidgets('slow_commit_hook_not_cut_short', (tester) async {
    final desk = GitDesk(
      status: statusOf(),
      setup: (link) {
        link.honourTimeouts = true;
        link.on('git.commit', (_) async {
          // A pre-commit hook that runs for 100 seconds.
          await Future<void>.delayed(const Duration(seconds: 100));
          return fixtureData('res_git_commit');
        });
      },
    );
    await openGit(tester, desk);
    await tester.enterText(find.byKey(GitKeys.message), 'Fix the parser');
    await tester.pump();
    await tester.tap(find.byKey(GitKeys.commit));
    await tester.pump();
    // Typed while it runs: kept after the commit.
    await tester.enterText(find.byKey(GitKeys.message), 'Next one');
    await tester.pump(const Duration(seconds: 60));
    expect(find.text('Committing…'), findsOneWidget);
    await tester.pump(const Duration(seconds: 41));
    await tester.pumpAndSettle();
    expect(find.text('[main 3f2a1c9] Fix the parser'), findsOneWidget);
    expect(find.text("The computer didn't answer in time."), findsNothing);
    final field = tester.widget<EditableText>(
      find.descendant(
        of: find.byKey(GitKeys.message),
        matching: find.byType(EditableText),
      ),
    );
    expect(field.controller.text, 'Next one');
    // Changing ops wait past the computer's 120 s; reads past its 30 s.
    expect(desk.link.sent('git.commit').single.timeout, GitController.longOp);
    expect(GitController.longOp.inSeconds, greaterThan(120));
    await tester.tap(find.byKey(GitKeys.toggle(GitGroup.changes, 'a.txt')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('git.stage').single.timeout, GitController.longOp);
    await tester.tap(find.byKey(GitKeys.row(GitGroup.changes, 'a.txt')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('git.diff').single.timeout, GitController.readOp);
    expect(GitController.readOp.inSeconds, greaterThan(30));
    // The back link is a full touch target.
    final back = tester.getRect(find.byKey(GitKeys.back));
    expect(back.width, greaterThanOrEqualTo(44));
    expect(back.height, greaterThanOrEqualTo(44));
    await tester.tap(find.byKey(GitKeys.back));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(GitKeys.branch));
    await tester.pumpAndSettle();
    expect(desk.link.sent('git.branches').single.timeout, GitController.readOp);
  });

  testWidgets('git_status_resubscribes_with_fresh_snapshot', (tester) async {
    final desk = GitDesk(status: statusOf());
    await openGit(tester, desk);
    final topic = desk.link.topic('git/$root');
    expect(rowsIn(tester, GitGroup.changes), hasLength(5));
    topic.snapshotOnSubscribe({
      'repo': true,
      'branch': 'main',
      'upstream': null,
      'ahead': 0,
      'behind': 0,
      'files': [
        {'path': 'only.txt', 'staged': null, 'unstaged': 'modified'},
      ],
    });
    topic.lose();
    await tester.pump();
    await tester.pump(GitController.resubscribeAfter);
    await tester.pumpAndSettle();
    expect(topic.subscribes, hasLength(2));
    // Replaced, not added to.
    expect(rowsIn(tester, GitGroup.changes), ['only.txt']);
    expect(rowsIn(tester, GitGroup.staged), isEmpty);
  });
}
