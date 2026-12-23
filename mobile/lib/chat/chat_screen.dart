import 'dart:async';
import 'dart:math' as math;

import 'package:cupertino_ui/cupertino_ui.dart'
    show cupertinoTextSelectionHandleControls;
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../kit/kit.dart';
import '../layout/views.dart';
import '../link/connections.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'cards.dart';
import 'chat_data.dart';
import 'transcript.dart';

export 'cards.dart' show ChatKeys;

/// The chat view's slot content: the open chat, a new chat, or what to
/// pick.
class ChatSlot extends StatelessWidget {
  const ChatSlot({super.key, required this.place});

  final ShellPlace place;

  @override
  Widget build(BuildContext context) {
    final machine = place.machineId;
    final project = place.project;
    final chatId = place.chatId;
    final Widget child;
    if (machine != null && chatId != null) {
      child = ChatScreen(
        key: ValueKey('chat-$machine-$chatId'),
        chat: ChatKey(machine, chatId),
      );
    } else if (machine != null && project != null && place.newChat) {
      child = NewChatScreen(
        key: ValueKey('new-chat-$machine-$project'),
        project: ProjectKey(machine, project),
        name: place.workspace?.name,
      );
    } else {
      return SlotPlaceholder(
        view: SaiView.chat,
        empty: project == null
            ? 'Pick a chat.'
            : 'Pick a chat or start a new one.',
      );
    }
    return KeyedSubtree(key: const ValueKey('slot-chat'), child: child);
  }
}

/// Pads its child up by however much of it the keyboard covers, so the
/// composer stays above it whatever sits below the slot (the compact
/// bottom strip, safe areas).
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
    // Measured after layout: where this box ends on screen.
    MediaQuery.viewInsetsOf(context);
    WidgetsBinding.instance.addPostFrameCallback((_) => _measure());
    return Padding(
      padding: EdgeInsets.only(bottom: _pad),
      child: widget.child,
    );
  }
}

/// A row under the pane header: the agent and the chat's state.
class _StatusRow extends StatelessWidget {
  const _StatusRow({required this.children});

  final List<Widget> children;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: t.colors.line)),
      ),
      child: SizedBox(
        height: t.type.row,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
          child: Row(children: children),
        ),
      ),
    );
  }
}

/// An open chat: its transcript, newest at the bottom, and the composer.
class ChatScreen extends ConsumerStatefulWidget {
  const ChatScreen({super.key, required this.chat});

  final ChatKey chat;

  @override
  ConsumerState<ChatScreen> createState() => _ChatScreenState();
}

class _ChatScreenState extends ConsumerState<ChatScreen> {
  late final ScrollController _scroll;
  late final ChatController _ctl;

  @override
  void initState() {
    super.initState();
    _ctl = ref.read(chatProvider(widget.chat).notifier);
    _scroll = ScrollController(initialScrollOffset: _ctl.scrollOffset);
  }

  @override
  void dispose() {
    _scroll.dispose();
    super.dispose();
  }

  /// Scrolled near the oldest item shown: fetch earlier ones.
  bool _onScroll(ScrollNotification n) {
    if (n.depth != 0) return false;
    _ctl.scrollOffset = n.metrics.pixels;
    if (n.metrics.extentAfter < 300) unawaited(_ctl.pageBack());
    return false;
  }

  /// Back to the newest item (the composer was focused).
  void _toBottom() {
    if (_scroll.hasClients && _scroll.offset > 0) {
      unawaited(
        _scroll.animateTo(
          0,
          duration: const Duration(milliseconds: 200),
          curve: Curves.easeOut,
        ),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final chat = ref.watch(chatProvider(widget.chat));
    final ctl = ref.read(chatProvider(widget.chat).notifier);
    // An older sai-rs can't take a queued message back (`chat_unqueue`).
    final canUnqueue =
        !(ref
                .watch(
                  connectionsProvider.select(
                    (c) => c.of(widget.chat.machineId),
                  ),
                )
                ?.lacks('chat_unqueue') ??
            false);
    final items = chat.items;
    final provider = providerLabel(chat.header?.provider ?? '');
    // A list shorter than the screen can't be scrolled to its top: page
    // back now.
    if (chat.loaded &&
        chat.firstIndex > 0 &&
        !chat.paging &&
        !chat.pagingStopped) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted &&
            _scroll.hasClients &&
            _scroll.position.maxScrollExtent <= 0) {
          unawaited(ctl.pageBack());
        }
      });
    }
    final Widget body;
    if (chat.gone) {
      body = _Note("This chat isn't on the computer any more.");
    } else if (!chat.loaded) {
      body = _Note(chat.offline ? 'Waiting for the computer…' : 'Loading…');
    } else {
      body = NotificationListener<ScrollNotification>(
        onNotification: _onScroll,
        child: SelectableRegion(
          selectionControls: _touch
              ? cupertinoTextSelectionHandleControls
              : emptyTextSelectionControls,
          contextMenuBuilder: (context, state) => SaiSelectionMenu.of(state),
          child: ListView.builder(
            key: ChatKeys.transcript,
            controller: _scroll,
            reverse: true,
            padding: const EdgeInsets.only(bottom: SaiSpace.m),
            itemCount: items.length + 1,
            itemBuilder: (context, i) {
              if (i == items.length) {
                return _Top(
                  paging: chat.paging,
                  first: chat.firstIndex == 0,
                  stopped: chat.pagingStopped,
                  onRetry: ctl.retryPaging,
                );
              }
              final ix = items.length - 1 - i;
              return ChatItemView(
                key: ValueKey(chat.firstIndex + ix),
                item: items[ix],
                index: chat.firstIndex + ix,
                chat: chat,
                controller: ctl,
                speaker: _speaks(items, ix) ? provider : null,
              );
            },
          ),
        ),
      );
    }
    return _AboveKeyboard(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          _StatusRow(
            children: [
              SaiLabel(provider, color: c.accent),
              const Spacer(),
              if (chat.reconnecting)
                Text(
                  'Reconnecting…',
                  style: t.caption.copyWith(color: c.yellow),
                )
              else if (chat.working)
                SaiLabel('working', color: c.accent)
              else if (chat.loaded)
                SaiLabel('idle', color: c.faint),
            ],
          ),
          Expanded(child: body),
          _Composer(
            draftKey: '${widget.chat.machineId}|${widget.chat.chatId}',
            working: chat.working,
            sending: chat.sending,
            error: chat.sendError,
            queued: chat.queued,
            onSend: ctl.send,
            onStop: chat.working ? ctl.interrupt : null,
            onUnqueue: canUnqueue ? ctl.unqueue : null,
            onFocus: _toBottom,
            enabled: chat.loaded && !chat.gone,
          ),
        ],
      ),
    );
  }

  /// An assistant reply names its agent once per turn: not again after
  /// another reply with only thinking and tools between.
  static bool _speaks(List<Item> items, int ix) {
    if (items[ix] is! AssistantItem) return false;
    for (var i = ix - 1; i >= 0; i--) {
      final it = items[i];
      if (it is ThinkingItem || it is ToolItem) continue;
      return it is! AssistantItem;
    }
    return true;
  }
}

bool get _touch => switch (defaultTargetPlatform) {
  TargetPlatform.iOS || TargetPlatform.android => true,
  _ => false,
};

class _Note extends StatelessWidget {
  const _Note(this.text);

  final String text;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(SaiSpace.m),
        child: Text(
          text,
          textAlign: TextAlign.center,
          style: t.body.copyWith(color: t.colors.muted),
        ),
      ),
    );
  }
}

/// Above the oldest item: loading older ones, or the start of the chat.
class _Top extends StatelessWidget {
  const _Top({
    required this.paging,
    required this.first,
    required this.stopped,
    required this.onRetry,
  });

  final bool paging;
  final bool first;

  /// Paging stopped (an empty page or a failure): tap to try again.
  final bool stopped;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    if (stopped && !first) {
      return Center(
        child: SaiPressable(
          key: ChatKeys.pageRetry,
          onTap: onRetry,
          builder: (context, pressed) => Padding(
            padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
            child: SaiLabel('load earlier', color: pressed ? c.fg : c.accent),
          ),
        ),
      );
    }
    return Padding(
      padding: const EdgeInsets.all(SaiSpace.m),
      child: Center(
        child: SaiLabel(
          paging
              ? 'loading earlier'
              : first
              ? 'start of chat'
              : 'scroll for earlier',
          color: c.faint,
        ),
      ),
    );
  }
}

/// The message box: queued messages above it, then the field with STOP
/// (while working) and SEND (QUEUE while working).
class _Composer extends ConsumerStatefulWidget {
  const _Composer({
    required this.draftKey,
    required this.working,
    required this.sending,
    required this.queued,
    required this.onSend,
    this.onStop,
    this.onUnqueue,
    this.onFocus,
    this.error,
    this.enabled = true,
    this.header,
  });

  final String draftKey;
  final bool working;
  final bool sending;
  final List<String> queued;
  final String? error;
  final bool enabled;

  /// True once sent: the box is cleared.
  final Future<bool> Function(String text) onSend;
  final Future<void> Function()? onStop;
  final Future<void> Function(int index)? onUnqueue;
  final VoidCallback? onFocus;

  /// Above the field (the new chat's pickers).
  final Widget? header;

  @override
  ConsumerState<_Composer> createState() => _ComposerState();
}

class _ComposerState extends ConsumerState<_Composer> {
  late final TextEditingController _text;
  final _focus = FocusNode();

  @override
  void initState() {
    super.initState();
    final drafts = ref.read(draftsProvider);
    _text = TextEditingController(text: drafts[widget.draftKey] ?? '');
    _text.addListener(() => drafts[widget.draftKey] = _text.text);
    _focus.addListener(() {
      if (_focus.hasFocus) widget.onFocus?.call();
    });
  }

  @override
  void dispose() {
    _text.dispose();
    _focus.dispose();
    super.dispose();
  }

  Future<void> _send() async {
    final text = _text.text;
    if (text.trim().isEmpty) return;
    if (await widget.onSend(text) && mounted) {
      // Only what was sent: a word typed meanwhile stays.
      if (_text.text == text) _text.clear();
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.surface,
        border: Border(top: BorderSide(color: c.line)),
      ),
      child: Padding(
        padding: const EdgeInsets.all(SaiSpace.s),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            ?widget.header,
            for (var i = 0; i < widget.queued.length; i++)
              _QueuedRow(
                text: widget.queued[i],
                onRemove: widget.onUnqueue == null
                    ? null
                    : () => widget.onUnqueue!(i),
                removeKey: ChatKeys.unqueue(i),
              ),
            if (widget.error case final e?)
              Padding(
                padding: const EdgeInsets.only(bottom: SaiSpace.xs),
                child: Text(e, style: t.caption.copyWith(color: c.red)),
              ),
            Row(
              crossAxisAlignment: CrossAxisAlignment.end,
              children: [
                Expanded(
                  child: ConstrainedBox(
                    constraints: const BoxConstraints(maxHeight: 160),
                    child: SaiTextField(
                      key: ChatKeys.composer,
                      controller: _text,
                      focusNode: _focus,
                      placeholder: widget.working
                          ? 'Queue a message'
                          : 'Message',
                      maxLines: null,
                      textCapitalization: TextCapitalization.sentences,
                    ),
                  ),
                ),
                if (widget.onStop case final stop?) ...[
                  const SizedBox(width: SaiSpace.xs),
                  KeyedSubtree(
                    key: ChatKeys.stop,
                    child: SaiButton(
                      label: 'Stop',
                      tone: SaiTone.danger,
                      onPressed: () => unawaited(stop()),
                    ),
                  ),
                ],
                const SizedBox(width: SaiSpace.xs),
                KeyedSubtree(
                  key: ChatKeys.send,
                  child: SaiButton(
                    label: widget.working ? 'Queue' : 'Send',
                    haptic: true,
                    onPressed: widget.enabled && !widget.sending
                        ? () => unawaited(_send())
                        : null,
                  ),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

class _QueuedRow extends StatelessWidget {
  const _QueuedRow({
    required this.text,
    required this.onRemove,
    required this.removeKey,
  });

  final String text;
  final VoidCallback? onRemove;
  final Key removeKey;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return Padding(
      padding: const EdgeInsets.only(bottom: SaiSpace.xs),
      child: Row(
        children: [
          SaiLabel('queued', color: c.accent),
          const SizedBox(width: SaiSpace.s),
          Expanded(
            child: Text(
              text,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: t.body.copyWith(color: c.muted),
            ),
          ),
          // Hidden when the computer can't take it back (older sai-rs).
          if (onRemove != null)
            SaiPressable(
              key: removeKey,
              onTap: onRemove,
              label: 'Remove from the queue',
              builder: (context, pressed) => SizedBox(
                width: SaiKit.minTouch,
                child: Center(
                  child: Text(
                    '×',
                    style: t.body.copyWith(color: pressed ? c.fg : c.faint),
                  ),
                ),
              ),
            )
          else
            const SizedBox(height: SaiKit.minTouch),
        ],
      ),
    );
  }
}

/// A new chat: pick the agent and the approval mode, write the first
/// message.
class NewChatScreen extends ConsumerWidget {
  const NewChatScreen({super.key, required this.project, this.name});

  final ProjectKey project;
  final String? name;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final s = ref.watch(newChatProvider(project));
    final ctl = ref.read(newChatProvider(project).notifier);
    final where =
        name ??
        project.project
            .split('/')
            .lastWhere((p) => p.isNotEmpty, orElse: () => '/');
    Widget pickers(
      String label,
      List<String> values,
      String on,
      void Function(String) set,
    ) => Padding(
      padding: const EdgeInsets.only(bottom: SaiSpace.xs),
      child: Row(
        children: [
          SizedBox(width: 84, child: SaiLabel(label)),
          Expanded(
            child: Wrap(
              spacing: SaiSpace.xs,
              children: [
                for (final v in values)
                  SaiChip(
                    label: v,
                    active: v == on,
                    onTap: s.sending ? null : () => set(v),
                  ),
              ],
            ),
          ),
        ],
      ),
    );
    return _AboveKeyboard(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          _StatusRow(
            children: [
              SaiLabel('new chat', color: c.accent),
              const SizedBox(width: SaiSpace.s),
              Expanded(
                child: Text(
                  where,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: t.caption.copyWith(color: c.muted),
                ),
              ),
            ],
          ),
          Expanded(
            child: _Note(
              s.sending ? 'Starting the chat…' : 'Write the first message.',
            ),
          ),
          _Composer(
            draftKey: '${project.machineId}|${project.project}|new',
            working: false,
            sending: s.sending,
            error: s.error,
            queued: const [],
            onSend: ctl.start,
            header: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                pickers('agent', providers, s.provider, ctl.setProvider),
                pickers('approvals', approvalModes, s.mode, ctl.setMode),
              ],
            ),
          ),
        ],
      ),
    );
  }
}
