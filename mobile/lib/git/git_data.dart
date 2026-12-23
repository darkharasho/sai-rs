import 'dart:async';
import 'dart:convert';
import 'dart:isolate';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../chat/chat_data.dart' show ProjectKey, errorText;
import '../link/connections.dart';
import '../link/link_api.dart';

// ---------------------------------------------------------------------------
// Status.

/// Where a changed file is listed.
enum GitGroup {
  staged('staged'),
  changes('changes'),
  untracked('untracked');

  const GitGroup(this.label);

  final String label;
}

/// A changed file as `git/<root>` lists it: [staged] is its change in the
/// index, [unstaged] the one in the working tree (null for none).
@immutable
class GitFile {
  const GitFile(this.path, {this.staged, this.unstaged});

  final String path;
  final String? staged;
  final String? unstaged;

  static GitFile? from(Object? j) {
    if (j is! Map || j['path'] is! String) return null;
    String? kind(Object? v) => v is String ? v : null;
    return GitFile(
      j['path'] as String,
      staged: kind(j['staged']),
      unstaged: kind(j['unstaged']),
    );
  }

  /// The change shown in [g]: one letter, as git's short status.
  String markIn(GitGroup g) {
    final k = g == GitGroup.staged ? staged : unstaged;
    return switch (k) {
      'modified' => 'M',
      'added' => 'A',
      'deleted' => 'D',
      'renamed' => 'R',
      'typechange' => 'T',
      'untracked' => 'U',
      'conflicted' => '!',
      // Unknown kinds count as changed.
      _ => 'M',
    };
  }

  bool get conflicted => unstaged == 'conflicted';
}

/// The repository's status (`git/<root>` snapshot).
@immutable
class GitStatus {
  const GitStatus({
    required this.repo,
    this.branch,
    this.upstream,
    this.ahead = 0,
    this.behind = 0,
    this.files = const [],
    this.truncated = false,
    this.error,
  });

  final bool repo;

  /// Null on a detached `HEAD`.
  final String? branch;
  final String? upstream;
  final int ahead;
  final int behind;
  final List<GitFile> files;
  final bool truncated;

  /// Git couldn't read the status (its message).
  final String? error;

  static GitStatus? from(Object? j) {
    if (j is! Map) return null;
    if (j['repo'] != true) return const GitStatus(repo: false);
    int n(Object? v) => v is int ? v : 0;
    return GitStatus(
      repo: true,
      branch: j['branch'] is String ? j['branch'] as String : null,
      upstream: j['upstream'] is String ? j['upstream'] as String : null,
      ahead: n(j['ahead']),
      behind: n(j['behind']),
      files: [
        if (j['files'] is List)
          for (final f in j['files'] as List) ?GitFile.from(f),
      ],
      truncated: j['truncated'] == true,
      error: j['error'] is String ? j['error'] as String : null,
    );
  }

  /// The files listed under [g], in git's order. A file staged and
  /// changed again is in both [GitGroup.staged] and [GitGroup.changes].
  Iterable<GitFile> inGroup(GitGroup g) => switch (g) {
    GitGroup.staged => files.where((f) => f.staged != null),
    GitGroup.changes => files.where(
      (f) => f.unstaged != null && f.unstaged != 'untracked',
    ),
    GitGroup.untracked => files.where((f) => f.unstaged == 'untracked'),
  };

  bool get hasStaged => files.any((f) => f.staged != null);

  /// Anything in the working tree or index.
  bool get dirty => files.any((f) => f.staged != null || f.unstaged != null);
}

/// A repository op that runs a while: its progress line.
enum GitOp {
  stage('Staging…'),
  unstage('Unstaging…'),
  commit('Committing…'),
  pull('Pulling…'),
  push('Pushing…'),
  switchBranch('Switching…');

  const GitOp(this.progress);

  final String progress;
}

@immutable
class GitState {
  const GitState({
    this.status,
    this.error,
    this.running,
    this.failure,
    this.output,
    this.lost = false,
  });

  /// Null until the first snapshot.
  final GitStatus? status;

  /// The status can't be followed (an older computer, a bad project).
  final String? error;

  /// The op under way: one at a time from here (the computer refuses a
  /// second with `git is busy` anyway).
  final GitOp? running;

  /// The last op's failure, as the computer said it.
  final String? failure;

  /// The last op's output line (commit, pull, push).
  final String? output;

  /// The subscription ended; a new one is on its way.
  final bool lost;

  GitState copyWith({
    GitStatus? Function()? status,
    String? Function()? error,
    GitOp? Function()? running,
    String? Function()? failure,
    String? Function()? output,
    bool? lost,
  }) => GitState(
    status: status != null ? status() : this.status,
    error: error != null ? error() : this.error,
    running: running != null ? running() : this.running,
    failure: failure != null ? failure() : this.failure,
    output: output != null ? output() : this.output,
    lost: lost ?? this.lost,
  );
}

String gitTopic(String root) => 'git/$root';

/// A project's repository: the `git/<root>` status and the ops on it.
/// Kept while the view shows it (and while an op runs).
class GitController extends Notifier<GitState> {
  GitController(this.key);

  final ProjectKey key;

  static const resubscribeAfter = Duration(seconds: 2);

  /// The computer stops a changing op (hooks, the network) after 120
  /// seconds and says so: wait a little longer than that.
  static const longOp = Duration(seconds: 130);

  /// The same for `git.diff` and `git.branches` (30 seconds there).
  static const readOp = Duration(seconds: 35);

  LinkHandle? _link;
  StreamSubscription<LinkEvent>? _sub;
  Timer? _retry;

  @override
  GitState build() {
    ref.onDispose(() {
      _retry?.cancel();
      unawaited(_sub?.cancel());
      _sub = null;
    });
    ref.listen(
      connectionsProvider.select((c) => c.of(key.machineId)?.link),
      (_, l) => _sync(l),
    );
    final l = ref.read(connectionsProvider).of(key.machineId)?.link;
    scheduleMicrotask(() {
      if (ref.mounted) _sync(l);
    });
    return const GitState();
  }

  void _sync(LinkHandle? l) {
    if (identical(l, _link)) return;
    _retry?.cancel();
    unawaited(_sub?.cancel());
    _sub = null;
    _link = l;
    if (l != null) _listen(l);
  }

  void _listen(LinkHandle link) {
    var delivered = false;
    final Stream<LinkEvent> stream;
    try {
      stream = link.subscribe(gitTopic(key.project));
    } on LinkError catch (e) {
      state = state.copyWith(error: () => errorText(e));
      return;
    }
    late final StreamSubscription<LinkEvent> sub;
    sub = stream.listen(
      (e) {
        if (!ref.mounted || !identical(_sub, sub)) return;
        switch (e) {
          case LinkEvent_Lost():
            _sub = null;
            if (!delivered && link.isConnected && !link.isRefused) {
              state = state.copyWith(
                error: () => "Can't follow this repository.",
              );
              return;
            }
            state = state.copyWith(lost: true);
            if (!link.isConnected || link.isRefused) return;
            _retry?.cancel();
            _retry = Timer(resubscribeAfter, () {
              if (ref.mounted && identical(_link, link) && _sub == null) {
                _listen(link);
              }
            });
          case LinkEvent_Snapshot(:final field0) ||
              LinkEvent_Event(:final field0):
            delivered = true;
            Object? j;
            try {
              j = jsonDecode(field0);
            } on FormatException {
              return;
            }
            final s = GitStatus.from(j);
            if (s != null) {
              state = state.copyWith(
                status: () => s,
                error: () => null,
                lost: false,
              );
            }
        }
      },
      onError: (Object e) {
        if (ref.mounted && identical(_sub, sub)) {
          state = state.copyWith(error: () => errorText(e));
        }
      },
    );
    _sub = sub;
  }

  /// Run [op] (`git.<name>` with [args]); its answer, or null when it
  /// failed (the failure is in [GitState.failure]).
  Future<Object?> _run(
    GitOp op,
    String name,
    Map<String, Object?> args, {
    Duration timeout = longOp,
  }) async {
    if (state.running != null) return null;
    final link = _link;
    if (link == null) {
      state = state.copyWith(
        failure: () =>
            errorText(const LinkError(LinkErrorKind.offline, 'not connected')),
      );
      return null;
    }
    // Leaving the view mustn't drop the answer.
    final keep = ref.keepAlive();
    state = state.copyWith(
      running: () => op,
      failure: () => null,
      output: () => null,
    );
    try {
      final r = await link.call(name, {'root': key.project, ...args}, timeout);
      if (ref.mounted) state = state.copyWith(running: () => null);
      return r ?? const <String, Object?>{};
    } catch (e) {
      if (ref.mounted) {
        state = state.copyWith(
          running: () => null,
          failure: () => errorText(e),
        );
      }
      return null;
    } finally {
      keep.close();
    }
  }

  static String? _output(Object? r) =>
      r is Map && r['output'] is String && (r['output'] as String).isNotEmpty
      ? r['output'] as String
      : null;

  Future<bool> stage(List<String> paths) async =>
      await _run(GitOp.stage, 'git.stage', {'paths': paths}) != null;

  Future<bool> unstage(List<String> paths) async =>
      await _run(GitOp.unstage, 'git.unstage', {'paths': paths}) != null;

  /// Commit what is staged with [message]; true when it went through.
  Future<bool> commit(String message) async {
    if (message.trim().isEmpty) return false;
    final r = await _run(GitOp.commit, 'git.commit', {'message': message});
    if (r == null) return false;
    // Only what was committed goes: words typed meanwhile stay.
    final draft = ref.read(gitDraftProvider(key).notifier);
    if (ref.read(gitDraftProvider(key)) == message) draft.set('');
    if (ref.mounted) state = state.copyWith(output: () => _output(r));
    return true;
  }

  Future<void> pull() async {
    final r = await _run(GitOp.pull, 'git.pull', const {});
    if (r != null && ref.mounted) {
      state = state.copyWith(output: () => _output(r));
    }
  }

  Future<void> push() async {
    final r = await _run(GitOp.push, 'git.push', const {});
    if (r != null && ref.mounted) {
      state = state.copyWith(output: () => _output(r) ?? 'Pushed');
    }
  }

  /// The local branches, most recently committed first, and the current
  /// one. Throws the computer's error.
  Future<(String?, List<String>)> branches() async {
    final link = _link;
    if (link == null) {
      throw const LinkError(LinkErrorKind.offline, 'not connected');
    }
    final r = await link.call('git.branches', {'root': key.project}, readOp);
    if (r is! Map) return (null, const <String>[]);
    return (
      r['current'] is String ? r['current'] as String : null,
      [
        if (r['branches'] is List)
          for (final b in r['branches'] as List)
            if (b is String) b,
      ],
    );
  }

  /// Check out [branch]. Git refuses when changes would be lost; that
  /// shows as the failure.
  Future<bool> switchTo(String branch) async =>
      await _run(GitOp.switchBranch, 'git.switch', {'branch': branch}) != null;

  void dismiss() =>
      state = state.copyWith(failure: () => null, output: () => null);
}

/// The commit message being written, kept while the app runs (leaving
/// the view keeps it).
class GitDraft extends Notifier<String> {
  GitDraft(this.key);

  final ProjectKey key;

  @override
  String build() => '';

  void set(String text) => state = text;
}

final gitDraftProvider = NotifierProvider.family<GitDraft, String, ProjectKey>(
  GitDraft.new,
);

final gitProvider = NotifierProvider.autoDispose
    .family<GitController, GitState, ProjectKey>(GitController.new);

// ---------------------------------------------------------------------------
// Diffs.

enum DiffKind { context, added, removed }

@immutable
class DiffLine {
  const DiffLine(this.kind, this.text, {this.old, this.neu});

  final DiffKind kind;
  final String text;

  /// 1-based line numbers on each side (null on the side it isn't on).
  final int? old;
  final int? neu;
}

@immutable
class DiffHunk {
  const DiffHunk(this.header, this.lines);

  final String header;
  final List<DiffLine> lines;
}

@immutable
class GitDiff {
  const GitDiff(this.hunks, {this.binary = false, this.truncated = false});

  final List<DiffHunk> hunks;
  final bool binary;
  final bool truncated;

  static GitDiff? from(Object? j) {
    if (j is! Map) return null;
    final hunks = <DiffHunk>[];
    if (j['hunks'] is List) {
      for (final h in j['hunks'] as List) {
        if (h is! Map) continue;
        final lines = <DiffLine>[];
        if (h['lines'] is List) {
          for (final l in h['lines'] as List) {
            if (l is! Map) continue;
            final kind = switch (l['kind']) {
              'added' => DiffKind.added,
              'removed' => DiffKind.removed,
              _ => DiffKind.context,
            };
            lines.add(
              DiffLine(
                kind,
                l['text'] is String ? l['text'] as String : '',
                old: l['old'] is int ? l['old'] as int : null,
                neu: l['new'] is int ? l['new'] as int : null,
              ),
            );
          }
        }
        hunks.add(
          DiffHunk(h['header'] is String ? h['header'] as String : '', lines),
        );
      }
    }
    return GitDiff(
      hunks,
      binary: j['binary'] == true,
      truncated: j['truncated'] == true,
    );
  }
}

/// One file's diff: its project, path and side.
@immutable
class DiffKey {
  const DiffKey(this.project, this.path, {this.staged = false});

  final ProjectKey project;
  final String path;
  final bool staged;

  @override
  bool operator ==(Object other) =>
      other is DiffKey &&
      other.project == project &&
      other.path == path &&
      other.staged == staged;

  @override
  int get hashCode => Object.hash(project, path, staged);
}

@immutable
class DiffState {
  const DiffState({this.diff, this.error, this.loading = false});

  final GitDiff? diff;
  final String? error;
  final bool loading;
}

/// Answers at least this long (JSON text) are decoded off the UI isolate.
const _offloadOver = 64 * 1024;

GitDiff? _decodeDiff(String text) {
  try {
    return GitDiff.from(jsonDecode(text));
  } on FormatException {
    return null;
  }
}

/// A file's diff (`git.diff`), asked again when the repository's status
/// changes.
class DiffController extends Notifier<DiffState> {
  DiffController(this.key);

  final DiffKey key;
  int _gen = 0;

  @override
  DiffState build() {
    ref.listen(gitProvider(key.project).select((s) => s.status), (prev, next) {
      if (prev != null && next != null && !identical(prev, next)) {
        unawaited(load());
      }
    });
    scheduleMicrotask(() {
      if (ref.mounted) unawaited(load());
    });
    return const DiffState(loading: true);
  }

  Future<void> load() async {
    final gen = ++_gen;
    final link = ref.read(connectionsProvider).of(key.project.machineId)?.link;
    if (link == null) {
      state = DiffState(
        diff: state.diff,
        error: errorText(const LinkError(LinkErrorKind.offline, '')),
      );
      return;
    }
    if (state.diff == null) state = const DiffState(loading: true);
    try {
      final text = await link.request(
        'git.diff',
        argsJson: jsonEncode({
          'root': key.project.project,
          'path': key.path,
          'staged': key.staged,
        }),
        timeout: GitController.readOp,
      );
      final d = text.length < _offloadOver
          ? _decodeDiff(text)
          : await Isolate.run(() => _decodeDiff(text));
      if (!ref.mounted || gen != _gen) return;
      state = DiffState(diff: d ?? const GitDiff([]));
    } catch (e) {
      if (!ref.mounted || gen != _gen) return;
      state = DiffState(diff: state.diff, error: errorText(e));
    }
  }
}

final diffProvider = NotifierProvider.autoDispose
    .family<DiffController, DiffState, DiffKey>(DiffController.new);
