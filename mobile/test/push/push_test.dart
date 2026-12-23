import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:cryptography/cryptography.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/app.dart';
import 'package:sai_rs/inbox/machines_screen.dart';
import 'package:sai_rs/layout/screen.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/link/connections.dart';
import 'package:sai_rs/link/link_api.dart';
import 'package:sai_rs/link/secure_kv.dart';
import 'package:sai_rs/push/push.dart';
import 'package:sai_rs/push/push_store.dart';

import '../support/fake_link_api.dart';
import '../support/fonts.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

/// The desktop's own sealed note (crates/link/fixtures/v1/push), so the
/// tap test opens exactly what the desktop sends.
final _fixture = jsonDecode(
  File('../crates/link/fixtures/v1/push/sealed.json').readAsStringSync(),
) as Map<String, Object?>;

const _token =
    'abababababababababababababababababababababababababababababababab';

/// APNs faked; opening is real AES-GCM ([aesGcmOpen]), as CryptoKit does.
class FakePushNative implements PushNative {
  FakePushNative({this.token = const ApnsToken(_token, 'sandbox')});

  ApnsToken? token;
  int registers = 0;
  Map<String, Object?>? launchTap;
  final tapsCtl = StreamController<Map<String, Object?>>.broadcast();
  final opened = <String>[];

  /// When set, `register` throws it (APNs failed).
  Object? registerError;

  @override
  Future<ApnsToken?> register() async {
    registers++;
    if (registerError case final e?) throw e;
    return token;
  }

  @override
  Future<Map<String, Object?>?> takeLaunchTap() async {
    final t = launchTap;
    launchTap = null;
    return t;
  }

  @override
  Stream<Map<String, Object?>> get taps => tapsCtl.stream;

  @override
  Future<Uint8List?> open(Uint8List key, String sealed) async {
    opened.add(base64Encode(key));
    return aesGcmOpen(key, sealed);
  }
}

/// What the iOS side does with CryptoKit, in pure Dart (tests only):
/// nonce(12) ‖ ciphertext ‖ tag(16), AES-256-GCM, no associated data.
Future<Uint8List?> aesGcmOpen(Uint8List key, String sealed) async {
  try {
    final all = base64Decode(sealed);
    if (all.length < 28) return null;
    final box = SecretBox(
      all.sublist(12, all.length - 16),
      nonce: all.sublist(0, 12),
      mac: Mac(all.sublist(all.length - 16)),
    );
    final plain = await AesGcm.with256bits().decrypt(
      box,
      secretKey: SecretKey(key),
    );
    return Uint8List.fromList(plain);
  } on SecretBoxAuthenticationError {
    return null;
  } on FormatException {
    return null;
  }
}

class FakePushRelay implements PushRelay {
  final registers = <Map<String, Object?>>[];
  final created = <String>[];
  final deleted = <String>[];

  /// What `register` hands out.
  String pushId = 'AQIDBAUGBwgJCgsMDQ4PEA';
  int _secrets = 0;

  @override
  Future<RelayRegistration> register({
    required String token,
    required String env,
    String? pushId,
    String? ownerToken,
  }) async {
    registers.add({
      'token': token,
      'env': env,
      'pushId': pushId,
      'ownerToken': ownerToken,
    });
    return RelayRegistration(this.pushId, 'owner-token');
  }

  @override
  Future<RelaySecret> createSecret(String pushId, String ownerToken) async {
    _secrets++;
    created.add(pushId);
    return RelaySecret('secret-$_secrets', 'send-secret-$_secrets');
  }

  @override
  Future<void> deleteSecret(
    String pushId,
    String ownerToken,
    String secretId,
  ) async {
    deleted.add(secretId);
  }
}

/// A relay that can't be reached until [down] is false.
class _FlakyRelay extends FakePushRelay {
  bool down = true;

  @override
  Future<RelayRegistration> register({
    required String token,
    required String env,
    String? pushId,
    String? ownerToken,
  }) async {
    if (down) throw Exception('unreachable');
    return super.register(
      token: token,
      env: env,
      pushId: pushId,
      ownerToken: ownerToken,
    );
  }
}

const _features = [...FakeLink.allFeatures, 'push'];

/// Desktop d1 ("studio") serving push (or not, with [push] false), with
/// an answer for every push op; [more] desktops (id: name) alike.
FakeLinkApi _desk({bool push = true, Map<String, String> more = const {}}) {
  final api = FakeLinkApi();
  final desks = FakeDesktops(api)
    ..add('d1', 'studio', [
      wsJson('/home/u/code/app', [chatJson('c1', 'Run cargo test')]),
    ]);
  for (final e in more.entries) {
    desks.add(e.key, e.value, []);
  }
  desks.setup = (id, l) {
    l.hostInfo = HostInfo(
      name: 'studio',
      appVersion: '0.9.0',
      features: push ? _features : FakeLink.allFeatures,
    );
    for (final op in ['push.enable', 'push.disable', 'push.state']) {
      l.reply(op, <String, Object?>{});
    }
  };
  return api;
}

List<Override> _push(FakePushNative native, FakePushRelay relay) => [
  pushNativeProvider.overrideWithValue(native),
  pushRelayProvider.overrideWithValue(relay),
];

ProviderContainer _container(WidgetTester tester) => ProviderScope.containerOf(
  tester.element(find.byType(HomeGate, skipOffstage: false)),
);

Future<void> _start(
  WidgetTester tester,
  FakeLinkApi api,
  FakePushNative native,
  FakePushRelay relay, {
  SecureKv? kv,
}) async {
  usePhone(tester);
  await tester.pumpWidget(
    linkApp(const SaiHome(), api: api, kv: kv, overrides: _push(native, relay)),
  );
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('enable_flow_registers_and_sends_secret', (tester) async {
    final api = _desk();
    final native = FakePushNative();
    final relay = FakePushRelay();
    final kv = MemorySecureKv();
    await _start(tester, api, native, relay, kv: kv);
    // Registered with APNs, then the relay (a first registration).
    expect(native.registers, 1);
    expect(relay.registers, [
      {'token': _token, 'env': 'sandbox', 'pushId': null, 'ownerToken': null},
    ]);
    // One secret for the one desktop, handed over with a fresh key.
    expect(relay.created, ['AQIDBAUGBwgJCgsMDQ4PEA']);
    final link = api.link('d1');
    expect(link.sent('push.state').single.args, {'foreground': true});
    final enable = link.sent('push.enable').single.args! as Map;
    expect(enable['push_id'], 'AQIDBAUGBwgJCgsMDQ4PEA');
    expect(enable['send_secret'], 'send-secret-1');
    expect(base64Decode(enable['key'] as String), hasLength(32));
    // Kept in the keychain.
    final saved = await PushStore(kv).load();
    expect(saved.pushId, 'AQIDBAUGBwgJCgsMDQ4PEA');
    expect(saved.ownerToken, 'owner-token');
    expect(saved.machine('d1').secretId, 'secret-1');
    expect(saved.machine('d1').key, enable['key']);
    // Leaving and coming back tells the desktop.
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await tester.pump();
    expect(link.sent('push.state').last.args, {'foreground': false});
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(link.sent('push.state').last.args, {'foreground': true});
    expect(link.sent('push.enable'), hasLength(1));
  });

  testWidgets('every_launch_registers_again_with_the_saved_id', (tester) async {
    final kv = MemorySecureKv();
    await PushStore(kv).save(
      const PushData(
        pushId: 'AQIDBAUGBwgJCgsMDQ4PEA',
        ownerToken: 'owner-token',
        machines: {
          'd1': MachinePush(
            secretId: 'secret-9',
            sendSecret: 'send-secret-9',
            key: 'QEFCQ0RFRkdISUpLTE1OT1BRUlNUVVZXWFlaW1xdXl8=',
          ),
        },
      ),
    );
    final api = _desk();
    final native = FakePushNative();
    final relay = FakePushRelay();
    await _start(tester, api, native, relay, kv: kv);
    expect(relay.registers.single['pushId'], 'AQIDBAUGBwgJCgsMDQ4PEA');
    expect(relay.registers.single['ownerToken'], 'owner-token');
    // Same registration: the desktop keeps its secret.
    expect(relay.created, isEmpty);
    final enable = api.link('d1').sent('push.enable').single.args! as Map;
    expect(enable['send_secret'], 'send-secret-9');
  });

  testWidgets('a_new_registration_replaces_old_secrets', (tester) async {
    final kv = MemorySecureKv();
    await PushStore(kv).save(
      const PushData(
        pushId: 'OLDOLDOLDOLDOLDOLDOLDO',
        ownerToken: 'old-owner',
        machines: {
          'd1': MachinePush(secretId: 's', sendSecret: 'ss', key: 'k'),
        },
      ),
    );
    final api = _desk();
    final relay = FakePushRelay();
    await _start(tester, api, FakePushNative(), relay, kv: kv);
    expect(relay.created, hasLength(1));
    final enable = api.link('d1').sent('push.enable').single.args! as Map;
    expect(enable['push_id'], 'AQIDBAUGBwgJCgsMDQ4PEA');
    expect(enable['send_secret'], 'send-secret-1');
  });

  testWidgets('tap_opens_chat', (tester) async {
    final kv = MemorySecureKv();
    // d1 was given the fixture's key; its id is the fixture's machine.
    final machine = (_fixture['plain']! as Map)['machine']! as String;
    await PushStore(kv).save(
      PushData(
        pushId: 'AQIDBAUGBwgJCgsMDQ4PEA',
        ownerToken: 'owner-token',
        machines: {
          'd0': const MachinePush(
            secretId: 'x',
            sendSecret: 'y',
            key: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
          ),
          machine: MachinePush(
            secretId: 'secret-1',
            sendSecret: 'send-secret-1',
            key: _fixture['key']! as String,
          ),
        },
      ),
    );
    final api = _desk();
    FakeDesktops(api)
      ..add('d0', 'laptop', [])
      ..add(machine, 'studio', [
        wsJson('/home/u/code/app', [chatJson('c1', 'Run cargo test')]),
      ]);
    final native = FakePushNative()
      ..launchTap = {
        'aps': {
          'alert': {'title': 'sai-rs', 'body': 'An agent needs your approval'},
        },
        's': _fixture['sealed'],
      };
    await _start(tester, api, native, FakePushRelay(), kv: kv);
    final place = _container(tester).read(shellProvider);
    expect(place.machineId, machine);
    expect(place.project, '/home/u/code/app');
    expect(place.chatId, 'c1');
    // A tap while running does the same; one no key opens does nothing.
    _container(tester).read(shellProvider.notifier).home();
    native.tapsCtl.add({'s': 'bm90IHNlYWxlZCBmb3IgdXMgYXQgYWxsIGF0IGFsbA=='});
    await tester.pumpAndSettle();
    expect(_container(tester).read(shellProvider).chatId, isNull);
    native.tapsCtl.add({'s': _fixture['sealed']});
    await tester.pumpAndSettle();
    expect(_container(tester).read(shellProvider).chatId, 'c1');
  });

  testWidgets('toggle_off_disables_and_deletes_the_secret', (tester) async {
    final api = _desk();
    final relay = FakePushRelay();
    await _start(tester, api, FakePushNative(), relay);
    showMachines(tester.element(find.byType(HomeGate)));
    await tester.pumpAndSettle();
    final toggle = find.byKey(MachinesKeys.notifications('d1'));
    expect(toggle, findsOneWidget);
    expect(tester.getSize(toggle).height, greaterThanOrEqualTo(44));
    await tester.tap(toggle);
    await tester.pumpAndSettle();
    final link = api.link('d1');
    expect(link.sent('push.disable'), hasLength(1));
    expect(relay.deleted, ['secret-1']);
    final push = _container(tester).read(pushProvider);
    expect(push.isOn('d1'), isFalse);
    expect(push.data.machine('d1').hasSecret, isFalse);
    // And on again: a new secret and key.
    await tester.tap(toggle);
    await tester.pumpAndSettle();
    expect(relay.created, hasLength(2));
    final enables = link.sent('push.enable');
    expect(enables, hasLength(2));
    expect((enables.last.args! as Map)['send_secret'], 'send-secret-2');
  });

  testWidgets('toggle_hidden_without_the_feature', (tester) async {
    final api = _desk(push: false);
    final relay = FakePushRelay();
    await _start(tester, api, FakePushNative(), relay);
    showMachines(tester.element(find.byType(HomeGate)));
    await tester.pumpAndSettle();
    expect(find.byKey(MachinesKeys.notifications('d1')), findsNothing);
    expect(find.text('studio'), findsOneWidget);
    // Nothing push is sent to it.
    expect(api.link('d1').sent('push.state'), isEmpty);
    expect(relay.created, isEmpty);
  });

  testWidgets('forgetting_a_machine_deletes_its_secret', (tester) async {
    final api = _desk();
    final relay = FakePushRelay();
    await _start(tester, api, FakePushNative(), relay);
    await _container(tester).read(connectionsProvider.notifier).forget('d1');
    await tester.pumpAndSettle();
    expect(relay.deleted, ['secret-1']);
    expect(_container(tester).read(pushProvider).data.machines, isEmpty);
  });

  testWidgets('a_failed_registration_is_tried_again_on_resume', (tester) async {
    final api = _desk();
    final relay = _FlakyRelay();
    await _start(tester, api, FakePushNative(), relay);
    expect(_container(tester).read(pushProvider).status, PushStatus.failed);
    expect(api.link('d1').sent('push.enable'), isEmpty);
    relay.down = false;
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(_container(tester).read(pushProvider).status, PushStatus.ready);
    expect(api.link('d1').sent('push.enable'), isNotEmpty);
  });

  testWidgets('a_reconnect_under_the_same_link_resends_state', (tester) async {
    final api = _desk();
    await _start(tester, api, FakePushNative(), FakePushRelay());
    final link = api.link('d1');
    expect(link.sent('push.state'), hasLength(1));
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await tester.pump();
    expect(link.sent('push.state').last.args, {'foreground': false});
    // The link drops and comes back by itself: a new connection on the
    // desktop, which must hear again that the app is away.
    link.connected = false;
    await tester.pump(Connections.poll * 2);
    link.connected = true;
    await tester.pump(Connections.poll * 2);
    await tester.pump();
    expect(link.sent('push.state'), hasLength(3));
    expect(link.sent('push.state').last.args, {'foreground': false});
    expect(link.sent('push.enable'), hasLength(2));
    expect(api.handedOut['d1'], hasLength(1));
  });

  testWidgets('apns_failure_is_failed_not_declined_and_retried', (
    tester,
  ) async {
    final api = _desk();
    final native = FakePushNative()
      ..registerError = const PushRegisterError('no network');
    final relay = FakePushRelay();
    await _start(tester, api, native, relay);
    expect(_container(tester).read(pushProvider).status, PushStatus.failed);
    showMachines(tester.element(find.byType(HomeGate)));
    await tester.pumpAndSettle();
    expect(find.text('off in iOS settings'), findsNothing);
    native.registerError = null;
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(native.registers, 2);
    expect(_container(tester).read(pushProvider).status, PushStatus.ready);
    expect(relay.registers, hasLength(1));
  });

  testWidgets('a_failure_is_retried_when_focus_returns_unhidden', (
    tester,
  ) async {
    final api = _desk();
    final native = FakePushNative()
      ..registerError = const PushRegisterError('no network');
    await _start(tester, api, native, FakePushRelay());
    expect(_container(tester).read(pushProvider).status, PushStatus.failed);
    native.registerError = null;
    // A system prompt or sheet: inactive and back, never hidden.
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(native.registers, 2);
    expect(_container(tester).read(pushProvider).status, PushStatus.ready);
  });

  test('dart_aes_gcm_opens_the_desktop_fixture', () async {
    final plain = await aesGcmOpen(
      base64Decode(_fixture['key']! as String),
      _fixture['sealed']! as String,
    );
    expect(utf8.decode(plain!), _fixture['plain_text']);
    expect(
      await aesGcmOpen(Uint8List(32), _fixture['sealed']! as String),
      isNull,
    );
  });

  testWidgets('declined_notifications_say_so', (tester) async {
    final api = _desk();
    final relay = FakePushRelay();
    await _start(tester, api, FakePushNative(token: null), relay);
    expect(relay.registers, isEmpty);
    expect(_container(tester).read(pushProvider).status, PushStatus.denied);
    showMachines(tester.element(find.byType(HomeGate)));
    await tester.pumpAndSettle();
    expect(find.text('off in iOS settings'), findsOneWidget);
    // The desktop still hears the app's state, but gets no secret.
    expect(api.link('d1').sent('push.state'), hasLength(1));
    expect(api.link('d1').sent('push.enable'), isEmpty);
  });

  test('push_note_parses_the_desktop_plaintext', () {
    final note = PushNote.parse(
      Uint8List.fromList(utf8.encode(_fixture['plain_text']! as String)),
    )!;
    expect(note.kind, 'approval');
    expect(note.project, '/home/u/code/app');
    expect(note.chatId, 'c1');
    expect(note.title, 'Run cargo test');
    expect(PushNote.parse(Uint8List.fromList(utf8.encode('{"v":2}'))), isNull);
    expect(PushNote.parse(Uint8List.fromList([0xff, 0xfe])), isNull);
  });

  // The Machines screen on the iPhone Duo's cover (rail on the right,
  // under the status bar). SAI_PUSH_PROBES=<dir> also writes a PNG there.
  testWidgets('machines_toggle_on_the_duo_cover', (tester) async {
    await tester.runAsync(loadAppFonts);
    tester.platformDispatcher.platformBrightnessTestValue = Brightness.dark;
    addTearDown(tester.platformDispatcher.clearPlatformBrightnessTestValue);
    useScreen(tester, const Size(466, 678));
    const pad = FakeViewPadding(right: 59 * 3, bottom: 21 * 3);
    tester.view.padding = pad;
    tester.view.viewPadding = pad;
    addTearDown(tester.view.resetPadding);
    addTearDown(tester.view.resetViewPadding);
    final api = _desk(more: {'d2': 'laptop'});
    await tester.pumpWidget(
      linkApp(
        const SaiHome(),
        api: api,
        overrides: [
          ..._push(FakePushNative(), FakePushRelay()),
          nativeScreenProvider.overrideWith(_DuoScreen.new),
        ],
      ),
    );
    await tester.pumpAndSettle();
    showMachines(tester.element(find.byType(HomeGate)));
    await tester.pumpAndSettle();
    for (final id in ['d1', 'd2']) {
      final r = tester.getRect(find.byKey(MachinesKeys.notifications(id)));
      expect(r.height, greaterThanOrEqualTo(44));
      expect(r.right, lessThanOrEqualTo(407));
      expect(r.bottom, lessThanOrEqualTo(678 - 21));
    }
    final dir = Platform.environment['SAI_PUSH_PROBES'];
    if (dir != null && dir.isNotEmpty) {
      await expectLater(
        find.byType(WidgetsApp),
        matchesGoldenFile(Uri.file('$dir/machines_duo_cover_466x678.png')),
      );
    }
  });
}

/// iOS's answer on the Duo cover: the status bar down the right column.
class _DuoScreen extends NativeScreenNotifier {
  @override
  NativeScreen build() => const NativeScreen(
    statusBar: Rect.fromLTWH(407, 0, 59, 230),
    safeArea: EdgeInsets.fromLTRB(0, 0, 59, 21),
  );
}
