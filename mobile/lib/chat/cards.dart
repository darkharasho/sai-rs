import 'dart:convert';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../kit/kit.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'attach_ui.dart';
import 'chat_data.dart';
import 'markdown.dart';
import 'transcript.dart';
import 'working.dart';

/// Lines of tool output shown before the rest folds behind a note.
const toolOutputLines = 20;

/// Keys of the chat screen's parts, for tests.
abstract final class ChatKeys {
  static const transcript = ValueKey('chat-transcript');
  static const composer = ValueKey('chat-composer');
  static const send = ValueKey('chat-send');
  static const stop = ValueKey('chat-stop');
  static const pageRetry = ValueKey('chat-page-retry');
  static const statusRow = ValueKey('chat-status-row');
  static const working = ValueKey('chat-working');
  static const worked = ValueKey('chat-worked');
  static const agentChip = ValueKey('chat-agent-chip');
  static const modeChip = ValueKey('chat-mode-chip');
  static ValueKey<String> approval(String id) => ValueKey('chat-approval-$id');
  static ValueKey<String> retry(int id) => ValueKey('chat-retry-$id');
  static ValueKey<String> discard(int id) => ValueKey('chat-discard-$id');
  static ValueKey<String> unqueue(int i) => ValueKey('chat-unqueue-$i');
  static ValueKey<String> tool(String id) => ValueKey('chat-tool-$id');
  static ValueKey<String> questionReply(String id) =>
      ValueKey('chat-q-reply-$id');
  static ValueKey<String> questionReplySend(String id) =>
      ValueKey('chat-q-reply-send-$id');
  static const attach = ValueKey('chat-attach');
  static const attachSheet = ValueKey('chat-attach-sheet');
  static const attachChips = ValueKey('chat-attach-chips');
  static const attachError = ValueKey('chat-attach-error');
  static const sendBusy = ValueKey('chat-send-busy');
  static const imageViewer = ValueKey('chat-image-viewer');
  static const imageViewerClose = ValueKey('chat-image-viewer-close');
  static ValueKey<String> attachSource(String id) =>
      ValueKey('chat-attach-source-$id');
  static ValueKey<String> attachChip(int id) =>
      ValueKey('chat-attach-chip-$id');
  static ValueKey<String> attachRemove(int id) =>
      ValueKey('chat-attach-remove-$id');
  static ValueKey<String> attachRetry(int id) =>
      ValueKey('chat-attach-retry-$id');
  static ValueKey<String> thumb(String path) => ValueKey('chat-thumb-$path');
}

/// One transcript item. [index] is its index in the whole chat (keys for
/// open cards); [speaker] names who wrote a message, when it should show.
class ChatItemView extends StatelessWidget {
  const ChatItemView({
    super.key,
    required this.item,
    required this.index,
    required this.chat,
    required this.controller,
    this.speaker,
    this.previous,
    this.dense = false,
  });

  final Item item;

  /// The item before it, if loaded.
  final Item? previous;
  final int index;
  final ChatState chat;
  final ChatController controller;
  final String? speaker;

  /// The short layout: tight tool rows, approvals on one row.
  final bool dense;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final item = this.item;
    final restart = item is UserItem ? item.restartLabel : null;
    // Sent again before the agent did anything: one card stands for all.
    if (restart != null) {
      final p = previous;
      if (p is UserItem && p.restartLabel == restart) {
        return const SizedBox.shrink();
      }
    }
    final body = switch (item) {
      UserItem(:final text) when restart != null => _Resumed(
        label: restart,
        text: text,
        open: chat.expanded.contains('resumed:$index'),
        onTap: () => controller.toggle('resumed:$index'),
        dense: dense,
      ),
      UserItem(:final peer?) => _Peer(
        message: peer,
        machineId: controller.key.machineId,
        open: chat.expanded.contains('peer:$index'),
        onTap: () => controller.toggle('peer:$index'),
        dense: dense,
      ),
      UserItem(:final text) => _Message(
        label: 'You',
        labelColor: c.fg,
        band: true,
        child: MessageBody(
          text: text,
          machineId: controller.key.machineId,
          dense: dense,
        ),
      ),
      AssistantItem(:final text) => _Message(
        label: speaker,
        labelColor: c.accent,
        child: SaiMarkdown(text.trim(), color: c.body),
      ),
      ThinkingItem(:final text) => _Thinking(
        text: text,
        open: chat.expanded.contains('think:$index'),
        onTap: () => controller.toggle('think:$index'),
        dense: dense,
      ),
      // Keyed by position: a provider may reuse a tool id.
      final ToolItem tool => ToolCard(
        tool: tool,
        index: index,
        open: chat.expanded.contains('tool:$index'),
        full: chat.expanded.contains('out:$index'),
        controller: controller,
        dense: dense,
      ),
      final ApprovalItem a => ApprovalCard(
        key: ChatKeys.approval(a.id),
        approval: a,
        busy: chat.answering.contains(a.id),
        error: chat.cardErrors[a.id],
        controller: controller,
        oneRow: dense,
        open: chat.expanded.contains('approval:${a.id}'),
      ),
      final QuestionItem q => QuestionCard(
        question: q,
        chat: chat,
        controller: controller,
      ),
      NoticeItem(:final text) => Text(
        '— $text',
        style: t.caption.copyWith(color: c.faint),
      ),
      ErrorItem(:final text) => DecoratedBox(
        decoration: BoxDecoration(
          border: Border.all(color: c.red),
          borderRadius: BorderRadius.circular(SaiSpace.radius),
        ),
        child: Padding(
          padding: const EdgeInsets.all(SaiSpace.s),
          child: Text(text, style: t.body.copyWith(color: c.red)),
        ),
      ),
    };
    final band = item is UserItem && restart == null && item.peer == null;
    final tight = dense && (item is ToolItem || item is ThinkingItem);
    return Padding(
      padding: EdgeInsets.fromLTRB(
        band ? 0 : SaiSpace.m,
        band
            ? (dense ? SaiSpace.s : SaiSpace.m)
            : tight
            ? 0
            : SaiSpace.s,
        band ? 0 : SaiSpace.m,
        0,
      ),
      child: body,
    );
  }
}

/// A message with its speaker above it. The user's sits on a raised band
/// with hairlines, as on the desktop.
class _Message extends StatelessWidget {
  const _Message({
    required this.child,
    required this.labelColor,
    this.label,
    this.band = false,
  });

  final Widget child;
  final String? label;
  final Color labelColor;
  final bool band;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    final col = Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (label != null) ...[
          SaiLabel(label!, color: labelColor),
          const SizedBox(height: SaiSpace.xxs),
        ],
        child,
      ],
    );
    if (!band) return col;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.raised,
        border: Border.symmetric(horizontal: BorderSide(color: c.line)),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(
          horizontal: SaiSpace.m,
          vertical: SaiSpace.s,
        ),
        child: col,
      ),
    );
  }
}

/// Output hanging off its line by delta's ⎿ connector, drawn as two
/// hairlines.
class _Connector extends StatelessWidget {
  const _Connector({required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return Padding(
      padding: const EdgeInsets.only(left: SaiSpace.xs + SaiIcon.small / 2),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          SizedBox(
            width: SaiSpace.s,
            height: t.type.bodyLine / 2 + 1,
            child: DecoratedBox(
              decoration: BoxDecoration(
                border: Border(
                  left: BorderSide(color: t.colors.faint),
                  bottom: BorderSide(color: t.colors.faint),
                ),
              ),
            ),
          ),
          const SizedBox(width: SaiSpace.s),
          Expanded(child: child),
        ],
      ),
    );
  }
}

/// A tool's status: a dot, amber while it runs, green done, red failed.
class _Dot extends StatelessWidget {
  const _Dot(this.color);

  final Color color;

  @override
  Widget build(BuildContext context) => SizedBox.square(
    dimension: 6,
    child: DecoratedBox(
      decoration: BoxDecoration(shape: BoxShape.circle, color: color),
    ),
  );
}

/// An answer given to a question: an arrow and the text.
class _Answer extends StatelessWidget {
  const _Answer(this.text);

  final String text;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        SizedBox(
          height: t.type.bodyLine,
          child: SaiIcon(SaiIcons.answer, color: t.colors.faint),
        ),
        const SizedBox(width: SaiSpace.xs),
        Expanded(
          child: Text(text, style: t.body.copyWith(color: t.colors.fg)),
        ),
      ],
    );
  }
}

/// A tappable line: at least a touch target tall.
class _Line extends StatelessWidget {
  const _Line({
    required this.onTap,
    required this.children,
    this.dense = false,
    super.key,
  });

  final VoidCallback onTap;
  final List<Widget> children;

  /// Tight rows (the short layout): a line and a little, not a full touch
  /// target, so a run of tool calls stays compact.
  final bool dense;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return SaiPressable(
      onTap: onTap,
      button: false,
      minHeight: dense ? t.type.bodyLine + SaiSpace.s : SaiKit.minTouch,
      builder: (context, pressed) => ColoredBox(
        color: pressed ? c.highlight : const Color(0x00000000),
        child: Row(children: children),
      ),
    );
  }
}

/// A message from another computer: its name and what it is, then its text
/// beside a rule. A long one is cut short until opened.
class _Peer extends StatelessWidget {
  const _Peer({
    required this.message,
    required this.machineId,
    required this.open,
    required this.onTap,
    this.dense = false,
  });

  final PeerMessage message;
  final String machineId;
  final bool open;
  final VoidCallback onTap;
  final bool dense;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final preview = message.preview;
    final head = [
      SaiIcon(SaiIcons.swap, color: c.blue),
      const SizedBox(width: SaiSpace.s),
      Flexible(
        child: Text(
          message.machine,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: t.caption.copyWith(color: c.blue),
        ),
      ),
      const SizedBox(width: SaiSpace.s),
      Text(message.says, style: t.caption.copyWith(color: c.faint)),
      if (preview != null) ...[
        const SizedBox(width: SaiSpace.s),
        SaiIcon(
          open ? SaiIcons.chevronDown : SaiIcons.chevronRight,
          color: c.faint,
        ),
      ],
    ];
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border(left: BorderSide(color: c.blue, width: 2)),
      ),
      child: Padding(
        padding: const EdgeInsets.only(left: SaiSpace.s),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (preview != null)
              _Line(onTap: onTap, dense: dense, children: head)
            else
              Row(children: head),
            if (message.body.isNotEmpty) ...[
              const SizedBox(height: SaiSpace.xxs),
              MessageBody(
                text: open ? message.body : preview ?? message.body,
                machineId: machineId,
                dense: dense,
              ),
            ],
          ],
        ),
      ),
    );
  }
}

/// What sai-rs told the agent around a restart: one line ([label]), with
/// the message when opened.
class _Resumed extends StatelessWidget {
  const _Resumed({
    required this.label,
    required this.text,
    required this.open,
    required this.onTap,
    this.dense = false,
  });

  final String label;
  final String text;
  final bool open;
  final VoidCallback onTap;
  final bool dense;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border.all(color: c.line),
        borderRadius: BorderRadius.circular(SaiSpace.radius),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: SaiSpace.s),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            _Line(
              onTap: onTap,
              dense: dense,
              children: [
                SaiIcon(SaiIcons.retry, color: c.accent),
                const SizedBox(width: SaiSpace.s),
                Expanded(
                  child: Text(label, style: t.caption.copyWith(color: c.muted)),
                ),
                SaiIcon(
                  open ? SaiIcons.chevronDown : SaiIcons.chevronRight,
                  color: c.faint,
                ),
              ],
            ),
            if (open)
              Padding(
                padding: const EdgeInsets.only(bottom: SaiSpace.s),
                child: Text(text, style: t.caption.copyWith(color: c.faint)),
              ),
          ],
        ),
      ),
    );
  }
}

/// Thinking: one faint line, the whole text when opened.
class _Thinking extends StatelessWidget {
  const _Thinking({
    required this.text,
    required this.open,
    required this.onTap,
    this.dense = false,
  });

  final String text;
  final bool open;
  final VoidCallback onTap;
  final bool dense;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    if (text.trim().isEmpty) return const SizedBox.shrink();
    final first = text
        .split('\n')
        .firstWhere((l) => l.trim().isNotEmpty, orElse: () => '');
    final style = t.body.copyWith(color: c.muted, fontStyle: FontStyle.italic);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _Line(
          onTap: onTap,
          dense: dense,
          children: [
            SaiIcon(
              open ? SaiIcons.chevronDown : SaiIcons.chevronRight,
              color: c.faint,
            ),
            const SizedBox(width: SaiSpace.xs),
            SaiIcon(SaiIcons.brain, color: c.faint),
            const SizedBox(width: SaiSpace.s),
            Text('Thought', style: t.body.copyWith(color: c.muted)),
          ],
        ),
        _Connector(
          child: open
              ? Text(text.trim(), style: style)
              : Text(
                  first.trim(),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: style,
                ),
        ),
      ],
    );
  }
}

/// A tool call: `● Name  summary`, coloured by its status. Opened, the
/// input and the last [toolOutputLines] lines of output, the rest behind
/// a note.
class ToolCard extends StatelessWidget {
  const ToolCard({
    super.key,
    required this.tool,
    required this.index,
    required this.open,
    required this.full,
    required this.controller,
    this.dense = false,
  });

  final ToolItem tool;

  /// Tight rows (the short layout).
  final bool dense;

  /// The item's index in the whole chat.
  final int index;
  final bool open;

  /// All of the output, not just its end.
  final bool full;
  final ChatController controller;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final color = switch (tool.status) {
      ToolStatus.running => c.accent,
      ToolStatus.done => c.green,
      ToolStatus.failed => c.red,
    };
    final summary = toolSummary(tool.name, tool.input);
    // Collapsed, only the count (kept on the item as output streams in);
    // the output is split only while the card is open.
    final count = tool.lineCount;
    var out = '';
    var more = 0;
    var shown = '';
    if (open) {
      out = tool.output.trimRight();
      final lines = out.isEmpty ? const <String>[] : out.split('\n');
      more = full ? 0 : lines.length - toolOutputLines;
      shown = more > 0 ? lines.sublist(more).join('\n') : out;
    }
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _Line(
          key: ChatKeys.tool(tool.id),
          dense: dense,
          onTap: () => controller.toggle('tool:$index'),
          children: [
            SizedBox(
              width: SaiIcon.small,
              child: Center(child: _Dot(color)),
            ),
            const SizedBox(width: SaiSpace.xs),
            SaiIcon(toolIcon(tool.name), color: c.muted),
            const SizedBox(width: SaiSpace.s),
            Text(
              tool.name,
              style: t.body.copyWith(color: c.fg, fontWeight: FontWeight.bold),
            ),
            const SizedBox(width: SaiSpace.s),
            Expanded(
              child: Text(
                summary,
                maxLines: 1,
                softWrap: false,
                overflow: TextOverflow.ellipsis,
                style: t.body.copyWith(color: c.muted),
              ),
            ),
            if (!open && count > 1)
              Text('$count lines', style: t.caption.copyWith(color: c.faint)),
          ],
        ),
        if (open) ...[
          if (_inputText(tool.input, summary) case final input?)
            _Connector(
              child: Text(input, style: t.body.copyWith(color: c.faint)),
            ),
          if (out.isNotEmpty)
            _Connector(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  SingleChildScrollView(
                    scrollDirection: Axis.horizontal,
                    child: Text(
                      shown,
                      softWrap: false,
                      style: t.body.copyWith(
                        color: tool.status == ToolStatus.failed
                            ? c.red
                            : c.muted,
                      ),
                    ),
                  ),
                  if (more > 0)
                    _Line(
                      onTap: () => controller.toggle('out:$index'),
                      children: [
                        Text(
                          '… +$more lines',
                          style: t.body.copyWith(color: c.faint),
                        ),
                      ],
                    ),
                ],
              ),
            ),
        ],
      ],
    );
  }

  /// The input in full, when the summary doesn't already say it all.
  static String? _inputText(Object? input, String summary) {
    if (input == null || (input is Map && input.isEmpty)) return null;
    if (input is Map && input.length == 1 && input.values.first == summary) {
      return null;
    }
    return const JsonEncoder.withIndent('  ').convert(input);
  }
}

/// A card's frame: amber while it waits on the user.
class _Card extends StatelessWidget {
  const _Card({required this.open, required this.children});

  final bool open;
  final List<Widget> children;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.surface,
        border: Border.all(color: open ? c.accent : c.line),
        borderRadius: BorderRadius.circular(SaiSpace.radius),
      ),
      child: Padding(
        padding: const EdgeInsets.all(SaiSpace.s),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            for (var i = 0; i < children.length; i++) ...[
              if (i > 0) const SizedBox(height: SaiSpace.s),
              children[i],
            ],
          ],
        ),
      ),
    );
  }
}

class ApprovalCard extends StatelessWidget {
  const ApprovalCard({
    super.key,
    required this.approval,
    required this.busy,
    required this.controller,
    this.error,
    this.oneRow = false,
    this.open = false,
  });

  final ApprovalItem approval;

  /// The answer is on its way.
  final bool busy;
  final String? error;
  final ChatController controller;

  /// The short layout: title and summary on the left, ALLOW / DENY on the
  /// right; tapping the text shows the whole detail ([open]).
  final bool oneRow;
  final bool open;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final pending = approval.state == ApprovalState.pending;
    if (oneRow) return _oneRow(context, pending);
    return _Card(
      open: pending,
      children: [
        SaiLabel(approval.title, color: pending ? c.accent : c.muted),
        if (approval.detail.isNotEmpty)
          Text(approval.detail, style: t.body.copyWith(color: c.fg)),
        if (pending)
          Wrap(
            spacing: SaiSpace.xs,
            children: [
              SaiButton(
                label: 'Allow',
                haptic: true,
                onPressed: busy
                    ? null
                    : () => controller.respond(approval.id, allow: true),
              ),
              SaiButton(
                label: 'Deny',
                tone: SaiTone.ghost,
                haptic: true,
                onPressed: busy
                    ? null
                    : () => controller.respond(approval.id, allow: false),
              ),
            ],
          )
        else
          SaiLabel(switch (approval.state) {
            ApprovalState.allowed => 'Allowed',
            ApprovalState.denied => 'Denied',
            _ => 'Expired',
          }, color: c.faint),
        if (error != null)
          Text(error!, style: t.caption.copyWith(color: c.red)),
      ],
    );
  }
}

extension on ApprovalCard {
  Widget _oneRow(BuildContext context, bool pending) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final detail = approval.detail.trim();
    final summary = detail.split('\n').first;
    final text = LayoutBuilder(
      builder: (context, box) {
        // Something to open: more lines, or a first line cut short.
        final style = t.body;
        var cut = false;
        if (summary.isNotEmpty) {
          final p = TextPainter(
            text: TextSpan(text: summary, style: style),
            maxLines: 1,
            textDirection: TextDirection.ltr,
            textScaler: MediaQuery.textScalerOf(context),
          )..layout(maxWidth: box.maxWidth);
          cut = p.didExceedMaxLines;
          p.dispose();
        }
        final more = cut || detail.length > summary.length;
        return SaiPressable(
          onTap: more || open
              ? () => controller.toggle('approval:${approval.id}')
              : null,
          button: false,
          label: more || open
              ? (open ? 'Hide the detail' : 'Show the detail')
              : null,
          builder: (context, pressed) => Align(
            alignment: Alignment.centerLeft,
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                SaiLabel(approval.title, color: pending ? c.accent : c.muted),
                if (!open && summary.isNotEmpty)
                  Text(
                    summary,
                    maxLines: 1,
                    softWrap: false,
                    overflow: TextOverflow.ellipsis,
                    style: style.copyWith(color: pressed ? c.fg : c.body),
                  ),
              ],
            ),
          ),
        );
      },
    );
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.surface,
        border: Border.all(color: pending ? c.accent : c.line),
        borderRadius: BorderRadius.circular(SaiSpace.radius),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: SaiSpace.s),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                Expanded(child: text),
                const SizedBox(width: SaiSpace.s),
                if (pending) ...[
                  SaiButton(
                    label: 'Allow',
                    haptic: true,
                    onPressed: busy
                        ? null
                        : () => controller.respond(approval.id, allow: true),
                  ),
                  const SizedBox(width: SaiSpace.xs),
                  SaiButton(
                    label: 'Deny',
                    tone: SaiTone.ghost,
                    haptic: true,
                    onPressed: busy
                        ? null
                        : () => controller.respond(approval.id, allow: false),
                  ),
                ] else
                  SaiLabel(switch (approval.state) {
                    ApprovalState.allowed => 'Allowed',
                    ApprovalState.denied => 'Denied',
                    _ => 'Expired',
                  }, color: c.faint),
              ],
            ),
            if (open && detail.isNotEmpty)
              Padding(
                padding: const EdgeInsets.only(bottom: SaiSpace.s),
                child: Text(detail, style: t.body.copyWith(color: c.fg)),
              ),
            if (error != null)
              Padding(
                padding: const EdgeInsets.only(bottom: SaiSpace.xs),
                child: Text(error!, style: t.caption.copyWith(color: c.red)),
              ),
          ],
        ),
      ),
    );
  }
}

class QuestionCard extends ConsumerStatefulWidget {
  const QuestionCard({
    super.key,
    required this.question,
    required this.chat,
    required this.controller,
  });

  final QuestionItem question;
  final ChatState chat;
  final ChatController controller;

  @override
  ConsumerState<QuestionCard> createState() => _QuestionCardState();
}

class _QuestionCardState extends ConsumerState<QuestionCard> {
  late final TextEditingController _reply;

  /// The typed reply lives in [draftsProvider], so a layout change that
  /// rebuilds the card keeps it.
  String get _draftKey {
    final k = widget.controller.key;
    return 'q:${k.machineId}|${k.chatId}|${widget.question.id}';
  }

  @override
  void initState() {
    super.initState();
    final drafts = ref.read(draftsProvider);
    _reply = TextEditingController(text: drafts[_draftKey] ?? '');
    _reply.addListener(() => drafts[_draftKey] = _reply.text);
  }

  @override
  void dispose() {
    _reply.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final q = widget.question;
    final chat = widget.chat;
    final ctl = widget.controller;
    final pending = q.pending;
    final busy = chat.answering.contains(q.id);
    final picks = chat.picks[q.id];
    final lone = q.questions.length == 1 && !q.questions[0].multiSelect;
    final replying = chat.replying.contains(q.id);
    final children = <Widget>[];
    for (var qi = 0; qi < q.questions.length; qi++) {
      final one = q.questions[qi];
      children.add(
        Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (one.header.isNotEmpty)
              SaiLabel(one.header, color: pending ? c.accent : c.muted),
            Text(
              one.question,
              style: t.body.copyWith(color: pending ? c.fg : c.muted),
            ),
            if (pending)
              for (var oi = 0; oi < one.options.length; oi++)
                _Option(
                  option: one.options[oi],
                  multi: one.multiSelect,
                  on: picks?.elementAtOrNull(qi)?.contains(oi) ?? false,
                  onTap: busy ? null : () => ctl.pick(q, qi, oi),
                )
            else if (q.answers?.elementAtOrNull(qi) case final a?
                when a.isNotEmpty)
              _Answer(a),
          ],
        ),
      );
    }
    if (pending) {
      children.add(
        Wrap(
          spacing: SaiSpace.xs,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: [
            if (!lone)
              SaiButton(
                label: 'Submit',
                haptic: true,
                onPressed: busy || !ctl.ready(q)
                    ? null
                    : () => ctl.submitPicks(q),
              ),
            SaiButton(
              label: 'Skip',
              tone: SaiTone.ghost,
              onPressed: busy ? null : () => ctl.answer(q.id, const []),
            ),
            SaiButton(
              label: 'Type a reply',
              tone: SaiTone.ghost,
              onPressed: busy ? null : () => ctl.toggleReply(q.id),
            ),
          ],
        ),
      );
      if (replying) {
        children.add(
          Row(
            children: [
              Expanded(
                child: SaiTextField(
                  key: ChatKeys.questionReply(q.id),
                  controller: _reply,
                  placeholder: 'Your reply',
                  maxLines: null,
                  autofocus: true,
                ),
              ),
              const SizedBox(width: SaiSpace.xs),
              KeyedSubtree(
                key: ChatKeys.questionReplySend(q.id),
                child: SaiButton(
                  label: 'Send',
                  haptic: true,
                  onPressed: busy
                      ? null
                      : () {
                          final text = _reply.text.trim();
                          if (text.isEmpty) return;
                          ctl.answer(
                            q.id,
                            List.filled(q.questions.length, ''),
                            reply: text,
                          );
                        },
                ),
              ),
            ],
          ),
        );
      }
    } else if (q.reply case final r?) {
      children.add(_Answer(r));
    } else if (q.answers!.every((a) => a.isEmpty)) {
      children.add(SaiLabel('Skipped', color: c.faint));
    }
    if (chat.cardErrors[q.id] case final e?) {
      children.add(Text(e, style: t.caption.copyWith(color: c.red)));
    }
    return _Card(open: pending, children: children);
  }
}

class _Option extends StatelessWidget {
  const _Option({
    required this.option,
    required this.multi,
    required this.on,
    required this.onTap,
  });

  final QuestionOption option;
  final bool multi;
  final bool on;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final mark = multi
        ? (on ? SaiIcons.boxChecked : SaiIcons.box)
        : (on ? SaiIcons.radioOn : SaiIcons.radio);
    return SaiPressable(
      onTap: onTap,
      button: false,
      selected: on,
      builder: (context, pressed) => ColoredBox(
        color: on || pressed ? c.highlight : const Color(0x00000000),
        child: Padding(
          padding: const EdgeInsets.symmetric(
            horizontal: SaiSpace.s,
            vertical: SaiSpace.xs,
          ),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              SizedBox(
                width: SaiIcon.small + SaiSpace.s,
                height: t.type.bodyLine,
                child: Align(
                  alignment: Alignment.centerLeft,
                  child: SaiIcon(mark, color: on ? c.accent : c.faint),
                ),
              ),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    Text(
                      option.label,
                      style: t.body.copyWith(color: on ? c.fg : c.muted),
                    ),
                    if (option.description.isNotEmpty)
                      Text(
                        option.description,
                        style: t.caption.copyWith(color: c.faint),
                      ),
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
