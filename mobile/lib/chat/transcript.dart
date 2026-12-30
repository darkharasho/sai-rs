/// The chat as it is shown, built by folding `ChatEvent`s: a port of the
/// desktop's `Transcript::apply` (crates/chat/src/transcript.rs) following
/// docs/link-protocol.md, "Folding". `crates/link/fixtures/v1/fold` holds
/// the desktop's own results; `test/chat/transcript_test.dart` checks this
/// against every one of them.
library;

import 'dart:convert';

import 'package:flutter/foundation.dart';

enum ToolStatus {
  running,
  done,
  failed;

  static ToolStatus from(Object? s) => switch (s) {
    'done' => done,
    'failed' => failed,
    _ => running,
  };
}

enum ApprovalState {
  pending,
  allowed,
  denied,

  /// The turn or the agent ended before it was answered.
  expired;

  static ApprovalState from(Object? s) => switch (s) {
    'allowed' => allowed,
    'denied' => denied,
    'expired' => expired,
    _ => pending,
  };
}

String _str(Object? v) => v is String ? v : '';

/// One option of a question.
@immutable
class QuestionOption {
  const QuestionOption(this.label, [this.description = '']);

  factory QuestionOption.from(Object? j) {
    final m = j is Map ? j : const {};
    return QuestionOption(_str(m['label']), _str(m['description']));
  }

  final String label;
  final String description;

  Map<String, Object?> toJson() => {'label': label, 'description': description};
}

/// One question of an agent's question card (Claude's AskUserQuestion).
@immutable
class Question {
  const Question({
    required this.question,
    this.header = '',
    this.options = const [],
    this.multiSelect = false,
  });

  factory Question.from(Object? j) {
    final m = j is Map ? j : const {};
    final opts = m['options'];
    return Question(
      question: _str(m['question']),
      header: _str(m['header']),
      options: [
        if (opts is List)
          for (final o in opts) QuestionOption.from(o),
      ],
      multiSelect: m['multiSelect'] == true,
    );
  }

  static List<Question> listFrom(Object? j) => [
    if (j is List)
      for (final q in j) Question.from(q),
  ];

  final String question;
  final String header;
  final List<QuestionOption> options;
  final bool multiSelect;

  Map<String, Object?> toJson() => {
    'question': question,
    'header': header,
    'options': [for (final o in options) o.toJson()],
    'multiSelect': multiSelect,
  };
}

/// An item of the chat as shown (`Item` in the protocol). Items are
/// mutable while they are folded; the screen gets copies of the list.
sealed class Item {
  /// The wire form: `{"kind": ..., "value": ...}`.
  Map<String, Object?> toJson();

  /// Null for a kind this app doesn't know (it MUST be skipped).
  static Item? from(Object? j) {
    if (j is! Map) return null;
    final v = j['value'];
    switch (j['kind']) {
      case 'user':
        return UserItem(_str(v));
      case 'assistant':
        return AssistantItem(_str(v));
      case 'thinking':
        return ThinkingItem(_str(v));
      case 'notice':
        return NoticeItem(_str(v));
      case 'error':
        return ErrorItem(_str(v));
      case 'tool':
        final m = v is Map ? v : const {};
        return ToolItem(
          id: _str(m['id']),
          name: _str(m['name']),
          input: m['input'],
          output: _str(m['output']),
          status: ToolStatus.from(m['status']),
        );
      case 'approval':
        final m = v is Map ? v : const {};
        return ApprovalItem(
          id: _str(m['id']),
          title: _str(m['title']),
          detail: _str(m['detail']),
          state: ApprovalState.from(m['state']),
        );
      case 'question':
        final m = v is Map ? v : const {};
        final a = m['answers'];
        final r = m['reply'];
        return QuestionItem(
          id: _str(m['id']),
          questions: Question.listFrom(m['questions']),
          answers: a is List ? [for (final s in a) _str(s)] : null,
          reply: r is String ? r : null,
        );
    }
    return null;
  }

  /// The known items of [j], in order.
  static List<Item> listFrom(Object? j) => [
    if (j is List)
      for (final i in j) ?Item.from(i),
  ];
}

/// User, assistant and thinking text, notices and errors.
sealed class TextItem extends Item {
  TextItem(this.text);

  String text;
  String get kind;

  @override
  Map<String, Object?> toJson() => {'kind': kind, 'value': text};
}

/// How the message starts that a chat gets when sai-rs restarted while it
/// was working (`sai_chat::restart` on the desktop).
const restartNote = 'sai-rs restarted (it was closed, updated or crashed)';

/// How the desktop asks a working chat to pause for a restart, and how it
/// says there's none after all.
const restartPause = 'sai-rs is about to restart, and the user wants';
const restartCalledOff = "sai-rs isn't restarting after all:";

/// A message another computer sent into a chat, as people see it: the same
/// texts as `sai_chat::peer` on the desktop.
class PeerMessage {
  const PeerMessage(this.machine, this.says, this.body);

  final String machine;

  /// What it is, in a word or two.
  final String says;

  /// What it carries, without the parts only the agent needs.
  final String body;

  static final _request = RegExp(
    r'^\[sai-rs\] From the agent on (.*?):\n\n',
    dotAll: true,
  );
  static final _news = RegExp(
    r'^\[sai-rs\] (.*?)he chat on (.*?) \(chat_id [^)]*\)\s*',
    dotAll: true,
  );

  /// Null when the user wrote [text].
  static PeerMessage? parse(String text) {
    if (!text.startsWith('[sai-rs] ')) return null;
    final r = _request.firstMatch(text);
    if (r != null) {
      return PeerMessage(r[1]!, 'Request', text.substring(r.end));
    }
    final n = _news.firstMatch(text);
    if (n == null) return null;
    final rest = text.substring(n.end);
    String after(String mark) {
      final i = rest.indexOf(mark);
      return i < 0 ? '' : rest.substring(i + mark.length);
    }

    String before(String s, String mark) {
      final i = s.lastIndexOf(mark);
      return i < 0 ? s : s.substring(0, i);
    }

    final String says;
    var body = '';
    if (n[1] != 'T') {
      says = 'Stopped';
    } else if (rest.startsWith('finished its turn')) {
      says = 'Finished';
      body = after('Its report:\n\n');
    } else if (rest.startsWith('was cut off')) {
      says = 'Cut off by a restart';
      body = after('The last it said:\n\n');
    } else if (rest.startsWith('is waiting for its owner')) {
      says = 'Waiting for you there';
      body = before(after(': '), '. They answer it on');
    } else if (rest.startsWith("couldn't start")) {
      says = "Couldn't start";
      body = after(': ');
    } else if (rest.startsWith('is gone')) {
      says = 'Gone';
      body = after(': ');
    } else {
      return null;
    }
    // How to follow up is for the agent.
    body = before(body, '\nFollow up with peer_chat_send {');
    return PeerMessage(n[2]!, says, body.trim());
  }

  static const _lines = 12;
  static const _chars = 1000;

  /// The start of a long message; null when it's short enough to show whole.
  String? get preview {
    final lines = body.split('\n');
    var s = lines.take(_lines).join('\n');
    if (s.length > _chars) s = String.fromCharCodes(s.runes.take(_chars));
    return s.length < body.length ? '${s.trimRight()}…' : null;
  }
}

class UserItem extends TextItem {
  UserItem(super.text);

  /// Set when another computer sent it, not the user.
  late final PeerMessage? peer = PeerMessage.parse(text);

  /// What the small card says for a message sai-rs sent around a restart;
  /// null for what the user wrote.
  String? get restartLabel => restartSays(text);

  @override
  String get kind => 'user';
}

/// [UserItem.restartLabel] for a message still waiting to be sent.
String? restartSays(String text) {
  if (text.startsWith(restartNote)) return 'Resumed after a restart';
  if (text.startsWith(restartPause)) return 'Asked to pause for a restart';
  if (text.startsWith(restartCalledOff)) return 'Restart called off';
  return null;
}

class AssistantItem extends TextItem {
  AssistantItem(super.text);
  @override
  String get kind => 'assistant';
}

class ThinkingItem extends TextItem {
  ThinkingItem(super.text);
  @override
  String get kind => 'thinking';
}

class NoticeItem extends TextItem {
  NoticeItem(super.text);
  @override
  String get kind => 'notice';
}

class ErrorItem extends TextItem {
  ErrorItem(super.text);
  @override
  String get kind => 'error';
}

class ToolItem extends Item {
  ToolItem({
    required this.id,
    required this.name,
    required this.input,
    String output = '',
    this.status = ToolStatus.running,
  }) : _output = output,
       _bytes = utf8Length(output),
       _newlines = _countNewlines(output);

  final String id;
  String name;

  /// Any JSON.
  Object? input;
  ToolStatus status;
  String _output;

  /// [output]'s length in UTF-8 bytes (the cap counts bytes, as Rust does).
  int _bytes;

  /// `\n`s in [output], kept as it grows so a collapsed card can show
  /// its line count without splitting it.
  int _newlines;

  String get output => _output;
  set output(String s) {
    _output = s;
    _bytes = utf8Length(s);
    _newlines = _countNewlines(s);
  }

  void _append(String text) {
    _output += text;
    _bytes += utf8Length(text);
    _newlines += _countNewlines(text);
  }

  /// Lines of output (a final newline doesn't start one).
  int get lineCount =>
      _output.isEmpty ? 0 : _newlines + (_output.endsWith('\n') ? 0 : 1);

  static int _countNewlines(String s) {
    var n = 0;
    for (var i = 0; i < s.length; i++) {
      if (s.codeUnitAt(i) == 0x0A) n++;
    }
    return n;
  }

  @override
  Map<String, Object?> toJson() => {
    'kind': 'tool',
    'value': {
      'id': id,
      'name': name,
      'input': input,
      'output': _output,
      'status': status.name,
    },
  };
}

class ApprovalItem extends Item {
  ApprovalItem({
    required this.id,
    required this.title,
    required this.detail,
    this.state = ApprovalState.pending,
  });

  final String id;
  final String title;
  final String detail;
  ApprovalState state;

  @override
  Map<String, Object?> toJson() => {
    'kind': 'approval',
    'value': {'id': id, 'title': title, 'detail': detail, 'state': state.name},
  };
}

class QuestionItem extends Item {
  QuestionItem({
    required this.id,
    required this.questions,
    this.answers,
    this.reply,
  });

  final String id;
  final List<Question> questions;

  /// Null while waiting; then one answer per question (`[]` when it
  /// expired unanswered; an empty string skips one).
  List<String>? answers;
  String? reply;

  bool get pending => answers == null;

  @override
  Map<String, Object?> toJson() => {
    'kind': 'question',
    'value': {
      'id': id,
      'questions': [for (final q in questions) q.toJson()],
      'answers': answers,
      'reply': reply,
    },
  };
}

/// Tool output kept per call, in UTF-8 bytes (`TOOL_OUTPUT_CAP`).
const toolOutputCap = 256 << 10;
const _truncated = '… (earlier output truncated)\n';
const _cut = '\n… (output truncated)\n';

/// [s]'s length in UTF-8 bytes, without encoding it.
int utf8Length(String s) {
  var n = 0;
  for (var i = 0; i < s.length; i++) {
    final c = s.codeUnitAt(i);
    if (c < 0x80) {
      n += 1;
    } else if (c < 0x800) {
      n += 2;
    } else if (c >= 0xD800 &&
        c <= 0xDBFF &&
        i + 1 < s.length &&
        (s.codeUnitAt(i + 1) & 0xFC00) == 0xDC00) {
      n += 4;
      i++;
    } else {
      n += 3;
    }
  }
  return n;
}

/// Byte index at or after [i] that starts a char.
int _ceilChar(List<int> b, int i) {
  while (i < b.length && (b[i] & 0xC0) == 0x80) {
    i++;
  }
  return i;
}

/// Streaming output over the cap: drop the start (down to half the cap),
/// keeping whole lines.
void _keepTail(ToolItem t) {
  if (t._bytes <= toolOutputCap) return;
  final b = utf8.encode(t._output);
  var cut = _ceilChar(b, b.length - toolOutputCap ~/ 2);
  final nl = b.indexOf(0x0A, cut);
  if (nl >= 0) cut = nl + 1;
  t.output = _truncated + utf8.decode(b.sublist(cut));
}

/// A final result over the cap: its start and end.
String _capped(String out) {
  if (utf8Length(out) <= toolOutputCap) return out;
  final b = utf8.encode(out);
  final head = _ceilChar(b, toolOutputCap ~/ 2);
  final tail = _ceilChar(b, b.length - toolOutputCap ~/ 2);
  return utf8.decode(b.sublist(0, head)) + _cut + utf8.decode(b.sublist(tail));
}

/// The error shown when the agent's process ends badly.
String exitMessage(int? code, String stderrTail) {
  final msg = code != null
      ? 'The agent stopped unexpectedly (exit code $code)'
      : 'The agent was killed by a signal (it crashed or ran out of memory)';
  final tail = stderrTail.trim();
  return tail.isEmpty ? msg : '$msg:\n$tail';
}

/// A chat's items plus the flags folding needs.
class Transcript {
  Transcript();

  /// A device's copy from a snapshot's [items]. The snapshot carries no
  /// flags, so they are worked out: [busy] (a turn is running; older
  /// desktops don't send it, then [working] stands for it), open cards
  /// are counted, and a chat with no turn running has its last block
  /// closed (the turn that wrote it is over). Working with no turn means
  /// background work; its list isn't sent, so a placeholder keeps the
  /// chat working until the next `background_tasks`.
  Transcript.fromSnapshot(List<Item> items, {required bool working, bool? busy})
    : busy = busy ?? working {
    this.items.addAll(items);
    if (working && !this.busy) background = const [<String, Object?>{}];
    _blockClosed = !this.busy;
    for (final i in items) {
      if ((i is ApprovalItem && i.state == ApprovalState.pending) ||
          (i is QuestionItem && i.pending)) {
        _pending++;
      }
    }
  }

  /// A deep copy (items too): what folding on another isolate hands back.
  Transcript copy() {
    final t = Transcript()
      ..items.addAll(Item.listFrom([for (final i in items) i.toJson()]))
      ..busy = busy
      ..background = List.of(background)
      ..exited = exited
      ..injected.addAll(injected);
    t
      .._injectGrace = _injectGrace
      .._blockClosed = _blockClosed
      .._pending = _pending;
    return t;
  }

  /// Fold [events] (decoded `ChatEvent` JSON) into an empty chat.
  static Transcript fold(List<Object?> events) =>
      Transcript()..applyAll(events);

  /// Batches longer than this fold on another isolate.
  static const isolateBatch = 200;

  final items = <Item>[];

  /// A turn is running.
  bool busy = false;

  /// Background tasks (raw JSON); non-empty keeps the chat working.
  List<Object?> background = const [];
  bool exited = false;

  /// Messages injected into the running turn, not taken in yet.
  final injected = <String>[];
  bool _injectGrace = false;
  bool _blockClosed = false;
  int _pending = 0;

  /// Running a turn, or work in the background.
  bool get working => busy || background.isNotEmpty;

  /// An approval or a question is waiting on the user.
  bool get waitingOnUser => _pending > 0;

  void applyAll(Iterable<Object?> events) {
    for (final e in events) {
      apply(e);
    }
  }

  /// [applyAll], on another isolate when there are more than
  /// [isolateBatch] events. Returns the transcript to use from now on
  /// (this one, or the folded copy).
  Future<Transcript> applyBatch(List<Object?> events) async {
    if (events.length <= isolateBatch) {
      applyAll(events);
      return this;
    }
    return compute(_foldOn, (this, events));
  }

  static Transcript _foldOn((Transcript, List<Object?>) a) =>
      a.$1..applyAll(a.$2);

  /// The last item, unless the previous turn ended since it was written.
  Item? _openBlock() {
    if (_blockClosed) {
      _blockClosed = false;
      return null;
    }
    return items.isEmpty ? null : items.last;
  }

  ToolItem? _tool(String id) {
    for (var i = items.length - 1; i >= 0; i--) {
      final it = items[i];
      if (it is ToolItem && it.id == id) return it;
    }
    return null;
  }

  void _expirePending() {
    if (_pending == 0) return;
    for (final i in items) {
      if (i is ApprovalItem && i.state == ApprovalState.pending) {
        i.state = ApprovalState.expired;
      } else if (i is QuestionItem && i.pending) {
        i.answers = <String>[];
      }
    }
    _pending = 0;
  }

  void _settleInjected() {
    for (final t in injected) {
      items.add(UserItem(t));
    }
    injected.clear();
    _injectGrace = false;
  }

  /// Apply one `ChatEvent`. Unknown kinds and malformed events are
  /// ignored.
  void apply(Object? ev) {
    if (ev is! Map) return;
    final text = ev['text'];
    final id = ev['id'];
    switch (ev['kind']) {
      case 'user' when text is String:
        items.add(UserItem(text));
        busy = true;
        exited = false;
      case 'injected' when text is String:
        injected.add(text);
      case 'inject_delivered' when text is String:
        final i = injected.indexOf(text);
        if (i >= 0) {
          injected.removeAt(i);
          items.add(UserItem(text));
          _injectGrace = false;
          if (!exited) busy = true;
        }
      case 'inject_failed' when text is String:
        injected.remove(text);
        final grace = _injectGrace;
        if (injected.isEmpty) _injectGrace = false;
        if (injected.isEmpty && grace) busy = false;
      case 'text_delta' when text is String:
        if (_openBlock() case final AssistantItem a) {
          a.text += text;
        } else {
          items.add(AssistantItem(text));
        }
      case 'text' when text is String:
        if (_openBlock() case final AssistantItem a) {
          a.text = text;
        } else {
          items.add(AssistantItem(text));
        }
      case 'thinking_delta' when text is String:
        if (_openBlock() case final ThinkingItem a) {
          a.text += text;
        } else {
          items.add(ThinkingItem(text));
        }
      case 'thinking' when text is String:
        if (_openBlock() case final ThinkingItem a) {
          a.text = text;
        } else {
          items.add(ThinkingItem(text));
        }
      case 'tool_start' when id is String:
        final name = _str(ev['name']);
        if (_tool(id) case final t?) {
          t
            ..input = ev['input']
            ..name = name;
        } else {
          items.add(ToolItem(id: id, name: name, input: ev['input']));
        }
      case 'tool_output_delta' when id is String && text is String:
        if (_tool(id) case final t?) {
          t._append(text);
          _keepTail(t);
        }
      case 'tool_end' when id is String:
        final output = _str(ev['output']);
        final status = ev['is_error'] == true
            ? ToolStatus.failed
            : ToolStatus.done;
        if (_tool(id) case final t?) {
          if (output.isNotEmpty) t.output = _capped(output);
          t.status = status;
        } else {
          items.add(
            ToolItem(
              id: id,
              name: 'tool',
              input: null,
              output: _capped(output),
              status: status,
            ),
          );
        }
      case 'approval' when id is String:
        items.add(
          ApprovalItem(
            id: id,
            title: _str(ev['title']),
            detail: _str(ev['detail']),
          ),
        );
        _pending++;
      case 'approval_answered' when id is String:
        for (var i = items.length - 1; i >= 0; i--) {
          final it = items[i];
          if (it is ApprovalItem && it.id == id) {
            if (it.state == ApprovalState.pending) _pending--;
            it.state = ev['allow'] == true
                ? ApprovalState.allowed
                : ApprovalState.denied;
            break;
          }
        }
      case 'question' when id is String:
        items.add(
          QuestionItem(id: id, questions: Question.listFrom(ev['questions'])),
        );
        _pending++;
      case 'question_answered' when id is String:
        for (var i = items.length - 1; i >= 0; i--) {
          final it = items[i];
          if (it is QuestionItem && it.id == id) {
            if (it.pending) _pending--;
            final a = ev['answers'];
            it.answers = [
              if (a is List)
                for (final s in a) _str(s),
            ];
            final r = ev['reply'];
            it.reply = r is String ? r : null;
            break;
          }
        }
      case 'turn_started':
        if (!exited) busy = true;
      case 'background_tasks':
        final t = ev['tasks'];
        background = t is List ? List.of(t) : const [];
      case 'turn_done':
        busy = false;
        _blockClosed = true;
        for (final i in items) {
          if (i is ToolItem && i.status == ToolStatus.running) {
            i.status = ToolStatus.done;
          }
        }
        _expirePending();
        if (injected.isNotEmpty) {
          if (_injectGrace) {
            _settleInjected();
          } else {
            _injectGrace = true;
            busy = true;
          }
        }
      case 'notice' when text is String:
        items.add(NoticeItem(text));
      case 'error':
        items.add(ErrorItem(_str(ev['message'])));
      case 'exited':
        busy = false;
        _injectGrace = false;
        exited = true;
        background = const [];
        _expirePending();
        final c = ev['code'];
        final code = c is int ? c : null;
        final tail = _str(ev['stderr_tail']);
        // A device has no stop flag: a signal is never clean here.
        final clean = code == 0 && tail.trim().isEmpty;
        if (!clean) items.add(ErrorItem(exitMessage(code, tail)));
      // session, worktree and subagent are metadata; unknown kinds are
      // ignored.
      default:
        break;
    }
  }
}

/// `header` of a chat snapshot.
@immutable
class ChatHeader {
  const ChatHeader({
    required this.chatId,
    required this.provider,
    required this.project,
    this.created = 0,
    this.origin,
  });

  factory ChatHeader.from(Object? j) {
    final m = j is Map ? j : const {};
    final o = m['origin'];
    final c = m['created'];
    return ChatHeader(
      chatId: _str(m['chat_id']),
      provider: _str(m['provider']),
      project: _str(m['project']),
      created: c is int ? c : 0,
      origin: o is String ? o : null,
    );
  }

  final String chatId;
  final String provider;
  final String project;
  final int created;
  final String? origin;
}

List<String> _strings(Object? j) => [
  if (j is List)
    for (final s in j)
      if (s is String) s,
];

/// A `chat/<id>` snapshot.
@immutable
class ChatSnapshot {
  const ChatSnapshot({
    required this.header,
    required this.items,
    required this.firstIndex,
    required this.working,
    required this.queued,
    this.busy,
    this.turnElapsedMs,
  });

  /// Null if [j] isn't a snapshot.
  static ChatSnapshot? from(Object? j) {
    if (j is! Map || j['items'] is! List) return null;
    final f = j['first_index'];
    final b = j['busy'];
    final e = j['turn_elapsed_ms'];
    return ChatSnapshot(
      header: ChatHeader.from(j['header']),
      items: Item.listFrom(j['items']),
      firstIndex: f is int ? f : 0,
      working: j['working'] == true,
      busy: b is bool ? b : null,
      turnElapsedMs: e is int && e >= 0 ? e : null,
      queued: _strings(j['queued']),
    );
  }

  final ChatHeader header;
  final List<Item> items;
  final int firstIndex;
  final bool working;

  /// A turn is running (null from desktops that don't say).
  final bool? busy;

  /// How long the running turn has taken, by the desktop's clock (null
  /// when idle, or from desktops that don't say).
  final int? turnElapsedMs;
  final List<String> queued;
}

/// A `chat/<id>` event: a batch of `ChatEvent`s and the queue after it.
@immutable
class ChatBatch {
  const ChatBatch(this.events, this.queued);

  static ChatBatch? from(Object? j) {
    if (j is! Map) return null;
    final e = j['events'];
    return ChatBatch(e is List ? e : const [], _strings(j['queued']));
  }

  final List<Object?> events;
  final List<String> queued;
}
