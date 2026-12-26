import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:sai_rs/link/link_api.dart';

/// A scriptable [LinkApi] for widget and unit tests: no Rust, no network.
///
/// - Pairing: set [nextAttempt] (or [pairError]); [pairCalls] records each
///   call. A [FakePairAttempt] answers `matches` when the test says so.
/// - Pairings: [paired] is the store; a successful `matches` adds to it.
/// - Connecting: every successful connect hands out a fresh [FakeLink], as
///   the real API does; a closed link is never reopened. [link] is the
///   latest one for a desktop (made ahead of time if none was handed out
///   yet, so a test can set it up before the connect). [setupLink] runs on
///   each fresh link (reply handlers, topics). [connectErrors] make a
///   connect fail; [connectCalls] records each call; [handedOut] lists
///   every link a desktop got, oldest first.
class FakeLinkApi implements LinkApi {
  final paired = <PairingInfo>[];

  /// The next `pairCode`/`pairQr` result.
  FakePairAttempt? nextAttempt;

  /// When set, `pairCode`/`pairQr` throw it.
  LinkError? pairError;

  /// Completes the pair call; null answers at once. Lets a test hold the
  /// "reaching the computer" step.
  Completer<void>? pairGate;
  final pairCalls = <FakePairCall>[];

  /// The latest link per desktop: handed out, or waiting for the next
  /// connect.
  final links = <String, FakeLink>{};
  final handedOut = <String, List<FakeLink>>{};

  /// Runs on every link before it's handed out.
  void Function(String desktopId, FakeLink link)? setupLink;
  final connectErrors = <String, LinkError>{};

  /// Completes connects; null answers at once.
  Completer<void>? connectGate;
  final connectCalls = <FakeConnectCall>[];

  final forgotten = <String>[];
  int identitiesMade = 0;

  /// A pairing for desktop [id] named [name].
  static PairingInfo machine(String id, [String? name]) => PairingInfo(
    desktopId: id,
    name: name ?? id,
    publicB64: base64Encode(List.filled(32, id.hashCode & 0xff)),
  );

  /// The latest link for [desktopId]: the one handed out last, or (made
  /// if missing) the one the next connect will hand out.
  FakeLink link(String desktopId) => links.putIfAbsent(desktopId, FakeLink.new);

  @override
  Uint8List newIdentity() {
    identitiesMade++;
    return Uint8List.fromList(List.generate(32, (i) => i + identitiesMade));
  }

  Future<PairAttemptHandle> _pair(FakePairCall call) async {
    pairCalls.add(call);
    await pairGate?.future;
    if (pairError case final e?) throw e;
    final a = nextAttempt ?? FakePairAttempt();
    a._api = this;
    return a;
  }

  @override
  Future<PairAttemptHandle> pairCode({
    required Device device,
    required String code,
    required String name,
    required String kind,
    String relay = '',
  }) => _pair(FakePairCall(code: code, name: name, kind: kind));

  @override
  Future<PairAttemptHandle> pairQr({
    required Device device,
    required String uri,
    required String name,
    required String kind,
    String? lanHint,
  }) => _pair(FakePairCall(uri: uri, name: name, kind: kind, lanHint: lanHint));

  /// When set, `pairings` throws it (an unreadable pairings.json).
  Object? pairingsError;

  @override
  List<PairingInfo> pairings(Device device) {
    if (pairingsError case final e?) throw e;
    return List.of(paired);
  }

  @override
  void forget(Device device, String desktopId) {
    forgotten.add(desktopId);
    paired.removeWhere((p) => p.desktopId == desktopId);
  }

  @override
  Future<LinkHandle> connect(
    Device device,
    String desktopId, {
    String? lanHint,
  }) async {
    connectCalls.add(FakeConnectCall(desktopId, lanHint));
    await connectGate?.future;
    if (connectErrors[desktopId] case final e?) throw e;
    if (!paired.any((p) => p.desktopId == desktopId)) {
      throw LinkError(LinkErrorKind.notPaired, 'not paired with $desktopId');
    }
    // Reuse a link the test set up ahead of time, never one handed out.
    var l = links[desktopId];
    final given = handedOut.putIfAbsent(desktopId, () => []);
    if (l == null || given.contains(l)) {
      l = FakeLink();
      links[desktopId] = l;
    }
    setupLink?.call(desktopId, l);
    if (l.hostInfo.name == FakeLink.unnamed) {
      l.rename(paired.firstWhere((p) => p.desktopId == desktopId).name);
    }
    given.add(l);
    return l;
  }
}

class FakePairCall {
  FakePairCall({
    this.code,
    this.uri,
    required this.name,
    required this.kind,
    this.lanHint,
  });

  final String? code;
  final String? uri;
  final String name;
  final String kind;
  final String? lanHint;
}

class FakeConnectCall {
  FakeConnectCall(this.desktopId, this.lanHint);

  final String desktopId;
  final String? lanHint;
}

/// A pairing attempt whose `matches` waits until [allow] or [refuse]
/// (or answers at once with [result] / [error] when given up front).
class FakePairAttempt implements PairAttemptHandle {
  FakePairAttempt({this.sas = 'K7Q2MX', this.result, this.error});

  @override
  final String sas;

  /// Answer `matches` with this at once.
  final PairingInfo? result;

  /// Fail `matches` with this at once.
  final LinkError? error;

  FakeLinkApi? _api;
  final _answer = Completer<PairingInfo>();
  bool cancelled = false;
  int matchesCalls = 0;

  /// The computer's owner allows: `matches` gives [info] and it's stored.
  void allow(PairingInfo info) {
    if (_answer.isCompleted) return;
    _api?.paired
      ?..removeWhere((p) => p.desktopId == info.desktopId)
      ..add(info);
    _answer.complete(info);
  }

  /// The pairing fails with [kind].
  void refuse([LinkErrorKind kind = LinkErrorKind.refused]) {
    if (_answer.isCompleted) return;
    // Nobody may be waiting yet: don't report it as unhandled.
    _answer.future.ignore();
    _answer.completeError(LinkError(kind));
  }

  @override
  Future<PairingInfo> matches() {
    matchesCalls++;
    if (result case final r?) allow(r);
    if (error case final e?) refuse(e.kind);
    return _answer.future;
  }

  @override
  void cancel() {
    cancelled = true;
    if (!_answer.isCompleted) {
      _answer.future.ignore();
      _answer.completeError(
        const LinkError(LinkErrorKind.cancelled, 'pairing cancelled'),
      );
    }
  }
}

/// One recorded request: [args] is the decoded JSON (null when empty).
class FakeRequest {
  FakeRequest(this.op, this.args, [this.timeout]);

  final String op;
  final Object? args;

  /// The timeout the caller gave.
  final Duration? timeout;

  @override
  String toString() => 'FakeRequest($op, $args)';
}

/// A link whose requests are answered by [on] handlers and whose topics
/// are [FakeTopic]s the test drives.
class FakeLink implements LinkHandle {
  final requests = <FakeRequest>[];
  final _handlers = <String, FutureOr<Object?> Function(Object? args)>{};
  final _topics = <String, FakeTopic>{};

  @override
  bool get isConnected => connected && !closed;
  bool connected = true;

  @override
  String path = 'lan';

  @override
  bool isRefused = false;

  /// Every feature a current desktop serves; tests of older desktops
  /// replace it.
  static const allFeatures = [
    'chat',
    'workspaces',
    'notify',
    'files',
    'buffer',
    'canvas',
    'chat_unqueue',
    'attachments',
    'buffer_edit',
    'buffer_revert',
  ];

  /// The name until a test gives one: the link then uses its pairing's.
  static const unnamed = 'studio';

  @override
  HostInfo hostInfo = const HostInfo(
    name: unnamed,
    appVersion: '0.9.0',
    features: allFeatures,
  );

  /// The computer now calls itself [name].
  void rename(String name) => hostInfo = HostInfo(
    name: name,
    appVersion: hostInfo.appVersion,
    features: hostInfo.features,
  );

  bool closed = false;
  int closeCalls = 0;

  /// Fail requests whose handler takes longer than their timeout (on the
  /// test's clock).
  bool honourTimeouts = false;
  int retries = 0;

  /// Answer [op] with [handler]'s value (JSON-encoded), or its thrown
  /// [LinkError].
  void on(String op, FutureOr<Object?> Function(Object? args) handler) =>
      _handlers[op] = handler;

  /// Answer [op] with [value] every time.
  void reply(String op, Object? value) => on(op, (_) => value);

  /// The requests made for [op].
  List<FakeRequest> sent(String op) =>
      requests.where((r) => r.op == op).toList();

  /// The topic [name] (made if missing). `notify` starts with the empty
  /// snapshot (`data: null`) the desktop always sends first
  /// (docs/link-protocol.md, `notify`); set its [FakeTopic.hasInitial] to
  /// false to fake a desktop that rejects the topic.
  FakeTopic topic(String name) => _topics.putIfAbsent(name, () {
    final t = FakeTopic();
    if (name == 'notify') t.snapshotOnSubscribe(null);
    return t;
  });

  @override
  Future<String> request(
    String op, {
    String argsJson = '',
    Duration timeout = const Duration(seconds: 15),
  }) async {
    if (closed) throw closedError;
    final args = argsJson.isEmpty ? null : jsonDecode(argsJson);
    requests.add(FakeRequest(op, args, timeout));
    if (!isConnected) {
      throw const LinkError(LinkErrorKind.offline, 'not connected');
    }
    final h = _handlers[op];
    if (h == null) throw LinkError(LinkErrorKind.failed, 'unknown op $op');
    if (!honourTimeouts) return jsonEncode(await h(args));
    // As the real link: no answer within [timeout] fails the request.
    final out = Completer<Object?>();
    final timer = Timer(timeout, () {
      if (!out.isCompleted) {
        out.completeError(const LinkError(LinkErrorKind.timeout, 'timed out'));
      }
    });
    Future.value(h(args)).then(
      (v) {
        if (!out.isCompleted) out.complete(v);
      },
      onError: (Object e) {
        if (!out.isCompleted) out.completeError(e);
      },
    );
    try {
      return jsonEncode(await out.future);
    } finally {
      timer.cancel();
    }
  }

  @override
  Stream<LinkEvent> subscribe(String topic, {String argsJson = ''}) {
    if (closed) throw closedError;
    return this
        .topic(topic)
        ._subscribe(argsJson.isEmpty ? null : jsonDecode(argsJson));
  }

  /// What a closed link throws, as `FfiLinkHandle` does.
  static const closedError = LinkError(LinkErrorKind.offline, 'link closed');

  @override
  void retry() {
    if (closed) throw closedError;
    retries++;
  }

  @override
  Future<void> close() async {
    closeCalls++;
    closed = true;
    for (final t in _topics.values) {
      t.lose();
    }
  }
}

/// A topic on a [FakeLink]. Each subscribe replaces the earlier stream
/// (which gets `lost`), as the real link does.
class FakeTopic {
  /// Sent as the snapshot to every new subscriber, when set.
  Object? initial;
  bool hasInitial = false;

  /// The args of each subscribe, in order.
  final subscribes = <Object?>[];

  /// How many streams were cancelled by their listener (unsubscribed).
  int unsubscribes = 0;

  StreamController<LinkEvent>? _live;

  /// Set the snapshot every new subscriber gets.
  void snapshotOnSubscribe(Object? json) {
    initial = json;
    hasInitial = true;
  }

  /// Someone is subscribed right now.
  bool get isLive => _live != null;

  Stream<LinkEvent> _subscribe(Object? args) {
    subscribes.add(args);
    lose();
    late final StreamController<LinkEvent> c;
    c = StreamController<LinkEvent>(
      onListen: () {
        if (hasInitial) c.add(LinkEvent.snapshot(jsonEncode(initial)));
      },
      onCancel: () {
        if (identical(_live, c)) {
          _live = null;
          unsubscribes++;
        }
      },
    );
    _live = c;
    return c.stream;
  }

  /// Send a full snapshot.
  void snapshot(Object? json) =>
      _live?.add(LinkEvent.snapshot(jsonEncode(json)));

  /// Send an event.
  void event(Object? json) => _live?.add(LinkEvent.event(jsonEncode(json)));

  /// End the live stream with `lost`.
  void lose() {
    final c = _live;
    _live = null;
    if (c == null) return;
    c.add(const LinkEvent.lost());
    c.close();
  }
}
