import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../chat/chat_data.dart' show ProjectKey, errorText, isUpdateNote;
import '../kit/kit.dart';
import '../layout/breakpoints.dart';
import '../layout/shell_state.dart';
import '../layout/views.dart';
import '../link/connections.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'term_data.dart';
import 'term_view.dart';

export 'term_view.dart' show TermKeys;

bool _compact(BuildContext context) =>
    layoutFor(MediaQuery.sizeOf(context).width) == SaiLayout.compact;

/// What to show when the computer is known not to serve terminals.
String? _missing(WidgetRef ref, String machine) {
  final m = ref.watch(connectionsProvider.select((c) => c.of(machine)));
  return m != null && m.lacks('term') ? m.updateNote('use the terminal') : null;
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
      builder: (context, pressed) => ConstrainedBox(
        constraints: const BoxConstraints(
          minWidth: SaiKit.minTouch,
          minHeight: SaiKit.minTouch,
        ),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: SaiSpace.xs),
          child: Center(
            widthFactor: 1,
            child: SaiLabel(label, color: pressed ? c.fg : c.accent),
          ),
        ),
      ),
    );
  }
}

/// Pads its child up by however much of it the keyboard covers, so the
/// key row rides on the keyboard whatever sits below the slot.
class _AboveKeyboard extends StatefulWidget {
  const _AboveKeyboard({required this.child});

  final Widget child;

  @override
  State<_AboveKeyboard> createState() => _AboveKeyboardState();
}

class _AboveKeyboardState extends State<_AboveKeyboard> {
  double _pad = 0;

  void _measure() {
    if (!mounted) return;
    final box = context.findRenderObject();
    if (box is! RenderBox || !box.hasSize) return;
    final mq = MediaQuery.of(context);
    final bottom = box.localToGlobal(Offset(0, box.size.height)).dy;
    final pad = math.max(0.0, bottom - (mq.size.height - mq.viewInsets.bottom));
    if ((pad - _pad).abs() > 0.5) setState(() => _pad = pad);
  }

  @override
  Widget build(BuildContext context) {
    MediaQuery.viewInsetsOf(context);
    WidgetsBinding.instance.addPostFrameCallback((_) => _measure());
    return Padding(
      padding: EdgeInsets.only(bottom: _pad),
      child: widget.child,
    );
  }
}

// ---------------------------------------------------------------------------
// Slots.

/// The terminal view's content: the open terminal, or (on a phone, where
/// there is no list pane) the list to pick one from.
class TerminalSlot extends ConsumerWidget {
  const TerminalSlot({super.key, required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final machine = place.machineId;
    final project = place.project;
    final id = place.terminal;
    if (machine == null || project == null) {
      return const SlotPlaceholder(
        view: SaiView.terminal,
        empty: 'Pick a project.',
      );
    }
    final note = _missing(ref, machine);
    if (note != null) {
      return SlotPlaceholder(view: SaiView.terminal, empty: note);
    }
    final Widget child;
    if (id != null) {
      child = TerminalScreen(
        key: ValueKey('term-$machine-$id'),
        project: ProjectKey(machine, project),
        id: id,
      );
    } else if (_compact(context)) {
      child = TerminalListView(place: place);
    } else {
      return const SlotPlaceholder(
        view: SaiView.terminal,
        empty: 'Pick a terminal.',
      );
    }
    return KeyedSubtree(key: const ValueKey('slot-terminal'), child: child);
  }
}

/// The terminal view's list: the project's terminals.
class TerminalListSlot extends ConsumerWidget {
  const TerminalListSlot({super.key, required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final machine = place.machineId;
    if (machine == null || place.project == null) {
      return const SlotPlaceholder(
        view: SaiView.terminal,
        empty: 'Pick a project.',
        list: true,
      );
    }
    final note = _missing(ref, machine);
    if (note != null) {
      return SlotPlaceholder(view: SaiView.terminal, empty: note, list: true);
    }
    return KeyedSubtree(
      key: const ValueKey('slot-terminal-list'),
      child: TerminalListView(place: place),
    );
  }
}

// ---------------------------------------------------------------------------
// The list.

/// The project's terminals, oldest first, with "New terminal"; listed
/// again when shown.
class TerminalListView extends ConsumerStatefulWidget {
  const TerminalListView({super.key, required this.place});

  final ShellPlace place;

  @override
  ConsumerState<TerminalListView> createState() => _TerminalListViewState();
}

class _TerminalListViewState extends ConsumerState<TerminalListView> {
  ProjectKey get _key =>
      ProjectKey(widget.place.machineId!, widget.place.project!);
  late final ScrollController _scroll;
  String? _closeError;

  @override
  void initState() {
    super.initState();
    final list = ref.read(termListProvider(_key).notifier);
    _scroll = ScrollController(initialScrollOffset: list.scrollOffset)
      ..addListener(() {
        if (_scroll.hasClients) list.scrollOffset = _scroll.offset;
      });
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) {
        unawaited(ref.read(termListProvider(_key).notifier).refresh());
      }
    });
  }

  @override
  void dispose() {
    _scroll.dispose();
    super.dispose();
  }

  Future<void> _close(TermInfo t) async {
    final err = await ref.read(termListProvider(_key).notifier).close(t.id);
    if (mounted) setState(() => _closeError = err);
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final s = ref.watch(termListProvider(_key));
    final shell = ref.read(shellProvider.notifier);
    final list = s.terminals;
    return ListView(
      key: TermKeys.list,
      controller: _scroll,
      padding: EdgeInsets.zero,
      children: [
        SaiRow(
          key: TermKeys.newTerminal,
          title: 'New terminal',
          leading: SaiIcon(SaiIcons.plus, color: c.accent),
          selected: widget.place.terminal == ShellState.newTerminal,
          onTap: () => shell.openTerminal(ShellState.newTerminal),
        ),
        if (s.error != null)
          _note(
            context,
            s.error!,
            color: isUpdateNote(s.error) ? c.muted : c.red,
          ),
        if (_closeError != null) _note(context, _closeError!, color: c.red),
        if (list == null && s.error == null)
          _note(context, 'Loading…', color: c.faint)
        else if (list != null && list.isEmpty)
          _note(context, 'No terminals yet.'),
        for (final term in list ?? const <TermInfo>[])
          SaiRow(
            key: TermKeys.row(term.id),
            title: term.title,
            detail: term.desktop ? 'desktop' : null,
            leading: SaiIcon(
              SaiIcons.terminal,
              color: term.exited ? c.faint : c.muted,
            ),
            selected: term.id == widget.place.terminal,
            trailing: !term.desktop && term.exited
                ? _Link(
                    'close',
                    key: TermKeys.closeRow(term.id),
                    onTap: () => unawaited(_close(term)),
                  )
                : null,
            onTap: () => shell.openTerminal(term.id),
          ),
      ],
    );
  }
}

// ---------------------------------------------------------------------------
// One terminal.

/// An open terminal: its title and controls, the grid, and the key row
/// riding on the keyboard. For [ShellState.newTerminal] it measures the
/// grid's room first and starts a terminal that fits it.
class TerminalScreen extends ConsumerStatefulWidget {
  const TerminalScreen({super.key, required this.project, required this.id});

  final ProjectKey project;
  final String id;

  @override
  ConsumerState<TerminalScreen> createState() => _TerminalScreenState();
}

class _TerminalScreenState extends ConsumerState<TerminalScreen> {
  final _focus = FocusNode(debugLabel: 'terminal');
  final _ctrlKey = ValueNotifier(false);
  final _altKey = ValueNotifier(false);
  final _view = GlobalKey<TerminalViewState>();
  bool _starting = false;
  String? _startError;

  bool get _isNew => widget.id == ShellState.newTerminal;
  TermKey get _term => TermKey(widget.project.machineId, widget.id);

  @override
  void dispose() {
    _focus.dispose();
    _ctrlKey.dispose();
    _altKey.dispose();
    super.dispose();
  }

  /// Start a terminal sized to [room] (the grid's space).
  void _start(Size room) {
    if (_starting || _startError != null) return;
    _starting = true;
    final (cols, rows) = TermMetrics(SaiTheme.of(context)).fit(room);
    final list = ref.read(termListProvider(widget.project).notifier);
    final shell = ref.read(shellProvider.notifier);
    list
        .createOnce(cols, rows)
        .then((id) {
          // Still waiting for it: open it.
          if (ref.read(shellProvider).terminal == ShellState.newTerminal) {
            shell.openTerminal(id);
          }
        })
        .catchError((Object e) {
          if (!mounted) return;
          setState(() {
            _starting = false;
            _startError = errorText(e);
          });
        });
  }

  Widget _header(BuildContext context, TermStatus? s) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final shell = ref.read(shellProvider.notifier);
    final title = _isNew ? 'New terminal' : (s?.title ?? 'Terminal');
    final canType =
        s != null && s.loaded && !s.closed && !s.exited && s.error == null;
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: c.line)),
      ),
      child: PaneRow(
        children: [
          if (_compact(context)) ...[
            _Link('terminals', onTap: shell.closeTerminal),
            const SizedBox(width: SaiSpace.s),
          ],
          Expanded(
            child: Text(
              title,
              maxLines: 1,
              softWrap: false,
              overflow: TextOverflow.ellipsis,
              style: t.body,
            ),
          ),
          if (s != null && s.desktop && s.loaded) ...[
            const SizedBox(width: SaiSpace.s),
            SaiLabel('${s.cols}×${s.rows}', color: c.faint),
          ],
          if (s != null && s.exited) ...[
            const SizedBox(width: SaiSpace.s),
            SaiLabel('exited', color: c.faint),
          ],
          if (s != null && s.exited && !s.desktop && !s.closed) ...[
            const SizedBox(width: SaiSpace.s),
            _Link(
              'close',
              key: TermKeys.close,
              onTap: () => unawaited(_closeTerminal()),
            ),
          ],
          if (canType)
            ListenableBuilder(
              listenable: _focus,
              builder: (context, _) {
                final up = _focus.hasFocus;
                return SaiPressable(
                  key: TermKeys.keyboard,
                  label: up ? 'Hide the keyboard' : 'Show the keyboard',
                  onTap: () => up
                      ? _view.currentState?.hideKeyboard()
                      : _view.currentState?.showKeyboard(),
                  builder: (context, pressed) => SizedBox(
                    width: SaiKit.minTouch,
                    child: Center(
                      child: SaiIcon(
                        up ? SaiIcons.keyboardOff : SaiIcons.keyboard,
                        size: SaiIcon.large,
                        color: pressed ? c.fg : c.muted,
                      ),
                    ),
                  ),
                );
              },
            ),
        ],
      ),
    );
  }

  Future<void> _closeTerminal() async {
    final err = await ref
        .read(termListProvider(widget.project).notifier)
        .close(widget.id);
    if (!mounted) return;
    if (err == null) {
      ref.read(shellProvider.notifier).closeTerminal();
    } else {
      setState(() => _startError = err);
    }
  }

  Widget _banner(BuildContext context, String text, Color color) {
    final t = SaiTheme.of(context);
    return DecoratedBox(
      key: TermKeys.banner,
      decoration: BoxDecoration(
        color: t.colors.surface,
        border: Border(bottom: BorderSide(color: t.colors.line)),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(
          horizontal: SaiSpace.m,
          vertical: SaiSpace.xs,
        ),
        child: Text(text, style: t.caption.copyWith(color: color)),
      ),
    );
  }

  Widget _message(BuildContext context, String text, {Color? color}) {
    final t = SaiTheme.of(context);
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(SaiSpace.m),
        child: Text(
          text,
          textAlign: TextAlign.center,
          style: t.body.copyWith(color: color ?? t.colors.muted),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    final s = _isNew ? null : ref.watch(termProvider(_term));
    final Widget body;
    String? banner;
    var bannerColor = c.faint;
    if (_isNew) {
      body = LayoutBuilder(
        builder: (context, box) {
          final room = box.biggest;
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (mounted) _start(room);
          });
          return _startError != null
              ? _message(context, _startError!, color: c.red)
              : _message(context, 'Starting…', color: c.faint);
        },
      );
    } else if (s!.error != null && !s.loaded) {
      body = _message(
        context,
        s.error!,
        color: isUpdateNote(s.error) ? c.muted : c.red,
      );
    } else if (!s.loaded) {
      body = _message(context, 'Opening…', color: c.faint);
    } else {
      body = TerminalView(
        key: _view,
        term: _term,
        focus: _focus,
        ctrl: _ctrlKey,
        alt: _altKey,
      );
      if (s.closed) {
        banner = 'This terminal closed.';
      } else if (s.error != null) {
        banner = s.error;
        bannerColor = c.red;
      } else if (s.note != null) {
        // Before "Reconnecting…": it says what happened to the typing.
        banner = s.note;
        bannerColor = s.reconnecting ? c.yellow : c.red;
      } else if (s.reconnecting) {
        banner = 'Reconnecting…';
        bannerColor = c.yellow;
      } else if (_startError != null) {
        banner = _startError;
        bannerColor = c.red;
      }
    }
    final canType =
        s != null && s.loaded && !s.closed && !s.exited && s.error == null;
    return _AboveKeyboard(
      child: Column(
        key: TermKeys.screen,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          _header(context, s),
          // Over the grid, not above it: a passing banner mustn't resize
          // the terminal.
          Expanded(
            child: Stack(
              fit: StackFit.expand,
              children: [
                body,
                if (banner != null)
                  Positioned(
                    left: 0,
                    right: 0,
                    top: 0,
                    child: _banner(context, banner, bannerColor),
                  ),
              ],
            ),
          ),
          TermKeyRow(
            enabled: canType,
            ctrl: _ctrlKey,
            alt: _altKey,
            onKey: (name) => _view.currentState?.key(name),
          ),
        ],
      ),
    );
  }
}
