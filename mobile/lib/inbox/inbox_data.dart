import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../link/connections.dart';
import '../link/link_api.dart';

/// A chat as the `workspaces` topic lists it.
@immutable
class ChatSummary {
  const ChatSummary({
    required this.id,
    required this.title,
    required this.status,
    required this.modified,
    this.origin,
  });

  final String id;
  final String title;

  /// `idle`, `working`, `waiting` or `background` (others shown as is).
  final String status;

  /// Seconds since the Unix epoch.
  final int modified;

  /// The device that started it, when one did.
  final String? origin;

  /// An approval or question is open on the computer.
  bool get waiting => status == 'waiting';

  static ChatSummary? from(Object? j) {
    if (j is! Map) return null;
    final id = j['id'];
    if (id is! String) return null;
    final title = j['title'];
    final status = j['status'];
    final modified = j['modified'];
    final origin = j['origin'];
    return ChatSummary(
      id: id,
      title: title is String && title.trim().isNotEmpty
          ? title
          : 'Untitled chat',
      status: status is String ? status : 'idle',
      modified: modified is num ? modified.toInt() : 0,
      origin: origin is String ? origin : null,
    );
  }
}

/// A project a computer has open or recent (the protocol's `Workspace`).
@immutable
class Workspace {
  const Workspace({
    required this.root,
    required this.name,
    this.chats = const [],
  });

  /// The computer's canonical path of the project.
  final String root;
  final String name;
  final List<ChatSummary> chats;

  static Workspace? from(Object? j) {
    if (j is! Map) return null;
    final root = j['root'];
    if (root is! String) return null;
    final name = j['name'];
    final chats = j['chats'];
    return Workspace(
      root: root,
      name: name is String && name.isNotEmpty
          ? name
          : root.split('/').lastWhere((s) => s.isNotEmpty, orElse: () => root),
      chats: [
        if (chats is List)
          for (final c in chats) ?ChatSummary.from(c),
      ],
    );
  }

  /// A `[Workspace]` snapshot; entries that don't parse are skipped.
  static List<Workspace> listFrom(Object? j) => [
    if (j is List)
      for (final w in j) ?Workspace.from(w),
  ];
}

enum NoticeKind { done, approval, question, error }

/// One `notify` event.
@immutable
class Notice {
  const Notice({
    required this.kind,
    required this.chatId,
    this.project = '',
    this.title = '',
    this.message = '',
    this.seq = 0,
  });

  final NoticeKind kind;
  final String chatId;
  final String project;
  final String title;
  final String message;

  /// When it arrived, on the inbox's own clock (see [Inbox]).
  final int seq;

  /// Waits on the user: an approval or a question.
  bool get pending =>
      kind == NoticeKind.approval || kind == NoticeKind.question;

  /// Null for an unknown `kind` (the protocol says to ignore those) or a
  /// malformed event.
  static Notice? from(Object? j, {int seq = 0}) {
    if (j is! Map) return null;
    final kind = switch (j['kind']) {
      'done' => NoticeKind.done,
      'approval' => NoticeKind.approval,
      'question' => NoticeKind.question,
      'error' => NoticeKind.error,
      _ => null,
    };
    final chat = j['chat_id'];
    if (kind == null || chat is! String) return null;
    String str(String k) => j[k] is String ? j[k] as String : '';
    return Notice(
      kind: kind,
      chatId: chat,
      project: str('project'),
      title: str('title'),
      message: str('message'),
      seq: seq,
    );
  }
}

/// What one computer last told the inbox.
@immutable
class MachineFeed {
  const MachineFeed({
    this.workspaces = const [],
    this.received = false,
    this.workspacesSeq = 0,
    this.notices = const {},
  });

  final List<Workspace> workspaces;

  /// A `workspaces` snapshot has arrived at least once.
  final bool received;

  /// When the latest snapshot arrived (the inbox's clock).
  final int workspacesSeq;

  /// The latest approval or question per chat id.
  final Map<String, Notice> notices;

  /// The open approval or question of [chat], or null. A chat the computer
  /// marks `waiting` is pending even before its notice arrives; a notice is
  /// pending until a later snapshot shows the chat no longer waiting.
  Notice? pendingOf(ChatSummary chat) {
    final n = notices[chat.id];
    if (n != null && (chat.waiting || n.seq > workspacesSeq)) return n;
    return null;
  }

  bool isPending(ChatSummary chat) => chat.waiting || pendingOf(chat) != null;

  bool projectPending(Workspace w) => w.chats.any(isPending);

  bool get anyPending => workspaces.any(projectPending);

  MachineFeed copyWith({
    List<Workspace>? workspaces,
    bool? received,
    int? workspacesSeq,
    Map<String, Notice>? notices,
  }) => MachineFeed(
    workspaces: workspaces ?? this.workspaces,
    received: received ?? this.received,
    workspacesSeq: workspacesSeq ?? this.workspacesSeq,
    notices: notices ?? this.notices,
  );

  /// The projects with pending ones first, each with its chats pending
  /// first, then newest first. Sorting is stable.
  List<Workspace> sorted() {
    final ws = [
      for (final w in workspaces)
        Workspace(
          root: w.root,
          name: w.name,
          chats: _stableSort(w.chats, (a, b) {
            final p = (isPending(b) ? 1 : 0) - (isPending(a) ? 1 : 0);
            return p != 0 ? p : b.modified.compareTo(a.modified);
          }),
        ),
    ];
    return _stableSort(
      ws,
      (a, b) => (projectPending(b) ? 1 : 0) - (projectPending(a) ? 1 : 0),
    );
  }
}

List<T> _stableSort<T>(List<T> xs, int Function(T, T) cmp) {
  final indexed = [for (var i = 0; i < xs.length; i++) (i, xs[i])];
  indexed.sort((a, b) {
    final c = cmp(a.$2, b.$2);
    return c != 0 ? c : a.$1.compareTo(b.$1);
  });
  return [for (final e in indexed) e.$2];
}

@immutable
class InboxState {
  const InboxState([this.feeds = const {}]);

  /// Per computer (desktop id).
  final Map<String, MachineFeed> feeds;

  MachineFeed of(String desktopId) => feeds[desktopId] ?? const MachineFeed();
}

class _Subs {
  _Subs(this.link);

  final LinkHandle link;
  StreamSubscription<LinkEvent>? workspaces;
  StreamSubscription<LinkEvent>? notify;
  final retry = <String, Timer>{};

  void cancel() {
    for (final t in retry.values) {
      t.cancel();
    }
    unawaited(workspaces?.cancel());
    unawaited(notify?.cancel());
  }
}

/// The inbox's data: every paired computer's `workspaces` and `notify`
/// topics, subscribed on each link [connectionsProvider] hands out. What a
/// computer last sent stays (shown as is) while it is offline; a forgotten
/// computer's goes.
class Inbox extends Notifier<InboxState> {
  final _subs = <String, _Subs>{};

  /// The inbox's clock: bumped for every message, so a notice can be told
  /// apart from a snapshot that came after it.
  int _seq = 0;

  @override
  InboxState build() {
    ref.onDispose(() {
      for (final s in _subs.values) {
        s.cancel();
      }
      _subs.clear();
    });
    ref.listen(connectionsProvider, (_, next) => _sync(next));
    _sync(ref.read(connectionsProvider), building: true);
    return const InboxState();
  }

  void _sync(ConnectionsState conns, {bool building = false}) {
    final ids = {for (final m in conns.machines) m.id};
    for (final id in [..._subs.keys]) {
      if (!ids.contains(id)) _subs.remove(id)!.cancel();
    }
    if (!building && conns.loaded) {
      final gone = state.feeds.keys.where((id) => !ids.contains(id));
      if (gone.isNotEmpty) {
        state = InboxState({
          for (final e in state.feeds.entries)
            if (ids.contains(e.key)) e.key: e.value,
        });
      }
    }
    for (final m in conns.machines) {
      final l = m.link;
      final have = _subs[m.id];
      if (have != null && identical(have.link, l)) continue;
      have?.cancel();
      _subs.remove(m.id);
      if (l != null) _subscribe(m.id, l);
    }
  }

  /// How long to wait before subscribing again after a topic was lost
  /// on a link that is still up.
  static const resubscribeAfter = Duration(seconds: 2);

  void _subscribe(String id, LinkHandle link) {
    final s = _Subs(link);
    _subs[id] = s;
    _listen(id, s, 'workspaces');
    _listen(id, s, 'notify');
  }

  /// Listen to [topic] on [s]'s link.
  ///
  /// `lost` also ends a `sub` the desktop rejected (an older desktop
  /// without the topic) and every subscription of a closed or refused
  /// link. So the topic is subscribed again (after [resubscribeAfter])
  /// only when it had delivered something and the link is still up: the
  /// desktop ended a working subscription, or something else took the
  /// topic over on this link. A closed or refused link is left to
  /// [_sync], which subscribes on the next link [connectionsProvider]
  /// hands out.
  void _listen(String id, _Subs s, String topic) {
    bool mine() => identical(_subs[id], s) && ref.mounted;
    var delivered = false;
    void lost() {
      final l = s.link;
      // Every topic's first event is a snapshot (`notify`'s is `null`:
      // docs/link-protocol.md §11), so nothing delivered means rejected.
      if (!delivered || !l.isConnected || l.isRefused) {
        debugPrint('sai inbox: $topic ended on ${l.path} link');
        return;
      }
      s.retry[topic]?.cancel();
      s.retry[topic] = Timer(resubscribeAfter, () {
        if (mine()) _listen(id, s, topic);
      });
    }

    final Stream<LinkEvent> stream;
    try {
      stream = s.link.subscribe(topic);
    } on LinkError catch (e) {
      // The link closed under us; the next one resubscribes.
      debugPrint('sai inbox: subscribe $topic: $e');
      return;
    }
    final sub = stream.listen(
      (e) {
        if (!mine()) return;
        if (e is! LinkEvent_Lost) delivered = true;
        switch (e) {
          case LinkEvent_Lost():
            lost();
          case LinkEvent_Snapshot(:final field0) when topic == 'workspaces':
            _workspaces(id, Workspace.listFrom(_decode(field0)));
          case LinkEvent_Event(:final field0) when topic == 'notify':
            _notice(id, Notice.from(_decode(field0), seq: ++_seq));
          default:
            break;
        }
      },
      // Older computers have no `notify`: chats still show `waiting`.
      onError: (Object e) => debugPrint('sai inbox: $topic: $e'),
    );
    if (topic == 'workspaces') {
      s.workspaces = sub;
    } else {
      s.notify = sub;
    }
  }

  void _workspaces(String id, List<Workspace> list) {
    final chats = {
      for (final w in list)
        for (final c in w.chats) c.id,
    };
    _update(id, (f) {
      // Notices of chats the computer no longer lists go, unless they
      // came after the previous snapshot (this one may predate the chat).
      final notices = {
        for (final e in f.notices.entries)
          if (chats.contains(e.key) || e.value.seq > f.workspacesSeq)
            e.key: e.value,
      };
      return f.copyWith(
        workspaces: list,
        received: true,
        workspacesSeq: ++_seq,
        notices: notices,
      );
    });
  }

  void _notice(String id, Notice? n) {
    if (n == null) return;
    _update(id, (f) {
      final notices = Map.of(f.notices);
      if (n.pending) {
        notices[n.chatId] = n;
      } else {
        notices.remove(n.chatId);
      }
      return f.copyWith(notices: notices);
    });
  }

  static Object? _decode(String s) {
    try {
      return jsonDecode(s);
    } on FormatException {
      return null;
    }
  }

  void _update(String id, MachineFeed Function(MachineFeed) f) {
    state = InboxState({...state.feeds, id: f(state.of(id))});
  }
}

final inboxProvider = NotifierProvider<Inbox, InboxState>(Inbox.new);
