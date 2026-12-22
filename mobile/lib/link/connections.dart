import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'lan_browser.dart';
import 'link_api.dart';
import 'providers.dart';

/// How a paired computer is reached right now.
enum ConnState {
  /// The first connect is under way.
  connecting,

  /// Connected over the local network.
  lan,

  /// Connected through the relay.
  relay,

  /// Not reachable (or the app is in the background); retried later.
  offline,

  /// The computer no longer knows this device (removed there). Pair again.
  notPaired,
}

/// One paired computer and its link.
@immutable
class MachineConnection {
  const MachineConnection({
    required this.machine,
    required this.state,
    this.link,
  });

  final PairingInfo machine;
  final ConnState state;

  /// The live link, while there is one (it may be reconnecting: see
  /// [state]).
  final LinkHandle? link;

  String get id => machine.desktopId;

  MachineConnection copyWith({
    PairingInfo? machine,
    ConnState? state,
    LinkHandle? Function()? link,
  }) => MachineConnection(
    machine: machine ?? this.machine,
    state: state ?? this.state,
    link: link != null ? link() : this.link,
  );
}

@immutable
class ConnectionsState {
  const ConnectionsState({this.loaded = false, this.machines = const []});

  /// The pairings have been read at least once.
  final bool loaded;

  /// Every paired computer, in pairing order.
  final List<MachineConnection> machines;

  MachineConnection? of(String desktopId) {
    for (final m in machines) {
      if (m.id == desktopId) return m;
    }
    return null;
  }
}

/// One link per paired computer. [start] connects them (the app's start
/// and resume); [backgrounded] closes them after [backgroundGrace] unless
/// the app comes back first. [LinkLifecycle] drives both from the app's
/// lifecycle.
///
/// While running, each link's state is polled every [poll] (cheap sync
/// calls into Rust); a link reconnects on its own, while a computer that
/// couldn't be reached at all is tried again every [retryOffline].
class Connections extends Notifier<ConnectionsState> {
  static const poll = Duration(seconds: 2);
  static const retryOffline = Duration(seconds: 15);
  static const backgroundGrace = Duration(seconds: 30);

  Timer? _poll;
  Timer? _background;
  bool _running = false;

  /// Bumped whenever links are dropped wholesale, so a connect that was
  /// under way then closes what it gets.
  int _epoch = 0;
  int _ticks = 0;
  final _connecting = <String>{};
  final _lastTry = <String, int>{};

  /// Every link handed out and not yet closed.
  final _open = <LinkHandle>{};

  /// Read once: `onDispose` may not use `ref`.
  late LanBrowser _lan;

  @override
  ConnectionsState build() {
    _lan = ref.read(lanBrowserProvider);
    ref.onDispose(() {
      _stopRunning();
      for (final l in [..._open]) {
        unawaited(_close(l));
      }
    });
    return const ConnectionsState();
  }

  /// Connect every paired computer and keep them up (idempotent): app
  /// start, resume, and after pairing.
  Future<void> start() async {
    _background?.cancel();
    _background = null;
    if (!_running) {
      _running = true;
      _lan.start();
      _poll = Timer.periodic(poll, (_) => _tick());
    }
    await refresh();
  }

  /// The app came back: links that died while it was away are replaced at
  /// once instead of waiting out their backoff.
  Future<void> resumed() async {
    for (final m in state.machines) {
      final l = m.link;
      if (l != null && !l.isConnected && !l.isRefused) {
        _update(
          m.id,
          (c) => c.copyWith(state: ConnState.connecting, link: () => null),
        );
        unawaited(_close(l));
      }
    }
    await start();
  }

  /// The app went to the background: close the links after
  /// [backgroundGrace].
  void backgrounded() {
    if (!_running || _background != null) return;
    _background = Timer(backgroundGrace, _sleep);
  }

  void _sleep() {
    _background = null;
    _stopRunning();
    _epoch++;
    _connecting.clear();
    final links = [for (final m in state.machines) ?m.link];
    state = ConnectionsState(
      loaded: state.loaded,
      machines: [
        for (final m in state.machines)
          m.copyWith(
            state: m.state == ConnState.notPaired
                ? ConnState.notPaired
                : ConnState.offline,
            link: () => null,
          ),
      ],
    );
    for (final l in links) {
      unawaited(_close(l));
    }
  }

  void _stopRunning() {
    _background?.cancel();
    _background = null;
    _poll?.cancel();
    _poll = null;
    if (_running) _lan.stop();
    _running = false;
  }

  /// Re-read the pairings: new computers are added (and connected while
  /// running), forgotten ones closed and dropped.
  Future<void> refresh() async {
    final List<PairingInfo> list;
    try {
      list = await ref.read(machineStoreProvider).list();
    } catch (_) {
      if (ref.mounted) {
        state = ConnectionsState(loaded: true, machines: state.machines);
      }
      return;
    }
    if (!ref.mounted) return;
    final old = {for (final m in state.machines) m.id: m};
    final ids = {for (final p in list) p.desktopId};
    for (final m in old.values) {
      if (!ids.contains(m.id) && m.link != null) unawaited(_close(m.link!));
    }
    state = ConnectionsState(
      loaded: true,
      machines: [
        for (final p in list)
          old[p.desktopId]?.copyWith(machine: p) ??
              MachineConnection(
                machine: p,
                state: _running ? ConnState.connecting : ConnState.offline,
              ),
      ],
    );
    if (!_running) return;
    for (final m in state.machines) {
      if (m.link == null && m.state != ConnState.notPaired) _connect(m.id);
    }
  }

  /// Forget [desktopId] on this device and close its link.
  Future<void> forget(String desktopId) async {
    final m = state.of(desktopId);
    await ref.read(machineStoreProvider).forget(desktopId);
    if (m?.link case final l?) unawaited(_close(l));
    if (!ref.mounted) return;
    state = ConnectionsState(
      loaded: state.loaded,
      machines: [
        for (final x in state.machines)
          if (x.id != desktopId) x,
      ],
    );
  }

  void _connect(String id) {
    if (_connecting.contains(id)) return;
    _connecting.add(id);
    _lastTry[id] = _ticks;
    final epoch = _epoch;
    if (state.of(id)?.state != ConnState.connecting) {
      _update(id, (c) => c.copyWith(state: ConnState.connecting));
    }
    final store = ref.read(machineStoreProvider);
    final lan = _lan;
    final api = ref.read(linkApiProvider);
    unawaited(() async {
      ConnState failed = ConnState.offline;
      LinkHandle? link;
      try {
        final dev = await store.device();
        final hint = await lan.hintFor(id);
        link = await api.connect(dev, id, lanHint: hint);
      } on LinkError catch (e) {
        if (e.kind == LinkErrorKind.notPaired) failed = ConnState.notPaired;
      } catch (_) {
        // Unexpected: treat as unreachable and try again later.
      }
      final current = epoch == _epoch && ref.mounted && _running;
      if (!current || state.of(id) == null) {
        if (link != null) unawaited(_close(link));
        if (epoch == _epoch) _connecting.remove(id);
        return;
      }
      _connecting.remove(id);
      final l = link;
      if (l != null) _open.add(l);
      _update(
        id,
        (c) =>
            c.copyWith(state: l == null ? failed : _stateOf(l), link: () => l),
      );
    }());
  }

  static ConnState _stateOf(LinkHandle l) {
    if (l.isRefused) return ConnState.notPaired;
    if (!l.isConnected) return ConnState.offline;
    return l.path == 'relay' ? ConnState.relay : ConnState.lan;
  }

  void _tick() {
    _ticks++;
    if (!ref.mounted) return;
    final retryTicks = (retryOffline.inMilliseconds / poll.inMilliseconds)
        .ceil();
    for (final m in state.machines) {
      final l = m.link;
      if (l != null) {
        final s = _stateOf(l);
        if (s != m.state) _update(m.id, (c) => c.copyWith(state: s));
      } else if (m.state == ConnState.offline &&
          _ticks - (_lastTry[m.id] ?? 0) >= retryTicks) {
        _connect(m.id);
      }
    }
  }

  void _update(String id, MachineConnection Function(MachineConnection) f) {
    if (!ref.mounted) return;
    state = ConnectionsState(
      loaded: state.loaded,
      machines: [
        for (final m in state.machines)
          if (m.id == id) f(m) else m,
      ],
    );
  }

  Future<void> _close(LinkHandle l) {
    _open.remove(l);
    return l.close().catchError((Object _) {});
  }
}

final connectionsProvider = NotifierProvider<Connections, ConnectionsState>(
  Connections.new,
);

/// Connects the paired computers when the app starts and comes back, and
/// lets them go 30 s after it leaves. Put it once near the app's root.
class LinkLifecycle extends ConsumerStatefulWidget {
  const LinkLifecycle({super.key, required this.child});

  final Widget child;

  @override
  ConsumerState<LinkLifecycle> createState() => _LinkLifecycleState();
}

class _LinkLifecycleState extends ConsumerState<LinkLifecycle> {
  late final AppLifecycleListener _listener;

  Connections get _connections => ref.read(connectionsProvider.notifier);

  @override
  void initState() {
    super.initState();
    _listener = AppLifecycleListener(
      onResume: () => unawaited(_connections.resumed()),
      onHide: () => _connections.backgrounded(),
    );
    unawaited(_connections.start());
  }

  @override
  void dispose() {
    _listener.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.child;
}
