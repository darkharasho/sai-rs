import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../chat/chat_data.dart' show ProjectKey, errorText;
import '../link/connections.dart';
import '../link/link_api.dart';
import '../theme/tokens.g.dart';
import 'buffer_text.dart';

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
  );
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

  @override
  BufferState build() {
    ref.onDispose(() {
      _retry?.cancel();
      _spanTimer?.cancel();
      _settle?.cancel();
      _throttle?.cancel();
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
    _text = !tooLarge && text is String ? BufferText(text) : null;
    final count = _text?.lineCount ?? (lines is int ? lines : 0);
    _spans = List<List<HighlightSpan>?>.filled(
      _text?.lineCount ?? 0,
      null,
      growable: true,
    );
    _newVersion(settle: false);
    state = state.copyWith(
      loaded: true,
      version: version is int ? version : 0,
      language: language is String ? language : '',
      lines: count,
      tooLarge: tooLarge || _text == null,
      text: () => _text,
      error: () => null,
      lost: false,
      selection: () => null,
      spans: () => _spans,
    );
  }

  void _event(Object? j) {
    if (j is! Map) return;
    if (j['error'] is String) {
      // The desktop stopped following the file: so do we.
      _stopped = true;
      _retry?.cancel();
      unawaited(_sub?.cancel());
      _sub = null;
      state = state.copyWith(
        error: () => j['error'] == 'outside project'
            ? 'This file is outside the project now.'
            : j['error'] as String,
      );
      return;
    }
    final version = j['version'];
    final edits = BufferEdit.listFrom(j['edits']);
    final t = _text;
    if (version is! int || edits == null || t == null) return;
    final ok = t.apply(
      edits,
      onChange: (c) => _spans.replaceRange(
        c.first,
        c.first + c.removed,
        List<List<HighlightSpan>?>.filled(c.added, null),
      ),
    );
    if (!ok) {
      debugPrint('sai files: an edit of ${key.topic} did not fit; resyncing');
      _resubscribe();
      return;
    }
    _newVersion(settle: true);
    state = state.copyWith(
      version: version,
      lines: t.lineCount,
      selection: () => _clamp(state.selection, t),
    );
    _askVisible();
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
    // Right after an edit: the settle timer asks.
    if (_settle != null) return;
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
    if (!ref.mounted || state.version != version || r is! Map) return;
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
    if (s != state.selection) state = state.copyWith(selection: () => s);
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
