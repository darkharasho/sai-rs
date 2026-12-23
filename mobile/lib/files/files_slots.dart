import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../chat/chat_data.dart' show ProjectKey;
import '../chat/markdown.dart';
import '../kit/kit.dart';
import '../layout/breakpoints.dart';
import '../layout/shell_state.dart';
import '../layout/views.dart';
import '../link/connections.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'editor_view.dart';
import 'files_data.dart';

export 'editor_view.dart' show FilesKeys;

bool _compact(BuildContext context) =>
    layoutFor(MediaQuery.sizeOf(context).width) == SaiLayout.compact;

/// A pane header: a title that truncates, then [trailing].
class _Header extends StatelessWidget {
  const _Header({required this.title, this.leading, this.trailing = const []});

  final String title;
  final Widget? leading;
  final List<Widget> trailing;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: t.colors.line)),
      ),
      child: PaneRow(
        children: [
          if (leading != null) ...[leading!, const SizedBox(width: SaiSpace.s)],
          Expanded(
            child: Text(
              title,
              maxLines: 1,
              softWrap: false,
              overflow: TextOverflow.ellipsis,
              style: t.body,
            ),
          ),
          for (final w in trailing) ...[const SizedBox(width: SaiSpace.s), w],
        ],
      ),
    );
  }
}

/// An uppercase link in a header.
class _Link extends StatelessWidget {
  const _Link(this.label, {required this.onTap});

  final String label;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    return SaiPressable(
      onTap: onTap,
      builder: (context, pressed) =>
          SaiLabel(label, color: pressed ? c.fg : c.accent),
    );
  }
}

Widget _note(BuildContext context, String text, {Color? color}) {
  final t = SaiTheme.of(context);
  return Padding(
    padding: const EdgeInsets.all(SaiSpace.m),
    child: Text(text, style: t.body.copyWith(color: color ?? t.colors.muted)),
  );
}

/// What to show when [machine] is known not to serve [feature] (an older
/// sai-rs there), or null when it does (or can't say yet).
String? _missing(WidgetRef ref, String machine, String feature, String what) {
  final m = ref.watch(connectionsProvider.select((c) => c.of(machine)));
  return m != null && m.lacks(feature) ? m.updateNote(what) : null;
}

// ---------------------------------------------------------------------------
// Files.

/// The files view's content: the open file, or (on a phone, where there
/// is no list pane) the tree to pick one from.
class FilesSlot extends ConsumerWidget {
  const FilesSlot({super.key, required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final machine = place.machineId;
    final project = place.project;
    final file = place.file;
    if (machine == null || project == null) {
      return const SlotPlaceholder(
        view: SaiView.files,
        empty: 'Pick a project.',
      );
    }
    final note = file != null
        ? _missing(ref, machine, 'buffer', 'open files')
        : _missing(ref, machine, 'files', 'browse files');
    if (note != null) return SlotPlaceholder(view: SaiView.files, empty: note);
    final Widget child;
    if (file != null) {
      child = FileScreen(
        key: ValueKey('file-$machine-$project-$file'),
        file: FileKey(machine, project, file),
      );
    } else if (_compact(context)) {
      child = FileTreeView(place: place);
    } else {
      return const SlotPlaceholder(view: SaiView.files, empty: 'Pick a file.');
    }
    return KeyedSubtree(key: const ValueKey('slot-files'), child: child);
  }
}

/// The files view's list: the project's tree.
class FilesListSlot extends ConsumerWidget {
  const FilesListSlot({super.key, required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final machine = place.machineId;
    if (machine == null || place.project == null) {
      return const SlotPlaceholder(
        view: SaiView.files,
        empty: 'Pick a project.',
        list: true,
      );
    }
    final note = _missing(ref, machine, 'files', 'browse files');
    if (note != null) {
      return SlotPlaceholder(view: SaiView.files, empty: note, list: true);
    }
    return KeyedSubtree(
      key: const ValueKey('slot-files-list'),
      child: FileTreeView(place: place),
    );
  }
}

/// An open file: its path and language over the editor.
class FileScreen extends ConsumerWidget {
  const FileScreen({super.key, required this.file});

  final FileKey file;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final c = SaiTheme.of(context).colors;
    final language = ref.watch(bufferProvider(file).select((s) => s.language));
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _Header(
          title: file.path,
          leading: _compact(context)
              ? _Link(
                  'files',
                  onTap: ref.read(shellProvider.notifier).closeFile,
                )
              : null,
          trailing: [
            if (language.isNotEmpty) SaiLabel(language, color: c.faint),
          ],
        ),
        Expanded(child: EditorView(file: file)),
      ],
    );
  }
}

/// The project's files as a tree: folders open in place and are listed
/// when opened.
class FileTreeView extends ConsumerStatefulWidget {
  const FileTreeView({super.key, required this.place});

  final ShellPlace place;

  @override
  ConsumerState<FileTreeView> createState() => _FileTreeViewState();
}

class _FileTreeViewState extends ConsumerState<FileTreeView> {
  ProjectKey get _key =>
      ProjectKey(widget.place.machineId!, widget.place.project!);
  late final ScrollController _scroll;

  @override
  void initState() {
    super.initState();
    final tree = ref.read(fileTreeProvider(_key).notifier);
    _scroll = ScrollController(initialScrollOffset: tree.scrollOffset)
      ..addListener(() {
        if (_scroll.hasClients) tree.scrollOffset = _scroll.offset;
      });
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) ref.read(fileTreeProvider(_key).notifier).ensureRoot();
    });
  }

  @override
  void dispose() {
    _scroll.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    ref.watch(fileTreeProvider(_key));
    final tree = ref.read(fileTreeProvider(_key).notifier);
    final rows = tree.rows();
    final open = ref.watch(fileTreeProvider(_key).select((s) => s.open));
    final shell = ref.read(shellProvider.notifier);
    final current = widget.place.file;
    return ListView.builder(
      key: FilesKeys.tree,
      controller: _scroll,
      padding: EdgeInsets.zero,
      itemCount: rows.length,
      itemBuilder: (context, i) {
        final r = rows[i];
        final indent = SizedBox(width: r.depth * SaiSpace.m);
        final e = r.entry;
        if (e == null) {
          if (r.note == null || r.note!.isEmpty) return const SizedBox.shrink();
          return Padding(
            padding: const EdgeInsets.symmetric(
              horizontal: SaiSpace.m,
              vertical: SaiSpace.xs,
            ),
            child: Row(
              children: [
                indent,
                const SizedBox(width: SaiSpace.m),
                Expanded(
                  child: Text(
                    r.note!,
                    style: t.caption.copyWith(
                      color: r.note == 'Loading…' || r.note == 'Empty.'
                          ? c.faint
                          : c.red,
                    ),
                  ),
                ),
              ],
            ),
          );
        }
        final isOpen = e.isDir && open.contains(r.path);
        final mark = e.isDir
            ? CustomPaint(
                size: const Size(SaiSpace.s, SaiSpace.s),
                painter: _Chevron(open: isOpen, color: c.muted),
              )
            : const SizedBox.shrink();
        return SaiRow(
          key: ValueKey('tree-${r.path}'),
          title: e.name,
          detail: e.kind == 'symlink' ? 'link' : null,
          divider: false,
          selected: !e.isDir && r.path == current,
          leading: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              indent,
              SizedBox(
                width: SaiSpace.s + 2,
                child: Center(child: mark),
              ),
            ],
          ),
          onTap: () => e.isDir ? tree.toggle(r.path) : shell.openFile(r.path),
        );
      },
    );
  }
}

// ---------------------------------------------------------------------------
// Canvases.

class CanvasSlot extends ConsumerWidget {
  const CanvasSlot({super.key, required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final machine = place.machineId;
    final project = place.project;
    final name = place.canvas;
    if (machine == null || project == null) {
      return const SlotPlaceholder(
        view: SaiView.canvas,
        empty: 'Pick a project.',
      );
    }
    final note = _missing(ref, machine, 'canvas', 'see canvases');
    if (note != null) return SlotPlaceholder(view: SaiView.canvas, empty: note);
    final Widget child;
    if (name != null) {
      child = CanvasScreen(
        key: ValueKey('canvas-$machine-$project-$name'),
        canvas: CanvasKey(machine, project, name),
      );
    } else if (_compact(context)) {
      child = CanvasListView(place: place);
    } else {
      return const SlotPlaceholder(
        view: SaiView.canvas,
        empty: 'Pick a canvas.',
      );
    }
    return KeyedSubtree(key: const ValueKey('slot-canvas'), child: child);
  }
}

class CanvasListSlot extends ConsumerWidget {
  const CanvasListSlot({super.key, required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final machine = place.machineId;
    if (machine == null || place.project == null) {
      return const SlotPlaceholder(
        view: SaiView.canvas,
        empty: 'Pick a project.',
        list: true,
      );
    }
    final note = _missing(ref, machine, 'canvas', 'see canvases');
    if (note != null) {
      return SlotPlaceholder(view: SaiView.canvas, empty: note, list: true);
    }
    return KeyedSubtree(
      key: const ValueKey('slot-canvas-list'),
      child: CanvasListView(place: place),
    );
  }
}

/// The project's canvases, newest first; listed again when shown.
class CanvasListView extends ConsumerStatefulWidget {
  const CanvasListView({super.key, required this.place});

  final ShellPlace place;

  @override
  ConsumerState<CanvasListView> createState() => _CanvasListViewState();
}

class _CanvasListViewState extends ConsumerState<CanvasListView> {
  ProjectKey get _key =>
      ProjectKey(widget.place.machineId!, widget.place.project!);
  late final ScrollController _scroll;

  @override
  void initState() {
    super.initState();
    final list = ref.read(canvasListProvider(_key).notifier);
    _scroll = ScrollController(initialScrollOffset: list.scrollOffset)
      ..addListener(() {
        if (_scroll.hasClients) list.scrollOffset = _scroll.offset;
      });
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) {
        unawaited(ref.read(canvasListProvider(_key).notifier).refresh());
      }
    });
  }

  @override
  void dispose() {
    _scroll.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    final s = ref.watch(canvasListProvider(_key));
    final shell = ref.read(shellProvider.notifier);
    final list = s.canvases;
    return ListView(
      key: FilesKeys.canvasList,
      controller: _scroll,
      padding: EdgeInsets.zero,
      children: [
        if (s.error != null) _note(context, s.error!, color: c.red),
        if (list == null && s.error == null)
          _note(context, 'Loading…', color: c.faint)
        else if (list != null && list.isEmpty)
          _note(context, 'No canvases yet.'),
        for (final cv in list ?? const <CanvasInfo>[])
          SaiRow(
            key: ValueKey('canvas-row-${cv.name}'),
            title: cv.name,
            selected: cv.name == widget.place.canvas,
            onTap: () => shell.openCanvas(cv.name),
          ),
      ],
    );
  }
}

/// An open canvas: its name over the Markdown.
class CanvasScreen extends ConsumerWidget {
  const CanvasScreen({super.key, required this.canvas});

  final CanvasKey canvas;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final c = SaiTheme.of(context).colors;
    final reconnecting = ref.watch(
      canvasProvider(canvas).select((s) => s.reconnecting),
    );
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _Header(
          title: canvas.name,
          leading: _compact(context)
              ? _Link(
                  'canvases',
                  onTap: ref.read(shellProvider.notifier).closeCanvas,
                )
              : null,
          trailing: [
            if (reconnecting) SaiLabel('Reconnecting…', color: c.faint),
          ],
        ),
        Expanded(child: CanvasView(canvas: canvas)),
      ],
    );
  }
}

/// A canvas's Markdown with tickable task boxes, live.
class CanvasView extends ConsumerStatefulWidget {
  const CanvasView({super.key, required this.canvas});

  final CanvasKey canvas;

  @override
  ConsumerState<CanvasView> createState() => _CanvasViewState();
}

class _CanvasViewState extends ConsumerState<CanvasView> {
  late final ScrollController _scroll;
  String? _parsedFor;
  List<CanvasBlock> _blocks = const [];

  CanvasController get _ctrl =>
      ref.read(canvasProvider(widget.canvas).notifier);

  @override
  void initState() {
    super.initState();
    _scroll = ScrollController(initialScrollOffset: _ctrl.scrollOffset)
      ..addListener(() {
        if (_scroll.hasClients) _ctrl.scrollOffset = _scroll.offset;
      });
  }

  @override
  void dispose() {
    _scroll.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final s = ref.watch(canvasProvider(widget.canvas));
    final text = s.text;
    if (text == null) {
      return _note(
        context,
        s.error ?? 'Opening…',
        color: s.error != null ? c.red : c.faint,
      );
    }
    if (!identical(text, _parsedFor)) {
      _parsedFor = text;
      _blocks = parseCanvas(text);
    }
    final children = <Widget>[];
    for (final b in _blocks) {
      if (children.isNotEmpty) {
        children.add(SizedBox(height: b is CanvasTaskLine ? 0 : SaiSpace.s));
      }
      switch (b) {
        case CanvasMarkdown(:final text):
          children.add(SaiMarkdown(text));
        case CanvasTaskLine():
          final checked = s.pending[b.line] ?? b.checked;
          children.add(
            CanvasTask(
              key: ValueKey('canvas-task-${b.line}'),
              text: b.text,
              mark: b.mark,
              indent: b.indent,
              checked: checked,
              onTap: () {
                HapticFeedback.selectionClick();
                unawaited(_ctrl.toggle(b.line, !checked, b.text));
              },
            ),
          );
      }
    }
    return Column(
      key: FilesKeys.canvas,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (s.error != null) _note(context, s.error!, color: c.red),
        if (s.toggleError != null) _note(context, s.toggleError!, color: c.red),
        Expanded(
          child: ListView(
            controller: _scroll,
            padding: const EdgeInsets.all(SaiSpace.m),
            children: children,
          ),
        ),
      ],
    );
  }
}

/// One task line: `[ ]`, `[x]` or `[!]` and its text; tap to tick.
class CanvasTask extends StatelessWidget {
  const CanvasTask({
    super.key,
    required this.text,
    required this.mark,
    required this.checked,
    required this.onTap,
    this.indent = 0,
  });

  final String text;

  /// The box's mark in the text (` `, `x`, `X` or `!`).
  final String mark;

  /// Shown ticked (a tick on its way included).
  final bool checked;
  final int indent;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final box = !checked
        ? '[ ]'
        : mark == '!'
        ? '[!]'
        : '[x]';
    final boxColor = !checked
        ? c.muted
        : mark == '!'
        ? c.accent
        : c.green;
    return SaiPressable(
      onTap: onTap,
      selected: checked,
      label: text,
      builder: (context, pressed) => ColoredBox(
        color: pressed ? c.highlight : const Color(0x00000000),
        child: Padding(
          padding: EdgeInsets.only(
            left: indent * t.type.sm * SaiFonts.monoCellEm,
          ),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              SizedBox(
                width: 4 * t.type.sm * SaiFonts.monoCellEm,
                child: Text(box, style: t.body.copyWith(color: boxColor)),
              ),
              Expanded(
                child: SaiMarkdown(text, color: checked ? c.muted : c.fg),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// A folder's chevron: pointing right when closed, down when open (Lilex
/// has no triangle glyphs).
class _Chevron extends CustomPainter {
  const _Chevron({required this.open, required this.color});

  final bool open;
  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final p = Paint()
      ..color = color
      ..strokeWidth = 1.2
      ..style = PaintingStyle.stroke;
    final w = size.width;
    final h = size.height;
    final path = open
        ? (Path()
            ..moveTo(0, h * 0.3)
            ..lineTo(w / 2, h * 0.75)
            ..lineTo(w, h * 0.3))
        : (Path()
            ..moveTo(w * 0.3, 0)
            ..lineTo(w * 0.75, h / 2)
            ..lineTo(w * 0.3, h));
    canvas.drawPath(path, p);
  }

  @override
  bool shouldRepaint(_Chevron old) => old.open != open || old.color != color;
}
