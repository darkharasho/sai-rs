import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../chat/chat_screen.dart';
import '../files/files_slots.dart';
import '../git/git_view.dart';
import '../inbox/inbox_data.dart';
import '../kit/kit.dart';
import '../link/connections.dart';
import '../link/link_api.dart';
import '../search/search_view.dart';
import '../terminal/term_slots.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'shell_state.dart';

/// The views the shell switches between.
enum SaiView {
  chat('chat', 'Chat'),
  files('files', 'Files'),
  canvas('canvas', 'Canvas'),
  terminal('terminal', 'Terminal'),
  git('git', 'Git'),
  search('search', 'Search');

  const SaiView(this.label, this.title);

  /// The tab and strip label (shown uppercase).
  final String label;
  final String title;

  /// Terminal, git and search are on the computer for now (phase 2b).
  bool get available => switch (this) {
    chat || files || canvas => true,
    terminal || git || search => false,
  };

  /// What a disabled view says when tapped.
  String get unavailableNote => '$title is on the computer for now.';

  /// The feature a computer must list for this view, for views that
  /// come with the computer rather than the app.
  String? get feature => switch (this) {
    terminal => 'term',
    git => 'git',
    search => 'search',
    _ => null,
  };

  /// What an update would let the phone do, for [noteOn].
  String get _updateWhat => switch (this) {
    git => 'use git',
    search => 'search the project',
    _ => 'use the ${title.toLowerCase()}',
  };

  /// Shown at a place on [machine]: always for [available] views, and
  /// for the others when the computer serves them.
  bool availableOn(MachineConnection? machine) {
    if (available) return true;
    final f = feature;
    return f != null && (machine?.features?.contains(f) ?? false);
  }

  /// What the view says when tapped while not [availableOn] [machine].
  String noteOn(MachineConnection? machine) {
    final f = feature;
    if (f != null && machine != null && machine.lacks(f)) {
      return machine.updateNote(_updateWhat);
    }
    return unavailableNote;
  }

  /// ⌘1–3.
  static const numbered = [chat, files, canvas];
}

/// Everything a view needs to know about where the user is.
@immutable
class ShellPlace {
  const ShellPlace({required this.state, this.machine, this.workspace});

  final ShellState state;

  /// The computer, while it is paired.
  final MachineConnection? machine;

  /// The project as the computer last listed it (null on the inbox, or
  /// before the list arrives).
  final Workspace? workspace;

  /// The live link to the computer, while connected or reconnecting.
  LinkHandle? get link => machine?.link;
  String? get machineId => state.machineId;
  String? get project => state.project;
  String? get chatId => state.chatId;
  bool get newChat => state.newChat;
  String? get file => state.file;
  String? get canvas => state.canvas;
  String? get terminal => state.terminal;
  String? get gitPath => state.gitPath;
  bool get gitStaged => state.gitStaged;

  /// The open chat as the computer lists it.
  ChatSummary? get chat {
    for (final c in workspace?.chats ?? const <ChatSummary>[]) {
      if (c.id == state.chatId) return c;
    }
    return null;
  }

  /// `machine / project` for the top bar and pane headers.
  String get name {
    final p = state.project;
    if (p == null) return 'sai-rs';
    final w =
        workspace?.name ??
        p.split('/').lastWhere((s) => s.isNotEmpty, orElse: () => p);
    final m = machine?.machine.name;
    return m == null ? w : '$m / $w';
  }
}

final shellPlaceProvider = Provider<ShellPlace>((ref) {
  final s = ref.watch(shellProvider);
  final id = s.machineId;
  if (id == null) return ShellPlace(state: s);
  final m = ref.watch(connectionsProvider).of(id);
  Workspace? ws;
  for (final w in ref.watch(inboxProvider).of(id).workspaces) {
    if (w.root == s.project) ws = w;
  }
  return ShellPlace(state: s, machine: m, workspace: ws);
});

/// Builds a view's part for the current place.
typedef SlotBuilder = Widget Function(BuildContext context, ShellPlace place);

/// What a view puts into the shell. Every layout asks the same slot:
///
/// - [content]: the view itself. Compact shows it full screen, medium in
///   the content pane, expanded in the centre (files, canvas) or the chat
///   pane (chat).
/// - [list]: the view's own list (the file tree, the canvases), for the
///   medium list pane, the compact drawer's section and the expanded
///   sidebar. Null for chat, whose list is the inbox.
///
/// Rules for slot widgets:
///
/// - Don't subscribe to `workspaces` or `notify`: the inbox owns them (a
///   second subscription on the same link replaces the inbox's). Read
///   [inboxProvider] or [ShellPlace.workspace] instead.
/// - Slot widgets are rebuilt from scratch when the layout changes
///   (rotating, unfolding, resizing a split): keep drafts, scroll
///   positions and open subscriptions in providers keyed by the place,
///   not in widget state.
@immutable
class ViewSlot {
  const ViewSlot({required this.content, this.list});

  final SlotBuilder content;
  final SlotBuilder? list;
}

/// The views' slots: chat is `lib/chat`, files and canvases `lib/files`,
/// terminals `lib/terminal`, git `lib/git` and search `lib/search`.
final viewSlotsProvider = Provider<Map<SaiView, ViewSlot>>(
  (ref) => {
    SaiView.chat: ViewSlot(content: (context, place) => ChatSlot(place: place)),
    SaiView.files: ViewSlot(
      content: (context, place) => FilesSlot(place: place),
      list: (context, place) => FilesListSlot(place: place),
    ),
    SaiView.canvas: ViewSlot(
      content: (context, place) => CanvasSlot(place: place),
      list: (context, place) => CanvasListSlot(place: place),
    ),
    SaiView.terminal: ViewSlot(
      content: (context, place) => TerminalSlot(place: place),
      list: (context, place) => TerminalListSlot(place: place),
    ),
    SaiView.git: ViewSlot(
      content: (context, place) => GitSlot(place: place),
      list: (context, place) => GitListSlot(place: place),
    ),
    SaiView.search: ViewSlot(
      content: (context, place) => SearchSlot(place: place),
    ),
  },
);

/// A view that hasn't landed yet: its name and what it would show.
class SlotPlaceholder extends StatelessWidget {
  const SlotPlaceholder({
    super.key,
    required this.view,
    required this.empty,
    this.title,
    this.ready = false,
    this.list = false,
  });

  final SaiView view;

  /// Shown when nothing is picked.
  final String empty;

  /// The picked chat, file or canvas.
  final String? title;
  final bool ready;

  /// The list part of the slot rather than its content.
  final bool list;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return KeyedSubtree(
      key: ValueKey('slot-${view.name}${list ? '-list' : ''}'),
      child: Padding(
        padding: const EdgeInsets.all(SaiSpace.m),
        child: Align(
          alignment: list ? Alignment.topLeft : Alignment.center,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: list
                ? CrossAxisAlignment.start
                : CrossAxisAlignment.center,
            children: [
              if (ready && title != null) ...[
                Text(
                  title!,
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                  textAlign: TextAlign.center,
                  style: t.body,
                ),
                const SizedBox(height: SaiSpace.xs),
                Text(
                  '${view.title} opens here.',
                  style: t.caption.copyWith(color: t.colors.faint),
                ),
              ] else
                Text(empty, style: t.body.copyWith(color: t.colors.muted)),
            ],
          ),
        ),
      ),
    );
  }
}

/// A view's slot, or a bare placeholder for one that has none.
ViewSlot slotOf(Map<SaiView, ViewSlot> slots, SaiView view) =>
    slots[view] ??
    ViewSlot(
      content: (context, place) =>
          SlotPlaceholder(view: view, empty: view.unavailableNote),
    );

/// A header-height row with the side padding panes use, so titles line
/// up across panes and layouts.
class PaneRow extends StatelessWidget {
  const PaneRow({super.key, required this.children});

  final List<Widget> children;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    // At least a touch target tall, so its links are easy to hit and
    // headers line up with tab rows across panes.
    final h = t.type.row + SaiSpace.s;
    return SizedBox(
      height: h > SaiKit.minTouch ? h : SaiKit.minTouch,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
        child: Row(children: children),
      ),
    );
  }
}
