import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_rust_bridge/flutter_rust_bridge.dart'
    show AnyhowException;

import '../src/rust/api.dart' as rust;

export '../src/rust/api.dart'
    show
        Device,
        HostInfo,
        LinkEvent,
        LinkEvent_Event,
        LinkEvent_Lost,
        LinkEvent_Snapshot,
        PairingInfo;

/// What went wrong, from the `[kind] message` errors of crates/link-mobile.
enum LinkErrorKind {
  /// The code or QR is malformed, or no computer is waiting with it.
  badCode,

  /// The computer turned the pairing down (a wrong code ends here too).
  refused,

  /// Nobody answered in time.
  timeout,

  /// The user cancelled.
  cancelled,

  /// Pairing couldn't reach the relay or the computer.
  network,

  /// Not paired here, or the computer no longer knows this device.
  notPaired,

  /// The computer can't be reached, or the link is down.
  offline,

  /// The computer answered the request with an error.
  failed,

  /// A caller mistake (bad key, args, finished attempt).
  invalid,

  /// Anything without a known kind.
  other;

  static LinkErrorKind fromWire(String s) => switch (s) {
    'bad_code' => badCode,
    'refused' => refused,
    'timeout' => timeout,
    'cancelled' => cancelled,
    'network' => network,
    'not_paired' => notPaired,
    'offline' => offline,
    'failed' => failed,
    'invalid' => invalid,
    _ => other,
  };
}

/// An error from the link layer, with a [kind] the UI can act on.
class LinkError implements Exception {
  const LinkError(this.kind, [this.message = '']);

  /// Reads Rust's `[kind] message` (only the first line: anyhow's debug
  /// form may add causes and a backtrace below it).
  factory LinkError.parse(String raw) {
    final line = raw.split('\n').first.trim();
    final m = RegExp(r'^\[([a-z_]+)\] ?(.*)$').firstMatch(line);
    if (m == null) return LinkError(LinkErrorKind.other, line);
    return LinkError(LinkErrorKind.fromWire(m[1]!), m[2]!);
  }

  final LinkErrorKind kind;
  final String message;

  @override
  String toString() => 'LinkError(${kind.name}: $message)';

  @override
  bool operator ==(Object other) =>
      other is LinkError && other.kind == kind && other.message == message;

  @override
  int get hashCode => Object.hash(kind, message);
}

/// sai link's device side, as the app uses it. [FfiLinkApi] is the real
/// one (crates/link-mobile); tests use `test/support/fake_link_api.dart`.
/// Every failure is a [LinkError].
abstract interface class LinkApi {
  /// A fresh 32-byte identity key, for the keychain.
  Uint8List newIdentity();

  /// Pair with the 9-digit code the computer shows. An empty [relay] is
  /// the default relay.
  Future<PairAttemptHandle> pairCode({
    required rust.Device device,
    required String code,
    required String name,
    required String kind,
    String relay = '',
  });

  /// Pair from a scanned QR. [lanHint] (`host:port`) is tried first.
  Future<PairAttemptHandle> pairQr({
    required rust.Device device,
    required String uri,
    required String name,
    required String kind,
    String? lanHint,
  });

  /// The paired computers.
  List<rust.PairingInfo> pairings(rust.Device device);

  /// Forget a computer on this device.
  void forget(rust.Device device, String desktopId);

  /// Connect to a paired computer. Fails if the first attempt fails; after
  /// that the link reconnects on its own.
  Future<LinkHandle> connect(
    rust.Device device,
    String desktopId, {
    String? lanHint,
  });
}

/// A pairing waiting for the user to compare the SAS.
abstract interface class PairAttemptHandle {
  /// The six characters to compare with the computer's.
  String get sas;

  /// They match: confirm and wait (up to about two minutes) for the
  /// computer's owner to allow it.
  Future<rust.PairingInfo> matches();

  /// They don't match or the user gave up. Also stops a waiting [matches]
  /// (it fails with [LinkErrorKind.cancelled]).
  void cancel();
}

/// A live link to one computer.
abstract interface class LinkHandle {
  /// Send [op] with [argsJson] (empty: null); the answer is JSON text.
  Future<String> request(
    String op, {
    String argsJson = '',
    Duration timeout = const Duration(seconds: 15),
  });

  /// Subscribe to [topic]; the first event is a snapshot and a lost
  /// subscription ends with [rust.LinkEvent.lost]. Cancelling the stream
  /// ends the subscription on the computer. Subscribing to a topic again
  /// replaces the earlier subscription (which gets `lost`).
  Stream<rust.LinkEvent> subscribe(String topic, {String argsJson = ''});

  /// Connected right now (it reconnects on its own while not).
  bool get isConnected;

  /// `lan` or `relay`: the transport in use, or last used.
  String get path;

  /// What the computer said about itself (name, app version, features)
  /// on the latest connect. `features` tells which views it serves.
  rust.HostInfo get hostInfo;

  /// The computer keeps refusing this device; reconnecting stopped.
  bool get isRefused;

  /// Start reconnecting again after a refusal.
  void retry();

  /// Disconnect for good; subscriptions get `lost`.
  Future<void> close();
}

extension LinkHandleJson on LinkHandle {
  /// [request] with Dart values: [args] is JSON-encoded and the answer
  /// decoded.
  Future<Object?> call(
    String op, [
    Object? args,
    Duration timeout = const Duration(seconds: 15),
  ]) async {
    final text = await request(
      op,
      argsJson: args == null ? '' : jsonEncode(args),
      timeout: timeout,
    );
    return jsonDecode(text);
  }
}

/// Runs [f], turning Rust's errors into [LinkError]s.
Future<T> _guard<T>(Future<T> Function() f) async {
  try {
    return await f();
  } on AnyhowException catch (e) {
    throw LinkError.parse(e.message);
  }
}

T _guardSync<T>(T Function() f) {
  try {
    return f();
  } on AnyhowException catch (e) {
    throw LinkError.parse(e.message);
  }
}

Object _wrapError(Object e) =>
    e is AnyhowException ? LinkError.parse(e.message) : e;

/// [LinkApi] over crates/link-mobile. Needs `RustLib.init()` first.
class FfiLinkApi implements LinkApi {
  const FfiLinkApi();

  @override
  Uint8List newIdentity() => rust.newIdentity();

  @override
  Future<PairAttemptHandle> pairCode({
    required rust.Device device,
    required String code,
    required String name,
    required String kind,
    String relay = '',
  }) => _guard(() async {
    final a = await rust.pairCode(
      dev: device,
      relay: relay,
      code: code,
      name: name,
      kind: kind,
    );
    return _FfiPairAttempt(a);
  });

  @override
  Future<PairAttemptHandle> pairQr({
    required rust.Device device,
    required String uri,
    required String name,
    required String kind,
    String? lanHint,
  }) => _guard(() async {
    final a = await rust.pairQr(
      dev: device,
      uri: uri,
      name: name,
      kind: kind,
      lanHint: lanHint,
    );
    return _FfiPairAttempt(a);
  });

  @override
  List<rust.PairingInfo> pairings(rust.Device device) =>
      _guardSync(() => rust.pairings(dev: device));

  @override
  void forget(rust.Device device, String desktopId) =>
      _guardSync(() => rust.forget(dev: device, desktopId: desktopId));

  @override
  Future<LinkHandle> connect(
    rust.Device device,
    String desktopId, {
    String? lanHint,
  }) => _guard(() async {
    final l = await rust.connect(
      dev: device,
      desktopId: desktopId,
      lanHint: lanHint,
    );
    return FfiLinkHandle(l);
  });
}

class _FfiPairAttempt implements PairAttemptHandle {
  _FfiPairAttempt(this._a) : sas = _a.sas();

  final rust.PairAttempt _a;

  @override
  final String sas;

  @override
  Future<rust.PairingInfo> matches() => _guard(_a.matches);

  @override
  void cancel() => _a.cancel();
}

/// [LinkHandle] over a Rust `Link`.
///
/// After [close] the handle is dead: [request], [subscribe] and [retry]
/// throw `LinkError(offline, 'link closed')`, the state getters report a
/// closed link ([isConnected] and [isRefused] false, [path] the last one
/// seen), and cancelling a live stream is quiet.
class FfiLinkHandle implements LinkHandle {
  FfiLinkHandle(this._link);

  final rust.Link _link;
  bool _closing = false;
  String _lastPath = 'relay';
  rust.HostInfo? _lastHost;

  /// The stream that owns each topic's subscription right now. A replaced
  /// stream's cancel must not end its successor.
  final _owners = <String, Object>{};

  static const _closedError = LinkError(LinkErrorKind.offline, 'link closed');

  bool get _dead => _closing || _link.isDisposed;

  void _checkOpen() {
    if (_dead) throw _closedError;
  }

  @override
  Future<String> request(
    String op, {
    String argsJson = '',
    Duration timeout = const Duration(seconds: 15),
  }) async {
    _checkOpen();
    return _guard(
      () => _link.request(
        op: op,
        argsJson: argsJson,
        timeoutMs: timeout.inMilliseconds,
      ),
    );
  }

  @override
  Stream<rust.LinkEvent> subscribe(String topic, {String argsJson = ''}) {
    _checkOpen();
    final owner = Object();
    StreamSubscription<rust.LinkEvent>? inner;
    late final StreamController<rust.LinkEvent> out;
    out = StreamController<rust.LinkEvent>(
      onListen: () {
        if (_dead) {
          // Closed between subscribe and listen.
          out
            ..addError(_closedError)
            ..close();
          return;
        }
        _owners[topic] = owner;
        inner = _link
            .subscribe(topic: topic, argsJson: argsJson)
            .listen(
              out.add,
              onError: (Object e, StackTrace s) =>
                  out.addError(_wrapError(e), s),
              onDone: () {
                if (identical(_owners[topic], owner)) _owners.remove(topic);
                out.close();
              },
            );
      },
      onPause: () => inner?.pause(),
      onResume: () => inner?.resume(),
      onCancel: () {
        // Nobody listens: end it on the computer too (Rust then ends the
        // inner stream with `lost`). A closed link has nothing to end.
        if (identical(_owners[topic], owner)) {
          _owners.remove(topic);
          if (!_dead) _link.unsubscribe(topic: topic);
        }
        return inner?.cancel();
      },
    );
    return out.stream;
  }

  @override
  bool get isConnected => !_dead && _link.isConnected();

  @override
  String get path => _dead ? _lastPath : (_lastPath = _link.path());

  @override
  rust.HostInfo get hostInfo => _dead
      ? (_lastHost ??
            const rust.HostInfo(name: '', appVersion: '', features: []))
      : (_lastHost = _link.hostInfo());

  @override
  bool get isRefused => !_dead && _link.isRefused();

  @override
  void retry() {
    _checkOpen();
    _link.retry();
  }

  @override
  Future<void> close() async {
    if (_dead) return;
    _lastPath = _link.path();
    _lastHost = _link.hostInfo();
    _closing = true;
    try {
      await _link.close();
    } finally {
      _owners.clear();
      _link.dispose();
    }
  }
}
