import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show KeepAliveLink;

import '../chat/chat_data.dart' show ProjectKey, errorText;
import '../link/connections.dart';
import '../link/link_api.dart';
import '../theme/tokens.g.dart';
import 'buffer_text.dart';
import 'edit_ops.dart';

/// `<root>/<rest>` without a doubled slash.
String joinRoot(String root, String rest) =>
    root.endsWith('/') ? '$root$rest' : '$root/$rest';

Object? _decode(String s) {
  try {
    return jsonDecode(s);
  } on FormatException {
    return null;
  }
}

LinkHandle? _linkOf(Ref ref, String machineId) =>
    ref.read(connectionsProvider).of(machineId)?.link;

bool _online(MachineConnection? m) =>
    m != null && (m.state == ConnState.lan || m.state == ConnState.relay);

// ---------------------------------------------------------------------------
// The file tree.

/// An entry of `fs.list` (docs/link-protocol.md, `Entry`).
@immutable
class FsEntry {
  const FsEntry(this.name, this.kind, {this.size = 0, this.modified = 0});

  final String name;

  /// `file`, `dir` or `symlink`. A symlink to a folder inside a project
  /// comes as `dir` and opens like one; `symlink` is anything else (shown
  /// as a link, opened as a file).
  final String kind;
  final int size;
  final int modified;

  bool get isDir => kind == 'dir';

  static FsEntry? from(Object? j) {
    if (j is! Map) return null;
    final name = j['name'];
    final kind = j['kind'];
    if (name is! String || kind is! String) return null;
    final size = j['size'];
    final modified = j['modified'];
    return FsEntry(
      name,
      kind,
      size: size is int ? size : 0,
      modified: modified is int ? modified : 0,
    );
  }
}

/// One folder of the tree as last listed.
@immutable
class FolderState {
  const FolderState({this.entries, this.loading = false, this.error});

  /// Null until the first listing arrives.
  final List<FsEntry>? entries;
  final bool loading;
  final String? error;
}

@immutable
class TreeState {
  const TreeState({this.folders = const {}, this.open = const {}});

  /// By path relative to the root (`''` is the root).
  final Map<String, FolderState> folders;

  /// Opened folders.
  final Set<String> open;

  FolderState folder(String path) => folders[path] ?? const FolderState();

  TreeState copyWith({Map<String, FolderState>? folders, Set<String>? open}) =>
      TreeState(folders: folders ?? this.folders, open: open ?? this.open);
}

/// A row of the flattened tree.
@immutable
class TreeRow {
  const TreeRow(this.path, this.depth, {this.entry, this.note});

  /// Relative to the root.
  final String path;
  final int depth;

  /// Null for a note row ("Loading…", an error) under a folder.
  final FsEntry? entry;
  final String? note;
}

/// A project's file tree: folders listed with `fs.list` when first
/// opened (and again each time they're opened, to pick up changes).
/// Kept for the session, so switching views or layouts keeps what's open.
class FileTree extends Notifier<TreeState> {
  FileTree(this.key);

  final ProjectKey key;

  @override
  TreeState build() {
    // A new link (reconnected): list the open folders again.
    ref.listen(connectionsProvider.select((c) => c.of(key.machineId)?.link), (
      prev,
      next,
    ) {
      if (next != null && !identical(prev, next)) refresh();
    });
    return const TreeState();
  }

  /// List the root if it hasn't been (the tree is being shown).
  void ensureRoot() {
    final r = state.folder('');
    if (r.entries == null && !r.loading) unawaited(load(''));
  }

  /// List the root and every open folder again.
  void refresh() {
    unawaited(load(''));
    for (final p in state.open) {
      unawaited(load(p));
    }
  }

  /// Listings asked per folder: only the latest one's answer is kept.
  final _asked = <String, int>{};

  /// Scroll offset of the tree, kept across layout rebuilds.
  double scrollOffset = 0;

  Future<void> load(String path) async {
    final n = _asked[path] = (_asked[path] ?? 0) + 1;
    bool latest() => ref.mounted && _asked[path] == n;
    final link = _linkOf(ref, key.machineId);
    final old = state.folder(path);
    if (link == null) {
      _set(
        path,
        FolderState(
          entries: old.entries,
          error: "Can't reach the computer right now.",
        ),
      );
      return;
    }
    _set(path, FolderState(entries: old.entries, loading: true));
    try {
      final r = await link.call('fs.list', {'root': key.project, 'path': path});
      final list = r is Map ? r['entries'] : null;
      final entries = <FsEntry>[
        if (list is List)
          for (final e in list) ?FsEntry.from(e),
      ];
      if (latest()) _set(path, FolderState(entries: entries));
    } catch (e) {
      if (latest()) {
        _set(
          path,
          FolderState(entries: state.folder(path).entries, error: errorText(e)),
        );
      }
    }
  }

  void _set(String path, FolderState f) =>
      state = state.copyWith(folders: {...state.folders, path: f});

  /// Open or close folder [path].
  void toggle(String path) {
    if (state.open.contains(path)) {
      state = state.copyWith(open: {...state.open}..remove(path));
      return;
    }
    state = state.copyWith(open: {...state.open, path});
    unawaited(load(path));
  }

  /// The rows to show, folders opened in place.
  List<TreeRow> rows() {
    final out = <TreeRow>[];
    void walk(String dir, int depth) {
      final f = state.folder(dir);
      final entries = f.entries;
      if (entries == null) {
        out.add(
          TreeRow(dir, depth, note: f.error ?? (f.loading ? 'Loading…' : '')),
        );
        return;
      }
      if (f.error != null) out.add(TreeRow(dir, depth, note: f.error));
      if (entries.isEmpty && f.error == null && depth > 0) {
        out.add(TreeRow(dir, depth, note: 'Empty.'));
      }
      for (final e in entries) {
        final p = dir.isEmpty ? e.name : '$dir/${e.name}';
        out.add(TreeRow(p, depth, entry: e));
        if (e.isDir && state.open.contains(p)) walk(p, depth + 1);
      }
    }

    walk('', 0);
    return out;
  }
}

final fileTreeProvider =
    NotifierProvider.family<FileTree, TreeState, ProjectKey>(FileTree.new);

// ---------------------------------------------------------------------------
// Buffers.

/// A file on a computer: [path] is relative to project [root].
@immutable
class FileKey {
  const FileKey(this.machineId, this.root, this.path);

  final String machineId;
  final String root;
  final String path;

  String get topic => 'buffer/${joinRoot(root, path)}';

  @override
  bool operator ==(Object other) =>
      other is FileKey &&
      other.machineId == machineId &&
      other.root == root &&
      other.path == path;

  @override
  int get hashCode => Object.hash(machineId, root, path);
}

/// One highlight span: UTF-16 columns are worked out when painting (the
/// desktop's are char columns).
@immutable
class HighlightSpan {
  const HighlightSpan(this.start, this.end, this.highlight);

  /// Char columns, end exclusive.
  final int start;
  final int end;
  final SaiHighlight highlight;
}

/// A selection in the editor: line and UTF-16 column at both ends
/// ([start] before [end]).
@immutable
class EditorSelection {
  const EditorSelection(this.start, this.end);

  final (int, int) start;
  final (int, int) end;

  /// Ordered so start comes first.
  factory EditorSelection.between((int, int) a, (int, int) b) {
    final before = a.$1 < b.$1 || (a.$1 == b.$1 && a.$2 <= b.$2);
    return before ? EditorSelection(a, b) : EditorSelection(b, a);
  }

  @override
  bool operator ==(Object other) =>
      other is EditorSelection && other.start == start && other.end == end;

  @override
  int get hashCode => Object.hash(start, end);
}

/// What the editor shows. [text] and the spans are the controller's own
/// (they change in place: copying 50k lines per edit would cost more than
/// the edit); [rev] changes with every change, so watchers rebuild.
@immutable
class BufferState {
  const BufferState({
    this.loaded = false,
    this.version = 0,
    this.language = '',
    this.lines = 0,
    this.tooLarge = false,
    this.text,
    this.error,
    this.lost = false,
    this.offline = false,
    this.selection,
    this.rev = 0,
    this.spans,
    this.editing = false,
    this.unsaved = false,
    this.saving = false,
    this.note,
    this.canUndo = false,
    this.canRedo = false,
  });

  final bool loaded;
  final int version;
  final String language;

  /// Line count (also for a too large file, which has no [text]).
  final int lines;
  final bool tooLarge;
  final BufferText? text;

  /// Why nothing more comes (outside the project, gone).
  final String? error;

  /// The subscription ended; a new one is on its way.
  final bool lost;

  /// The computer can't be reached right now.
  final bool offline;
  final EditorSelection? selection;
  final int rev;

  /// Spans per line, the controller's own list.
  final List<List<HighlightSpan>?>? spans;

  /// The pencil is on: taps place a caret and bring the keyboard up.
  final bool editing;

  /// The phone edited the file since it last saved it.
  final bool unsaved;
  final bool saving;

  /// A passing word about editing (a refused edit, a failed save).
  final String? note;
  final bool canUndo;
  final bool canRedo;

  bool get reconnecting => loaded && (lost || offline);

  /// The spans of line [i] (empty while unknown).
  List<HighlightSpan> spansAt(int i) {
    final s = spans;
    if (s == null || i < 0 || i >= s.length) return const [];
    return s[i] ?? const [];
  }

  BufferState copyWith({
    bool? loaded,
    int? version,
    String? language,
    int? lines,
    bool? tooLarge,
    BufferText? Function()? text,
    String? Function()? error,
    bool? lost,
    bool? offline,
    EditorSelection? Function()? selection,
    List<List<HighlightSpan>?>? Function()? spans,
    bool? editing,
    bool? unsaved,
    bool? saving,
    String? Function()? note,
    bool? canUndo,
    bool? canRedo,
  }) => BufferState(
    loaded: loaded ?? this.loaded,
    version: version ?? this.version,
    language: language ?? this.language,
    lines: lines ?? this.lines,
    tooLarge: tooLarge ?? this.tooLarge,
    text: text != null ? text() : this.text,
    error: error != null ? error() : this.error,
    lost: lost ?? this.lost,
    offline: offline ?? this.offline,
    selection: selection != null ? selection() : this.selection,
    rev: rev + 1,
    spans: spans != null ? spans() : this.spans,
    editing: editing ?? this.editing,
    unsaved: unsaved ?? this.unsaved,
    saving: saving ?? this.saving,
    note: note != null ? note() : this.note,
    canUndo: canUndo ?? this.canUndo,
    canRedo: canRedo ?? this.canRedo,
  );
}

/// How a save went.
enum SaveOutcome {
  saved,

  /// The file changed on the computer's disk since it was read: nothing
  /// was written (`buffer.save` `{saved: false, conflict: "disk"}`).
  diskConflict,
  failed,
}

/// Edits of the phone's not yet in the computer's text: sent as one
/// `buffer.edit` once [due].
class _Batch {
  _Batch(this.edits);

  List<BufferEdit> edits;

  /// Its `edit_id` once sent; its event carries it back.
  String? id;

  /// Typing paused: send it as soon as the batch before it is in.
  bool due = false;

  bool get sent => id != null;
}

/// One step of the phone's undo (or redo): edits that take the text back
/// (in order, against the text as it is now).
class _Step {
  _Step(this.edits, {this.caret = -1, this.typing = false});

  List<BufferEdit> edits;

  /// Where typing went on (UTF-8): a typed char right there joins the
  /// step, while [typing].
  int caret;
  bool typing;
  int bytes = 0;
}

/// One open file: its `buffer/<path>` subscription, the text with live
/// edits applied, and highlight spans fetched per visible chunk.
class BufferController extends Notifier<BufferState> {
  BufferController(this.key);

  final FileKey key;

  /// Lines per `buffer.spans` request (the protocol's limit).
  static const chunk = 400;

  /// How long spans wait after an edit, so typing on the computer doesn't
  /// ask for every keystroke's spans.
  static const spanSettle = Duration(milliseconds: 100);

  static const resubscribeAfter = Duration(seconds: 2);

  /// At most one span request round per this while scrolling.
  static const scrollThrottle = Duration(milliseconds: 60);

  LinkHandle? _link;
  StreamSubscription<LinkEvent>? _sub;
  Timer? _retry;
  bool _stopped = false;
  Timer? _throttle;
  bool _late = false;

  BufferText? _text;

  /// Spans per line. Kept (shifted with the edits) across versions until
  /// the new version's spans arrive, so colour doesn't flash off.
  List<List<HighlightSpan>?> _spans = [];

  /// Chunks whose spans are for the current version.
  final _fresh = <int>{};

  /// Chunks asked for the current version.
  final _asking = <int>{};

  /// Stale answers per chunk, to stop asking a desktop that lags.
  final _staleTries = <int, int>{};
  (int, int)? _visible;
  Timer? _spanTimer;

  /// Set for [spanSettle] after an edit.
  Timer? _settle;

  /// Scroll offsets, kept for when the layout rebuilds the editor.
  double scrollY = 0;
  double scrollX = 0;

  /// How long typing rests before its edits go out.
  static const sendAfter = Duration(milliseconds: 150);

  /// How long a save waits for the edits before it to be in.
  static const drainTimeout = Duration(seconds: 15);

  /// The protocol's limits per `buffer.edit`, with room to spare.
  static const _maxEdits = 900;
  static const _maxBatchBytes = 1 << 20;

  /// Undo steps kept.
  static const _maxSteps = 200;

  /// The computer's text (of [BufferState.version]) while the phone has
  /// edits it hasn't confirmed; null when it's the same as [_text].
  BufferText? _server;
  final _pending = <_Batch>[];
  Timer? _send;

  /// The fate of a sent batch is unknown (the link dropped): nothing more
  /// goes out until a fresh snapshot shows what the computer has.
  bool _awaitSnapshot = false;
  KeepAliveLink? _keep;
  final _undo = <_Step>[];
  final _redo = <_Step>[];

  /// The phone's text when the computer refused its edits: offered back
  /// as an undo step once the computer's text is in.
  String? _lostText;
  String? _lostNote;

  /// Bumped when the phone's edits are dropped: answers to requests made
  /// before are ignored.
  int _gen = 0;
  final _drained = <Completer<bool>>[];
  late final String _idPrefix =
      'm${math.Random().nextInt(1 << 32).toRadixString(36)}-';
  int _ids = 0;

  @override
  BufferState build() {
    ref.onDispose(() {
      _retry?.cancel();
      _spanTimer?.cancel();
      _settle?.cancel();
      _throttle?.cancel();
      _send?.cancel();
      for (final c in _drained) {
        if (!c.isCompleted) c.complete(false);
      }
      unawaited(_sub?.cancel());
      _sub = null;
    });
    ref.listen(
      connectionsProvider.select((c) => c.of(key.machineId)),
      (_, m) => _sync(m),
    );
    final m = ref.read(connectionsProvider).of(key.machineId);
    scheduleMicrotask(() {
      if (ref.mounted) _sync(m);
    });
    return const BufferState();
  }

  void _sync(MachineConnection? m) {
    final offline = !_online(m);
    if (offline != state.offline) state = state.copyWith(offline: offline);
    final l = m?.link;
    if (identical(l, _link)) return;
    _retry?.cancel();
    unawaited(_sub?.cancel());
    _sub = null;
    _link = l;
    if (l != null && !_stopped) _listen(l);
  }

  void _listen(LinkHandle link) {
    var delivered = false;
    final Stream<LinkEvent> stream;
    try {
      stream = link.subscribe(key.topic);
    } on LinkError catch (e) {
      debugPrint('sai files: subscribe ${key.topic}: $e');
      return;
    }
    late final StreamSubscription<LinkEvent> sub;
    sub = stream.listen((e) {
      if (!ref.mounted || !identical(_sub, sub)) return;
      switch (e) {
        case LinkEvent_Lost():
          _lost(link, delivered);
        case LinkEvent_Snapshot(:final field0):
          delivered = true;
          _snapshot(_decode(field0));
        case LinkEvent_Event(:final field0):
          delivered = true;
          _event(_decode(field0));
      }
    }, onError: (Object e) => debugPrint('sai files: ${key.topic}: $e'));
    _sub = sub;
  }

  void _lost(LinkHandle link, bool delivered) {
    _sub = null;
    // An edit's event may be lost with it: the next snapshot tells.
    if (_pending.any((b) => b.sent)) _awaitSnapshot = true;
    if (!delivered && link.isConnected && !link.isRefused) {
      state = state.copyWith(
        error: () => "Can't open this file on the computer.",
      );
      return;
    }
    state = state.copyWith(lost: true);
    if (!link.isConnected || link.isRefused) return;
    _retry?.cancel();
    _retry = Timer(resubscribeAfter, () {
      if (ref.mounted && identical(_link, link) && _sub == null) _listen(link);
    });
  }

  /// Start over with a fresh snapshot (an edit didn't fit).
  void _resubscribe() {
    final l = _link;
    unawaited(_sub?.cancel());
    _sub = null;
    if (l != null) _listen(l);
  }

  void _snapshot(Object? j) {
    if (j is! Map) return;
    final version = j['version'];
    final tooLarge = j['too_large'] == true;
    final text = j['text'];
    final lines = j['lines'];
    final language = j['language'];
    final fresh = !tooLarge && text is String ? text : null;
    final v = version is int ? version : 0;
    if (fresh != null && _keepsLocal(fresh, v)) {
      _awaitSnapshot = false;
      state = state.copyWith(
        loaded: true,
        version: v,
        language: language is String ? language : '',
        error: () => null,
        lost: false,
      );
      _flush();
      return;
    }
    // The phone's edits can't stand on this text: kept as an undo step.
    final mine = _lostText ?? (_pending.isEmpty ? null : _text?.text);
    final why = _lostNote ?? (mine != null ? _clashNote : null);
    final old = _text;
    final sameText = old != null && fresh != null && old.text == fresh;
    _dropPending();
    _lostText = null;
    _lostNote = null;
    _awaitSnapshot = false;
    _text = fresh != null ? BufferText(fresh) : null;
    final count = _text?.lineCount ?? (lines is int ? lines : 0);
    _spans = List<List<HighlightSpan>?>.filled(
      _text?.lineCount ?? 0,
      null,
      growable: true,
    );
    if (!sameText) {
      _undo.clear();
      _redo.clear();
    }
    String? note = state.note;
    if (mine != null && fresh != null && mine != fresh) {
      final back = diffEdit(fresh, mine)!;
      _undo.add(_Step([back]));
      note = why;
    }
    _newVersion(settle: false);
    final t = _text;
    state = state.copyWith(
      loaded: true,
      version: v,
      language: language is String ? language : '',
      lines: count,
      tooLarge: tooLarge || t == null,
      text: () => t,
      error: () => null,
      lost: false,
      selection: () =>
          state.editing && t != null ? _clamp(state.selection, t) : null,
      spans: () => _spans,
      note: () => note,
      canUndo: _undo.isNotEmpty,
      canRedo: _redo.isNotEmpty,
      editing: state.editing && t != null,
    );
  }

  static const _clashNote =
      'Your edit clashed with a change on the computer. Undo brings it back.';

  /// A fresh snapshot [fresh] of version [v] while the phone has edits
  /// out: true when they still stand on it (none, or just the first, got
  /// in), and they're kept to send again.
  bool _keepsLocal(String fresh, int v) {
    final server = _server;
    if (_lostText != null || server == null || _pending.isEmpty) return false;
    final known = server.text;
    if (fresh != known) {
      final first = _pending.first;
      if (!first.sent) return false;
      final after = server.copy();
      if (!after.apply(first.edits) || after.text != fresh) return false;
      _pending.removeAt(0);
    }
    _server = BufferText(fresh);
    for (final b in _pending) {
      b
        ..id = null
        ..due = true;
    }
    if (_pending.isEmpty) _settled();
    return true;
  }

  void _event(Object? j) {
    if (j is! Map) return;
    if (j['error'] is String) {
      // The desktop stopped following the file: so do we.
      _stopped = true;
      _retry?.cancel();
      unawaited(_sub?.cancel());
      _sub = null;
      _dropPending();
      state = state.copyWith(
        error: () => j['error'] == 'outside project'
            ? 'This file is outside the project now.'
            : j['error'] as String,
        editing: false,
      );
      return;
    }
    final version = j['version'];
    final edits = BufferEdit.listFrom(j['edits']);
    final t = _text;
    if (version is! int || edits == null || t == null) return;
    if (_awaitSnapshot) return;
    final server = _server;
    var rebuilt = false;
    if (server != null && _pending.isNotEmpty) {
      final first = _pending.first;
      final id = j['edit_id'];
      if (first.sent && id is String && id == first.id) {
        // The phone's own edit, in.
        _pending.removeAt(0);
        if (!server.apply(edits)) return _refused('bad range');
        if (!sameEdits(edits, first.edits)) {
          // The computer placed it otherwise (next to its own typing):
          // its text plus the edits still out.
          final mine = server.copy();
          for (final b in _pending) {
            if (!mine.apply(b.edits)) return _refused('conflict');
          }
          _text = mine;
          _spans = List<List<HighlightSpan>?>.filled(
            mine.lineCount,
            null,
            growable: true,
          );
          _undo.clear();
          _redo.clear();
          rebuilt = true;
        }
      } else {
        // The computer's edit, made before the phone's got there: the
        // phone's move past it, as the computer will move them.
        final flat = [for (final b in _pending) ...b.edits];
        final tr = transformEdits(edits, flat);
        if (tr == null) return _refused('conflict');
        if (!server.apply(edits)) return _refused('bad range');
        var i = 0;
        for (final b in _pending) {
          b.edits = tr.local.sublist(i, i + b.edits.length);
          i += b.edits.length;
        }
        if (!_applyRemote(t, tr.remote)) return _refused('bad range');
      }
    } else if (!_applyRemote(t, edits)) {
      debugPrint('sai files: an edit of ${key.topic} did not fit; resyncing');
      _resubscribe();
      return;
    }
    if (_pending.isEmpty) _settled();
    final now = _text!;
    _newVersion(settle: true);
    state = state.copyWith(
      version: version,
      lines: now.lineCount,
      text: rebuilt ? () => now : null,
      spans: rebuilt ? () => _spans : null,
      selection: () => _clamp(state.selection, now),
      canUndo: _undo.isNotEmpty,
      canRedo: _redo.isNotEmpty,
    );
    _askVisible();
    _flush();
  }

  /// Apply the computer's [edits] to the phone's text [t]: spans, the
  /// selection and the undo history move with them. False when they
  /// don't fit.
  bool _applyRemote(BufferText t, List<BufferEdit> edits) {
    final sel = state.selection;
    final a = sel == null ? null : t.offsetAt(sel.start);
    final b = sel == null ? null : t.offsetAt(sel.end);
    final ok = t.apply(
      edits,
      onChange: (c) => _spans.replaceRange(
        c.first,
        c.first + c.removed,
        List<List<HighlightSpan>?>.filled(c.added, null),
      ),
    );
    if (!ok) return false;
    _rebaseSteps(_undo, edits);
    _rebaseSteps(_redo, edits);
    if (a != null && b != null) {
      state = state.copyWith(
        selection: () => EditorSelection(
          t.positionAt(shiftOffset(a, edits)),
          t.positionAt(shiftOffset(b, edits)),
        ),
      );
    }
    return true;
  }

  /// Move undo steps past the computer's [edits] (made on the text as it
  /// is now): each step against the text the steps above it leave. A step
  /// the edits overlap can't be undone any more, nor the ones under it.
  static void _rebaseSteps(List<_Step> steps, List<BufferEdit> edits) {
    var cur = edits;
    for (var i = steps.length - 1; i >= 0; i--) {
      final s = steps[i];
      if (i == steps.length - 1 && s.caret >= 0) {
        s.caret = shiftOffset(s.caret, cur);
      }
      final tr = transformEdits(cur, s.edits);
      if (tr == null) {
        steps.removeRange(0, i + 1);
        return;
      }
      s.edits = tr.local;
      cur = tr.remote;
    }
  }

  /// The phone's edits are all in.
  void _settled() {
    _server = null;
    _keep?.close();
    _keep = null;
    for (final c in _drained) {
      if (!c.isCompleted) c.complete(true);
    }
    _drained.clear();
  }

  /// Forget the edits not yet in (the computer's text replaces them).
  void _dropPending() {
    _gen++;
    _send?.cancel();
    _send = null;
    _pending.clear();
    _server = null;
    _keep?.close();
    _keep = null;
    for (final c in _drained) {
      if (!c.isCompleted) c.complete(false);
    }
    _drained.clear();
  }

  /// The computer refused the phone's edits ([why]: `conflict`, a bad
  /// range, read-only…): take its text afresh, and keep the phone's as
  /// an undo step.
  void _refused(String why) {
    final t = _text;
    _lostText ??= t?.text;
    _lostNote = why == 'conflict'
        ? _clashNote
        : "The computer didn't take your edit ($why). Undo brings it back.";
    _dropPending();
    _undo.clear();
    _redo.clear();
    _awaitSnapshot = true;
    state = state.copyWith(canUndo: false, canRedo: false);
    _resubscribe();
  }

  EditorSelection? _clamp(EditorSelection? s, BufferText t) {
    if (s == null) return null;
    (int, int) fit((int, int) p) {
      final l = p.$1.clamp(0, t.lineCount - 1);
      return (l, p.$2.clamp(0, t.line(l).length));
    }

    return EditorSelection(fit(s.start), fit(s.end));
  }

  void _newVersion({required bool settle}) {
    _fresh.clear();
    _asking.clear();
    _staleTries.clear();
    _settle?.cancel();
    _settle = null;
    if (settle) {
      _settle = Timer(spanSettle, () {
        _settle = null;
        if (ref.mounted) _askVisible();
      });
    }
  }

  /// The editor shows lines [first] to [last] (inclusive): fetch the
  /// spans of the chunks they're in that aren't known for this version.
  ///
  /// Throttled: while scrolling fast (dragging the scrollbar through the
  /// file) it asks at most once per [scrollThrottle], for the lines in
  /// view then, not for every chunk passed on the way.
  void showing(int first, int last) {
    _visible = (first, last);
    if (_throttle != null) {
      _late = true;
      return;
    }
    _askVisible();
    _throttle = Timer(scrollThrottle, () {
      _throttle = null;
      if (_late && ref.mounted) {
        _late = false;
        _askVisible();
      }
    });
  }

  void _askVisible() {
    final v = _visible;
    final t = _text;
    final link = _link;
    if (v == null || t == null || link == null || state.tooLarge) return;
    // Right after an edit: the settle timer asks. While the phone has
    // edits out, the computer's spans are for another text: its event
    // brings a new version, which asks.
    if (_settle != null || _server != null) return;
    final last = v.$2.clamp(0, t.lineCount - 1);
    for (var c = v.$1 ~/ chunk; c <= last ~/ chunk; c++) {
      if (_fresh.contains(c) || _asking.contains(c)) continue;
      unawaited(_ask(link, c));
    }
  }

  Future<void> _ask(LinkHandle link, int c) async {
    final version = state.version;
    final from = c * chunk;
    final to = from + chunk < state.lines ? from + chunk : state.lines;
    if (to <= from) return;
    _asking.add(c);
    Object? r;
    try {
      r = await link.call('buffer.spans', {
        'root': key.root,
        'path': key.path,
        'from': from,
        'to': to,
      });
    } catch (e) {
      debugPrint('sai files: spans ${key.path} $from..$to: $e');
      if (!ref.mounted || state.version != version) return;
      if (e is LinkError && e.kind == LinkErrorKind.failed) {
        // The computer answered with an error (too large, …): plain
        // text stays; don't ask again for this version.
        _fresh.add(c);
      } else {
        // The request never got its answer (timeout, link dropped):
        // ask again in a moment.
        _spanTimer?.cancel();
        _spanTimer = Timer(resubscribeAfter, () {
          if (ref.mounted) _askVisible();
        });
      }
      return;
    } finally {
      if (ref.mounted && state.version == version) _asking.remove(c);
    }
    if (!ref.mounted ||
        state.version != version ||
        r is! Map ||
        _server != null) {
      return;
    }
    final got = r['version'];
    final lines = r['lines'];
    if (got != version || lines is! List) {
      // The desktop answered for another text. An older one: ask again
      // (a few times); a newer one: its edit is on the way, and asks then.
      final tries = _staleTries[c] = (_staleTries[c] ?? 0) + 1;
      if (got is int && got < version && tries <= 3) {
        _spanTimer?.cancel();
        _spanTimer = Timer(spanSettle, () {
          if (ref.mounted) _askVisible();
        });
      }
      return;
    }
    for (var i = 0; i < lines.length && from + i < _spans.length; i++) {
      _spans[from + i] = _parseSpans(lines[i]);
    }
    _fresh.add(c);
    state = state.copyWith();
  }

  static List<HighlightSpan> _parseSpans(Object? line) {
    if (line is! List || line.isEmpty) return const [];
    final out = <HighlightSpan>[];
    for (final s in line) {
      if (s is! List || s.length < 3) continue;
      final a = s[0];
      final b = s[1];
      final n = s[2];
      if (a is! int || b is! int || n is! String || b <= a) continue;
      final h = SaiHighlight.fromWire(n);
      // Unknown names stay plain text.
      if (h != null) out.add(HighlightSpan(a, b, h));
    }
    return out;
  }

  void select(EditorSelection? s) {
    if (_undo.isNotEmpty) _undo.last.typing = false;
    if (s != state.selection) state = state.copyWith(selection: () => s);
  }

  // -------------------------------------------------------------------
  // Editing (`buffer.edit`, `buffer.save`).

  /// Turn the pencil on or off.
  void setEditing(bool on) {
    if (on == state.editing) return;
    if (on && (_text == null || state.tooLarge)) return;
    state = state.copyWith(editing: on, note: () => null);
  }

  void clearNote() {
    if (state.note != null) state = state.copyWith(note: () => null);
  }

  /// Replace [range] of the text with [text] and put the caret after it,
  /// [back] UTF-16 units before its end (a pair's closing half). [typing]:
  /// a typed char, which joins the undo step of the chars typed before it.
  void edit(
    EditorSelection range,
    String text, {
    int back = 0,
    bool typing = false,
  }) {
    final t = _text;
    if (t == null || state.tooLarge || !state.editing) return;
    final a = t.offsetAt(range.start);
    final b = t.offsetAt(range.end);
    if (a == b && text.isEmpty) return;
    final e = BufferEdit(a, b, text);
    _local([e], typing: typing && !text.contains('\n'));
    final end = a + utf8Length(text);
    final at = end - utf8Length(text.substring(text.length - back));
    final p = t.positionAt(at);
    state = state.copyWith(selection: () => EditorSelection(p, p));
  }

  /// Apply the phone's own [edits] to its text, keep them to send, and
  /// record how to take them back: on the undo stack, or (for an undo)
  /// on [into].
  void _local(
    List<BufferEdit> edits, {
    bool typing = false,
    List<_Step>? into,
  }) {
    final t = _text!;
    _server ??= t.copy();
    final back = <BufferEdit>[];
    for (final e in edits) {
      final gone = t.slice(e.start, e.end);
      if (gone == null) return;
      back.insert(0, BufferEdit(e.start, e.start + utf8Length(e.text), gone));
      t.apply(
        [e],
        onChange: (c) => _spans.replaceRange(
          c.first,
          c.first + c.removed,
          List<List<HighlightSpan>?>.filled(c.added, null),
        ),
      );
    }
    _queue(edits);
    if (into != null) {
      into.add(_Step(back));
    } else {
      _redo.clear();
      _record(back, edits, typing);
    }
    if (_undo.length > _maxSteps) _undo.removeAt(0);
    if (_redo.length > _maxSteps) _redo.removeAt(0);
    state = state.copyWith(
      lines: t.lineCount,
      unsaved: true,
      note: () => null,
      canUndo: _undo.isNotEmpty,
      canRedo: _redo.isNotEmpty,
    );
  }

  void _record(List<BufferEdit> back, List<BufferEdit> done, bool typing) {
    final last = done.last;
    final caret = last.start + utf8Length(last.text);
    final top = _undo.isEmpty ? null : _undo.last;
    final size = done.fold(0, (n, e) => n + utf8Length(e.text));
    final joins =
        typing &&
        top != null &&
        top.typing &&
        done.length == 1 &&
        (last.start == top.caret || last.end == top.caret) &&
        top.bytes + size <= 40;
    if (joins) {
      top.edits = [...back, ...top.edits];
      top.caret = caret;
      top.bytes += size;
      return;
    }
    _undo.add(_Step(back, caret: caret, typing: typing)..bytes = size);
  }

  void undo() => _step(_undo, _redo);

  void redo() => _step(_redo, _undo);

  void _step(List<_Step> from, List<_Step> to) {
    final t = _text;
    if (from.isEmpty || t == null || state.tooLarge) return;
    final s = from.removeLast();
    _local(s.edits, into: to);
    final last = s.edits.last;
    final p = t.positionAt(last.start + utf8Length(last.text));
    state = state.copyWith(
      selection: () => EditorSelection(p, p),
      canUndo: _undo.isNotEmpty,
      canRedo: _redo.isNotEmpty,
    );
  }

  /// Keep [edits] to send: onto the batch being typed, or a new one; it
  /// goes out once typing rests for [sendAfter].
  void _queue(List<BufferEdit> edits) {
    _keep ??= ref.keepAlive();
    var b = _pending.isEmpty || _pending.last.sent ? null : _pending.last;
    for (final e in edits) {
      if (b == null ||
          b.edits.length >= _maxEdits ||
          b.edits.fold(0, (n, e) => n + e.text.length) > _maxBatchBytes) {
        b = _Batch([]);
        _pending.add(b);
      }
      final merged = b.edits.isEmpty ? null : mergeEdits(b.edits.last, e);
      if (merged != null) {
        b.edits.removeLast();
        if (merged.start != merged.end || merged.text.isNotEmpty) {
          b.edits.add(merged);
        }
      } else {
        b.edits.add(e);
      }
    }
    _pending.removeWhere((b) => !b.sent && b.edits.isEmpty);
    if (_pending.isEmpty) {
      // Typed and taken back before it went out.
      _settled();
      return;
    }
    _send?.cancel();
    _send = Timer(sendAfter, () {
      _send = null;
      if (!ref.mounted) return;
      for (final b in _pending) {
        b.due = true;
      }
      _flush();
    });
  }

  /// Send the first batch, when it's due and nothing is out.
  void _flush() {
    final link = _link;
    if (_awaitSnapshot || link == null || _pending.isEmpty) return;
    final b = _pending.first;
    if (b.sent || !b.due) return;
    if (b.edits.isEmpty) {
      _pending.removeAt(0);
      if (_pending.isEmpty) _settled();
      return _flush();
    }
    final id = b.id = '$_idPrefix${++_ids}';
    final gen = _gen;
    unawaited(_post(link, b, id, gen));
  }

  Future<void> _post(LinkHandle link, _Batch b, String id, int gen) async {
    try {
      await link.call('buffer.edit', {
        'root': key.root,
        'path': key.path,
        'base_version': state.version,
        'edits': [
          for (final e in b.edits)
            {
              'range': [e.start, e.end],
              'text': e.text,
            },
        ],
        'edit_id': id,
      });
      // Its event (before or after this answer) confirms it.
    } catch (e) {
      if (!ref.mounted || gen != _gen || !_pending.contains(b)) return;
      if (e is LinkError && e.kind == LinkErrorKind.failed) {
        _refused(e.message);
      } else {
        // Never answered: did it get in? A fresh snapshot tells.
        debugPrint('sai files: edit ${key.path}: $e');
        _awaitSnapshot = true;
        if (identical(link, _link) && link.isConnected) _resubscribe();
      }
    }
  }

  /// Wait until every edit is in the computer's text (true), or dropped.
  Future<bool> _drain() {
    if (_pending.isEmpty) return Future.value(true);
    for (final b in _pending) {
      b.due = true;
    }
    _send?.cancel();
    _send = null;
    _flush();
    final c = Completer<bool>();
    _drained.add(c);
    return c.future.timeout(drainTimeout, onTimeout: () => false);
  }

  /// Save the file on the computer: the edits go out first, then
  /// `buffer.save` of the version they made. [force] overwrites a file
  /// that changed on disk.
  Future<(SaveOutcome, String?)> save({bool force = false}) async {
    if (state.saving) return (SaveOutcome.failed, null);
    state = state.copyWith(saving: true, note: () => null);
    (SaveOutcome, String?) out;
    var saved = -1;
    try {
      if (!await _drain()) {
        out = (
          SaveOutcome.failed,
          "Your edits didn't reach the computer. Not saved.",
        );
      } else {
        final link = _link;
        if (link == null) {
          throw const LinkError(LinkErrorKind.offline, 'not connected');
        }
        final r = await link.call('buffer.save', {
          'root': key.root,
          'path': key.path,
          'version': state.version,
          if (force) 'force': true,
        });
        if (r is Map && r['saved'] == true) {
          final v = r['version'];
          saved = v is int ? v : state.version;
          out = (SaveOutcome.saved, null);
        } else if (r is Map && r['conflict'] == 'disk') {
          out = (SaveOutcome.diskConflict, null);
        } else {
          out = (SaveOutcome.failed, 'The computer did not save it.');
        }
      }
    } catch (e) {
      out = (SaveOutcome.failed, 'Not saved: ${errorText(e)}');
    }
    if (!ref.mounted) return out;
    state = state.copyWith(
      saving: false,
      // Typing that went in meanwhile isn't saved.
      unsaved: saved >= state.version && _pending.isEmpty ? false : null,
      note: () => out.$2,
    );
    return out;
  }

  /// Take the computer's text afresh (after a save found the disk
  /// changed): the phone's edits stay unsaved on the computer.
  void reload() {
    state = state.copyWith(
      note: () => 'Not saved. The file changed on the computer; your edits are still unsaved there.',
    );
    _resubscribe();
  }

  /// The selected text, or null.
  String? selectedText() {
    final s = state.selection;
    final t = _text;
    if (s == null || t == null) return null;
    final sel = _clamp(s, t)!;
    final (l0, c0) = sel.start;
    final (l1, c1) = sel.end;
    if (l0 == l1) return t.line(l0).substring(c0, c1);
    final b = StringBuffer(t.line(l0).substring(c0));
    for (var i = l0 + 1; i < l1; i++) {
      b
        ..write('\n')
        ..write(t.line(i));
    }
    b
      ..write('\n')
      ..write(t.line(l1).substring(0, c1));
    return b.toString();
  }

  /// One step of indent for this file: a tab where lines start with
  /// tabs, else as many spaces as its smallest indent (4 when none).
  String indentUnit() {
    final t = _text;
    if (t == null) return '    ';
    var tabs = 0;
    var spaces = 0;
    var least = 0;
    for (var i = 0; i < t.lineCount && i < 1000; i++) {
      final l = t.line(i);
      if (l.startsWith('\t')) {
        tabs++;
      } else if (l.startsWith(' ') && l.trim().isNotEmpty) {
        spaces++;
        final n = l.length - l.trimLeft().length;
        if (n >= 2 && (least == 0 || n < least)) least = n;
      }
    }
    if (tabs > spaces) return '\t';
    return ' ' * (least >= 2 && least <= 8 ? least : 4);
  }

  void selectAll() {
    final t = _text;
    if (t == null) return;
    select(
      EditorSelection(
        (0, 0),
        (t.lineCount - 1, t.line(t.lineCount - 1).length),
      ),
    );
  }
}

final bufferProvider = NotifierProvider.autoDispose
    .family<BufferController, BufferState, FileKey>(BufferController.new);

// ---------------------------------------------------------------------------
// Canvases.

@immutable
class CanvasInfo {
  const CanvasInfo(this.name, this.modified);

  final String name;
  final int modified;
}

@immutable
class CanvasListState {
  const CanvasListState({this.canvases, this.loading = false, this.error});

  /// Null until listed.
  final List<CanvasInfo>? canvases;
  final bool loading;
  final String? error;
}

/// A project's canvases (`canvas.list`), listed again whenever the list
/// is shown.
class CanvasList extends Notifier<CanvasListState> {
  CanvasList(this.key);

  final ProjectKey key;

  /// Scroll offset of the list, kept across layout rebuilds.
  double scrollOffset = 0;

  @override
  CanvasListState build() {
    ref.listen(connectionsProvider.select((c) => c.of(key.machineId)?.link), (
      prev,
      next,
    ) {
      if (next != null && !identical(prev, next)) unawaited(refresh());
    });
    return const CanvasListState();
  }

  Future<void> refresh() async {
    if (state.loading) return;
    final old = state.canvases;
    final link = _linkOf(ref, key.machineId);
    if (link == null) {
      state = CanvasListState(
        canvases: old,
        error: "Can't reach the computer right now.",
      );
      return;
    }
    state = CanvasListState(canvases: old, loading: true);
    try {
      final r = await link.call('canvas.list', {'root': key.project});
      final list = r is Map ? r['canvases'] : null;
      final out = <CanvasInfo>[];
      if (list is List) {
        for (final c in list) {
          if (c is Map && c['name'] is String) {
            final m = c['modified'];
            out.add(CanvasInfo(c['name'] as String, m is int ? m : 0));
          }
        }
      }
      if (ref.mounted) state = CanvasListState(canvases: out);
    } catch (e) {
      if (ref.mounted) {
        state = CanvasListState(canvases: old, error: errorText(e));
      }
    }
  }
}

final canvasListProvider =
    NotifierProvider.family<CanvasList, CanvasListState, ProjectKey>(
      CanvasList.new,
    );

/// A canvas on a computer.
@immutable
class CanvasKey {
  const CanvasKey(this.machineId, this.root, this.name);

  final String machineId;
  final String root;
  final String name;

  String get topic => 'canvas/${joinRoot(root, name)}';

  @override
  bool operator ==(Object other) =>
      other is CanvasKey &&
      other.machineId == machineId &&
      other.root == root &&
      other.name == name;

  @override
  int get hashCode => Object.hash(machineId, root, name);
}

@immutable
class CanvasState {
  const CanvasState({
    this.text,
    this.lost = false,
    this.offline = false,
    this.error,
    this.pending = const {},
    this.toggleError,
  });

  /// Null until the snapshot.
  final String? text;
  final bool lost;
  final bool offline;
  final String? error;

  /// Ticks on their way: line → ticked. Shown until the computer's new
  /// text arrives.
  final Map<int, bool> pending;
  final String? toggleError;

  bool get loaded => text != null;
  bool get reconnecting => loaded && (lost || offline);

  CanvasState copyWith({
    String? Function()? text,
    bool? lost,
    bool? offline,
    String? Function()? error,
    Map<int, bool>? pending,
    String? Function()? toggleError,
  }) => CanvasState(
    text: text != null ? text() : this.text,
    lost: lost ?? this.lost,
    offline: offline ?? this.offline,
    error: error != null ? error() : this.error,
    pending: pending ?? this.pending,
    toggleError: toggleError != null ? toggleError() : this.toggleError,
  );
}

/// One open canvas: its `canvas/<root>/<name>` subscription and ticks.
class CanvasController extends Notifier<CanvasState> {
  CanvasController(this.key);

  final CanvasKey key;

  static const resubscribeAfter = Duration(seconds: 2);

  LinkHandle? _link;
  StreamSubscription<LinkEvent>? _sub;
  Timer? _retry;
  bool _stopped = false;

  /// The canvas's scroll offset, kept across layout rebuilds.
  double scrollOffset = 0;

  @override
  CanvasState build() {
    ref.onDispose(() {
      _retry?.cancel();
      unawaited(_sub?.cancel());
      _sub = null;
    });
    ref.listen(
      connectionsProvider.select((c) => c.of(key.machineId)),
      (_, m) => _sync(m),
    );
    final m = ref.read(connectionsProvider).of(key.machineId);
    scheduleMicrotask(() {
      if (ref.mounted) _sync(m);
    });
    return const CanvasState();
  }

  void _sync(MachineConnection? m) {
    final offline = !_online(m);
    if (offline != state.offline) state = state.copyWith(offline: offline);
    final l = m?.link;
    if (identical(l, _link)) return;
    _retry?.cancel();
    unawaited(_sub?.cancel());
    _sub = null;
    _link = l;
    if (l != null && !_stopped) _listen(l);
  }

  void _listen(LinkHandle link) {
    var delivered = false;
    final Stream<LinkEvent> stream;
    try {
      stream = link.subscribe(key.topic);
    } on LinkError catch (e) {
      debugPrint('sai canvas: subscribe ${key.topic}: $e');
      return;
    }
    late final StreamSubscription<LinkEvent> sub;
    sub = stream.listen((e) {
      if (!ref.mounted || !identical(_sub, sub)) return;
      switch (e) {
        case LinkEvent_Lost():
          _lost(link, delivered);
        case LinkEvent_Snapshot(:final field0):
          delivered = true;
          _data(_decode(field0));
        case LinkEvent_Event(:final field0):
          delivered = true;
          _data(_decode(field0));
      }
    }, onError: (Object e) => debugPrint('sai canvas: ${key.topic}: $e'));
    _sub = sub;
  }

  void _lost(LinkHandle link, bool delivered) {
    _sub = null;
    if (!delivered && link.isConnected && !link.isRefused) {
      state = state.copyWith(
        error: () => "This canvas isn't on the computer any more.",
      );
      return;
    }
    state = state.copyWith(lost: true);
    if (!link.isConnected || link.isRefused) return;
    _retry?.cancel();
    _retry = Timer(resubscribeAfter, () {
      if (ref.mounted && identical(_link, link) && _sub == null) _listen(link);
    });
  }

  void _data(Object? j) {
    if (j is! Map) return;
    if (j['error'] is String) {
      _stopped = true;
      _retry?.cancel();
      unawaited(_sub?.cancel());
      _sub = null;
      state = state.copyWith(
        error: () => j['error'] == 'outside project'
            ? 'This canvas is outside the project now.'
            : j['error'] as String,
      );
      return;
    }
    final text = j['text'];
    if (text is! String) return;
    state = state.copyWith(
      text: () => text,
      lost: false,
      error: () => null,
      pending: const {},
    );
  }

  /// What `canvas.toggle` answers when [line] isn't the task the phone
  /// showed any more.
  static const canvasChanged = 'the canvas changed';

  /// Tick (or untick) the task on [line], whose text the phone shows as
  /// [text] (the computer refuses if that line changed meanwhile).
  Future<void> toggle(int line, bool checked, String text) async {
    final link = _link;
    state = state.copyWith(
      pending: {...state.pending, line: checked},
      toggleError: () => null,
    );
    try {
      if (link == null) {
        throw const LinkError(LinkErrorKind.offline, 'not connected');
      }
      await link.call('canvas.toggle', {
        'root': key.root,
        'name': key.name,
        'line': line,
        'checked': checked,
        'text': text.trim(),
      });
      // The tick shows until the computer's new text replaces it.
    } catch (e) {
      if (!ref.mounted) return;
      final changed = e is LinkError && e.message == canvasChanged;
      state = state.copyWith(
        pending: {...state.pending}..remove(line),
        toggleError: () => changed
            ? 'The canvas changed on the computer. This is the latest; tap again.'
            : errorText(e),
      );
      if (changed) _refresh();
    }
  }

  /// Subscribe again for a fresh snapshot of the canvas.
  void _refresh() {
    final link = _link;
    if (link == null || _stopped || !link.isConnected) return;
    _retry?.cancel();
    unawaited(_sub?.cancel());
    _sub = null;
    _listen(link);
  }
}

final canvasProvider = NotifierProvider.autoDispose
    .family<CanvasController, CanvasState, CanvasKey>(CanvasController.new);

/// A task line of a canvas (`canvas.toggle`'s rule): a list item whose
/// text starts with a box.
final _taskLine = RegExp(
  r'^([ \t]*)([-*+]|[0-9]+[.)])[ \t]+\[([ xX!])\](?=[ \t]|$)[ \t]?(.*)$',
);
final _fence = RegExp(r'^[ \t]{0,3}(```|~~~)');

/// A piece of a canvas: Markdown, or one task line.
sealed class CanvasBlock {
  const CanvasBlock();
}

class CanvasMarkdown extends CanvasBlock {
  const CanvasMarkdown(this.text);

  final String text;
}

class CanvasTaskLine extends CanvasBlock {
  const CanvasTaskLine({
    required this.line,
    required this.indent,
    required this.mark,
    required this.text,
  });

  /// 0-based line in the canvas text.
  final int line;

  /// Leading whitespace, in columns (a tab is 4).
  final int indent;

  /// ` `, `x`, `X` or `!`.
  final String mark;
  final String text;

  /// `[x]`, `[X]` and `[!]` count as ticked.
  bool get checked => mark != ' ';
}

/// [text] split into task lines (outside code fences) and the Markdown
/// between them, each run dedented.
List<CanvasBlock> parseCanvas(String text) {
  final out = <CanvasBlock>[];
  final run = <String>[];
  void flush() {
    if (run.isEmpty) return;
    if (run.any((l) => l.trim().isNotEmpty)) {
      var common = 1 << 30;
      for (final l in run) {
        if (l.trim().isEmpty) continue;
        final n = l.length - l.trimLeft().length;
        if (n < common) common = n;
      }
      out.add(
        CanvasMarkdown(
          run
              .map((l) => l.length >= common ? l.substring(common) : l.trim())
              .join('\n'),
        ),
      );
    }
    run.clear();
  }

  final lines = text.split('\n');
  var inFence = false;
  for (var i = 0; i < lines.length; i++) {
    final l = lines[i].endsWith('\r')
        ? lines[i].substring(0, lines[i].length - 1)
        : lines[i];
    if (_fence.hasMatch(l)) inFence = !inFence;
    final m = inFence ? null : _taskLine.firstMatch(l);
    if (m == null) {
      run.add(l);
      continue;
    }
    flush();
    final lead = m[1]!;
    out.add(
      CanvasTaskLine(
        line: i,
        indent: lead.replaceAll('\t', '    ').length,
        mark: m[3]!,
        text: m[4]!,
      ),
    );
  }
  flush();
  return out;
}
