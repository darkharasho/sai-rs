import 'dart:async';
import 'dart:convert';

import 'dart:math' as math;

import 'package:clock/clock.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../layout/shell_state.dart';
import '../link/connections.dart';
import '../link/link_api.dart';
import 'transcript.dart';

/// A chat on a computer.
@immutable
class ChatKey {
  const ChatKey(this.machineId, this.chatId);

  final String machineId;
  final String chatId;

  @override
  bool operator ==(Object other) =>
      other is ChatKey &&
      other.machineId == machineId &&
      other.chatId == chatId;

  @override
  int get hashCode => Object.hash(machineId, chatId);
}

enum OutgoingState {
  /// On its way to the computer.
  sending,

  /// The computer has it; shown until its `user` event (or the queue)
  /// shows it.
  sent,

  /// It didn't get there: [Outgoing.error] says why; retry sends it again.
  failed,

  /// In the computer's queue (which shows it): not drawn, but kept so it
  /// accounts for its queue entry and a same-text message after it isn't
  /// taken for that one.
  queued,
}

/// A message sent from here, shown at once at the end of the transcript
/// until the computer's copy arrives.
@immutable
class Outgoing {
  const Outgoing({
    required this.id,
    required this.text,
    required this.after,
    this.state = OutgoingState.sending,
    this.error,
  });

  /// Unique within the chat, for retries.
  final int id;
  final String text;

  /// How many items the chat had when it was sent: the computer's copy is
  /// a user item at or after this index (or an entry in its queue).
  final int after;
  final OutgoingState state;
  final String? error;

  Outgoing copyWith({OutgoingState? state, String? Function()? error}) =>
      Outgoing(
        id: id,
        text: text,
        after: after,
        state: state ?? this.state,
        error: error != null ? error() : this.error,
      );
}

/// [shown] (a user item or queue entry from the computer) is [sent] as the
/// computer passed it on: the same text, or with the canvas updates it
/// appends (`with_canvas_ticks`, crates/app/src/project_model.rs).
bool isEchoOf(String shown, String sent) =>
    shown == sent || shown.startsWith('$sent\n\n[Canvas update] ');

/// What the chat screen shows. [items] is a copy, made for each change.
@immutable
class ChatState {
  const ChatState({
    this.header,
    this.items = const [],
    this.firstIndex = 0,
    this.working = false,
    this.busy = false,
    this.turnStart,
    this.lastTurn,
    this.queued = const [],
    this.outbox = const [],
    this.loaded = false,
    this.lost = false,
    this.offline = false,
    this.gone = false,
    this.paging = false,
    this.pagingStopped = false,
    this.sendError,
    this.expanded = const {},
    this.picks = const {},
    this.replying = const {},
    this.answering = const {},
    this.cardErrors = const {},
  });

  final ChatHeader? header;
  final List<Item> items;

  /// The index of [items]' first item in the whole chat.
  final int firstIndex;
  final bool working;

  /// A turn is running (not just background work): the working line shows.
  final bool busy;

  /// When the running turn started, by this device's clock (from the
  /// snapshot's `turn_elapsed_ms`, or when this device saw it start).
  final DateTime? turnStart;

  /// How long the last turn took, once it's over ("Worked for").
  final Duration? lastTurn;
  final List<String> queued;

  /// Messages sent from here the computer's copy hasn't shown yet.
  final List<Outgoing> outbox;

  /// A snapshot has arrived.
  final bool loaded;

  /// The subscription ended; a new one is on its way.
  final bool lost;

  /// The computer can't be reached right now (the link reconnects).
  final bool offline;

  /// The computer turned the subscription down (no such chat).
  final bool gone;

  /// Older items are being fetched.
  final bool paging;

  /// Paging stopped after an empty page or a failure.
  final bool pagingStopped;

  /// Why taking a queued message back or stopping the turn failed.
  final String? sendError;

  /// Open tool cards, thinking blocks and full outputs (see [ChatState]
  /// keys in `cards.dart`).
  final Set<String> expanded;

  /// Picked options of open questions: question id → per question.
  final Map<String, List<Set<int>>> picks;

  /// Question cards with their reply box open.
  final Set<String> replying;

  /// Approvals and questions whose answer is on its way.
  final Set<String> answering;

  /// Why answering a card failed, by its id.
  final Map<String, String> cardErrors;

  /// Shown with "Reconnecting…" in the header, the transcript kept.
  bool get reconnecting => loaded && (lost || offline);

  ChatState copyWith({
    ChatHeader? header,
    List<Item>? items,
    int? firstIndex,
    bool? working,
    bool? busy,
    DateTime? Function()? turnStart,
    Duration? Function()? lastTurn,
    List<String>? queued,
    List<Outgoing>? outbox,
    bool? loaded,
    bool? lost,
    bool? offline,
    bool? gone,
    bool? paging,
    bool? pagingStopped,
    String? Function()? sendError,
    Set<String>? expanded,
    Map<String, List<Set<int>>>? picks,
    Set<String>? replying,
    Set<String>? answering,
    Map<String, String>? cardErrors,
  }) => ChatState(
    header: header ?? this.header,
    items: items ?? this.items,
    firstIndex: firstIndex ?? this.firstIndex,
    working: working ?? this.working,
    busy: busy ?? this.busy,
    turnStart: turnStart != null ? turnStart() : this.turnStart,
    lastTurn: lastTurn != null ? lastTurn() : this.lastTurn,
    queued: queued ?? this.queued,
    outbox: outbox ?? this.outbox,
    loaded: loaded ?? this.loaded,
    lost: lost ?? this.lost,
    offline: offline ?? this.offline,
    gone: gone ?? this.gone,
    paging: paging ?? this.paging,
    pagingStopped: pagingStopped ?? this.pagingStopped,
    sendError: sendError != null ? sendError() : this.sendError,
    expanded: expanded ?? this.expanded,
    picks: picks ?? this.picks,
    replying: replying ?? this.replying,
    answering: answering ?? this.answering,
    cardErrors: cardErrors ?? this.cardErrors,
  );
}

/// What to tell the user about [e]. The computer's own answers
/// (`failed`) are worded for people and shown as they are, except an op or
/// topic it doesn't know (an older sai-rs): then it needs an update. Link
/// internals become a plain sentence; the details go to the log.
/// What [errorText] says when the computer doesn't know an op or topic:
/// not a failure, so lists show it muted ([isUpdateNote]).
const updateNoteText =
    'Update sai-rs on the computer to do this from the phone.';

bool isUpdateNote(String? text) => text == updateNoteText;

String errorText(Object e) {
  switch (e) {
    case LinkError(kind: LinkErrorKind.offline):
      return "Can't reach the computer right now.";
    case LinkError(kind: LinkErrorKind.notPaired):
      return "This computer doesn't know this phone any more. Pair again.";
    case LinkError(kind: LinkErrorKind.timeout):
      return "The computer didn't answer in time.";
    case LinkError(kind: LinkErrorKind.failed, :final message)
        when message.startsWith('unknown op') ||
            message.startsWith('unknown topic'):
      debugPrint('sai: $e');
      return updateNoteText;
    case LinkError(kind: LinkErrorKind.failed, :final message)
        when message.isNotEmpty:
      return message;
    default:
      debugPrint('sai: $e');
      return 'Something went wrong. Try again.';
  }
}

/// One open chat: its `chat/<id>` subscription on the computer's current
/// link, the folded transcript, and what the screen keeps across layout
/// changes (open cards, picks, the scroll position).
class ChatController extends Notifier<ChatState> {
  ChatController(this.key);

  final ChatKey key;

  /// How long to wait before subscribing again after the topic was lost
  /// on a link that is still up.
  static const resubscribeAfter = Duration(seconds: 2);

  /// Items asked for per `chat.page`.
  static const pageSize = 100;

  LinkHandle? _link;
  StreamSubscription<LinkEvent>? _sub;
  Timer? _retry;
  var _transcript = Transcript();

  /// Bumped by every snapshot: a page or a fold started before it is
  /// dropped.
  int _gen = 0;

  /// Everything that changes the transcript (link events, pages) waits
  /// here while a big batch folds off the UI isolate, so it all applies in
  /// order to the transcript that fold hands back.
  final _steps = <FutureOr<void> Function()>[];
  bool _pumping = false;

  /// Paging stopped: an empty page, or a failure (until the next snapshot
  /// or [retryPaging]).
  Timer? _pageTimer;
  Duration _pageBackoff = Duration.zero;

  /// The transcript's scroll offset from the newest item (0 = at the
  /// bottom), kept for when the layout rebuilds the screen.
  double scrollOffset = 0;

  String get _topic => 'chat/${key.chatId}';

  @override
  ChatState build() {
    ref.onDispose(() {
      _retry?.cancel();
      _pageTimer?.cancel();
      unawaited(_sub?.cancel());
      _sub = null;
    });
    ref.listen(
      connectionsProvider.select((c) => c.of(key.machineId)),
      (_, m) => _sync(m),
    );
    final m = ref.read(connectionsProvider).of(key.machineId);
    scheduleMicrotask(() {
      if (ref.mounted) _sync(m);
    });
    return const ChatState();
  }

  void _sync(MachineConnection? m) {
    final offline =
        m == null || !(m.state == ConnState.lan || m.state == ConnState.relay);
    if (offline != state.offline) state = state.copyWith(offline: offline);
    final l = m?.link;
    if (identical(l, _link)) return;
    _retry?.cancel();
    unawaited(_sub?.cancel());
    _sub = null;
    _link = l;
    if (l != null) _listen(l);
  }

  void _listen(LinkHandle link) {
    var delivered = false;
    final Stream<LinkEvent> stream;
    try {
      stream = link.subscribe(_topic);
    } on LinkError catch (e) {
      debugPrint('sai chat: subscribe $_topic: $e');
      return;
    }
    late final StreamSubscription<LinkEvent> sub;
    sub = stream.listen((e) {
      if (!ref.mounted || !identical(_sub, sub)) return;
      if (e is LinkEvent_Lost) {
        _lost(link, delivered);
        return;
      }
      delivered = true;
      _enqueue(() => _linkEvent(e));
    }, onError: (Object e) => debugPrint('sai chat: $_topic: $e'));
    _sub = sub;
  }

  /// The subscription ended. Every topic's first event is a snapshot, so
  /// one that delivered nothing was turned down (no such chat). Otherwise
  /// it is taken up again: here after [resubscribeAfter] while the link is
  /// up, or on the next link the connection manager hands out.
  void _lost(LinkHandle link, bool delivered) {
    _sub = null;
    if (!delivered && link.isConnected && !link.isRefused) {
      state = state.copyWith(gone: true);
      return;
    }
    state = state.copyWith(lost: true);
    if (!link.isConnected || link.isRefused) return;
    _retry?.cancel();
    _retry = Timer(resubscribeAfter, () {
      if (ref.mounted && identical(_link, link) && _sub == null) _listen(link);
    });
  }

  void _enqueue(FutureOr<void> Function() step) {
    _steps.add(step);
    unawaited(_pump());
  }

  Future<void> _pump() async {
    if (_pumping) return;
    _pumping = true;
    try {
      while (_steps.isNotEmpty && ref.mounted) {
        // One failing step (a malformed batch, say) must not stall the
        // ones behind it.
        try {
          final r = _steps.removeAt(0)();
          if (r is Future) await r;
        } catch (e, s) {
          debugPrint('sai chat: ${key.chatId}: step failed: $e\n$s');
        }
      }
    } finally {
      _pumping = false;
    }
  }

  Future<void> _linkEvent(LinkEvent e) async {
    switch (e) {
      case LinkEvent_Snapshot(:final field0):
        _snapshot(_decode(field0));
      case LinkEvent_Event(:final field0):
        final b = ChatBatch.from(_decode(field0));
        if (b == null) return;
        // A message that starts a turn right after one ended (the queue's
        // next, sent in the same batch): a new turn, timed from now.
        var ended = false;
        var restart = false;
        for (final e in b.events) {
          if (e is! Map) continue;
          if (e['kind'] == 'turn_done') {
            ended = true;
          } else if (ended && e['kind'] == 'user') {
            restart = true;
          }
        }
        if (b.events.length > Transcript.isolateBatch) {
          final gen = _gen;
          final t = await ref.read(batchFolderProvider)(_transcript, b.events);
          if (!ref.mounted || gen != _gen) return;
          _transcript = t;
        } else {
          _transcript.applyAll(b.events);
        }
        _publish(queued: b.queued, newTurn: restart);
      default:
        break;
    }
  }

  void _snapshot(Object? j) {
    final s = ChatSnapshot.from(j);
    if (s == null) return;
    _gen++;
    _transcript = Transcript.fromSnapshot(
      s.items,
      working: s.working,
      busy: s.busy,
    );
    _pageTimer?.cancel();
    _pageBackoff = Duration.zero;
    final busy = _transcript.busy;
    final now = clock.now();
    final DateTime? start;
    if (!busy) {
      start = null;
    } else if (s.turnElapsedMs case final ms?) {
      start = now.subtract(Duration(milliseconds: ms));
    } else {
      // An older desktop (no `turn_elapsed_ms`): from when this device saw
      // the turn (still the one it was timing, after a reconnect). A turn
      // that started before this device looked reads short, and one that
      // ended and restarted while it was away keeps the old start.
      start = state.turnStart ?? now;
    }
    state = state.copyWith(
      header: s.header,
      items: List.unmodifiable(_transcript.items),
      firstIndex: s.firstIndex,
      working: _transcript.working,
      busy: busy,
      turnStart: () => start,
      // A turn that ended out of sight took an unknown time.
      lastTurn: () => busy || state.turnStart != null ? null : state.lastTurn,
      queued: s.queued,
      outbox: _reconcile(
        state.outbox,
        _transcript.items,
        s.firstIndex,
        s.queued,
      ),
      loaded: true,
      lost: false,
      gone: false,
      paging: false,
      pagingStopped: false,
      answering: _stillOpen(state.answering),
    );
  }

  void _publish({List<String>? queued, bool newTurn = false}) {
    final busy = _transcript.busy;
    var start = state.turnStart;
    var last = state.lastTurn;
    // As the desktop times turns (ChatCore): from when one starts to when
    // it ends.
    if (busy && (start == null || newTurn)) {
      start = clock.now();
      last = null;
    } else if (!busy && start != null) {
      last = clock.now().difference(start);
      start = null;
    }
    state = state.copyWith(
      items: List.unmodifiable(_transcript.items),
      working: _transcript.working,
      busy: busy,
      turnStart: () => start,
      lastTurn: () => last,
      queued: queued,
      outbox: _reconcile(
        state.outbox,
        _transcript.items,
        state.firstIndex,
        queued ?? state.queued,
      ),
      answering: _stillOpen(state.answering),
    );
  }

  /// [outbox] after what the computer now shows, whatever each row's state
  /// (a failed send may have got there after all). Each row takes one
  /// match of its text, exactly or with the canvas updates the computer
  /// appends ([isEchoOf]); rows on their way or delivered go first, oldest
  /// first, then failed ones, so a retyped message isn't taken for a
  /// failed one:
  ///
  /// - a user item at or after the row's [Outgoing.after] index: done,
  ///   dropped;
  /// - else an entry of [queued]: kept as [OutgoingState.queued], so it
  ///   keeps that entry and a same-text row after it doesn't take it;
  /// - else a row that was queued has left the queue (taken back, or sent
  ///   beyond what's loaded): dropped.
  static List<Outgoing> _reconcile(
    List<Outgoing> outbox,
    List<Item> items,
    int firstIndex,
    List<String> queued,
  ) {
    if (outbox.isEmpty) return outbox;
    final usedItems = <int>{};
    final usedQueued = <int>{};
    // Per row: null dropped, else what it becomes.
    final next = List<Outgoing?>.of(outbox);
    var changed = false;
    void settle(int r) {
      final o = outbox[r];
      for (var i = math.max(0, o.after - firstIndex); i < items.length; i++) {
        final it = items[i];
        if (it is UserItem &&
            !usedItems.contains(i) &&
            isEchoOf(it.text, o.text)) {
          usedItems.add(i);
          next[r] = null;
          changed = true;
          return;
        }
      }
      for (var q = 0; q < queued.length; q++) {
        if (!usedQueued.contains(q) && isEchoOf(queued[q], o.text)) {
          usedQueued.add(q);
          if (o.state != OutgoingState.queued) {
            next[r] = o.copyWith(
              state: OutgoingState.queued,
              error: () => null,
            );
            changed = true;
          }
          return;
        }
      }
      if (o.state == OutgoingState.queued) {
        next[r] = null;
        changed = true;
      }
    }

    for (var r = 0; r < outbox.length; r++) {
      if (outbox[r].state != OutgoingState.failed) settle(r);
    }
    for (var r = 0; r < outbox.length; r++) {
      if (outbox[r].state == OutgoingState.failed) settle(r);
    }
    return changed ? [for (final o in next) ?o] : outbox;
  }

  /// The ids of [ids] whose card is still open (an answer on its way
  /// ends when the computer's event closes the card).
  Set<String> _stillOpen(Set<String> ids) {
    if (ids.isEmpty) return ids;
    final open = {
      for (final i in _transcript.items)
        if (i is ApprovalItem && i.state == ApprovalState.pending)
          i.id
        else if (i is QuestionItem && i.pending)
          i.id,
    };
    return ids.intersection(open);
  }

  static Object? _decode(String s) {
    try {
      return jsonDecode(s);
    } on FormatException {
      return null;
    }
  }

  Future<Object?> _call(String op, Map<String, Object?> args) {
    final l = _link;
    if (l == null) {
      return Future.error(
        const LinkError(LinkErrorKind.offline, 'not connected'),
      );
    }
    return l.call(op, {'chat_id': key.chatId, ...args});
  }

  int _nextOutgoing = 0;

  /// Send [text]: queued after the running turn while working (the
  /// computer sends it at once if nothing runs by then). It shows at once
  /// at the end of the transcript, "sending…" until the computer has it;
  /// true as soon as it's on its way (the box can be cleared).
  Future<bool> send(String text) async {
    if (text.trim().isEmpty) return false;
    final o = Outgoing(
      id: _nextOutgoing++,
      text: text,
      after: state.firstIndex + state.items.length,
    );
    state = state.copyWith(outbox: [...state.outbox, o], sendError: () => null);
    unawaited(_deliver(o.id));
    return true;
  }

  /// Send outgoing message [id] again after it failed.
  void retry(int id) {
    final o = _outgoing(id);
    if (o == null || o.state != OutgoingState.failed) return;
    _setOutgoing(id, (o) => o.copyWith(state: OutgoingState.sending));
    unawaited(_deliver(id));
  }

  /// Drop outgoing message [id] that failed.
  void discard(int id) => state = state.copyWith(
    outbox: [
      for (final o in state.outbox)
        if (o.id != id || o.state != OutgoingState.failed) o,
    ],
  );

  Outgoing? _outgoing(int id) {
    for (final o in state.outbox) {
      if (o.id == id) return o;
    }
    return null;
  }

  void _setOutgoing(int id, Outgoing Function(Outgoing) f) => state = state
      .copyWith(outbox: [for (final o in state.outbox) o.id == id ? f(o) : o]);

  Future<void> _deliver(int id) async {
    final o = _outgoing(id);
    if (o == null) return;
    try {
      await _call(state.working ? 'chat.queue' : 'chat.send', {'text': o.text});
      if (!ref.mounted) return;
      // Still shown (its event hasn't come yet): no longer "sending…".
      _setOutgoing(
        id,
        (o) => o.state == OutgoingState.sending
            ? o.copyWith(state: OutgoingState.sent)
            : o,
      );
    } catch (e) {
      if (!ref.mounted) return;
      // Unless the computer has shown it meanwhile (queued).
      _setOutgoing(
        id,
        (o) => o.state == OutgoingState.sending
            ? o.copyWith(state: OutgoingState.failed, error: () => errorText(e))
            : o,
      );
    }
  }

  /// Take queued message [index] back.
  Future<void> unqueue(int index) async {
    if (index >= state.queued.length) return;
    try {
      await _call('chat.unqueue', {
        'index': index,
        'text': state.queued[index],
      });
    } catch (e) {
      if (ref.mounted) state = state.copyWith(sendError: () => errorText(e));
    }
  }

  /// Stop the running turn.
  Future<void> interrupt() async {
    try {
      await _call('chat.interrupt', {});
    } catch (e) {
      if (ref.mounted) state = state.copyWith(sendError: () => errorText(e));
    }
  }

  Future<void> _answerCard(
    String id,
    String op,
    Map<String, Object?> args,
  ) async {
    if (state.answering.contains(id)) return;
    state = state.copyWith(
      answering: {...state.answering, id},
      cardErrors: {...state.cardErrors}..remove(id),
    );
    try {
      await _call(op, args);
      // The card changes when the computer's event comes back.
    } catch (e) {
      if (!ref.mounted) return;
      state = state.copyWith(
        answering: {...state.answering}..remove(id),
        cardErrors: {...state.cardErrors, id: errorText(e)},
      );
    }
  }

  /// Answer approval [id].
  Future<void> respond(String id, {required bool allow}) =>
      _answerCard(id, 'chat.respond', {'approval_id': id, 'allow': allow});

  /// Answer question [id]: one answer per question (`[]` skips them all),
  /// or a typed [reply].
  Future<void> answer(String id, List<String> answers, {String? reply}) =>
      _answerCard(id, 'chat.answer', {
        'question_id': id,
        'answers': answers,
        'reply': reply,
      });

  /// Pick option [option] of question [q] of card [id]. A lone
  /// single-choice question answers at once.
  void pick(QuestionItem item, int q, int option) {
    final qs = item.questions;
    if (q >= qs.length) return;
    final picks = [
      for (var i = 0; i < qs.length; i++)
        {...?state.picks[item.id]?.elementAtOrNull(i)},
    ];
    if (qs[q].multiSelect) {
      if (!picks[q].remove(option)) picks[q].add(option);
    } else {
      picks[q] = {option};
    }
    state = state.copyWith(picks: {...state.picks, item.id: picks});
    if (qs.length == 1 && !qs[0].multiSelect) {
      unawaited(answer(item.id, [qs[0].options[option].label]));
    }
  }

  /// Every question of [item] has a pick.
  bool ready(QuestionItem item) {
    final p = state.picks[item.id];
    if (p == null) return false;
    for (var i = 0; i < item.questions.length; i++) {
      if (p.elementAtOrNull(i)?.isNotEmpty != true) return false;
    }
    return true;
  }

  /// Send [item]'s picks: labels joined with ", " per question.
  Future<void> submitPicks(QuestionItem item) {
    final p = state.picks[item.id] ?? const [];
    final answers = [
      for (var i = 0; i < item.questions.length; i++)
        ((p.elementAtOrNull(i) ?? const <int>{}).toList()..sort())
            .map((o) => item.questions[i].options.elementAtOrNull(o)?.label)
            .whereType<String>()
            .join(', '),
    ];
    return answer(item.id, answers);
  }

  /// Open or close the reply box of question [id].
  void toggleReply(String id) {
    final r = {...state.replying};
    if (!r.remove(id)) r.add(id);
    state = state.copyWith(replying: r);
  }

  /// Open or close [what] (a card's key).
  void toggle(String what) {
    final e = {...state.expanded};
    if (!e.remove(what)) e.add(what);
    state = state.copyWith(expanded: e);
  }

  /// Fetch the items before the first one shown. Stops after an empty
  /// page or a failure, until the next snapshot or [retryPaging].
  Future<void> pageBack() async {
    final before = state.firstIndex;
    if (!state.loaded || state.paging || state.pagingStopped || before <= 0) {
      return;
    }
    final gen = _gen;
    state = state.copyWith(paging: true);
    try {
      final r = await _call('chat.page', {'before': before, 'limit': pageSize});
      if (!ref.mounted || gen != _gen) return;
      // In line with the link's events: a fold in flight hands back the
      // transcript the page goes into.
      _enqueue(() => _insertPage(gen, before, r));
    } catch (e) {
      debugPrint('sai chat: page: $e');
      if (!ref.mounted || gen != _gen) return;
      _pageBackoff = _pageBackoff == Duration.zero
          ? pageRetryFirst
          : _pageBackoff * 2 > pageRetryMax
          ? pageRetryMax
          : _pageBackoff * 2;
      state = state.copyWith(paging: false, pagingStopped: true);
    }
  }

  /// First wait before paging again after a failure; it doubles up to
  /// [pageRetryMax].
  static const pageRetryFirst = Duration(seconds: 2);
  static const pageRetryMax = Duration(seconds: 30);

  void _insertPage(int gen, int before, Object? r) {
    if (gen != _gen || before != state.firstIndex) {
      state = state.copyWith(paging: false);
      return;
    }
    final m = r is Map ? r : const {};
    final f = m['first_index'];
    final first = f is int ? f : before;
    var older = Item.listFrom(m['items']);
    // Only what comes before the first item shown.
    if (first + older.length > before) {
      older = older.sublist(0, (before - first).clamp(0, older.length));
    }
    _pageBackoff = Duration.zero;
    _transcript.items.insertAll(0, older);
    state = state.copyWith(
      items: List.unmodifiable(_transcript.items),
      firstIndex: older.isEmpty ? before : first,
      paging: false,
      // Nothing came back: don't ask again until told to.
      pagingStopped: older.isEmpty,
    );
  }

  /// Page again after it stopped: now, or once the backoff after a
  /// failure is over.
  void retryPaging() {
    if (!state.pagingStopped) return;
    _pageTimer?.cancel();
    _pageTimer = Timer(_pageBackoff, () {
      if (!ref.mounted) return;
      state = state.copyWith(pagingStopped: false);
      unawaited(pageBack());
    });
  }
}

/// Folds a big batch off the UI isolate; tests swap it to hold a fold in
/// flight.
typedef BatchFolder = Future<Transcript> Function(
  Transcript t,
  List<Object?> events,
);

final batchFolderProvider = Provider<BatchFolder>(
  (ref) =>
      (t, events) => t.applyBatch(events),
);

final chatProvider = NotifierProvider.autoDispose
    .family<ChatController, ChatState, ChatKey>(ChatController.new);

/// Composer drafts, by chat (or new chat): kept here so a layout change
/// that rebuilds the screen keeps them. Not state: nothing redraws on a
/// keystroke.
final draftsProvider = Provider<Map<String, String>>((ref) => {});

/// The agents a new chat can use, in picker order.
const providers = ['claude', 'codex', 'antigravity'];

/// `approval_mode` values, in picker order. A new chat asks by default.
const approvalModes = ['ask', 'auto-edits', 'bypass'];

String providerLabel(String id) => switch (id) {
  'claude' => 'Claude',
  'codex' => 'Codex',
  'antigravity' => 'Antigravity',
  _ => id.isEmpty ? 'Agent' : id,
};

/// A project on a computer, for a new chat.
@immutable
class ProjectKey {
  const ProjectKey(this.machineId, this.project);

  final String machineId;
  final String project;

  @override
  bool operator ==(Object other) =>
      other is ProjectKey &&
      other.machineId == machineId &&
      other.project == project;

  @override
  int get hashCode => Object.hash(machineId, project);
}

@immutable
class NewChatState {
  const NewChatState({
    this.provider = 'claude',
    this.mode = 'ask',
    this.sending = false,
    this.error,
    this.created,
  });

  final String provider;
  final String mode;
  final bool sending;
  final String? error;

  /// The chat `chat.new` made whose first send failed: a retry sends to
  /// it instead of making another.
  final String? created;

  NewChatState copyWith({
    String? provider,
    String? mode,
    bool? sending,
    String? Function()? error,
    String? Function()? created,
  }) => NewChatState(
    provider: provider ?? this.provider,
    mode: mode ?? this.mode,
    sending: sending ?? this.sending,
    error: error != null ? error() : this.error,
    created: created != null ? created() : this.created,
  );
}

/// A chat being started in a project: the provider and approval mode, then
/// `chat.new` and its first `chat.send`.
class NewChat extends Notifier<NewChatState> {
  NewChat(this.key);

  final ProjectKey key;

  @override
  NewChatState build() => const NewChatState();

  // Another agent or mode needs another chat: the one made for the old
  // choice is left (the computer drops it, never sent to).
  void setProvider(String p) => state = state.copyWith(
    provider: p,
    created: p == state.provider ? null : () => null,
  );
  void setMode(String m) => state = state.copyWith(
    mode: m,
    created: m == state.mode ? null : () => null,
  );

  /// Start the chat with [text]. True once it is sent; the shell then
  /// shows the chat.
  Future<bool> start(String text) async {
    if (text.trim().isEmpty || state.sending) return false;
    final link = ref.read(connectionsProvider).of(key.machineId)?.link;
    if (link == null) {
      state = state.copyWith(
        error: () => "Can't reach the computer right now.",
      );
      return false;
    }
    state = state.copyWith(sending: true, error: () => null);
    String? id = state.created;
    try {
      if (id == null) {
        final r = await link.call('chat.new', {
          'project': key.project,
          'provider': state.provider,
          'approval_mode': state.mode,
        });
        final made = r is Map ? r['chat_id'] : null;
        if (made is! String) {
          throw const LinkError(LinkErrorKind.failed, 'no chat id');
        }
        id = made;
        if (ref.mounted) state = state.copyWith(created: () => made);
      }
      await link.call('chat.send', {'chat_id': id, 'text': text});
      if (!ref.mounted) return true;
      state = state.copyWith(sending: false, created: () => null);
      final shell = ref.read(shellProvider);
      if (shell.newChat &&
          shell.machineId == key.machineId &&
          shell.project == key.project) {
        ref.read(shellProvider.notifier).chatCreated(id);
      }
      return true;
    } catch (e) {
      if (ref.mounted) {
        // A chat whose first send failed may be gone: then start over.
        final gone = e is LinkError && e.message.contains('unknown chat');
        state = state.copyWith(
          sending: false,
          error: () => errorText(e),
          created: gone ? () => null : null,
        );
      }
      return false;
    }
  }
}

final newChatProvider =
    NotifierProvider.family<NewChat, NewChatState, ProjectKey>(NewChat.new);
