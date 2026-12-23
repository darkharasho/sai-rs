import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../files/unsent_store.dart';
import '../kit/kit.dart';
import '../layout/shell_state.dart';
import '../layout/views.dart';
import '../link/connections.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'inbox_data.dart';

/// The label and colour of a connection state.
(String, Color) connStateLook(ConnState s, SaiColors c) => switch (s) {
  ConnState.connecting => ('connecting', c.muted),
  ConnState.lan => ('lan', c.green),
  ConnState.relay => ('relay', c.accent),
  ConnState.offline => ('offline', c.faint),
  ConnState.notPaired => ('not paired', c.red),
};

/// A computer's connection state and path: `LAN`, `RELAY`, `OFFLINE`…
/// in a hairline box.
class ConnTag extends StatelessWidget {
  const ConnTag(this.state, {super.key});

  final ConnState state;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    final (label, color) = connStateLook(state, c);
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border.all(color: state == ConnState.offline ? c.line : color),
        borderRadius: BorderRadius.circular(SaiSpace.radius),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: SaiSpace.xs),
        child: SaiLabel(label, color: color),
      ),
    );
  }
}

/// A chat's status as a dot: amber while working, red while it waits on
/// the user, muted for background work, a hollow ring when idle.
class StatusDot extends StatelessWidget {
  const StatusDot({super.key, required this.status, this.pending = false});

  final String status;
  final bool pending;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    final Color? fill = pending
        ? c.red
        : switch (status) {
            'working' => c.accent,
            'waiting' => c.red,
            'background' => c.muted,
            _ => null,
          };
    return SizedBox.square(
      dimension: 7,
      child: DecoratedBox(
        decoration: BoxDecoration(
          shape: BoxShape.circle,
          color: fill,
          border: fill == null ? Border.all(color: c.faint) : null,
        ),
      ),
    );
  }
}

/// The inbox: every paired computer with its connection state, its
/// projects (from `workspaces`) and their chats. Computers, projects and
/// chats with an open approval or question come first.
///
/// [onOpened] runs after a chat or project was picked (to close a drawer
/// or a sheet).
class InboxList extends ConsumerWidget {
  const InboxList({
    super.key,
    this.onOpened,
    this.chats = true,
    this.shrinkWrap = false,
  });

  final VoidCallback? onOpened;

  /// Size to the content (inside a sheet).
  final bool shrinkWrap;

  /// List each project's chats; false lists projects only (the switcher).
  final bool chats;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final conns = ref.watch(connectionsProvider);
    final inbox = ref.watch(inboxProvider);
    final place = ref.watch(shellProvider);
    final shell = ref.read(shellProvider.notifier);

    if (conns.machines.isEmpty) {
      return Padding(
        padding: const EdgeInsets.all(SaiSpace.m),
        child: Text(
          !conns.loaded
              ? ''
              : conns.loadFailed
              ? "Couldn't read paired computers."
              : 'No paired computers yet.',
          style: t.body.copyWith(color: t.colors.muted),
        ),
      );
    }

    final machines = [...conns.machines];
    final pendingFirst = [
      ...machines.where((m) => inbox.of(m.id).anyPending),
      ...machines.where((m) => !inbox.of(m.id).anyPending),
    ];

    return ListView(
      padding: EdgeInsets.zero,
      shrinkWrap: shrinkWrap,
      children: [
        for (final m in pendingFirst)
          ..._machine(context, m, inbox.of(m.id), place, shell),
      ],
    );
  }

  List<Widget> _machine(
    BuildContext context,
    MachineConnection m,
    MachineFeed feed,
    ShellState place,
    Shell shell,
  ) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final name = m.machine.name;
    final note = switch (m.state) {
      ConnState.notPaired => '$name removed this device. Pair again.',
      ConnState.offline when !feed.received => "Can't reach $name right now.",
      ConnState.connecting when !feed.received => 'Connecting…',
      _ when feed.received && feed.workspaces.isEmpty => 'No open projects.',
      _ => null,
    };
    void opened() => onOpened?.call();
    return [
      DecoratedBox(
        decoration: BoxDecoration(
          color: c.surface,
          border: Border(bottom: BorderSide(color: c.line)),
        ),
        child: PaneRow(
          children: [
            Expanded(
              child: Text(
                name,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: t.body.copyWith(
                  color: c.fg,
                  fontWeight: FontWeight.bold,
                ),
              ),
            ),
            const SizedBox(width: SaiSpace.s),
            ConnTag(m.state),
          ],
        ),
      ),
      if (note != null)
        Padding(
          padding: const EdgeInsets.fromLTRB(
            SaiSpace.m,
            SaiSpace.s,
            SaiSpace.m,
            SaiSpace.s,
          ),
          child: Text(
            note,
            style: t.body.copyWith(
              color: m.state == ConnState.notPaired ? c.red : c.muted,
            ),
          ),
        ),
      if (chats) UnsentNotes(machineId: m.id, onOpened: opened),
      for (final w in feed.sorted()) ...[
        if (chats)
          _ProjectHeader(
            key: ValueKey('project-${m.id}-${w.root}'),
            workspace: w,
            selected: place.machineId == m.id && place.project == w.root,
            onTap: () {
              shell.openProject(m.id, w.root);
              opened();
            },
          )
        else
          SaiRow(
            key: ValueKey('project-${m.id}-${w.root}'),
            title: w.name,
            selected: place.machineId == m.id && place.project == w.root,
            trailing: feed.projectPending(w)
                ? SaiLabel('needs you', color: c.red)
                : null,
            onTap: () {
              shell.openProject(m.id, w.root);
              opened();
            },
          ),
        if (chats)
          for (final chat in w.chats)
            ChatRow(
              key: ValueKey('chat-${m.id}-${chat.id}'),
              chat: chat,
              notice: feed.pendingOf(chat),
              selected:
                  place.machineId == m.id &&
                  place.project == w.root &&
                  place.chatId == chat.id,
              onTap: () {
                shell.openChat(m.id, w.root, chat.id);
                opened();
              },
            ),
      ],
    ];
  }
}

/// Files of computer [machineId] with edits kept on the phone that
/// hadn't reached it: "Unsent edits in `file` — open", which opens the
/// file (and so brings them back).
class UnsentNotes extends ConsumerWidget {
  const UnsentNotes({super.key, required this.machineId, this.onOpened});

  final String machineId;
  final VoidCallback? onOpened;

  static ValueKey<String> keyOf(String machineId, UnsentEntry e) =>
      ValueKey('unsent-$machineId-${e.root}-${e.path}');

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final entries = {
      ...?ref.watch(unsentEntriesProvider(machineId)).value,
    }.toList()..sort((a, b) => a.path.compareTo(b.path));
    if (entries.isEmpty) return const SizedBox.shrink();
    final c = SaiTheme.of(context).colors;
    final shell = ref.read(shellProvider.notifier);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        for (final e in entries)
          SaiRow(
            key: keyOf(machineId, e),
            title: 'Unsent edits in ${e.path}',
            trailing: SaiLabel('open', color: c.accent),
            onTap: () {
              shell.openProject(machineId, e.root);
              shell.openFile(e.path);
              onOpened?.call();
            },
          ),
      ],
    );
  }
}

/// A project's header in the inbox: its name as a label and its root,
/// faint.
class _ProjectHeader extends StatelessWidget {
  const _ProjectHeader({
    super.key,
    required this.workspace,
    required this.selected,
    required this.onTap,
  });

  final Workspace workspace;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return SaiPressable(
      onTap: onTap,
      button: false,
      selected: selected,
      builder: (context, pressed) => DecoratedBox(
        decoration: BoxDecoration(
          color: pressed ? c.highlight : null,
          border: Border(bottom: BorderSide(color: c.line)),
        ),
        child: SizedBox(
          height: SaiKit.minTouch,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
            child: Row(
              children: [
                // A long name truncates too, before the root.
                Flexible(
                  flex: 2,
                  child: SaiLabel(
                    workspace.name,
                    color: selected ? c.accent : c.muted,
                  ),
                ),
                const SizedBox(width: SaiSpace.s),
                Expanded(
                  child: Text(
                    workspace.root,
                    maxLines: 1,
                    softWrap: false,
                    overflow: TextOverflow.ellipsis,
                    style: t.caption.copyWith(color: c.faint),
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

/// One chat: its status dot, title and state; an open approval or
/// question also shows what it asks.
class ChatRow extends StatelessWidget {
  const ChatRow({
    super.key,
    required this.chat,
    required this.onTap,
    this.notice,
    this.selected = false,
    this.indent = SaiSpace.l,
  });

  final ChatSummary chat;
  final Notice? notice;
  final bool selected;
  final VoidCallback onTap;

  /// Extra left padding (chats sit under their project in the inbox).
  final double indent;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final notice = this.notice;
    final (String? tag, Color tagColor) = notice != null
        ? (notice.kind.name, c.red)
        : switch (chat.status) {
            'idle' => (null, c.faint),
            'working' => ('working', c.accent),
            'waiting' => ('waiting', c.red),
            'background' => ('background', c.muted),
            final other => (other, c.muted),
          };
    return SaiPressable(
      onTap: onTap,
      button: false,
      selected: selected,
      builder: (context, pressed) => DecoratedBox(
        decoration: BoxDecoration(
          color: selected || pressed ? c.highlight : null,
          border: Border(
            left: BorderSide(
              color: selected ? c.accent : const Color(0x00000000),
              width: 2,
            ),
            bottom: BorderSide(color: c.line),
          ),
        ),
        child: Padding(
          // One line fills the touch height exactly.
          padding: EdgeInsets.fromLTRB(
            SaiSpace.m + indent,
            (SaiKit.minTouch - t.type.bodyLine) / 2,
            SaiSpace.m,
            (SaiKit.minTouch - t.type.bodyLine) / 2,
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Row(
                children: [
                  StatusDot(status: chat.status, pending: notice != null),
                  const SizedBox(width: SaiSpace.s),
                  Expanded(
                    child: Text(
                      chat.title,
                      maxLines: 1,
                      softWrap: false,
                      overflow: TextOverflow.ellipsis,
                      style: t.body.copyWith(color: selected ? c.fg : c.body),
                    ),
                  ),
                  if (tag != null) ...[
                    const SizedBox(width: SaiSpace.s),
                    SaiLabel(tag, color: tagColor),
                  ],
                ],
              ),
              if (notice != null && notice.message.isNotEmpty)
                Padding(
                  padding: const EdgeInsets.only(
                    left: 7 + SaiSpace.s,
                    top: SaiSpace.xxs,
                  ),
                  child: Text(
                    notice.message,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: t.caption.copyWith(color: c.muted),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// The chats of the project in front, pending first, with New chat: the
/// compact chat view before a chat is open, and the drawer's chats.
class ProjectChats extends ConsumerWidget {
  const ProjectChats({super.key, this.onOpened, this.shrinkWrap = false});

  final VoidCallback? onOpened;
  final bool shrinkWrap;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final place = ref.watch(shellProvider);
    final shell = ref.read(shellProvider.notifier);
    final id = place.machineId;
    final root = place.project;
    if (id == null || root == null) {
      return Padding(
        padding: const EdgeInsets.all(SaiSpace.m),
        child: Text(
          'Pick a project.',
          style: t.body.copyWith(color: t.colors.muted),
        ),
      );
    }
    final feed = ref.watch(inboxProvider).of(id);
    final w = feed.sorted().where((w) => w.root == root).firstOrNull;
    return ListView(
      padding: EdgeInsets.zero,
      shrinkWrap: shrinkWrap,
      children: [
        SaiRow(
          title: 'New chat',
          leading: SaiIcon(SaiIcons.plus, color: t.colors.accent),
          selected: place.newChat,
          onTap: () {
            shell.newChat();
            onOpened?.call();
          },
        ),
        for (final chat in w?.chats ?? const <ChatSummary>[])
          ChatRow(
            chat: chat,
            notice: feed.pendingOf(chat),
            selected: place.chatId == chat.id,
            indent: 0,
            onTap: () {
              shell.openChat(id, root, chat.id);
              onOpened?.call();
            },
          ),
      ],
    );
  }
}
