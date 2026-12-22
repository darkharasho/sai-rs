import 'dart:async';

import 'package:bonsoir/bonsoir.dart';

/// Finds paired computers on the local network. The computer advertises
/// `_sai-link._tcp` with TXT `id=<desktop id>`.
abstract interface class LanBrowser {
  /// Start browsing (idempotent).
  void start();

  /// Stop browsing (idempotent).
  void stop();

  /// `host:port` of [desktopId] on the LAN, if seen; may wait briefly for
  /// a browse that just started.
  Future<String?> hintFor(String desktopId);
}

/// No LAN discovery (tests, or a platform without it).
class NoLanBrowser implements LanBrowser {
  const NoLanBrowser();

  @override
  void start() {}

  @override
  void stop() {}

  @override
  Future<String?> hintFor(String desktopId) async => null;
}

/// Bonjour via bonsoir (on Linux it needs avahi; without it nothing is
/// found and links go by the stored address or the relay).
class BonsoirLanBrowser implements LanBrowser {
  BonsoirLanBrowser({this.settle = const Duration(milliseconds: 1500)});

  static const type = '_sai-link._tcp';

  /// How long [hintFor] waits for a browse that started just now.
  final Duration settle;

  BonsoirDiscovery? _discovery;
  StreamSubscription<BonsoirDiscoveryEvent>? _events;
  DateTime? _started;

  /// The current discovery finished starting (so [stop] must stop it).
  bool _live = false;

  /// Desktop id → `host:port`, and service name → desktop id (a lost
  /// service may come without its TXT record).
  final _found = <String, String>{};
  final _names = <String, String>{};
  final _changed = StreamController<void>.broadcast();

  @override
  void start() {
    if (_discovery != null) return;
    _started = DateTime.now();
    final d = BonsoirDiscovery(type: type, printLogs: false);
    _discovery = d;
    unawaited(_run(d));
  }

  Future<void> _run(BonsoirDiscovery d) async {
    try {
      await d.initialize();
      // Stopped while initializing: undo, quietly.
      if (!identical(_discovery, d)) {
        await _quietStop(d);
        return;
      }
      _events = d.eventStream?.listen((e) {
        switch (e) {
          case BonsoirDiscoveryServiceFoundEvent(:final service):
            unawaited(
              Future.sync(() => service.resolve(d.serviceResolver))
                  .catchError((_) {}),
            );
          case BonsoirDiscoveryServiceResolvedEvent(:final service) ||
              BonsoirDiscoveryServiceUpdatedEvent(:final service):
            _add(service);
          case BonsoirDiscoveryServiceLostEvent(:final service):
            final id = _names.remove(service.name) ?? service.attributes['id'];
            if (id != null) _found.remove(id);
          default:
        }
      });
      await d.start();
      if (!identical(_discovery, d)) {
        await _quietStop(d);
        return;
      }
      _live = true;
    } catch (_) {
      // No mDNS here (no avahi, no permission): nothing gets found.
    }
  }

  static Future<void> _quietStop(BonsoirDiscovery d) =>
      d.stop().catchError((_) {});

  void _add(BonsoirService s) {
    final id = s.attributes['id'];
    final host = s.hostAddresses
        .where((a) => !a.startsWith('fe80'))
        .firstOrNull;
    if (id == null || host == null || s.port <= 0) return;
    _names[s.name] = id;
    _found[id] = host.contains(':') ? '[$host]:${s.port}' : '$host:${s.port}';
    if (!_changed.isClosed) _changed.add(null);
  }

  @override
  void stop() {
    final d = _discovery;
    _discovery = null;
    _started = null;
    _found.clear();
    _names.clear();
    unawaited(_events?.cancel());
    _events = null;
    // One still starting stops itself in [_run].
    if (d != null && _live) unawaited(_quietStop(d));
    _live = false;
  }

  /// [stop], and let go of the change stream for good.
  void dispose() {
    stop();
    unawaited(_changed.close());
  }

  @override
  Future<String?> hintFor(String desktopId) async {
    if (_found[desktopId] case final h?) return h;
    final started = _started;
    if (started == null || _changed.isClosed) return null;
    final left = settle - DateTime.now().difference(started);
    if (left <= Duration.zero) return null;
    try {
      await _changed.stream
          .firstWhere((_) => _found.containsKey(desktopId))
          .timeout(left);
    } on TimeoutException {
      // Not on this network (or not yet).
    } on StateError {
      // Disposed while waiting.
    }
    return _found[desktopId];
  }
}
