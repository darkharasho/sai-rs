import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../chat/chat_data.dart' show ProjectKey, errorText, isUpdateNote;
import '../kit/kit.dart';
import '../layout/above_keyboard.dart';
import '../layout/breakpoints.dart';
import '../layout/shell_state.dart';
import '../layout/views.dart';
import '../link/connections.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'git_data.dart';

/// Keys of the git view, for tests.
abstract final class GitKeys {
  static const status = ValueKey('git-status');
  static const branch = ValueKey('git-branch');
  static const pull = ValueKey('git-pull');
  static const push = ValueKey('git-push');
  static const progress = ValueKey('git-progress');
  static const note = ValueKey('git-note');
  static const message = ValueKey('git-message');
  static const commit = ValueKey('git-commit');
  static const diff = ValueKey('git-diff');
  static const back = ValueKey('git-back');
  static const confirmSwitch = ValueKey('git-confirm-switch');
  static ValueKey<String> group(GitGroup g) => ValueKey('git-group-${g.name}');
  static ValueKey<String> row(GitGroup g, String path) =>
      ValueKey('git-row-${g.name}-$path');
  static ValueKey<String> toggle(GitGroup g, String path) =>
      ValueKey('git-toggle-${g.name}-$path');
  static ValueKey<String> diffLine(int hunk, int line) =>
      ValueKey('git-diff-$hunk-$line');
  static ValueKey<String> branchRow(String name) =>
      ValueKey('git-branch-$name');
}

bool _compact(BuildContext context) =>
    layoutFor(MediaQuery.sizeOf(context).width) == SaiLayout.compact;

/// What to show when the computer is known not to serve git.
String? _missing(WidgetRef ref, String machine) {
  final m = ref.watch(connectionsProvider.select((c) => c.of(machine)));
  return m != null && m.lacks('git') ? m.updateNote('use git') : null;
}

Widget _note(BuildContext context, String text, {Color? color}) {
  final t = SaiTheme.of(context);
  return Padding(
    padding: const EdgeInsets.all(SaiSpace.m),
    child: Text(text, style: t.body.copyWith(color: color ?? t.colors.muted)),
  );
}

/// An uppercase link in a header.
class _Link extends StatelessWidget {
  const _Link(this.label, {super.key, required this.onTap});

  final String label;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    // A full touch target around the word.
    return SaiPressable(
      onTap: onTap,
      label: label,
      builder: (context, pressed) => ConstrainedBox(
        constraints: const BoxConstraints(
          minWidth: SaiKit.minTouch,
          minHeight: SaiKit.minTouch,
        ),
        child: Center(
          widthFactor: 1,
          child: SaiLabel(label, color: pressed ? c.fg : c.accent),
        ),
      ),
    );
  }
}

/// A square, touch-sized icon button.
class _IconButton extends StatelessWidget {
  const _IconButton({
    super.key,
    required this.icon,
    required this.label,
    required this.onTap,
  });

  final IconData icon;
  final String label;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    return SaiPressable(
      onTap: onTap,
      label: label,
      builder: (context, pressed) => SizedBox(
        width: SaiKit.minTouch,
        height: SaiKit.minTouch,
        child: Center(
          child: SaiIcon(
            icon,
            size: SaiIcon.large,
            color: onTap == null
                ? c.faint
                : pressed
                ? c.fg
                : c.muted,
          ),
        ),
      ),
    );
  }
}

// ---------------------------------------------------------------------------
// Slots.

/// The git view's content: the open diff, or (on a phone, where there is
/// no list pane) the status to pick a file from.
class GitSlot extends ConsumerWidget {
  const GitSlot({super.key, required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final machine = place.machineId;
    final project = place.project;
    if (machine == null || project == null) {
      return const SlotPlaceholder(view: SaiView.git, empty: 'Pick a project.');
    }
    final note = _missing(ref, machine);
    if (note != null) return SlotPlaceholder(view: SaiView.git, empty: note);
    final key = ProjectKey(machine, project);
    final path = place.gitPath;
    final Widget child;
    if (path != null) {
      child = GitDiffScreen(
        key: ValueKey('diff-$machine-$project-$path-${place.gitStaged}'),
        diff: DiffKey(key, path, staged: place.gitStaged),
      );
    } else if (_compact(context)) {
      child = GitStatusView(project: key);
    } else {
      return const SlotPlaceholder(view: SaiView.git, empty: 'Pick a file.');
    }
    return KeyedSubtree(key: const ValueKey('slot-git'), child: child);
  }
}

/// The git view's list: the repository's status and commit box.
class GitListSlot extends ConsumerWidget {
  const GitListSlot({super.key, required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final machine = place.machineId;
    final project = place.project;
    if (machine == null || project == null) {
      return const SlotPlaceholder(
        view: SaiView.git,
        empty: 'Pick a project.',
        list: true,
      );
    }
    final note = _missing(ref, machine);
    if (note != null) {
      return SlotPlaceholder(view: SaiView.git, empty: note, list: true);
    }
    return KeyedSubtree(
      key: const ValueKey('slot-git-list'),
      child: GitStatusView(project: ProjectKey(machine, project)),
    );
  }
}

// ---------------------------------------------------------------------------
// Status.

/// The repository: branch, pull and push, changed files grouped Staged /
/// Changes / Untracked (each with stage or unstage), and the commit box.
class GitStatusView extends ConsumerStatefulWidget {
  const GitStatusView({super.key, required this.project});

  final ProjectKey project;

  @override
  ConsumerState<GitStatusView> createState() => _GitStatusViewState();
}

class _GitStatusViewState extends ConsumerState<GitStatusView> {
  late final TextEditingController _message;

  GitController get _git => ref.read(gitProvider(widget.project).notifier);

  @override
  void initState() {
    super.initState();
    _message = TextEditingController(
      text: ref.read(gitDraftProvider(widget.project)),
    );
  }

  @override
  void dispose() {
    _message.dispose();
    super.dispose();
  }

  Future<void> _commit() async {
    final text = _message.text;
    final ok = await _git.commit(text);
    // Words typed while it ran stay.
    if (ok && mounted && _message.text == text) _message.clear();
  }

  Future<void> _branches(GitStatus status) async {
    final picked = await showSaiSheet<String>(
      context,
      (context) => _BranchSheet(git: _git, current: status.branch),
    );
    if (picked == null || picked == status.branch || !mounted) return;
    if (status.dirty) {
      final ok = await showSaiSheet<bool>(
        context,
        (context) => _ConfirmSwitch(branch: picked),
      );
      if (ok != true || !mounted) return;
    }
    await _git.switchTo(picked);
  }

  Widget _bar(BuildContext context, GitState s) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final st = s.status;
    final idle = s.running == null;
    final repo = st != null && st.repo && st.error == null;
    final branch = st?.branch;
    final away = st == null || (st.ahead == 0 && st.behind == 0)
        ? null
        : '↑${st.ahead} ↓${st.behind}';
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: c.line)),
      ),
      child: Padding(
        padding: const EdgeInsets.only(left: SaiSpace.s),
        child: Row(
          children: [
            Expanded(
              child: Row(
                children: [
                  Flexible(
                    child: SaiPressable(
                      key: GitKeys.branch,
                      label: 'Branch ${branch ?? 'detached'}, switch',
                      onTap: repo && idle
                          ? () => unawaited(_branches(st))
                          : null,
                      builder: (context, pressed) => ConstrainedBox(
                        constraints: const BoxConstraints(
                          minWidth: SaiKit.minTouch,
                          minHeight: SaiKit.minTouch,
                        ),
                        child: Padding(
                          padding: const EdgeInsets.symmetric(
                            horizontal: SaiSpace.xs,
                          ),
                          child: Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              SaiIcon(SaiIcons.branch, color: c.accent),
                              const SizedBox(width: SaiSpace.xs),
                              Flexible(
                                child: Text(
                                  branch ?? (repo ? 'detached' : '—'),
                                  maxLines: 1,
                                  softWrap: false,
                                  overflow: TextOverflow.ellipsis,
                                  style: t.body.copyWith(
                                    color: pressed ? c.accent : c.fg,
                                  ),
                                ),
                              ),
                              const SizedBox(width: SaiSpace.xs),
                              SaiIcon(SaiIcons.chevronDown, color: c.faint),
                            ],
                          ),
                        ),
                      ),
                    ),
                  ),
                  if (away != null) ...[
                    const SizedBox(width: SaiSpace.xs),
                    Text(away, style: t.caption.copyWith(color: c.muted)),
                  ],
                ],
              ),
            ),
            _IconButton(
              key: GitKeys.pull,
              icon: SaiIcons.pull,
              label: 'Pull',
              onTap: repo && idle ? () => unawaited(_git.pull()) : null,
            ),
            _IconButton(
              key: GitKeys.push,
              icon: SaiIcons.push,
              label: 'Push',
              onTap: repo && idle ? () => unawaited(_git.push()) : null,
            ),
          ],
        ),
      ),
    );
  }

  /// Progress, the last failure or the last output: one line under the
  /// bar.
  Widget? _banner(BuildContext context, GitState s) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final (Key key, String text, Color color) = switch (s) {
      GitState(running: final op?) => (GitKeys.progress, op.progress, c.yellow),
      GitState(failure: final f?) => (GitKeys.note, f, c.red),
      GitState(output: final o?) => (GitKeys.note, o, c.muted),
      _ => (GitKeys.note, '', c.muted),
    };
    if (text.isEmpty) return null;
    return SaiPressable(
      key: key,
      onTap: s.running == null ? _git.dismiss : null,
      label: s.running == null ? '$text. Tap to dismiss.' : text,
      builder: (context, _) => DecoratedBox(
        decoration: BoxDecoration(
          color: c.surface,
          border: Border(bottom: BorderSide(color: c.line)),
        ),
        child: Padding(
          padding: const EdgeInsets.symmetric(
            horizontal: SaiSpace.m,
            vertical: SaiSpace.xs,
          ),
          child: Align(
            alignment: Alignment.centerLeft,
            child: Text(text, style: t.caption.copyWith(color: color)),
          ),
        ),
      ),
    );
  }

  Widget _header(BuildContext context, GitGroup g, int count) {
    final c = SaiTheme.of(context).colors;
    return Container(
      key: GitKeys.group(g),
      color: c.surface,
      padding: const EdgeInsets.fromLTRB(
        SaiSpace.m,
        SaiSpace.s,
        SaiSpace.m,
        SaiSpace.xs,
      ),
      child: SaiLabel('${g.label} $count', color: c.muted),
    );
  }

  Widget _row(
    BuildContext context,
    GitGroup g,
    GitFile f, {
    required ShellPlace place,
    required bool idle,
  }) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final shell = ref.read(shellProvider.notifier);
    return SaiRow(
      key: GitKeys.row(g, f.path),
      title: f.path,
      selected:
          place.gitPath == f.path && place.gitStaged == (g == GitGroup.staged),
      leading: SizedBox(
        width: 12,
        child: Text(
          f.markIn(g),
          style: t.body.copyWith(color: _markColor(c, f, g)),
        ),
      ),
      trailing: _IconButton(
        key: GitKeys.toggle(g, f.path),
        icon: g == GitGroup.staged ? SaiIcons.unstage : SaiIcons.stage,
        label: g == GitGroup.staged ? 'Unstage ${f.path}' : 'Stage ${f.path}',
        onTap: idle
            ? () => unawaited(
                g == GitGroup.staged
                    ? _git.unstage([f.path])
                    : _git.stage([f.path]),
              )
            : null,
      ),
      onTap: () => shell.openDiff(f.path, staged: g == GitGroup.staged),
    );
  }

  List<Widget Function(BuildContext)> _groupRows(
    GitGroup g,
    GitStatus st,
    ShellPlace place,
    bool idle,
  ) {
    final files = st.inGroup(g).toList();
    if (files.isEmpty) return const [];
    return [
      (context) => _header(context, g, files.length),
      for (final f in files)
        (context) => _row(context, g, f, place: place, idle: idle),
    ];
  }

  static Color _markColor(SaiColors c, GitFile f, GitGroup g) {
    if (f.conflicted && g != GitGroup.staged) return c.red;
    return switch (f.markIn(g)) {
      'A' || 'U' => c.green,
      'D' => c.red,
      'R' || 'T' => c.blue,
      _ => c.yellow,
    };
  }

  Widget _commitBox(BuildContext context, GitState s) {
    final c = SaiTheme.of(context).colors;
    final st = s.status;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.surface,
        border: Border(top: BorderSide(color: c.line)),
      ),
      child: Padding(
        padding: const EdgeInsets.all(SaiSpace.s),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.end,
          children: [
            Expanded(
              child: SaiTextField(
                key: GitKeys.message,
                controller: _message,
                placeholder: 'Commit message',
                maxLines: 4,
                minLines: 1,
                textCapitalization: TextCapitalization.sentences,
                onChanged: (v) =>
                    ref.read(gitDraftProvider(widget.project).notifier).set(v),
              ),
            ),
            const SizedBox(width: SaiSpace.s),
            // Only the button follows the typing, not the list above.
            ValueListenableBuilder<TextEditingValue>(
              valueListenable: _message,
              builder: (context, value, _) => SaiButton(
                key: GitKeys.commit,
                label: 'commit',
                onPressed:
                    s.running == null &&
                        value.text.trim().isNotEmpty &&
                        st != null &&
                        st.hasStaged
                    ? () => unawaited(_commit())
                    : null,
              ),
            ),
          ],
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    final s = ref.watch(gitProvider(widget.project));
    final st = s.status;
    final banner = _banner(context, s);
    // One builder per list row, built as they scroll into view.
    final List<Widget Function(BuildContext)> rows;
    if (st == null) {
      rows = [
        if (s.error != null)
          (context) => _note(
            context,
            s.error!,
            color: isUpdateNote(s.error) ? c.muted : c.red,
          )
        else
          (context) => _note(context, 'Loading…', color: c.faint),
      ];
    } else if (!st.repo) {
      rows = [
        (context) => _note(context, "This project isn't in a git repository."),
      ];
    } else if (st.error != null) {
      rows = [(context) => _note(context, st.error!, color: c.red)];
    } else {
      final place = ref.watch(shellPlaceProvider);
      final idle = s.running == null;
      rows = [
        if (st.files.isEmpty) (context) => _note(context, 'No changes.'),
        for (final g in GitGroup.values) ..._groupRows(g, st, place, idle),
        if (st.truncated)
          (context) => _note(
            context,
            'More files changed than are listed here.',
            color: c.faint,
          ),
      ];
    }
    final repo = st != null && st.repo && st.error == null;
    return AboveKeyboard(
      child: Column(
        key: GitKeys.status,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          _bar(context, s),
          ?banner,
          if (s.lost && s.error == null)
            _note(context, 'Reconnecting…', color: c.yellow),
          Expanded(
            child: ListView.builder(
              padding: EdgeInsets.zero,
              itemCount: rows.length,
              itemBuilder: (context, i) => rows[i](context),
            ),
          ),
          if (repo) _commitBox(context, s),
        ],
      ),
    );
  }
}

/// The local branches to switch to.
class _BranchSheet extends StatefulWidget {
  const _BranchSheet({required this.git, required this.current});

  final GitController git;
  final String? current;

  @override
  State<_BranchSheet> createState() => _BranchSheetState();
}

class _BranchSheetState extends State<_BranchSheet> {
  List<String>? _branches;
  String? _current;
  String? _error;

  @override
  void initState() {
    super.initState();
    _current = widget.current;
    widget.git
        .branches()
        .then((r) {
          if (mounted) {
            setState(() {
              _current = r.$1;
              _branches = r.$2;
            });
          }
        })
        .catchError((Object e) {
          if (mounted) setState(() => _error = errorText(e));
        });
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final list = _branches;
    final h = MediaQuery.sizeOf(context).height;
    return SaiSheet(
      title: 'branch',
      padded: false,
      child: ConstrainedBox(
        constraints: BoxConstraints(maxHeight: h * 0.6),
        child: _error != null
            ? _note(context, _error!, color: c.red)
            : list == null
            ? _note(context, 'Loading…', color: c.faint)
            : list.isEmpty
            ? _note(context, 'No branches yet.')
            : ListView(
                shrinkWrap: true,
                padding: EdgeInsets.zero,
                children: [
                  for (final b in list)
                    SaiRow(
                      key: GitKeys.branchRow(b),
                      title: b,
                      selected: b == _current,
                      leading: SaiIcon(
                        b == _current ? SaiIcons.check : SaiIcons.branch,
                        color: b == _current ? c.accent : c.faint,
                      ),
                      onTap: () => Navigator.of(context).pop(b),
                    ),
                ],
              ),
      ),
    );
  }
}

/// Switching with changes in the tree: git keeps them if it can and
/// refuses if they'd be lost; the user says go first.
class _ConfirmSwitch extends StatelessWidget {
  const _ConfirmSwitch({required this.branch});

  final String branch;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return SaiSheet(
      title: 'switch branch',
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(
            'Switch to $branch with changes in the tree? Git carries them '
            "over, or refuses if they'd be lost.",
            style: t.body,
          ),
          const SizedBox(height: SaiSpace.m),
          Row(
            children: [
              Expanded(
                child: SaiButton(
                  label: 'cancel',
                  tone: SaiTone.ghost,
                  expand: true,
                  onPressed: () => Navigator.of(context).pop(false),
                ),
              ),
              const SizedBox(width: SaiSpace.s),
              Expanded(
                child: SaiButton(
                  key: GitKeys.confirmSwitch,
                  label: 'switch',
                  expand: true,
                  onPressed: () => Navigator.of(context).pop(true),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

// ---------------------------------------------------------------------------
// Diff.

/// One file's diff: hunks with their headers, lines on the theme's diff
/// fills, both line numbers in the gutter.
class GitDiffScreen extends ConsumerWidget {
  const GitDiffScreen({super.key, required this.diff});

  final DiffKey diff;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final s = ref.watch(diffProvider(diff));
    final shell = ref.read(shellProvider.notifier);
    final d = s.diff;
    final Widget body;
    if (d == null) {
      body = s.error != null
          ? _note(context, s.error!, color: c.red)
          : _note(context, 'Loading…', color: c.faint);
    } else if (d.binary) {
      body = _note(context, 'A binary file: no diff to show.');
    } else if (d.hunks.isEmpty) {
      body = _note(context, 'No changes.');
    } else {
      body = _DiffList(diff: d);
    }
    return Column(
      key: GitKeys.diff,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        DecoratedBox(
          decoration: BoxDecoration(
            border: Border(bottom: BorderSide(color: c.line)),
          ),
          child: PaneRow(
            children: [
              if (_compact(context)) ...[
                _Link('git', key: GitKeys.back, onTap: shell.closeDiff),
                const SizedBox(width: SaiSpace.s),
              ],
              Expanded(
                child: Text(
                  diff.path,
                  maxLines: 1,
                  softWrap: false,
                  overflow: TextOverflow.ellipsis,
                  style: t.body,
                ),
              ),
              const SizedBox(width: SaiSpace.s),
              SaiLabel(diff.staged ? 'staged' : 'changes', color: c.faint),
            ],
          ),
        ),
        if (d != null && s.error != null)
          _note(context, s.error!, color: c.red),
        Expanded(child: body),
      ],
    );
  }
}

/// The hunks, built lazily (a diff can run to 5000 lines).
class _DiffList extends StatelessWidget {
  const _DiffList({required this.diff});

  final GitDiff diff;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    // Flatten: a header row per hunk, then its lines.
    final rows = <(int, int)>[];
    var widest = 1;
    for (final (h, hunk) in diff.hunks.indexed) {
      rows.add((h, -1));
      for (final (i, l) in hunk.lines.indexed) {
        rows.add((h, i));
        widest = math.max(widest, math.max(l.old ?? 0, l.neu ?? 0));
      }
    }
    final digits = math.max(2, '$widest'.length);
    final numStyle = t.caption.copyWith(color: c.faint);
    final tp = TextPainter(
      text: TextSpan(text: '0' * digits, style: numStyle),
      textDirection: TextDirection.ltr,
      // As the numbers are drawn: larger text gets a wider column.
      textScaler: MediaQuery.textScalerOf(context),
    )..layout();
    final numW = tp.width + SaiSpace.xs;
    tp.dispose();
    return ListView.builder(
      padding: EdgeInsets.zero,
      itemCount: rows.length + (diff.truncated ? 1 : 0),
      itemBuilder: (context, n) {
        if (n == rows.length) {
          return _note(
            context,
            'Cut short here. The rest is on the computer.',
            color: c.faint,
          );
        }
        final (h, i) = rows[n];
        final hunk = diff.hunks[h];
        if (i < 0) {
          return Container(
            color: c.surface,
            padding: const EdgeInsets.symmetric(
              horizontal: SaiSpace.s,
              vertical: SaiSpace.xs,
            ),
            child: Text(
              hunk.header,
              maxLines: 1,
              softWrap: false,
              overflow: TextOverflow.ellipsis,
              style: t.caption.copyWith(color: c.blue),
            ),
          );
        }
        final l = hunk.lines[i];
        final (Color fill, String mark, Color ink) = switch (l.kind) {
          DiffKind.added => (c.diffAddBg, '+', c.green),
          DiffKind.removed => (c.diffDelBg, '-', c.red),
          DiffKind.context => (c.bg, ' ', c.faint),
        };
        return KeyedSubtree(
          key: GitKeys.diffLine(h, i),
          child: ColoredBox(
            color: fill,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: SaiSpace.s),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  SizedBox(
                    width: numW,
                    child: Text(
                      l.old?.toString() ?? '',
                      textAlign: TextAlign.right,
                      style: numStyle,
                    ),
                  ),
                  SizedBox(
                    width: numW,
                    child: Text(
                      l.neu?.toString() ?? '',
                      textAlign: TextAlign.right,
                      style: numStyle,
                    ),
                  ),
                  const SizedBox(width: SaiSpace.xs),
                  Text(mark, style: t.body.copyWith(color: ink)),
                  const SizedBox(width: SaiSpace.xs),
                  Expanded(
                    child: Text(
                      l.text,
                      style: t.body.copyWith(
                        color: l.kind == DiffKind.context ? c.body : c.fg,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}
