import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../chat/chat_data.dart';
import '../chat/working.dart';
import '../files/files_data.dart' show fileTreeProvider;
import '../inbox/inbox_data.dart';
import '../inbox/inbox_list.dart';
import '../inbox/machines_screen.dart';
import '../kit/kit.dart';
import '../link/connections.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'breakpoints.dart';
import 'hinge.dart';
import 'rail.dart';
import 'sections.dart';
import 'screen.dart';
import 'shell_state.dart';
import 'shortcuts.dart';
import 'views.dart';

/// The app's shell: compact, medium or expanded by window width, kept off
/// a fold or hinge, with the hardware-keyboard shortcuts. The views come
/// from [viewSlotsProvider]; the place from [shellProvider].
///
/// It assumes it fills the window (display features are in window
/// coordinates).
class SaiScaffold extends ConsumerWidget {
  const SaiScaffold({super.key});

  /// Builds so far, for tests (it must not rebuild per keyboard frame).
  @visibleForTesting
  static int builds = 0;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    assert(() {
      builds++;
      return true;
    }());
    final shell = ref.read(shellProvider.notifier);
    // Only the aspects it uses: not padding or insets, which the keyboard
    // changes every frame.
    final size = MediaQuery.sizeOf(context);
    final layout = layoutFor(size.width);
    final hinge = Hinge.of(context);
    final column = SideColumn.of(
      size,
      MediaQuery.viewPaddingOf(context),
      ref.watch(nativeScreenProvider),
      native: nativeScreenAvailable,
    );
    final rail = column != null;
    final Widget layoutBody = switch (layout) {
      SaiLayout.compact => _Compact(rail: rail),
      SaiLayout.medium => _Medium(hinge: hinge, rail: rail),
      SaiLayout.expanded => _Expanded(hinge: hinge, rail: rail),
    };
    // Always a Row, the layout keyed, so a rail coming or going keeps the
    // layout's state (scroll positions). The column is the rail's: the
    // layout runs up to it, with no inset left on that side.
    final body = Row(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (column != null && !column.right)
          _Rail(key: const ValueKey('rail-left'), column: column),
        Expanded(
          key: const ValueKey('shell-layout'),
          child: RemoveSidePadding(
            left: column != null && !column.right,
            right: column != null && column.right,
            child: layoutBody,
          ),
        ),
        if (column != null && column.right)
          _Rail(key: const ValueKey('rail-right'), column: column),
      ],
    );
    return KeyedSubtree(
      key: ShellKeys.root,
      child: ShellShortcuts(
        onNewChat: shell.newChat,
        onSwitch: () => unawaited(showSwitcher(context)),
        onView: shell.setView,
        child: body,
      ),
    );
  }
}

/// [child] with padding taken off some sides. It reads the whole media
/// query itself, so a padding change rebuilds only this, not its parent.
class RemoveSidePadding extends StatelessWidget {
  const RemoveSidePadding({
    super.key,
    required this.child,
    this.left = false,
    this.right = false,
    this.bottom = false,
  });

  final Widget child;
  final bool left;
  final bool right;
  final bool bottom;

  // Always the same wrapper, flags or not, so the child's element (and
  // its state) survives the flags changing.
  @override
  Widget build(BuildContext context) => MediaQuery.removePadding(
    context: context,
    removeLeft: left,
    removeRight: right,
    removeBottom: bottom,
    child: child,
  );
}

/// What the rail asks of the compact drawer.
enum DrawerCommand { toggle, close }

/// Commands for the compact drawer from outside it (the rail): each one
/// a new value, so the same command twice is seen twice.
class DrawerRequest extends Notifier<(int, DrawerCommand)?> {
  @override
  (int, DrawerCommand)? build() => null;

  void send(DrawerCommand c) => state = ((state?.$1 ?? 0) + 1, c);
}

final drawerRequestProvider =
    NotifierProvider<DrawerRequest, (int, DrawerCommand)?>(DrawerRequest.new);

/// [SideRail] for the current place: the menu opens the compact drawer
/// (or the switcher in wider layouts), the clock shows the open chat's
/// running turn.
class _Rail extends ConsumerWidget {
  const _Rail({super.key, required this.column});

  final SideColumn column;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final place = ref.watch(shellPlaceProvider);
    final shell = ref.read(shellProvider.notifier);
    final compact =
        layoutFor(MediaQuery.sizeOf(context).width) == SaiLayout.compact;
    final drawer = ref.read(drawerRequestProvider.notifier);
    return SideRail(
      column: column,
      active: place.state.view,
      views: [
        ...SaiView.numbered,
        if (SaiView.terminal.availableOn(place.machine)) SaiView.terminal,
      ],
      // A tab closes an open drawer: the view switches in front.
      onView: (v) {
        if (compact) drawer.send(DrawerCommand.close);
        shell.setView(v);
      },
      onMenu: compact
          ? () => drawer.send(DrawerCommand.toggle)
          : () => unawaited(showSwitcher(context)),
      clock: _TurnClock(place: place, vertical: true),
    );
  }
}

/// The machine/project switcher (⌘K, or the compact top bar's name).
Future<void> showSwitcher(BuildContext context) {
  final height = MediaQuery.sizeOf(context).height;
  return showSaiSheet<void>(
    context,
    (sheet) => SaiSheet(
      key: ShellKeys.switcher,
      title: 'switch project',
      child: ConstrainedBox(
        constraints: BoxConstraints(maxHeight: height * 0.6),
        child: InboxList(
          chats: false,
          shrinkWrap: true,
          onOpened: () => Navigator.of(sheet).pop(),
        ),
      ),
    ),
  );
}

/// A pressable uppercase label (MACHINES, NEW).
class _Link extends StatelessWidget {
  const _Link(this.label, {required this.onTap, this.semantics});

  final String label;
  final VoidCallback onTap;
  final String? semantics;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    return SaiPressable(
      onTap: onTap,
      label: semantics,
      builder: (context, pressed) => Padding(
        padding: const EdgeInsets.symmetric(horizontal: SaiSpace.xs),
        child: SaiLabel(label, color: pressed ? c.fg : c.muted),
      ),
    );
  }
}

/// A pressable icon in a bar: the menu, back.
class _IconLink extends StatelessWidget {
  const _IconLink(this.icon, {required this.onTap, this.label, super.key});

  final IconData icon;
  final VoidCallback onTap;
  final String? label;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    return SaiPressable(
      onTap: onTap,
      label: label,
      builder: (context, pressed) =>
          SaiIcon(icon, color: pressed ? c.fg : c.muted),
    );
  }
}

/// Opens the compact drawer, for those who don't know the left-edge swipe
/// (and for screen readers).
class _MenuButton extends StatelessWidget {
  const _MenuButton({required this.onTap});

  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) => _IconLink(
    SaiIcons.menu,
    key: ShellKeys.menu,
    label: 'Open projects, chats and files',
    onTap: onTap,
  );
}

/// The place's name; tapping it opens the switcher.
class _PlaceName extends ConsumerWidget {
  const _PlaceName();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final place = ref.watch(shellPlaceProvider);
    return SaiPressable(
      label: 'Switch project',
      onTap: () => unawaited(showSwitcher(context)),
      builder: (context, pressed) => Align(
        alignment: Alignment.centerLeft,
        child: Text(
          place.name,
          maxLines: 1,
          softWrap: false,
          overflow: TextOverflow.ellipsis,
          style: t.body.copyWith(
            color: pressed ? t.colors.accent : t.colors.fg,
            fontWeight: FontWeight.bold,
          ),
        ),
      ),
    );
  }
}

/// The views as a row of cells. [strip]: the compact bottom strip (equal
/// cells, safe-area padding below). Otherwise tabs that shrink to fit.
/// Views that are on the computer for now are drawn faint; tapping one
/// says so for a few seconds.
class ViewBar extends StatefulWidget {
  const ViewBar({
    super.key,
    required this.views,
    required this.active,
    required this.onView,
    this.strip = false,
    this.machine,
  });

  final List<SaiView> views;
  final SaiView? active;
  final ValueChanged<SaiView> onView;
  final bool strip;

  /// The computer of the place: views it serves are enabled.
  final MachineConnection? machine;

  static const noteFor = Duration(seconds: 3);

  @override
  State<ViewBar> createState() => _ViewBarState();
}

class _ViewBarState extends State<ViewBar> {
  String? _note;
  Timer? _clear;

  void _tap(SaiView v) {
    if (v.availableOn(widget.machine)) {
      _clear?.cancel();
      setState(() => _note = null);
      widget.onView(v);
      return;
    }
    _clear?.cancel();
    setState(() => _note = v.noteOn(widget.machine));
    _clear = Timer(ViewBar.noteFor, () {
      if (mounted) setState(() => _note = null);
    });
  }

  @override
  void dispose() {
    _clear?.cancel();
    super.dispose();
  }

  Widget _cell(BuildContext context, SaiView v) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final on = v == widget.active;
    final available = v.availableOn(widget.machine);
    return SaiPressable(
      onTap: () => _tap(v),
      button: true,
      selected: on,
      label: available ? null : '${v.title}, on the computer for now',
      builder: (context, pressed) => DecoratedBox(
        decoration: BoxDecoration(
          color: on ? c.fg : (pressed ? c.highlight : null),
          border: widget.strip ? null : Border.all(color: on ? c.fg : c.line),
          borderRadius: BorderRadius.circular(SaiSpace.radius),
        ),
        child: SizedBox(
          height: t.type.row,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: SaiSpace.xs),
            child: Center(
              widthFactor: widget.strip ? null : 1,
              child: SaiLabel(
                v.label,
                color: on
                    ? c.bg
                    : available
                    ? c.muted
                    : c.faint,
              ),
            ),
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final note = _note;
    final cells = [
      for (final (i, v) in widget.views.indexed) ...[
        if (!widget.strip && i > 0) const SizedBox(width: SaiSpace.xs),
        if (widget.strip)
          Expanded(child: _cell(context, v))
        else
          Flexible(child: _cell(context, v)),
      ],
    ];
    final noteText = note == null
        ? null
        : Padding(
            padding: const EdgeInsets.symmetric(
              horizontal: SaiSpace.m,
              vertical: SaiSpace.xs,
            ),
            child: Text(note, style: t.caption.copyWith(color: c.muted)),
          );
    if (widget.strip) {
      final bottom = MediaQuery.paddingOf(context).bottom;
      return DecoratedBox(
        decoration: BoxDecoration(
          color: c.surface,
          border: Border(top: BorderSide(color: c.line)),
        ),
        child: Padding(
          padding: EdgeInsets.only(bottom: bottom),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              ?noteText,
              Padding(
                padding: const EdgeInsets.symmetric(horizontal: SaiSpace.xs),
                child: Row(children: cells),
              ),
            ],
          ),
        ),
      );
    }
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
          child: Row(children: cells),
        ),
        ?noteText,
      ],
    );
  }
}

// ---------------------------------------------------------------------------
// Compact

class _Compact extends ConsumerStatefulWidget {
  const _Compact({this.rail = false});

  /// The side rail holds the menu, the clock and the views: the top bar
  /// and the foot have none.
  final bool rail;

  @override
  ConsumerState<_Compact> createState() => _CompactState();
}

class _CompactState extends ConsumerState<_Compact>
    with SingleTickerProviderStateMixin {
  /// How far in from the left edge a swipe opens the drawer.
  static const edge = 20.0;

  late final _drawer = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 180),
  );

  @override
  void initState() {
    super.initState();
    ref.listenManual(drawerRequestProvider, (_, r) {
      switch (r?.$2) {
        case DrawerCommand.toggle:
          // By where it's heading: a drawer on its way shut opens again.
          switch (_drawer.status) {
            case AnimationStatus.forward || AnimationStatus.completed:
              _close();
            case AnimationStatus.reverse || AnimationStatus.dismissed:
              _open();
          }
        case DrawerCommand.close:
          if (_drawer.value > 0) _close();
        case null:
          break;
      }
    });
    // Back closes an open drawer: rebuild the PopScope when it opens or
    // shuts.
    _drawer.addStatusListener((_) {
      if (mounted) setState(() {});
    });
  }

  double get _drawerWidth {
    final w = MediaQuery.sizeOf(context).width;
    return w * 0.85 < 320 ? w * 0.85 : 320;
  }

  @override
  void dispose() {
    _drawer.dispose();
    super.dispose();
  }

  void _open() => _drawer.fling(velocity: 2);
  void _close() => _drawer.fling(velocity: -2);

  void _dragUpdate(DragUpdateDetails d) =>
      _drawer.value += d.primaryDelta! / _drawerWidth;

  void _dragEnd(DragEndDetails d) {
    final v = d.primaryVelocity ?? 0;
    if (v.abs() > 300) {
      v > 0 ? _open() : _close();
    } else {
      _drawer.value > 0.5 ? _open() : _close();
    }
  }

  /// The top bar. [short]: it also holds the running turn's clock and the
  /// CHAT / FILES / CANVAS switch (there's no bottom strip); the name
  /// truncates first.
  Widget _topBar(ShellPlace place, {required bool short}) {
    final c = SaiTheme.of(context).colors;
    final home = place.project == null;
    final shell = ref.read(shellProvider.notifier);
    final rail = widget.rail;
    final views = short && !rail
        ? Row(
            key: ShellKeys.headerViews,
            mainAxisSize: MainAxisSize.min,
            children: [
              for (final (i, v) in SaiView.numbered.indexed) ...[
                if (i > 0) const SizedBox(width: SaiSpace.xs),
                SaiChip(
                  label: v.label,
                  active: v == place.state.view,
                  onTap: () => shell.setView(v),
                ),
              ],
            ],
          )
        : null;
    return KeyedSubtree(
      key: ShellKeys.topBar,
      child: PaneRow(
        children: [
          if (!rail) ...[
            _MenuButton(onTap: _open),
            const SizedBox(width: SaiSpace.s),
          ],
          if (home) ...[
            SaiLabel('01/', color: c.accent),
            const SizedBox(width: SaiSpace.xs),
            const Expanded(child: SaiLabel('inbox')),
            _Link('machines', onTap: () => unawaited(showMachines(context))),
          ] else ...[
            _IconLink(
              SaiIcons.back,
              key: ShellKeys.back,
              label: 'Back to the inbox',
              onTap: shell.home,
            ),
            const SizedBox(width: SaiSpace.xs),
            const Expanded(child: _PlaceName()),
            const SizedBox(width: SaiSpace.s),
            if (short && !rail)
              _TurnClock(place: place)
            else if (!short)
              SaiLabel(place.state.view.label, color: c.accent),
          ],
          if (views != null) ...[const SizedBox(width: SaiSpace.s), views],
        ],
      ),
    );
  }

  Widget _body(ShellPlace place, Map<SaiView, ViewSlot> slots) {
    final s = place.state;
    if (s.view == SaiView.chat) {
      if (s.project == null) return const InboxList();
      if (s.chatId == null && !s.newChat) return const ProjectChats();
    }
    return slotOf(slots, s.view).content(context, place);
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final place = ref.watch(shellPlaceProvider);
    final slots = ref.watch(viewSlotsProvider);
    final shell = ref.read(shellProvider.notifier);
    final short = isShortLayout(MediaQuery.sizeOf(context));
    // The views are in the bottom strip, unless the header or the rail
    // has them.
    final strip = !short && !widget.rail;
    final s = place.state;
    // Who takes the home indicator: the strip (tall), the chat's composer
    // (short; its surface runs under it), or a safe area.
    final composer =
        s.view == SaiView.chat &&
        s.machineId != null &&
        (s.chatId != null || (s.newChat && s.project != null));
    final Widget body;
    if (strip) {
      body = RemoveSidePadding(
        bottom: true,
        child: SafeArea(top: false, bottom: false, child: _body(place, slots)),
      );
    } else {
      body = SafeArea(
        top: false,
        bottom: !composer,
        child: _body(place, slots),
      );
    }
    return PopScope(
      canPop: place.project == null && _drawer.value == 0,
      onPopInvokedWithResult: (didPop, _) {
        if (didPop) return;
        if (_drawer.value > 0) {
          _close();
        } else {
          shell.home();
        }
      },
      child: DisplayFeatureSubScreen(
        child: Stack(
          children: [
            Positioned.fill(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  SafeArea(bottom: false, child: _topBar(place, short: short)),
                  const Hairline(),
                  Expanded(child: body),
                  if (strip)
                    ViewBar(
                      key: ShellKeys.bottomStrip,
                      strip: true,
                      views: SaiView.values,
                      active: place.state.view,
                      onView: shell.setView,
                      machine: place.machine,
                    ),
                ],
              ),
            ),
            // The left-edge swipe.
            Positioned(
              left: 0,
              top: 0,
              bottom: 0,
              width: edge,
              child: GestureDetector(
                behavior: HitTestBehavior.translucent,
                onHorizontalDragUpdate: _dragUpdate,
                onHorizontalDragEnd: _dragEnd,
              ),
            ),
            Positioned.fill(
              child: AnimatedBuilder(
                animation: _drawer,
                builder: (context, _) {
                  final v = _drawer.value;
                  if (v == 0) return const SizedBox.shrink();
                  final w = _drawerWidth;
                  return Stack(
                    children: [
                      Positioned.fill(
                        child: GestureDetector(
                          onTap: _close,
                          onHorizontalDragUpdate: _dragUpdate,
                          onHorizontalDragEnd: _dragEnd,
                          child: ColoredBox(
                            color: t.colors.scrim.withValues(
                              alpha: t.colors.scrim.a * v,
                            ),
                          ),
                        ),
                      ),
                      Positioned(
                        left: -(1 - v) * w,
                        top: 0,
                        bottom: 0,
                        width: w,
                        child: GestureDetector(
                          onHorizontalDragUpdate: _dragUpdate,
                          onHorizontalDragEnd: _dragEnd,
                          child: _Drawer(onClose: _close, short: !strip),
                        ),
                      ),
                    ],
                  );
                },
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// The height an open drawer section above the last open one may take,
/// of a list area [height] tall holding [headers] headers and [open] open
/// sections: 40 % of what the headers leave, and never so much that the
/// last open section gets under three rows.
double drawerSectionCap(
  double height, {
  required int headers,
  required double headerHeight,
  required int open,
}) {
  const share = 0.4;
  const minLast = 3 * SaiKit.minTouch;
  final avail = math.max(0.0, height - headers * headerHeight);
  final above = open - 1;
  if (above <= 0) return avail;
  return math.max(0.0, math.min(avail * share, (avail - minLast) / above));
}

/// The compact drawer: projects, the project's chats, and its files.
class _Drawer extends ConsumerWidget {
  const _Drawer({required this.onClose, this.short = false});

  final VoidCallback onClose;

  /// The short layout: the views that are on the computer for now are
  /// listed here (there's no bottom strip).
  final bool short;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final place = ref.watch(shellPlaceProvider);
    final slots = ref.watch(viewSlotsProvider);
    final conns = [
      for (final m in ref.watch(connectionsProvider).machines)
        (m.id, m.machine.name),
    ];
    final inbox = ref.watch(inboxProvider);
    final shell = ref.read(shellProvider.notifier);
    final files = slotOf(slots, SaiView.files).list;
    final chosen = ref.watch(sectionsProvider);
    final sections = ref.read(sectionsProvider.notifier);
    final projectOpen = place.project != null;
    bool folded(ListSection s) =>
        Sections.collapsedIn(chosen, s, projectOpen: projectOpen);
    final projects = [
      for (final m in conns)
        for (final w in inbox.of(m.$1).sorted()) (m, w),
    ];
    final m = place.machineId;
    final chats = m == null || place.project == null
        ? null
        : inbox
              .of(m)
              .sorted()
              .where((w) => w.root == place.project)
              .firstOrNull
              ?.chats
              .length;
    final rootEntries = m == null || place.project == null
        ? null
        : ref
              .watch(fileTreeProvider(ProjectKey(m, place.project!)))
              .folder('')
              .entries
              ?.length;
    Widget body(ListSection s, {required bool shrink}) => switch (s) {
      ListSection.projects => ListView(
        padding: EdgeInsets.zero,
        shrinkWrap: shrink,
        children: [
          for (final (m, w) in projects)
            SaiRow(
              title: w.name,
              detail: m.$2,
              selected: place.machineId == m.$1 && place.project == w.root,
              onTap: () {
                shell.openProject(m.$1, w.root);
              },
            ),
        ],
      ),
      ListSection.chats => ProjectChats(onOpened: onClose, shrinkWrap: shrink),
      _ =>
        place.project == null || files == null
            ? Padding(
                padding: const EdgeInsets.all(SaiSpace.m),
                child: Text(
                  'Pick a project.',
                  style: t.body.copyWith(color: c.muted),
                ),
              )
            : files(context, place),
    };
    const order = [ListSection.projects, ListSection.chats, ListSection.files];
    final counts = {
      ListSection.projects: projects.length,
      ListSection.chats: chats,
      ListSection.files: rootEntries,
    };
    final open = order.where((s) => !folded(s)).toList();
    return DecoratedBox(
      key: ShellKeys.drawer,
      decoration: BoxDecoration(
        color: c.surface,
        border: Border(right: BorderSide(color: c.line)),
      ),
      child: SafeArea(
        right: false,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            // Open sections take what their rows need, up to [_Drawer.cap]
            // of the height each (scrolling inside); the last open one
            // takes the rest. A folded one is its header.
            Expanded(
              child: LayoutBuilder(
                builder: (context, box) {
                  final cap = drawerSectionCap(
                    box.maxHeight,
                    headers: order.length,
                    headerHeight: SectionHeader.heightOf(t),
                    open: open.length,
                  );
                  return Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      for (final s in order) ...[
                        SectionHeader(
                          key: ShellKeys.section(s.name),
                          label: s.name,
                          count: counts[s],
                          collapsed: folded(s),
                          onToggle: () =>
                              sections.toggle(s, projectOpen: projectOpen),
                        ),
                        if (!folded(s))
                          if (s == open.last)
                            Expanded(child: body(s, shrink: false))
                          else
                            ConstrainedBox(
                              key: ShellKeys.sectionBody(s.name),
                              constraints: BoxConstraints(maxHeight: cap),
                              child: body(s, shrink: true),
                            ),
                      ],
                    ],
                  );
                },
              ),
            ),
            if (short) ...[
              const Hairline(),
              Padding(
                padding: const EdgeInsets.symmetric(vertical: SaiSpace.xs),
                child: ViewBar(
                  views: [
                    for (final v in SaiView.values)
                      if (!SaiView.numbered.contains(v)) v,
                  ],
                  active: place.state.view,
                  machine: place.machine,
                  onView: (v) {
                    onClose();
                    shell.setView(v);
                  },
                ),
              ),
            ],
            const Hairline(),
            SaiRow(
              title: 'Machines',
              divider: false,
              onTap: () {
                onClose();
                unawaited(showMachines(context));
              },
            ),
          ],
        ),
      ),
    );
  }
}

/// The short top bar's spinner and elapsed time, while the open chat's
/// turn runs.
class _TurnClock extends ConsumerWidget {
  const _TurnClock({required this.place, this.vertical = false});

  final ShellPlace place;

  /// Spinner above the time (the side rail).
  final bool vertical;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final m = place.machineId;
    final id = place.chatId;
    if (m == null || id == null) return const SizedBox.shrink();
    final started = ref.watch(
      chatProvider(ChatKey(m, id)).select((s) => s.busy ? s.turnStart : null),
    );
    if (started == null) return const SizedBox.shrink();
    return HeaderClock(started: started, vertical: vertical);
  }
}

/// A chat pane header's agent and running turn, on a short window (the
/// chat has no status row there). Compact has its own top bar.
class _ChatStatus extends ConsumerWidget {
  const _ChatStatus({required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final m = place.machineId;
    final id = place.chatId;
    if (m == null || id == null) return const SizedBox.shrink();
    if (!isShortWindow(MediaQuery.sizeOf(context))) {
      return const SizedBox.shrink();
    }
    final c = SaiTheme.of(context).colors;
    final key = ChatKey(m, id);
    final provider = ref.watch(
      chatProvider(key).select((s) => s.header?.provider ?? ''),
    );
    final started = ref.watch(
      chatProvider(key).select((s) => s.busy ? s.turnStart : null),
    );
    return Row(
      key: ShellKeys.chatStatus,
      mainAxisSize: MainAxisSize.min,
      children: [
        const SizedBox(width: SaiSpace.s),
        SaiLabel(providerLabel(provider), color: c.accent),
        if (started != null) ...[
          const SizedBox(width: SaiSpace.s),
          HeaderClock(started: started),
        ],
        const SizedBox(width: SaiSpace.xs),
      ],
    );
  }
}

// ---------------------------------------------------------------------------
// Medium

class _Medium extends ConsumerWidget {
  const _Medium({this.hinge, this.rail = false});

  final Hinge? hinge;

  /// The side rail has the views: no strip in the list pane.
  final bool rail;

  static const listWidth = 320.0;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final place = ref.watch(shellPlaceProvider);
    final slots = ref.watch(viewSlotsProvider);
    final shell = ref.read(shellProvider.notifier);
    final view = place.state.view;
    final slot = slotOf(slots, view);
    final Widget list = view == SaiView.chat
        ? const InboxList()
        : place.project == null || slot.list == null
        ? const InboxList(chats: false)
        : slot.list!(context, place);
    return SplitPanes(
      hinge: hinge,
      startExtent: listWidth,
      start: SafeArea(
        child: Column(
          key: ShellKeys.listPane,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            PaneRow(
              children: [
                const Expanded(child: _PlaceName()),
                _Link(
                  'machines',
                  onTap: () => unawaited(showMachines(context)),
                ),
              ],
            ),
            // Only the views there are: at 320 dp the faint ones would
            // crowd the strip (compact and expanded still list them).
            if (!rail)
              ViewBar(
                strip: true,
                views: [
                  for (final v in SaiView.values)
                    if (v.availableOn(place.machine)) v,
                ],
                active: view,
                onView: shell.setView,
                machine: place.machine,
              ),
            const Hairline(),
            Expanded(child: list),
          ],
        ),
      ),
      end: SafeArea(
        child: Column(
          key: ShellKeys.contentPane,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            PaneRow(
              children: [
                SaiLabel(view.label, color: t.colors.accent),
                const SizedBox(width: SaiSpace.s),
                Expanded(
                  child: _ContentTitle(place: place, view: view),
                ),
                if (view == SaiView.chat) _ChatStatus(place: place),
                if (view == SaiView.chat && place.project != null)
                  _Link('new', onTap: shell.newChat, semantics: 'New chat'),
              ],
            ),
            const Hairline(),
            Expanded(child: slot.content(context, place)),
          ],
        ),
      ),
    );
  }
}

/// What a content pane shows, after its view label: the chat's title, the
/// file's path, the canvas's name.
class _ContentTitle extends StatelessWidget {
  const _ContentTitle({required this.place, required this.view});

  final ShellPlace place;
  final SaiView view;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final text = switch (view) {
      SaiView.chat => place.newChat ? 'New chat' : place.chat?.title,
      SaiView.files => place.file,
      SaiView.canvas => place.canvas,
      SaiView.git => place.gitPath,
      _ => null,
    };
    return Text(
      text ?? '',
      maxLines: 1,
      softWrap: false,
      overflow: TextOverflow.ellipsis,
      style: t.body.copyWith(color: t.colors.body),
    );
  }
}

// ---------------------------------------------------------------------------
// Expanded

class _Expanded extends ConsumerWidget {
  const _Expanded({this.hinge, this.rail = false});

  final Hinge? hinge;

  /// The side rail has the views: no centre tabs.
  final bool rail;

  static const sidebarWidth = 280.0;
  static const chatWidth = 380.0;

  static const centreViews = [
    SaiView.files,
    SaiView.canvas,
    SaiView.terminal,
    SaiView.git,
    SaiView.search,
  ];

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final place = ref.watch(shellPlaceProvider);
    final slots = ref.watch(viewSlotsProvider);
    final shell = ref.read(shellProvider.notifier);
    final centre = place.state.centre;
    final centreSlot = slotOf(slots, centre);
    final chatFront = place.state.view == SaiView.chat;
    final centreList = centreSlot.list;
    // Files and canvases fold apart.
    final listSection = switch (centre) {
      SaiView.canvas => ListSection.canvases,
      SaiView.terminal => ListSection.terminals,
      SaiView.git => ListSection.git,
      _ => ListSection.files,
    };
    final filesFolded = Sections.collapsedIn(
      ref.watch(sectionsProvider),
      listSection,
      projectOpen: true,
    );

    final sidebar = SizedBox(
      key: ShellKeys.sidebar,
      width: sidebarWidth,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          PaneRow(
            children: [
              const Expanded(child: _PlaceName()),
              _Link('machines', onTap: () => unawaited(showMachines(context))),
            ],
          ),
          const Hairline(),
          const Expanded(flex: 3, child: InboxList()),
          // The centre view's list (files, canvases), foldable like the
          // drawer's sections (files shares the drawer's FILES state).
          if (place.project != null && centreList != null) ...[
            const Hairline(),
            SectionHeader(
              key: ShellKeys.section(listSection.name),
              label: centre.label,
              collapsed: filesFolded,
              onToggle: () => ref
                  .read(sectionsProvider.notifier)
                  .toggle(listSection, projectOpen: true),
            ),
            if (!filesFolded)
              Expanded(flex: 2, child: centreList(context, place)),
          ],
        ],
      ),
    );

    final centrePane = Column(
      key: ShellKeys.centre,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (!rail) ...[
          ViewBar(
            key: ShellKeys.centreTabs,
            views: centreViews,
            active: centre,
            onView: shell.setView,
            machine: place.machine,
          ),
          const Hairline(),
        ],
        Expanded(child: centreSlot.content(context, place)),
      ],
    );

    final chatPane = Column(
      key: ShellKeys.chatPane,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        PaneRow(
          children: [
            SaiLabel('chat', color: chatFront ? c.accent : c.muted),
            const SizedBox(width: SaiSpace.s),
            Expanded(
              child: _ContentTitle(place: place, view: SaiView.chat),
            ),
            _ChatStatus(place: place),
            if (place.project != null)
              _Link('new', onTap: shell.newChat, semantics: 'New chat'),
          ],
        ),
        const Hairline(),
        Expanded(child: slotOf(slots, SaiView.chat).content(context, place)),
      ],
    );

    if (hinge case final h?) {
      return SplitPanes(
        hinge: h,
        startExtent: 0,
        start: SafeArea(
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              sidebar,
              const Hairline(vertical: true),
              Expanded(child: centrePane),
            ],
          ),
        ),
        end: SafeArea(child: chatPane),
      );
    }
    return SafeArea(
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          sidebar,
          const Hairline(vertical: true),
          Expanded(child: centrePane),
          const Hairline(vertical: true),
          SizedBox(width: chatWidth, child: chatPane),
        ],
      ),
    );
  }
}
