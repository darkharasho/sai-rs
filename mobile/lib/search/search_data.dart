import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../chat/chat_data.dart' show ProjectKey, errorText;
import '../files/buffer_text.dart' show charToUtf16;
import '../link/connections.dart';
import '../link/link_api.dart';

/// One matching line as `search/<root>` sends it. Columns there count
/// Unicode scalars; [utf16Ranges] are the same matches as Dart string
/// indexes into [preview].
@immutable
class SearchMatch {
  const SearchMatch({
    required this.path,
    required this.line,
    required this.col,
    required this.preview,
    required this.ranges,
    required this.utf16Ranges,
  });

  final String path;

  /// 1-based.
  final int line;

  /// 1-based scalar column of the first match in the whole line.
  final int col;
  final String preview;

  /// The matches in [preview]: scalar columns, end exclusive.
  final List<(int, int)> ranges;

  /// [ranges] as UTF-16 indexes into [preview] (clamped to it).
  final List<(int, int)> utf16Ranges;

  /// The first match's length in scalars (0 when none is shown).
  int get firstLength => ranges.isEmpty ? 0 : ranges.first.$2 - ranges.first.$1;

  static SearchMatch? from(Object? j) {
    if (j is! Map ||
        j['path'] is! String ||
        j['line'] is! int ||
        j['preview'] is! String) {
      return null;
    }
    final preview = j['preview'] as String;
    final ranges = <(int, int)>[];
    final utf16 = <(int, int)>[];
    if (j['ranges'] is List) {
      for (final r in j['ranges'] as List) {
        if (r is List && r.length == 2 && r[0] is int && r[1] is int) {
          final a = r[0] as int;
          final b = r[1] as int;
          if (a < 0 || b < a) continue;
          ranges.add((a, b));
          utf16.add((charToUtf16(preview, a), charToUtf16(preview, b)));
        }
      }
    }
    return SearchMatch(
      path: j['path'] as String,
      line: j['line'] as int,
      col: j['col'] is int ? j['col'] as int : 1,
      preview: preview,
      ranges: ranges,
      utf16Ranges: utf16,
    );
  }
}

/// A file's matching lines, by line.
@immutable
class SearchFile {
  const SearchFile(this.path, this.matches);

  final String path;
  final List<SearchMatch> matches;
}

/// What to search for (the topic's `args`).
@immutable
class SearchQuery {
  const SearchQuery({
    this.text = '',
    this.matchCase = false,
    this.regex = false,
    this.wholeWord = false,
  });

  final String text;
  final bool matchCase;
  final bool regex;
  final bool wholeWord;

  Map<String, Object?> get args => {
    'query': text,
    'case': matchCase,
    'regex': regex,
    'whole_word': wholeWord,
  };

  SearchQuery copyWith({
    String? text,
    bool? matchCase,
    bool? regex,
    bool? wholeWord,
  }) => SearchQuery(
    text: text ?? this.text,
    matchCase: matchCase ?? this.matchCase,
    regex: regex ?? this.regex,
    wholeWord: wholeWord ?? this.wholeWord,
  );

  @override
  bool operator ==(Object other) =>
      other is SearchQuery &&
      other.text == text &&
      other.matchCase == matchCase &&
      other.regex == regex &&
      other.wholeWord == wholeWord;

  @override
  int get hashCode => Object.hash(text, matchCase, regex, wholeWord);
}

@immutable
class SearchState {
  const SearchState({
    this.query = const SearchQuery(),
    this.files = const [],
    this.running = false,
    this.done = false,
    this.total = 0,
    this.capped = false,
    this.error,
  });

  final SearchQuery query;

  /// In the order they came.
  final List<SearchFile> files;

  /// Asked and not finished.
  final bool running;
  final bool done;

  /// Matching lines the computer sent.
  final int total;

  /// Stopped at the computer's limit.
  final bool capped;
  final String? error;

  int get lines => files.fold(0, (n, f) => n + f.matches.length);
}

/// A project's search (`search/<root>`). Typing settles for [settle]
/// before searching; a new query or toggle stops the running search
/// first (the computer runs at most two per device). Kept while the app
/// runs, so results are still there after opening one.
class SearchController extends Notifier<SearchState> {
  SearchController(this.key);

  final ProjectKey key;

  static const settle = Duration(milliseconds: 250);
  static const resubscribeAfter = Duration(seconds: 2);

  /// The protocol's limit on `query`.
  static const maxQueryBytes = 1000;

  LinkHandle? _link;
  StreamSubscription<LinkEvent>? _sub;
  Timer? _debounce;
  Timer? _retry;
  final _files = <String, List<SearchMatch>>{};

  double scrollOffset = 0;

  String get topic => 'search/${key.project}';

  @override
  SearchState build() {
    ref.onDispose(() {
      _debounce?.cancel();
      _retry?.cancel();
      unawaited(_sub?.cancel());
      _sub = null;
    });
    ref.listen(connectionsProvider.select((c) => c.of(key.machineId)?.link), (
      _,
      l,
    ) {
      if (identical(l, _link)) return;
      _link = l;
      // A search cut off by the link going away runs again.
      if (l != null && state.running) _start();
    });
    _link = ref.read(connectionsProvider).of(key.machineId)?.link;
    return const SearchState();
  }

  void setText(String text) => _change(state.query.copyWith(text: text));

  void toggleCase() =>
      _change(state.query.copyWith(matchCase: !state.query.matchCase));

  void toggleRegex() =>
      _change(state.query.copyWith(regex: !state.query.regex));

  void toggleWholeWord() =>
      _change(state.query.copyWith(wholeWord: !state.query.wholeWord));

  void _change(SearchQuery q) {
    if (q == state.query) return;
    // Stop the old search now; the new one starts once typing settles.
    _stop();
    _files.clear();
    state = SearchState(query: q);
    _debounce?.cancel();
    _debounce = Timer(settle, () {
      if (ref.mounted) _start();
    });
  }

  /// Search again with the same query.
  void again() {
    _debounce?.cancel();
    _start();
  }

  void _stop() {
    _retry?.cancel();
    final s = _sub;
    _sub = null;
    unawaited(s?.cancel());
  }

  void _start() {
    _stop();
    _files.clear();
    final q = state.query;
    if (q.text.isEmpty) {
      state = SearchState(query: q);
      return;
    }
    if (utf8.encode(q.text).length > maxQueryBytes) {
      state = SearchState(query: q, done: true, error: 'Too long to search.');
      return;
    }
    final link = _link;
    if (link == null) {
      state = SearchState(
        query: q,
        done: true,
        error: errorText(const LinkError(LinkErrorKind.offline, '')),
      );
      return;
    }
    state = SearchState(query: q, running: true);
    final Stream<LinkEvent> stream;
    try {
      stream = link.subscribe(topic, argsJson: jsonEncode(q.args));
    } on LinkError catch (e) {
      state = SearchState(query: q, done: true, error: errorText(e));
      return;
    }
    var delivered = false;
    late final StreamSubscription<LinkEvent> sub;
    sub = stream.listen(
      (e) {
        if (!ref.mounted || !identical(_sub, sub)) return;
        switch (e) {
          case LinkEvent_Lost():
            _sub = null;
            if (!delivered && link.isConnected && !link.isRefused) {
              state = SearchState(
                query: q,
                done: true,
                error: "The computer didn't take this search.",
              );
              return;
            }
            if (!link.isConnected || link.isRefused) return;
            _retry = Timer(resubscribeAfter, () {
              if (ref.mounted && state.running && _sub == null) _start();
            });
          case LinkEvent_Snapshot(:final field0):
            delivered = true;
            _apply(field0, snapshot: true);
          case LinkEvent_Event(:final field0):
            delivered = true;
            _apply(field0);
        }
      },
      onError: (Object err) {
        if (!ref.mounted || !identical(_sub, sub)) return;
        _sub = null;
        state = SearchState(query: q, done: true, error: errorText(err));
      },
    );
    _sub = sub;
  }

  void _apply(String text, {bool snapshot = false}) {
    Object? j;
    try {
      j = jsonDecode(text);
    } on FormatException {
      return;
    }
    if (j is! Map) return;
    if (snapshot) {
      // The search (re)starts on the computer: what came before goes, or
      // a resumed search would list its matches twice.
      _files.clear();
      state = SearchState(query: state.query, running: true);
    }
    final s = state;
    if (j['done'] == true) {
      // Nothing comes after it: let the computer forget the search.
      _stop();
      state = SearchState(
        query: s.query,
        files: s.files,
        done: true,
        total: j['total'] is int ? j['total'] as int : s.lines,
        capped: j['capped'] == true,
        error: j['error'] is String ? j['error'] as String : null,
      );
      return;
    }
    final matches = j['matches'];
    if (matches is! List || matches.isEmpty) return;
    final order = [for (final f in s.files) f.path];
    for (final m in matches) {
      final sm = SearchMatch.from(m);
      if (sm == null) continue;
      final list = _files[sm.path];
      if (list == null) {
        _files[sm.path] = [sm];
        order.add(sm.path);
      } else {
        list.add(sm);
      }
    }
    state = SearchState(
      query: s.query,
      running: true,
      files: [
        for (final p in order)
          SearchFile(
            p,
            List.unmodifiable(_files[p]!..sort((a, b) => a.line - b.line)),
          ),
      ],
    );
  }
}

final searchProvider =
    NotifierProvider.family<SearchController, SearchState, ProjectKey>(
      SearchController.new,
    );
