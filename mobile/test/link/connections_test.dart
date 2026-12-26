import 'dart:async';
import 'dart:convert';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/files/unsent_store.dart';
import 'package:sai_rs/link/connections.dart';
import 'package:sai_rs/link/lan_browser.dart';
import 'package:sai_rs/link/link_api.dart';
import 'package:sai_rs/link/machine_store.dart';
import 'package:sai_rs/link/providers.dart';
import 'package:sai_rs/link/secure_kv.dart';

import '../support/fake_link_api.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

/// The app shell with the connection manager, as main.dart builds it.
Widget managed(FakeLinkApi api, {LanBrowser lan = const NoLanBrowser()}) =>
    linkApp(
      const LinkLifecycle(child: SizedBox.expand()),
      api: api,
      lan: lan,
    );

ProviderContainer containerIn(WidgetTester tester) =>
    ProviderScope.containerOf(tester.element(find.byType(LinkLifecycle)));

void setLifecycle(WidgetTester tester, AppLifecycleState s) =>
    tester.binding.handleAppLifecycleStateChanged(s);

/// Background the app the way iOS does: inactive, hidden, paused.
void background(WidgetTester tester) {
  setLifecycle(tester, AppLifecycleState.inactive);
  setLifecycle(tester, AppLifecycleState.hidden);
  setLifecycle(tester, AppLifecycleState.paused);
}

void foreground(WidgetTester tester) {
  setLifecycle(tester, AppLifecycleState.hidden);
  setLifecycle(tester, AppLifecycleState.inactive);
  setLifecycle(tester, AppLifecycleState.resumed);
}

class _Hints implements LanBrowser {
  final hints = <String, String>{};
  int starts = 0;
  int stops = 0;

  @override
  Future<String?> hintFor(String desktopId) async => hints[desktopId];

  @override
  void start() => starts++;

  @override
  void stop() => stops++;
}

void main() {
  testWidgets('connections_reconnect_on_resume', (tester) async {
    final api = FakeLinkApi()..paired.add(FakeLinkApi.machine('d1', 'ws'));
    await tester.pumpWidget(managed(api));
    await tester.pumpAndSettle();
    final c = containerIn(tester);
    // Connected on start.
    expect(api.connectCalls, hasLength(1));
    expect(c.read(connectionsProvider).of('d1')!.state, ConnState.lan);
    final first = api.link('d1');
    var now = DateTime(2026, 12, 22, 12);
    c.read(connectionsProvider.notifier).now = () => now;

    // A short trip to the background keeps the link.
    background(tester);
    await tester.pump(const Duration(seconds: 4));
    now = now.add(const Duration(seconds: 4));
    foreground(tester);
    await tester.pumpAndSettle();
    expect(first.closed, isFalse);
    expect(api.connectCalls, hasLength(1));

    // 30 s in the background closes it.
    background(tester);
    await tester.pump(const Duration(seconds: 29));
    expect(first.closed, isFalse);
    await tester.pump(const Duration(seconds: 2));
    expect(first.closed, isTrue);
    expect(c.read(connectionsProvider).of('d1')!.state, ConnState.offline);

    // Back in front: it connects again, with a fresh link.
    foreground(tester);
    await tester.pumpAndSettle();
    expect(api.connectCalls, hasLength(2));
    expect(c.read(connectionsProvider).of('d1')!.state, ConnState.lan);
    final second = c.read(connectionsProvider).of('d1')!.link;
    expect(second, isNot(same(first)));
    expect(second, same(api.link('d1')));
    expect(first.closed, isTrue);
  });

  testWidgets('resume_after_5s_hidden_replaces_every_link', (tester) async {
    final api = FakeLinkApi()
      ..paired.addAll([FakeLinkApi.machine('d1'), FakeLinkApi.machine('d2')]);
    await tester.pumpWidget(managed(api));
    await tester.pumpAndSettle();
    final c = containerIn(tester);
    var now = DateTime(2026, 12, 22, 12);
    c.read(connectionsProvider.notifier).now = () => now;
    final (a, b) = (api.link('d1'), api.link('d2'));
    background(tester);
    // iOS froze the app (no timers ran) for 6 s; the sockets look fine
    // but may be dead.
    now = now.add(const Duration(seconds: 6));
    foreground(tester);
    await tester.pumpAndSettle();
    expect((a.closeCalls, b.closeCalls), (1, 1));
    expect(api.connectCalls, hasLength(4));
    expect(c.read(connectionsProvider).of('d1')!.link, isNot(same(a)));
    expect(c.read(connectionsProvider).of('d1')!.state, ConnState.lan);
    // The next quick trip keeps the new links.
    final fresh = c.read(connectionsProvider).of('d1')!.link;
    background(tester);
    now = now.add(const Duration(seconds: 2));
    foreground(tester);
    await tester.pumpAndSettle();
    expect(c.read(connectionsProvider).of('d1')!.link, same(fresh));
    expect(api.connectCalls, hasLength(4));
  });

  testWidgets('resume_replaces_a_link_that_dropped', (tester) async {
    final api = FakeLinkApi()..paired.add(FakeLinkApi.machine('d1'));
    await tester.pumpWidget(managed(api));
    await tester.pumpAndSettle();
    final link = api.link('d1');
    background(tester);
    await tester.pump(const Duration(seconds: 5));
    // The OS killed the socket while suspended.
    link.connected = false;
    foreground(tester);
    await tester.pumpAndSettle();
    expect(link.closeCalls, 1);
    expect(api.connectCalls, hasLength(2));
  });

  testWidgets('states_follow_the_link', (tester) async {
    final api = FakeLinkApi()
      ..paired.addAll([
        FakeLinkApi.machine('lan'),
        FakeLinkApi.machine('relay'),
        FakeLinkApi.machine('gone'),
        FakeLinkApi.machine('off'),
      ])
      ..connectErrors['gone'] = const LinkError(LinkErrorKind.notPaired)
      ..connectErrors['off'] = const LinkError(LinkErrorKind.offline);
    api.link('relay').path = 'relay';
    final gate = Completer<void>();
    api.connectGate = gate;
    await tester.pumpWidget(managed(api));
    await tester.pump();
    final c = containerIn(tester);
    ConnState of(String id) => c.read(connectionsProvider).of(id)!.state;
    expect(c.read(connectionsProvider).machines, hasLength(4));
    expect(of('lan'), ConnState.connecting);

    gate.complete();
    await tester.pumpAndSettle();
    expect(of('lan'), ConnState.lan);
    expect(of('relay'), ConnState.relay);
    expect(of('gone'), ConnState.notPaired);
    expect(of('off'), ConnState.offline);

    // The link drops and comes back; the path changes; the desktop forgets
    // this device.
    api.link('lan').connected = false;
    await tester.pump(Connections.poll);
    expect(of('lan'), ConnState.offline);
    api.link('lan')
      ..connected = true
      ..path = 'relay';
    await tester.pump(Connections.poll);
    expect(of('lan'), ConnState.relay);
    api.link('relay').isRefused = true;
    await tester.pump(Connections.poll);
    expect(of('relay'), ConnState.notPaired);

    // An offline computer is tried again later.
    api.connectErrors.remove('off');
    await tester.pump(Connections.retryOffline);
    await tester.pump(Connections.poll);
    await tester.pumpAndSettle();
    expect(of('off'), ConnState.lan);
  });

  testWidgets('lan_hint_comes_from_bonjour', (tester) async {
    final hints = _Hints()..hints['d1'] = '192.168.1.20:7777';
    final api = FakeLinkApi()
      ..paired.addAll([FakeLinkApi.machine('d1'), FakeLinkApi.machine('d2')]);
    await tester.pumpWidget(managed(api, lan: hints));
    await tester.pumpAndSettle();
    final byId = {for (final c in api.connectCalls) c.desktopId: c.lanHint};
    expect(byId, {'d1': '192.168.1.20:7777', 'd2': null});
    expect(hints.starts, 1);
    background(tester);
    await tester.pump(const Duration(seconds: 31));
    expect(hints.stops, 1);
  });

  testWidgets('forget_closes_and_removes', (tester) async {
    final api = FakeLinkApi()
      ..paired.addAll([FakeLinkApi.machine('d1'), FakeLinkApi.machine('d2')]);
    await tester.pumpWidget(managed(api));
    await tester.pumpAndSettle();
    final c = containerIn(tester);
    // Unsent edits kept for its files go with it; another's stay.
    final store = c.read(unsentStoreProvider);
    await store.write('d1', 'a', '/r', 'a.rs', {'base': ''});
    await store.write('d2', 'b', '/r', 'b.rs', {'base': ''});
    await c.read(connectionsProvider.notifier).forget('d1');
    await tester.pumpAndSettle();
    expect(await store.list('d1'), isEmpty);
    expect(await store.list('d2'), [const UnsentEntry('/r', 'b.rs')]);
    expect(api.link('d1').closed, isTrue);
    expect(api.forgotten, ['d1']);
    expect(c.read(connectionsProvider).machines.map((m) => m.id), ['d2']);
  });

  testWidgets('repair_after_not_paired_reconnects', (tester) async {
    final api = FakeLinkApi()
      ..paired.addAll([FakeLinkApi.machine('d1'), FakeLinkApi.machine('d2')])
      ..connectErrors['d1'] = const LinkError(LinkErrorKind.notPaired);
    await tester.pumpWidget(managed(api));
    await tester.pumpAndSettle();
    final c = containerIn(tester);
    ConnState of(String id) => c.read(connectionsProvider).of(id)!.state;
    expect(of('d1'), ConnState.notPaired);
    // d2's link is refused later (removed on that computer).
    final refused = api.link('d2')..isRefused = true;
    await tester.pump(Connections.poll);
    expect(of('d2'), ConnState.notPaired);
    // Never retried on its own.
    await tester.pump(Connections.retryOffline * 2);
    expect(api.connectCalls, hasLength(2));

    // Paired again on both computers: both connect at once.
    api.connectErrors.clear();
    final n = c.read(connectionsProvider.notifier);
    await n.paired(FakeLinkApi.machine('d1'));
    await n.paired(FakeLinkApi.machine('d2'));
    await tester.pumpAndSettle();
    expect(of('d1'), ConnState.lan);
    expect(of('d2'), ConnState.lan);
    expect(refused.closeCalls, 1);
    expect(c.read(connectionsProvider).of('d2')!.link, isNot(same(refused)));
    expect(api.connectCalls, hasLength(4));
  });

  testWidgets('changed_pairing_starts_over', (tester) async {
    final api = FakeLinkApi()..paired.add(FakeLinkApi.machine('d1', 'studio'));
    await tester.pumpWidget(managed(api));
    await tester.pumpAndSettle();
    final c = containerIn(tester);
    final first = api.link('d1');
    // Paired again elsewhere in the app (say a restored backup re-paired):
    // the stored pairing changed.
    api.paired
      ..clear()
      ..add(
        PairingInfo(
          desktopId: 'd1',
          name: 'studio',
          publicB64: FakeLinkApi.machine('d1').publicB64,
          relay: 'wss://relay.example',
        ),
      );
    await c.read(connectionsProvider.notifier).refresh();
    await tester.pumpAndSettle();
    expect(first.closeCalls, 1);
    final now = c.read(connectionsProvider).of('d1')!;
    expect(now.machine.relay, 'wss://relay.example');
    expect(now.state, ConnState.lan);
    expect(now.link, isNot(same(first)));
  });

  testWidgets('a_renamed_computer_shows_its_new_name', (tester) async {
    final api = FakeLinkApi()..paired.add(FakeLinkApi.machine('d1', 'bass'));
    final link = api.link('d1')..rename('saturn');
    await tester.pumpWidget(managed(api));
    await tester.pumpAndSettle();
    final c = containerIn(tester);
    String name() => c.read(connectionsProvider).of('d1')!.machine.name;
    expect(name(), 'saturn');
    // Reading the pairings again, still under the old name, neither brings
    // it back nor reconnects.
    await c.read(connectionsProvider.notifier).refresh();
    await tester.pumpAndSettle();
    expect(name(), 'saturn');
    expect(link.closeCalls, 0);
    // Renamed while connected: found when the link reconnects by itself.
    link.rename('jupiter');
    await tester.pump(const Duration(seconds: 5));
    expect(name(), 'jupiter');
    expect(link.closeCalls, 0);
  });

  testWidgets('resume_tries_a_refused_computer_again', (tester) async {
    final api = FakeLinkApi()
      ..paired.add(FakeLinkApi.machine('d1'))
      ..connectErrors['d1'] = const LinkError(LinkErrorKind.notPaired);
    await tester.pumpWidget(managed(api));
    await tester.pumpAndSettle();
    final c = containerIn(tester);
    expect(c.read(connectionsProvider).of('d1')!.state, ConnState.notPaired);
    api.connectErrors.clear();
    background(tester);
    await tester.pump(const Duration(seconds: 5));
    foreground(tester);
    await tester.pumpAndSettle();
    expect(c.read(connectionsProvider).of('d1')!.state, ConnState.lan);
  });

  testWidgets('unreadable_pairings_say_so', (tester) async {
    final api = FakeLinkApi()..pairingsError = StateError('bad json');
    usePhone(tester);
    await tester.pumpWidget(shellApp(api));
    await tester.pumpAndSettle();
    expect(find.text("Couldn't read paired computers."), findsOneWidget);
    expect(find.text('No paired computers yet.'), findsNothing);
  });

  test('a_damaged_stored_key_is_an_error_not_a_new_identity', () async {
    final api = FakeLinkApi();
    final kv = MemorySecureKv()
      ..values[MachineStore.identityKey] = base64Encode(List.filled(16, 1));
    final c = linkContainer(api, kv: kv);
    addTearDown(c.dispose);
    await expectLater(c.read(machineStoreProvider).device(), throwsStateError);
    expect(api.identitiesMade, 0);
    expect(
      kv.values[MachineStore.identityKey],
      base64Encode(List.filled(16, 1)),
    );
  });

  test('identity_is_made_once_and_kept_in_the_keychain', () async {
    final api = FakeLinkApi();
    final kv = MemorySecureKv();
    final c = linkContainer(api, kv: kv);
    addTearDown(c.dispose);
    final dev = await c.read(machineStoreProvider).device();
    expect(dev.private, hasLength(32));
    expect(dev.dir, '/fake/pairings');
    // The hello's app version comes from Dart (the build name).
    expect(dev.appVersion, appVersion);
    expect(kv.values.keys, [MachineStore.identityKey]);
    expect(api.identitiesMade, 1);

    // A new store (next launch) reads the same key back.
    final again = linkContainer(api, kv: kv);
    addTearDown(again.dispose);
    final dev2 = await again.read(machineStoreProvider).device();
    expect(dev2.private, dev.private);
    expect(api.identitiesMade, 1);
  });

  test('device_carries_the_app_version', () async {
    final store = MachineStore(
      api: FakeLinkApi(),
      kv: MemorySecureKv(),
      dir: () async => '/p',
      name: () async => 'n',
      version: '2.4.0',
    );
    expect((await store.device()).appVersion, '2.4.0');
  });
}
