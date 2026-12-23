import 'dart:async';
import 'dart:math' as math;

import 'package:cupertino_ui/cupertino_ui.dart'
    show cupertinoTextSelectionHandleControls;
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../kit/kit.dart';
import '../layout/breakpoints.dart';
import '../layout/views.dart';
import '../link/connections.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'attach_ui.dart';
import 'attachments.dart';
import 'cards.dart';
import 'chat_data.dart';
import 'transcript.dart';
import 'working.dart';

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

/// A row under the pane header: the agent and the chat's state (not in
/// the short layout).
class _StatusRow extends StatelessWidget {
  const _StatusRow({required this.children, super.key});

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
    final conn = ref.watch(
      connectionsProvider.select((c) => c.of(widget.chat.machineId)),
    );
    final canUnqueue = !(conn?.lacks('chat_unqueue') ?? false);
    // An older sai-rs takes no attachments (`attachments`).
    final attachable = !(conn?.lacks(attachmentsFeature) ?? false);
    final machineId = widget.chat.machineId;
    final items = chat.items;
    final provider = providerLabel(chat.header?.provider ?? '');
    final short = isShortWindow(MediaQuery.sizeOf(context));
    // After the last item, top to bottom: queued messages (the short
    // layout; the others keep them over the composer), what was just sent,
    // "Reconnecting…" (short).
    final tail = <Widget>[
      if (short)
        for (final (i, q) in chat.queued.indexed)
          _QueuedItem(
            key: ValueKey('queued-$i'),
            machineId: machineId,
            text: q,
            removeKey: ChatKeys.unqueue(i),
            onRemove: canUnqueue ? () => unawaited(ctl.unqueue(i)) : null,
          ),
      for (final o in chat.outbox)
        if (o.state != OutgoingState.queued)
          _OutgoingItem(
            key: ValueKey('out-${o.id}'),
            machineId: machineId,
            outgoing: o,
            onRetry: () => ctl.retry(o.id),
            onDiscard: () => ctl.discard(o.id),
          ),
      if (short && chat.reconnecting)
        Padding(
          key: const ValueKey('reconnecting'),
          padding: const EdgeInsets.fromLTRB(
            SaiSpace.m,
            SaiSpace.s,
            SaiSpace.m,
            0,
          ),
          child: Text(
            'Reconnecting…',
            style: t.caption.copyWith(color: c.yellow),
          ),
        ),
    ];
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
            padding: EdgeInsets.only(bottom: short ? SaiSpace.s : SaiSpace.m),
            itemCount: tail.length + items.length + 1,
            itemBuilder: (context, i) {
              if (i < tail.length) return tail[tail.length - 1 - i];
              i -= tail.length;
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
                dense: short,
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
          if (!short)
            _StatusRow(
              key: ChatKeys.statusRow,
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
          // The status line, fixed above the composer as on the desktop:
          // seen however far back the transcript is scrolled. Only its own
          // clock rebuilds per spinner step.
          if (chat.loaded && chat.busy && chat.turnStart != null)
            WorkingLine(
              key: ChatKeys.working,
              started: chat.turnStart!,
              status: turnStatus(
                items,
                firstIndex: chat.firstIndex,
                chatId: widget.chat.chatId,
              ),
            )
          else if (chat.loaded && !chat.busy && chat.lastTurn != null)
            WorkedLine(key: ChatKeys.worked, took: chat.lastTurn!),
          _Composer(
            draftKey: '${widget.chat.machineId}|${widget.chat.chatId}',
            machineId: machineId,
            attachable: attachable,
            short: short,
            working: chat.working,
            error: chat.sendError,
            queued: short ? const [] : chat.queued,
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
/// (while working) and SEND (QUEUE while working). [short]: one row, the
/// field and square icon buttons (stop, send), queued messages in the
/// transcript instead.
class _Composer extends ConsumerStatefulWidget {
  const _Composer({
    required this.draftKey,
    required this.machineId,
    this.attachable = false,
    required this.working,
    required this.queued,
    required this.onSend,
    this.short = false,
    this.sending = false,
    this.onStop,
    this.onUnqueue,
    this.onFocus,
    this.error,
    this.enabled = true,
    this.header,
    this.leading = const [],
  });

  final String draftKey;

  /// The computer the message (and its attachments) go to.
  final String machineId;

  /// The computer takes attachments: the paperclip shows.
  final bool attachable;
  final bool short;
  final bool working;

  /// A new chat is being started: no second send meanwhile.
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

  /// Before the field, in the short layout (the new chat's agent chip).
  final List<Widget> leading;

  @override
  ConsumerState<_Composer> createState() => _ComposerState();
}

class _ComposerState extends ConsumerState<_Composer> {
  late final TextEditingController _text;

  /// When the uploads Send waits for began: the spinner's clock, kept so
  /// a rebuild doesn't restart it.
  DateTime? _uploadingSince;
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

  AttachmentsKey get _attachments =>
      AttachmentsKey(widget.machineId, widget.draftKey);

  Future<void> _send() async {
    final text = _text.text;
    final pending = ref.read(pendingAttachmentsProvider(_attachments));
    // Every attachment uploaded first (Send is off meanwhile).
    if (pending.any((a) => a.state != UploadState.done)) return;
    final refs = [for (final a in pending) ?a.uploaded];
    if (text.trim().isEmpty && refs.isEmpty) return;
    // Marker lines as the desktop's composer writes them, so the echo
    // matches what the outbox shows.
    final message = refs.isEmpty ? text : composeAttachments(text, refs);
    if (await widget.onSend(message) && mounted) {
      // Only what was sent: a word typed meanwhile stays.
      if (_text.text == text) _text.clear();
      final ctl = ref.read(pendingAttachmentsProvider(_attachments).notifier);
      for (final a in pending) {
        ctl.remove(a.id);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final short = widget.short;
    final pending = ref.watch(pendingAttachmentsProvider(_attachments));
    // Uploads on their way, or one failed: Send waits.
    final uploading = pending.any(
      (a) =>
          a.state == UploadState.preparing || a.state == UploadState.uploading,
    );
    final held = pending.any((a) => a.state != UploadState.done);
    _uploadingSince = uploading ? (_uploadingSince ?? DateTime.now()) : null;
    final canSend = widget.enabled && !widget.sending && !held;
    final attach = widget.attachable
        ? AttachButton(
            onTap: widget.enabled && !widget.sending
                ? () => unawaited(showAttachSheet(context, ref, _attachments))
                : null,
          )
        : null;
    final busy = KeyedSubtree(
      key: ChatKeys.sendBusy,
      child: TurnClock(
        started: _uploadingSince ?? DateTime.now(),
        builder: (context, elapsed) =>
            SpinnerGlyph(frame: spinnerStep(elapsed), color: c.faint, size: 12),
      ),
    );
    final field = Expanded(
      child: ConstrainedBox(
        constraints: BoxConstraints(maxHeight: short ? 120 : 160),
        child: SaiTextField(
          key: ChatKeys.composer,
          controller: _text,
          focusNode: _focus,
          placeholder: widget.working ? 'Queue a message' : 'Message',
          maxLines: null,
          textCapitalization: TextCapitalization.sentences,
        ),
      ),
    );
    final stop = widget.onStop;
    final row = Row(
      crossAxisAlignment: CrossAxisAlignment.end,
      children: short
          ? [
              for (final w in widget.leading) ...[
                w,
                const SizedBox(width: SaiSpace.xs),
              ],
              ?attach,
              field,
              if (stop != null) ...[
                const SizedBox(width: SaiSpace.xs),
                _IconButton(
                  key: ChatKeys.stop,
                  label: 'Stop',
                  tone: SaiTone.danger,
                  onPressed: () => unawaited(stop()),
                  child: SaiIcon(SaiIcons.stop, color: c.red),
                ),
              ],
              const SizedBox(width: SaiSpace.xs),
              _IconButton(
                key: ChatKeys.send,
                label: widget.working ? 'Queue' : 'Send',
                onPressed: canSend ? () => unawaited(_send()) : null,
                child: uploading
                    ? busy
                    : SaiIcon(
                        SaiIcons.send,
                        size: SaiIcon.large,
                        color: canSend ? c.accentInk : c.faint,
                      ),
              ),
            ]
          : [
              ?attach,
              field,
              if (stop != null) ...[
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
              if (uploading) ...[
                SizedBox(
                  height: SaiKit.minTouch,
                  child: Center(child: busy),
                ),
                const SizedBox(width: SaiSpace.xs),
              ],
              KeyedSubtree(
                key: ChatKeys.send,
                child: SaiButton(
                  label: widget.working ? 'Queue' : 'Send',
                  haptic: true,
                  onPressed: canSend ? () => unawaited(_send()) : null,
                ),
              ),
            ],
    );
    // Below the composer: the home indicator (short layout; elsewhere the
    // strip or a safe area has taken it). The surface runs under it, the
    // controls don't. Side margins match the transcript's, plus any inset
    // still left on that side.
    final pad = MediaQuery.paddingOf(context);
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.surface,
        border: Border(top: BorderSide(color: c.line)),
      ),
      child: Padding(
        padding: EdgeInsets.fromLTRB(
          SaiSpace.m + pad.left,
          SaiSpace.s,
          SaiSpace.m + pad.right,
          SaiSpace.s + pad.bottom,
        ),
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
            if (pending.isNotEmpty)
              Padding(
                padding: const EdgeInsets.only(bottom: SaiSpace.xs),
                child: AttachmentChips(attachments: _attachments),
              ),
            row,
          ],
        ),
      ),
    );
  }
}

/// A square, touch-target-sized button with a drawn icon: the short
/// composer's stop (red outline) and send (amber).
class _IconButton extends StatelessWidget {
  const _IconButton({
    super.key,
    required this.label,
    required this.onPressed,
    required this.child,
    this.tone = SaiTone.primary,
  });

  final String label;
  final VoidCallback? onPressed;
  final Widget child;
  final SaiTone tone;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    final enabled = onPressed != null;
    final (Color? fill, Color border) = !enabled
        ? (null, c.line)
        : switch (tone) {
            SaiTone.danger => (null, c.red),
            _ => (c.accent, c.accent),
          };
    return SaiPressable(
      onTap: onPressed,
      haptic: true,
      label: label,
      builder: (context, pressed) => DecoratedBox(
        decoration: BoxDecoration(
          color: pressed
              ? (fill == null ? c.highlight : Color.lerp(fill, c.fg, 0.15))
              : fill,
          border: Border.all(color: border),
          borderRadius: BorderRadius.circular(SaiSpace.radius),
        ),
        child: SizedBox.square(
          dimension: SaiKit.minTouch,
          child: Center(child: child),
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
              _queuedText(text),
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: t.body.copyWith(color: c.muted),
            ),
          ),
          // Hidden when the computer can't take it back (older sai-rs).
          if (onRemove != null)
            _RemoveX(removeKey: removeKey, onRemove: onRemove!)
          else
            const SizedBox(height: SaiKit.minTouch),
        ],
      ),
    );
  }
}

/// A queued message's text for its row: attachments as a count.
String _queuedText(String text) {
  final (body, atts) = splitAttachments(text);
  if (atts.isEmpty) return text;
  final n = atts.length == 1 ? '1 attachment' : '${atts.length} attachments';
  return body.trim().isEmpty ? n : '${body.trim()} · $n';
}

/// The × that takes a queued message back.
class _RemoveX extends StatelessWidget {
  const _RemoveX({
    required this.removeKey,
    required this.onRemove,
    this.label = 'Remove from the queue',
  });

  final Key removeKey;
  final VoidCallback onRemove;
  final String label;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    return SaiPressable(
      key: removeKey,
      onTap: onRemove,
      label: label,
      builder: (context, pressed) => SizedBox(
        width: SaiKit.minTouch,
        child: Center(
          child: SaiIcon(SaiIcons.close, color: pressed ? c.fg : c.faint),
        ),
      ),
    );
  }
}

/// A message on the user's band in the transcript, with a status on its
/// label line: a queued one (short layout) or one just sent.
class _PendingBand extends StatelessWidget {
  const _PendingBand({
    required this.label,
    required this.text,
    required this.machineId,
    this.status,
    this.trailing,
    this.note,
    this.onTap,
    this.tapKey,
    this.tapLabel,
  });

  final String label;
  final String text;
  final String machineId;
  final Widget? status;
  final Widget? trailing;
  final Widget? note;

  /// The whole band but [trailing] is one target (retry a failed send).
  final VoidCallback? onTap;
  final Key? tapKey;
  final String? tapLabel;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final body = Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Row(
          children: [
            Flexible(child: SaiLabel(label, color: c.muted)),
            if (status != null) ...[const SizedBox(width: SaiSpace.s), status!],
          ],
        ),
        const SizedBox(height: SaiSpace.xxs),
        MessageBody(text: text, machineId: machineId, color: c.muted),
        ?note,
      ],
    );
    return Padding(
      padding: const EdgeInsets.only(top: SaiSpace.s),
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: c.raised,
          border: Border.symmetric(horizontal: BorderSide(color: c.line)),
        ),
        child: Padding(
          padding: EdgeInsets.fromLTRB(
            SaiSpace.m,
            SaiSpace.xs,
            trailing == null ? SaiSpace.m : 0,
            SaiSpace.xs,
          ),
          child: Row(
            children: [
              Expanded(
                child: onTap == null
                    ? body
                    : SaiPressable(
                        key: tapKey,
                        onTap: onTap,
                        label: tapLabel,
                        builder: (context, pressed) => ColoredBox(
                          color: pressed
                              ? c.highlight
                              : const Color(0x00000000),
                          child: body,
                        ),
                      ),
              ),
              ?trailing,
            ],
          ),
        ),
      ),
    );
  }
}

/// A queued message in the transcript (short layout): `YOU · QUEUED`,
/// and × to take it back.
class _QueuedItem extends StatelessWidget {
  const _QueuedItem({
    super.key,
    required this.machineId,
    required this.text,
    required this.removeKey,
    required this.onRemove,
  });

  final String machineId;
  final String text;
  final Key removeKey;
  final VoidCallback? onRemove;

  @override
  Widget build(BuildContext context) => _PendingBand(
    label: 'You · queued',
    text: text,
    machineId: machineId,
    trailing: onRemove == null
        ? null
        : _RemoveX(removeKey: removeKey, onRemove: onRemove!),
  );
}

/// A message just sent: "sending…" until the computer has it, or "not
/// sent · retry".
class _OutgoingItem extends StatelessWidget {
  const _OutgoingItem({
    super.key,
    required this.machineId,
    required this.outgoing,
    required this.onRetry,
    required this.onDiscard,
  });

  final String machineId;
  final Outgoing outgoing;
  final VoidCallback onRetry;
  final VoidCallback onDiscard;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final o = outgoing;
    final failed = o.state == OutgoingState.failed;
    return _PendingBand(
      label: 'You',
      text: o.text,
      machineId: machineId,
      status: switch (o.state) {
        OutgoingState.sending => Text(
          'sending…',
          style: t.caption.copyWith(color: c.faint),
        ),
        OutgoingState.sent || OutgoingState.queued => null,
        OutgoingState.failed => Text(
          'not sent · retry',
          style: t.caption.copyWith(color: c.red),
        ),
      },
      // A failed band is one big retry target; × stays apart.
      onTap: failed ? onRetry : null,
      tapKey: failed ? ChatKeys.retry(o.id) : null,
      tapLabel: failed ? 'Not sent. Send it again' : null,
      note: failed && o.error != null
          ? Text(o.error!, style: t.caption.copyWith(color: c.faint))
          : null,
      trailing: failed
          ? _RemoveX(
              removeKey: ChatKeys.discard(o.id),
              onRemove: onDiscard,
              label: 'Discard this message',
            )
          : null,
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
    final attachable =
        !(ref
                .watch(
                  connectionsProvider.select((c) => c.of(project.machineId)),
                )
                ?.lacks(attachmentsFeature) ??
            false);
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
    final short = isShortWindow(MediaQuery.sizeOf(context));
    // The short layout's one-row composer: the agent and approval mode as
    // chips before the field; a tap moves each to its next value.
    String next(List<String> values, String on) =>
        values[(values.indexOf(on) + 1) % values.length];
    final leading = short
        ? [
            SaiChip(
              key: ChatKeys.agentChip,
              label: providerLabel(s.provider),
              active: false,
              onTap: s.sending
                  ? null
                  : () => ctl.setProvider(next(providers, s.provider)),
            ),
            SaiChip(
              key: ChatKeys.modeChip,
              label: s.mode,
              active: false,
              onTap: s.sending
                  ? null
                  : () => ctl.setMode(next(approvalModes, s.mode)),
            ),
          ]
        : const <Widget>[];
    return _AboveKeyboard(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (!short)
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
              s.sending
                  ? 'Starting the chat…'
                  : short
                  ? 'Write the first message in $where.'
                  : 'Write the first message.',
            ),
          ),
          _Composer(
            draftKey: '${project.machineId}|${project.project}|new',
            machineId: project.machineId,
            attachable: attachable,
            short: short,
            working: false,
            sending: s.sending,
            error: s.error,
            queued: const [],
            onSend: ctl.start,
            leading: leading,
            header: short
                ? null
                : Column(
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
