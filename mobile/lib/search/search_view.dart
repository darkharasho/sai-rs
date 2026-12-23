import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../chat/chat_data.dart' show ProjectKey;
import '../files/file_reveal.dart';
import '../files/files_data.dart' show FileKey;
import '../kit/kit.dart';
import '../layout/shell_state.dart';
import '../layout/views.dart';
import '../link/connections.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'search_data.dart';

/// Keys of the search view, for tests.
abstract final class SearchKeys {
  static const screen = ValueKey('search-screen');
  static const field = ValueKey('search-field');
  static const status = ValueKey('search-status');
  static const results = ValueKey('search-results');
  static const preview = ValueKey('search-preview');

  /// `case`, `regex` or `word`.
  static ValueKey<String> toggle(String name) => ValueKey('search-$name');
  static ValueKey<String> file(String path) => ValueKey('search-file-$path');
  static ValueKey<String> match(String path, int line) =>
      ValueKey('search-match-$path:$line');
}

/// The search view: the whole view in every layout (it has no list).
class SearchSlot extends ConsumerWidget {
  const SearchSlot({super.key, required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final machine = place.machineId;
    final project = place.project;
    if (machine == null || project == null) {
      return const SlotPlaceholder(
        view: SaiView.search,
        empty: 'Pick a project.',
      );
    }
    final m = ref.watch(connectionsProvider.select((c) => c.of(machine)));
    if (m != null && m.lacks('search')) {
      return SlotPlaceholder(
        view: SaiView.search,
        empty: m.updateNote('search the project'),
      );
    }
    return KeyedSubtree(
      key: const ValueKey('slot-search'),
      child: SearchScreen(project: ProjectKey(machine, project)),
    );
  }
}

/// A query field with case, regex and whole-word toggles over the results
/// grouped by file; tapping a line opens the file there.
class SearchScreen extends ConsumerStatefulWidget {
  const SearchScreen({super.key, required this.project});

  final ProjectKey project;

  @override
  ConsumerState<SearchScreen> createState() => _SearchScreenState();
}

class _SearchScreenState extends ConsumerState<SearchScreen> {
  late final TextEditingController _query;
  late final ScrollController _scroll;

  SearchController get _search =>
      ref.read(searchProvider(widget.project).notifier);

  @override
  void initState() {
    super.initState();
    final s = _search;
    _query = TextEditingController(
      text: ref.read(searchProvider(widget.project)).query.text,
    );
    _scroll = ScrollController(initialScrollOffset: s.scrollOffset)
      ..addListener(() {
        if (_scroll.hasClients) _search.scrollOffset = _scroll.offset;
      });
  }

  @override
  void dispose() {
    _query.dispose();
    _scroll.dispose();
    super.dispose();
  }

  void _open(SearchMatch m) {
    final p = widget.project;
    ref
        .read(fileRevealProvider.notifier)
        .request(
          FileReveal(
            FileKey(p.machineId, p.project, m.path),
            m.line - 1,
            col: m.col - 1,
            length: m.firstLength,
          ),
        );
    ref.read(shellProvider.notifier).openFile(m.path);
  }

  Widget _toggle(
    String name,
    IconData icon,
    String label,
    bool on,
    VoidCallback onTap,
  ) {
    final c = SaiTheme.of(context).colors;
    return SaiPressable(
      key: SearchKeys.toggle(name),
      selected: on,
      label: label,
      onTap: onTap,
      builder: (context, pressed) => SizedBox(
        width: SaiKit.minTouch,
        height: SaiKit.minTouch,
        child: Center(
          child: DecoratedBox(
            decoration: BoxDecoration(
              color: on ? c.highlight : (pressed ? c.highlight : null),
              border: Border.all(color: on ? c.accent : c.line),
              borderRadius: BorderRadius.circular(SaiSpace.radius),
            ),
            child: Padding(
              padding: const EdgeInsets.all(SaiSpace.xs),
              child: SaiIcon(icon, color: on ? c.accent : c.muted),
            ),
          ),
        ),
      ),
    );
  }

  String _status(SearchState s) {
    if (s.error != null) return s.error!;
    if (s.query.text.isEmpty) return '';
    final files = s.files.length;
    final lines = s.lines;
    String count() =>
        '$lines ${lines == 1 ? 'line' : 'lines'} in '
        '$files ${files == 1 ? 'file' : 'files'}';
    if (!s.done) return lines == 0 ? 'Searching…' : 'Searching… ${count()}';
    if (lines == 0) return 'No matches.';
    return s.capped ? '${count()} (the first ${s.total})' : count();
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final s = ref.watch(searchProvider(widget.project));
    final q = s.query;
    final status = _status(s);
    // Flatten: a header per file, then its lines.
    final rows = <(SearchFile, SearchMatch?)>[
      for (final f in s.files) ...[
        (f, null),
        for (final m in f.matches) (f, m),
      ],
    ];
    return Column(
      key: SearchKeys.screen,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        DecoratedBox(
          decoration: BoxDecoration(
            border: Border(bottom: BorderSide(color: c.line)),
          ),
          child: Padding(
            padding: const EdgeInsets.fromLTRB(
              SaiSpace.s,
              SaiSpace.xs,
              0,
              SaiSpace.xs,
            ),
            child: Row(
              children: [
                Expanded(
                  child: SaiTextField(
                    key: SearchKeys.field,
                    controller: _query,
                    placeholder: 'Search the project',
                    autocorrect: false,
                    textInputAction: TextInputAction.search,
                    onChanged: _search.setText,
                    onSubmitted: (_) => _search.again(),
                  ),
                ),
                _toggle(
                  'case',
                  SaiIcons.matchCase,
                  'Match case',
                  q.matchCase,
                  _search.toggleCase,
                ),
                _toggle(
                  'regex',
                  SaiIcons.regex,
                  'Regular expression',
                  q.regex,
                  _search.toggleRegex,
                ),
                _toggle(
                  'word',
                  SaiIcons.wholeWord,
                  'Whole words',
                  q.wholeWord,
                  _search.toggleWholeWord,
                ),
              ],
            ),
          ),
        ),
        if (status.isNotEmpty)
          Padding(
            key: SearchKeys.status,
            padding: const EdgeInsets.symmetric(
              horizontal: SaiSpace.m,
              vertical: SaiSpace.xs,
            ),
            child: Text(
              status,
              style: t.caption.copyWith(
                color: s.error != null ? c.red : (s.done ? c.muted : c.yellow),
              ),
            ),
          ),
        Expanded(
          child: ListView.builder(
            key: SearchKeys.results,
            controller: _scroll,
            padding: EdgeInsets.zero,
            keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
            itemCount: rows.length,
            itemBuilder: (context, i) {
              final (f, m) = rows[i];
              if (m == null) return _FileHeader(file: f);
              return _MatchRow(match: m, onTap: () => _open(m));
            },
          ),
        ),
      ],
    );
  }
}

class _FileHeader extends StatelessWidget {
  const _FileHeader({required this.file});

  final SearchFile file;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final slash = file.path.lastIndexOf('/');
    final name = file.path.substring(slash + 1);
    final dir = slash < 0 ? '' : file.path.substring(0, slash);
    return Container(
      key: SearchKeys.file(file.path),
      color: c.surface,
      padding: const EdgeInsets.fromLTRB(
        SaiSpace.m,
        SaiSpace.s,
        SaiSpace.m,
        SaiSpace.xs,
      ),
      child: Row(
        children: [
          SaiIcon(SaiIcons.file, color: c.faint),
          const SizedBox(width: SaiSpace.s),
          Text(name, style: t.body.copyWith(color: c.fg)),
          if (dir.isNotEmpty) ...[
            const SizedBox(width: SaiSpace.s),
            Expanded(
              child: Text(
                dir,
                maxLines: 1,
                softWrap: false,
                overflow: TextOverflow.ellipsis,
                style: t.caption.copyWith(color: c.faint),
              ),
            ),
          ] else
            const Spacer(),
          Text(
            '${file.matches.length}',
            style: t.caption.copyWith(color: c.muted),
          ),
        ],
      ),
    );
  }
}

class _MatchRow extends StatelessWidget {
  const _MatchRow({required this.match, required this.onTap});

  final SearchMatch match;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final p = match.preview;
    final base = t.body.copyWith(color: c.body);
    final hit = base.copyWith(
      color: c.fg,
      backgroundColor: c.accent.withValues(alpha: 0.3),
    );
    final spans = <TextSpan>[];
    var at = 0;
    for (final (a, b) in match.utf16Ranges) {
      if (a < at || b <= a) continue;
      if (a > at) spans.add(TextSpan(text: p.substring(at, a)));
      spans.add(TextSpan(text: p.substring(a, b), style: hit));
      at = b;
    }
    if (at < p.length) spans.add(TextSpan(text: p.substring(at)));
    return SaiPressable(
      key: SearchKeys.match(match.path, match.line),
      onTap: onTap,
      button: false,
      label: '${match.path} line ${match.line}: $p',
      builder: (context, pressed) => DecoratedBox(
        decoration: BoxDecoration(
          color: pressed ? c.highlight : null,
          border: Border(bottom: BorderSide(color: c.line)),
        ),
        child: ConstrainedBox(
          constraints: const BoxConstraints(minHeight: SaiKit.minTouch),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
            child: Row(
              children: [
                SizedBox(
                  width: 40,
                  child: Text(
                    '${match.line}',
                    textAlign: TextAlign.right,
                    style: t.caption.copyWith(color: c.faint),
                  ),
                ),
                const SizedBox(width: SaiSpace.s),
                Expanded(
                  child: RichText(
                    key: SearchKeys.preview,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    textScaler: MediaQuery.textScalerOf(context),
                    text: TextSpan(style: base, children: spans),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
