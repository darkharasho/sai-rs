import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../files/unsent_store.dart';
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

/// [p] called [name].
PairingInfo _named(PairingInfo p, String name) => name.isEmpty || name == p.name
    ? p
    : PairingInfo(
        desktopId: p.desktopId,
        name: name,
        publicB64: p.publicB64,
        relay: p.relay,
        lanAddr: p.lanAddr,
      );

/// One paired computer and its link.
@immutable
class MachineConnection {
  const MachineConnection({
    required this.machine,
    required this.state,
    this.link,
  });

  /// Its pairing, under the name the computer last gave: it may have been
  /// renamed since they were paired.
  final PairingInfo machine;
  final ConnState state;

  /// The live link, while there is one (it may be reconnecting: see
  /// [state]).
  final LinkHandle? link;

  String get id => machine.desktopId;

  /// What the computer serves (its hello's `features`), or null while
  /// there is no link to ask.
  List<String>? get features => link?.hostInfo.features;

  /// The computer is known not to serve [feature] (an older sai-rs).
  bool lacks(String feature) {
    final f = features;
    return f != null && !f.contains(feature);
  }

  /// What to show instead of a view the computer doesn't serve: [what] is
  /// what the update would allow ("browse files").
  String updateNote(String what) =>
      'Update sai-rs on ${machine.name} to $what here.';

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
  const ConnectionsState({
    this.loaded = false,
    this.machines = const [],
    this.loadFailed = false,
  });

  /// The pairings have been read at least once.
  final bool loaded;

  /// The last read of the pairings failed ([machines] is what was known
  /// before).
  final bool loadFailed;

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
/// couldn't be reached at all is tried again every [retryOffline]. A
/// computer that no longer knows this device ([ConnState.notPaired]) is
/// tried again on resume, and at once after pairing with it again
/// ([paired]).
class Connections extends Notifier<ConnectionsState> {
  static const poll = Duration(seconds: 2);
  static const retryOffline = Duration(seconds: 15);
  static const backgroundGrace = Duration(seconds: 30);

  /// Hidden longer than this, every link is replaced on resume: iOS
  /// suspends the app about 5 s after it leaves, and a socket that slept
  /// through that may be dead without knowing it yet (the protocol sends
  /// fresh snapshots on the new link, so this is cheap).
  static const staleAfter = Duration(seconds: 5);

  /// The wall clock (tests replace it). Wall time, not a timer: timers
  /// don't run while iOS has the app suspended.
  DateTime Function() now = DateTime.now;

  /// When the app was last hidden, until it comes back.
  DateTime? _hiddenAt;

  Timer? _poll;
  Timer? _background;
  bool _running = false;

  /// Bumped whenever links are dropped wholesale, so a connect that was
  /// under way then closes what it gets.
  int _epoch = 0;
  int _ticks = 0;
  final _connecting = <String>{};
  final _lastTry = <String, int>{};

  /// Per computer, bumped by [_drop]: a connect started before then closes
  /// what it gets.
  final _gen = <String, int>{};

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
  /// once instead of waiting out their backoff, and computers that refused
  /// this device get one more try (it may have been paired again there).
  /// After more than [staleAfter] hidden, every link is replaced.
  Future<void> resumed() async {
    final hiddenAt = _hiddenAt;
    _hiddenAt = null;
    final stale = hiddenAt != null && now().difference(hiddenAt) > staleAfter;
    for (final m in state.machines) {
      final l = m.link;
      final dead = l != null && (stale || !l.isConnected || l.isRefused);
      if (dead || (l == null && m.state == ConnState.notPaired)) {
        _drop(m.id, ConnState.connecting);
      }
    }
    await start();
  }

  /// [machine] was just paired (perhaps again): drop any old link to it,
  /// refused or not, and connect fresh.
  Future<void> paired(PairingInfo machine) async {
    if (state.of(machine.desktopId) != null) {
      _drop(machine.desktopId, ConnState.connecting);
    }
    await start();
  }

  /// Forget [id]'s link (closing it) and any connect under way for it.
  void _drop(String id, ConnState to) {
    _gen[id] = (_gen[id] ?? 0) + 1;
    _connecting.remove(id);
    final l = state.of(id)?.link;
    _update(id, (c) => c.copyWith(state: to, link: () => null));
    if (l != null) unawaited(_close(l));
  }

  /// The app went to the background: close the links after
  /// [backgroundGrace].
  void backgrounded() {
    _hiddenAt ??= now();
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
      loadFailed: state.loadFailed,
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
    } catch (e) {
      debugPrint('sai link: reading pairings failed: $e');
      if (ref.mounted) {
        state = ConnectionsState(
          loaded: true,
          loadFailed: true,
          machines: state.machines,
        );
      }
      return;
    }
    if (!ref.mounted) return;
    // A pairing that changed (paired again, new relay or address) starts
    // over with a fresh link.
    for (final p in list) {
      final m = state.of(p.desktopId);
      // Only its name differs: the same computer, renamed.
      if (m != null && m.machine != _named(p, m.machine.name)) {
        _drop(m.id, ConnState.connecting);
      }
    }
    final old = {for (final m in state.machines) m.id: m};
    final ids = {for (final p in list) p.desktopId};
    for (final m in old.values) {
      if (!ids.contains(m.id)) {
        _gen[m.id] = (_gen[m.id] ?? 0) + 1;
        _connecting.remove(m.id);
        if (m.link case final l?) unawaited(_close(l));
      }
    }
    state = ConnectionsState(
      loaded: true,
      machines: [
        for (final p in list)
          old[p.desktopId]?.copyWith(
                machine: _named(p, old[p.desktopId]!.machine.name),
              ) ??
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
    await ref.read(machineStoreProvider).forget(desktopId);
    // Edits kept for its files go with it.
    await ref.read(unsentStoreProvider).forget(desktopId);
    if (!ref.mounted) return;
    // Read the link now: it may have been replaced while forgetting.
    _gen[desktopId] = (_gen[desktopId] ?? 0) + 1;
    _connecting.remove(desktopId);
    if (state.of(desktopId)?.link case final l?) unawaited(_close(l));
    state = ConnectionsState(
      loaded: state.loaded,
      loadFailed: state.loadFailed,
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
    final gen = _gen[id] ?? 0;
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
      final mine = epoch == _epoch && gen == (_gen[id] ?? 0);
      final current = mine && ref.mounted && _running;
      if (!current || state.of(id) == null) {
        if (link != null) unawaited(_close(link));
        if (mine) _connecting.remove(id);
        return;
      }
      _connecting.remove(id);
      final l = link;
      if (l != null) _open.add(l);
      _update(
        id,
        (c) => c.copyWith(
          machine: l == null ? null : _named(c.machine, l.hostInfo.name),
          state: l == null ? failed : _stateOf(l),
          link: () => l,
        ),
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
        // The link reconnects by itself, and may find a new name.
        final machine = _named(m.machine, l.hostInfo.name);
        if (s != m.state || machine != m.machine) {
          _update(m.id, (c) => c.copyWith(state: s, machine: machine));
        }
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
      loadFailed: state.loadFailed,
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
