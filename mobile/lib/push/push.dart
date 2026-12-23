import 'dart:async';
import 'dart:convert';
import 'dart:math';
import 'dart:typed_data';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../layout/shell_state.dart';
import '../link/connections.dart';
import '../link/link_api.dart';
import '../link/providers.dart';
import 'push_native.dart';
import 'push_relay.dart';
import 'push_store.dart';

export 'push_native.dart' show ApnsToken, PushNative, PushRegisterError;
export 'push_relay.dart' show PushRelay, RelayRegistration, RelaySecret;

/// The desktop feature that serves `push.*` (docs/link-protocol.md).
const pushFeature = 'push';

/// Where notifications stand on this phone.
enum PushStatus {
  /// Not registered yet (nothing paired, or registering).
  starting,

  /// Registered with the relay: desktops can be given secrets.
  ready,

  /// The user turned notifications down in iOS.
  denied,

  /// No APNs here (the Linux build).
  unavailable,

  /// APNs or the relay failed (not the user's choice); tried again when
  /// the app next comes to the front.
  failed,
}

@immutable
class PushState {
  const PushState({
    this.status = PushStatus.starting,
    this.data = const PushData(),
  });

  final PushStatus status;
  final PushData data;

  /// The Machines toggle for desktop [id].
  bool isOn(String id) => data.machine(id).on;

  PushState copyWith({PushStatus? status, PushData? data}) =>
      PushState(status: status ?? this.status, data: data ?? this.data);
}

/// A note a desktop sealed for a notification (docs/link-protocol.md,
/// "Push").
@immutable
class PushNote {
  const PushNote({
    required this.kind,
    required this.project,
    required this.chatId,
    this.machine,
    this.title = '',
    this.message = '',
  });

  final String kind;
  final String? machine;
  final String project;
  final String chatId;
  final String title;
  final String message;

  /// The plaintext's JSON, or null if it isn't a v1 note.
  static PushNote? parse(Uint8List bytes) {
    try {
      final m = jsonDecode(utf8.decode(bytes));
      if (m is! Map || m['v'] != 1) return null;
      final project = m['project'], chat = m['chat_id'];
      if (project is! String || chat is! String) return null;
      return PushNote(
        kind: '${m['kind'] ?? ''}',
        machine: m['machine'] as String?,
        project: project,
        chatId: chat,
        title: m['title'] is String ? m['title'] as String : '',
        message: m['message'] is String ? m['message'] as String : '',
      );
    } catch (_) {
      return null;
    }
  }
}

final pushNativeProvider = Provider<PushNative>((ref) => platformPushNative());
final pushRelayProvider = Provider<PushRelay>((ref) => HttpPushRelay());
final pushStoreProvider = Provider<PushStore>(
  (ref) => PushStore(ref.watch(secureKvProvider)),
);

/// Notifications from paired desktops.
///
/// Once something is paired, every launch registers with APNs and then
/// with the relay (with the saved `pushId`, so the registration and its
/// secrets carry on and its 180 days start again). Each connected desktop
/// that serves `push` hears whether the app is in front (`push.state`),
/// and, while its Machines toggle is on, gets a send secret from the relay
/// and a fresh key (`push.enable`). Turning the toggle off sends
/// `push.disable` and deletes the secret at the relay, as forgetting the
/// desktop does. A tap on a notification opens the sealed note with each
/// desktop's key and goes to its chat.
class Push extends Notifier<PushState> {
  bool _foreground = true;
  Future<void>? _loading;
  bool _registering = false;

  /// A registration is running: a resume doesn't start a second one (on a
  /// first registration both would make a relay registration).
  bool _attempting = false;

  /// Links that heard everything they need, while connected. A link that
  /// drops out (it reconnects under the same handle, as a new connection
  /// the desktop knows nothing about) or closes leaves the set, so it
  /// hears it all again once back.
  final _synced = <LinkHandle>{};

  /// Desktops with a sync under way.
  final _syncing = <String>{};

  @override
  PushState build() {
    ref.listen(connectionsProvider, (_, next) => _onConnections(next));
    return const PushState();
  }

  PushStore get _store => ref.read(pushStoreProvider);
  PushRelay get _relay => ref.read(pushRelayProvider);

  /// Read the saved settings (once).
  Future<void> _load() => _loading ??= () async {
    final d = await _store.load();
    if (ref.mounted) state = state.copyWith(data: d);
  }();

  Future<void> _save(PushData d) async {
    if (!ref.mounted) return;
    state = state.copyWith(data: d);
    try {
      await _store.save(d);
    } catch (e) {
      debugPrint('sai push: saving settings failed: $e');
    }
  }

  /// The app started: load, and register if something is paired.
  Future<void> start() async {
    await _load();
    _onConnections(ref.read(connectionsProvider));
  }

  void _onConnections(ConnectionsState c) {
    if (_loading == null) return;
    if (c.loaded && !c.loadFailed) {
      final ids = {for (final m in c.machines) m.id};
      for (final id in [...state.data.machines.keys]) {
        if (!ids.contains(id)) unawaited(_forgotten(id));
      }
      if (c.machines.isNotEmpty && !_registering) {
        _registering = true;
        unawaited(_attempt());
      }
    }
    _sync();
  }

  Future<void> _attempt() async {
    _attempting = true;
    try {
      await _register();
    } finally {
      _attempting = false;
    }
  }

  Future<void> _register() async {
    final native = ref.read(pushNativeProvider);
    final ApnsToken? token;
    try {
      token = await native.register();
    } catch (e) {
      // APNs failed or didn't answer: not the user's choice. Tried again
      // when the app next comes to the front.
      debugPrint('sai push: APNs registration failed: $e');
      _setStatus(PushStatus.failed);
      return;
    }
    if (!ref.mounted) return;
    if (token == null) {
      _setStatus(
        native is NoPushNative ? PushStatus.unavailable : PushStatus.denied,
      );
      return;
    }
    final d = state.data;
    try {
      final reg = await _relay.register(
        token: token.token,
        env: token.env,
        pushId: d.pushId,
        ownerToken: d.ownerToken,
      );
      if (!ref.mounted) return;
      final now = state.data;
      // A new registration: secrets of the old one are gone.
      final same = reg.pushId == now.pushId;
      await _save(
        PushData(
          pushId: reg.pushId,
          ownerToken: reg.ownerToken,
          machines: {
            for (final e in now.machines.entries)
              e.key: same ? e.value : e.value.cleared(),
          },
        ),
      );
      _setStatus(PushStatus.ready);
    } catch (e) {
      debugPrint('sai push: relay registration failed: $e');
      // Tried again when the app next comes to the front.
      _setStatus(PushStatus.failed);
    }
  }

  void _setStatus(PushStatus s) {
    if (!ref.mounted) return;
    state = state.copyWith(status: s);
    // Every link hears again what this status means for it.
    _synced.clear();
    _sync();
  }

  /// The connected desktops that serve push.
  Iterable<MachineConnection> _pushable() =>
      ref.read(connectionsProvider).machines.where((m) {
        final l = m.link;
        return l != null &&
            l.isConnected &&
            (m.features?.contains(pushFeature) ?? false);
      });

  void _sync() {
    if (!ref.mounted || _loading == null) return;
    final live = {for (final m in _pushable()) m.link!};
    _synced.removeWhere((l) => !live.contains(l));
    for (final m in _pushable()) {
      final l = m.link!;
      if (_synced.contains(l) || _syncing.contains(m.id)) continue;
      unawaited(_syncOne(m.id, l));
    }
  }

  Future<void> _syncOne(String id, LinkHandle link) async {
    _syncing.add(id);
    try {
      await link.call('push.state', {'foreground': _foreground});
      final m = state.data.machine(id);
      if (!m.on) {
        await link.call('push.disable', <String, Object?>{});
      } else if (state.status == PushStatus.ready) {
        final d = state.data;
        var mp = m;
        if (!mp.hasSecret) {
          final s = await _relay.createSecret(d.pushId!, d.ownerToken!);
          mp = MachinePush(
            secretId: s.secretId,
            sendSecret: s.sendSecret,
            key: base64Encode(_newKey()),
          );
          if (!ref.mounted || !state.data.machine(id).on) {
            // Turned off meanwhile.
            unawaited(_deleteSecret(d, mp));
            return;
          }
          await _save(state.data.withMachine(id, mp));
        }
        await link.call('push.enable', {
          'push_id': d.pushId,
          'send_secret': mp.sendSecret,
          'key': mp.key,
        });
      } else if (state.status == PushStatus.starting) {
        // Enabled once registered.
        return;
      }
      _synced.add(link);
    } catch (e) {
      debugPrint('sai push: setting up $id failed: $e');
    } finally {
      _syncing.remove(id);
    }
  }

  static Uint8List _newKey() {
    final r = Random.secure();
    return Uint8List.fromList(List.generate(32, (_) => r.nextInt(256)));
  }

  Future<void> _deleteSecret(PushData d, MachinePush m) async {
    final (id, token, secret) = (d.pushId, d.ownerToken, m.secretId);
    if (id == null || token == null || secret == null) return;
    try {
      await _relay.deleteSecret(id, token, secret);
    } catch (e) {
      debugPrint('sai push: deleting a secret failed: $e');
    }
  }

  Future<void> _forgotten(String id) async {
    final d = state.data;
    final m = d.machines[id];
    if (m == null) return;
    await _save(d.withMachine(id, null));
    await _deleteSecret(d, m);
  }

  /// The app came to the front or left it: tell every desktop.
  /// [fg] true also comes when the app regains focus without having been
  /// hidden (after the permission prompt): a failed registration is tried
  /// again then too.
  void setForeground(bool fg) {
    if (fg && state.status == PushStatus.failed) {
      // Only here: a failure isn't retried on every connection change.
      if (!_attempting) {
        _registering = false;
        _onConnections(ref.read(connectionsProvider));
      }
    }
    if (_foreground == fg) return;
    _foreground = fg;
    for (final m in _pushable()) {
      unawaited(
        m.link!
            .call('push.state', {'foreground': fg})
            .then<void>((_) {})
            .catchError((Object e) {
              debugPrint('sai push: push.state failed: $e');
            }),
      );
    }
  }

  /// The Machines toggle for desktop [id].
  Future<void> setEnabled(String id, bool on) async {
    await _load();
    final cur = state.data.machine(id);
    if (cur.on == on) return;
    final link = ref.read(connectionsProvider).of(id)?.link;
    if (link != null) _synced.remove(link);
    if (on) {
      await _save(state.data.withMachine(id, cur.copyWith(on: true)));
      _sync();
      return;
    }
    final before = state.data;
    await _save(before.withMachine(id, const MachinePush(on: false)));
    if (_pushable().any((m) => m.id == id)) {
      try {
        await link!.call('push.disable', <String, Object?>{});
        _synced.add(link);
      } catch (e) {
        debugPrint('sai push: push.disable failed: $e');
      }
    }
    await _deleteSecret(before, cur);
  }

  /// A notification was tapped: open its chat. False when no desktop's
  /// key opens it.
  Future<bool> handleTap(Map<String, Object?> info) async {
    final sealed = info['s'];
    if (sealed is! String) return false;
    await _load();
    final native = ref.read(pushNativeProvider);
    for (final e in state.data.machines.entries) {
      final key = e.value.key;
      if (key == null) continue;
      final plain = await native.open(base64Decode(key), sealed);
      if (plain == null) continue;
      final note = PushNote.parse(plain);
      if (note == null || (note.machine != null && note.machine != e.key)) {
        continue;
      }
      if (!ref.mounted) return false;
      ref
          .read(shellProvider.notifier)
          .openChat(e.key, note.project, note.chatId);
      return true;
    }
    return false;
  }
}

final pushProvider = NotifierProvider<Push, PushState>(Push.new);

/// Starts notifications with the app, tells desktops when it comes and
/// goes, and opens the chat of a tapped notification. Put it once near the
/// app's root, inside [LinkLifecycle].
class PushLifecycle extends ConsumerStatefulWidget {
  const PushLifecycle({super.key, required this.child});

  final Widget child;

  @override
  ConsumerState<PushLifecycle> createState() => _PushLifecycleState();
}

class _PushLifecycleState extends ConsumerState<PushLifecycle> {
  late final AppLifecycleListener _listener;
  StreamSubscription<Map<String, Object?>>? _taps;

  Push get _push => ref.read(pushProvider.notifier);

  @override
  void initState() {
    super.initState();
    _listener = AppLifecycleListener(
      onResume: () => _push.setForeground(true),
      onHide: () => _push.setForeground(false),
    );
    final native = ref.read(pushNativeProvider);
    _taps = native.taps.listen((info) => unawaited(_push.handleTap(info)));
    unawaited(() async {
      final launch = await native.takeLaunchTap();
      if (launch != null && mounted) await _push.handleTap(launch);
    }());
    unawaited(_push.start());
  }

  @override
  void dispose() {
    _listener.dispose();
    unawaited(_taps?.cancel());
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.child;
}
