import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/inbox/inbox_data.dart';
import 'package:sai_rs/inbox/inbox_list.dart';
import 'package:sai_rs/inbox/machines_screen.dart';
import 'package:sai_rs/kit/kit.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/link/link_api.dart';
import 'package:sai_rs/pairing/pair_screen.dart';

import '../support/fake_link_api.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

Future<void> pumpPhone(WidgetTester tester, FakeLinkApi api) async {
  usePhone(tester);
  await tester.pumpWidget(shellApp(api));
  await tester.pumpAndSettle();
}

double yOf(WidgetTester tester, String text) =>
    tester.getTopLeft(find.text(text)).dy;

ProviderContainer containerOf(WidgetTester tester) =>
    ProviderScope.containerOf(tester.element(find.byType(InboxList).first));

void main() {
  test('workspaces_parse_from_the_fixture_shape', () {
    final list = Workspace.listFrom([
      {
        'root': '/home/u/code/app',
        'name': 'app',
        'chats': [
          {
            'id': 'c1',
            'title': 'fix the build',
            'status': 'working',
            'modified': 1766400000,
            'origin': 'Pixel 9',
          },
          {'id': 'c2', 'title': null, 'status': 'idle', 'modified': 1},
        ],
      },
      'junk',
    ]);
    expect(list, hasLength(1));
    expect(list.single.name, 'app');
    expect(list.single.chats.first.origin, 'Pixel 9');
    expect(list.single.chats.first.status, 'working');
    expect(list.single.chats.last.title, 'Untitled chat');
    expect(
      Notice.from({
        'kind': 'approval',
        'project': '/p',
        'chat_id': 'c1',
        'title': 'Run cargo test',
        'message': 'cargo test -p app',
      })!.kind,
      NoticeKind.approval,
    );
    expect(Notice.from({'kind': 'mystery', 'chat_id': 'c1'}), isNull);
  });

  testWidgets('inbox_sorts_pending_first', (tester) async {
    final api = FakeLinkApi();
    final desks = FakeDesktops(api)
      ..add('d1', 'studio', [
        wsJson('/home/u/code/app', [
          chatJson('c1', 'newest chat', modified: 1766400300),
          chatJson('c2', 'middle chat', modified: 1766400200),
          chatJson('c3', 'oldest chat', modified: 1766400100),
        ]),
        wsJson('/home/u/code/web', [
          chatJson('w1', 'web chat', status: 'waiting', modified: 1),
        ]),
      ]);
    await pumpPhone(tester, api);
    // The project with a chat waiting on the user comes first.
    expect(yOf(tester, 'web chat'), lessThan(yOf(tester, 'newest chat')));
    expect(yOf(tester, 'newest chat'), lessThan(yOf(tester, 'middle chat')));
    expect(yOf(tester, 'middle chat'), lessThan(yOf(tester, 'oldest chat')));

    // A question from `notify` lifts the oldest chat to the top of its
    // project, with what it asks.
    api.link('d1').topic('notify').event({
      'kind': 'question',
      'project': '/home/u/code/app',
      'chat_id': 'c3',
      'title': 'oldest chat',
      'message': 'Which database?',
    });
    await tester.pumpAndSettle();
    expect(yOf(tester, 'oldest chat'), lessThan(yOf(tester, 'newest chat')));
    expect(find.text('QUESTION'), findsOneWidget);
    expect(find.text('Which database?'), findsOneWidget);
    expect(find.text('WAITING'), findsOneWidget);

    // A later snapshot where it no longer waits puts it back.
    desks.workspaces['d1'] = [
      wsJson('/home/u/code/app', [
        chatJson('c1', 'newest chat', modified: 1766400300),
        chatJson('c2', 'middle chat', modified: 1766400200),
        chatJson('c3', 'oldest chat', modified: 1766400100),
      ]),
    ];
    api.link('d1').topic('workspaces').snapshot(desks.workspaces['d1']);
    await tester.pumpAndSettle();
    expect(yOf(tester, 'oldest chat'), greaterThan(yOf(tester, 'middle chat')));
    expect(find.text('QUESTION'), findsNothing);
    expect(find.text('web chat'), findsNothing);
  });

  testWidgets('pending_machine_sorts_first', (tester) async {
    final api = FakeLinkApi();
    FakeDesktops(api)
      ..add('d1', 'alpha', [
        wsJson('/a/one', [chatJson('a1', 'alpha chat')]),
      ])
      ..add('d2', 'beta', [
        wsJson('/b/two', [chatJson('b1', 'beta chat')]),
      ]);
    await pumpPhone(tester, api);
    expect(yOf(tester, 'alpha'), lessThan(yOf(tester, 'beta')));
    api.link('d2').topic('notify').event({
      'kind': 'approval',
      'project': '/b/two',
      'chat_id': 'b1',
      'title': 'beta chat',
      'message': 'rm -rf target',
    });
    await tester.pumpAndSettle();
    expect(yOf(tester, 'beta'), lessThan(yOf(tester, 'alpha')));
    expect(find.text('APPROVAL'), findsOneWidget);
    // Done clears it.
    api.link('d2').topic('notify').event({
      'kind': 'done',
      'project': '/b/two',
      'chat_id': 'b1',
      'title': 'beta chat',
      'message': 'finished',
    });
    await tester.pumpAndSettle();
    expect(find.text('APPROVAL'), findsNothing);
    expect(yOf(tester, 'alpha'), lessThan(yOf(tester, 'beta')));
  });

  testWidgets('connection_path_shows_as_a_chip', (tester) async {
    final api = FakeLinkApi();
    final desks = FakeDesktops(api)
      ..add('d1', 'alpha', [])
      ..add('d2', 'beta', []);
    desks.setup = (id, l) {
      if (id == 'd2') l.path = 'relay';
    };
    await pumpPhone(tester, api);
    expect(find.text('LAN'), findsOneWidget);
    expect(find.text('RELAY'), findsOneWidget);
    expect(find.text('No open projects.'), findsNWidgets(2));
  });

  testWidgets('offline_machine_shows_state', (tester) async {
    final api = FakeLinkApi();
    FakeDesktops(api)
      ..add('d1', 'studio', [
        wsJson('/home/u/code/app', [chatJson('c1', 'fix the build')]),
      ])
      ..add('d2', 'laptop', []);
    api.connectErrors['d2'] = const LinkError(LinkErrorKind.offline);
    await pumpPhone(tester, api);
    expect(find.text('OFFLINE'), findsOneWidget);
    expect(find.text("Can't reach laptop right now."), findsOneWidget);
    expect(find.text('LAN'), findsOneWidget);

    // A computer that drops keeps its last projects, marked offline.
    api.link('d1').connected = false;
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpAndSettle();
    expect(find.text('OFFLINE'), findsNWidgets(2));
    expect(find.text('fix the build'), findsOneWidget);

    // One that no longer knows this device says to pair again.
    api.link('d1')
      ..connected = true
      ..isRefused = true;
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpAndSettle();
    expect(find.text('NOT PAIRED'), findsOneWidget);
    expect(
      find.text('studio removed this device. Pair again.'),
      findsOneWidget,
    );
  });

  testWidgets('first_run_lands_on_pairing', (tester) async {
    final api = FakeLinkApi();
    await pumpPhone(tester, api);
    expect(find.byType(PairScreen), findsOneWidget);
    expect(find.byType(InboxList), findsNothing);
  });

  testWidgets('machines_screen_forgets_after_asking', (tester) async {
    final api = FakeLinkApi();
    FakeDesktops(api)
      ..add('d1', 'studio', [])
      ..add('d2', 'laptop', []);
    await pumpPhone(tester, api);
    await tester.tap(find.text('MACHINES'));
    await tester.pumpAndSettle();
    expect(find.byType(MachinesScreen), findsOneWidget);
    expect(find.text('studio'), findsOneWidget);
    expect(find.text('laptop'), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey('forget-d2')));
    await tester.pumpAndSettle();
    expect(
      find.text("Forget laptop? You'll need to pair again."),
      findsOneWidget,
    );
    // Cancel keeps it.
    await tester.tap(find.text('CANCEL'));
    await tester.pumpAndSettle();
    expect(api.forgotten, isEmpty);

    await tester.tap(find.byKey(const ValueKey('forget-d2')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('confirm-forget')));
    await tester.pumpAndSettle();
    expect(api.forgotten, ['d2']);
    expect(find.text('laptop'), findsNothing);
    expect(find.text('studio'), findsOneWidget);

    // PAIR A COMPUTER opens pairing over it.
    await tester.tap(find.text('PAIR A COMPUTER'));
    await tester.pumpAndSettle();
    expect(find.byType(PairScreen), findsOneWidget);
    expect(find.text('CLOSE'), findsOneWidget);
  });

  testWidgets('lost_topics_are_subscribed_again', (tester) async {
    final api = FakeLinkApi();
    final desks = FakeDesktops(api)
      ..add('d1', 'studio', [
        wsJson('/a/app', [chatJson('c1', 'first chat')]),
      ]);
    await pumpPhone(tester, api);
    final ws = api.link('d1').topic('workspaces');
    expect(ws.subscribes, hasLength(1));

    // The desktop ends the subscription (the link stays up).
    desks.workspaces['d1'] = [
      wsJson('/a/app', [chatJson('c1', 'first chat'), chatJson('c2', 'new')]),
    ];
    ws
      ..snapshotOnSubscribe(desks.workspaces['d1'])
      ..lose();
    await tester.pump();
    expect(ws.subscribes, hasLength(1));
    await tester.pump(Inbox.resubscribeAfter);
    await tester.pumpAndSettle();
    expect(ws.subscribes, hasLength(2));
    expect(find.text('new'), findsOneWidget);

    api.link('d1').topic('notify').lose();
    await tester.pump(Inbox.resubscribeAfter);
    await tester.pumpAndSettle();
    expect(api.link('d1').topic('notify').subscribes, hasLength(2));
  });

  testWidgets('notices_of_gone_chats_are_dropped', (tester) async {
    final api = FakeLinkApi();
    FakeDesktops(api).add('d1', 'studio', [
      wsJson('/a/app', [chatJson('c1', 'first chat')]),
    ]);
    await pumpPhone(tester, api);
    final link = api.link('d1');
    void approval(String chat) => link.topic('notify').event({
      'kind': 'approval',
      'project': '/a/app',
      'chat_id': chat,
      'title': chat,
      'message': 'rm x',
    });
    final c = containerOf(tester);
    Iterable<String> notices() => c.read(inboxProvider).of('d1').notices.keys;

    approval('c1');
    await tester.pumpAndSettle();
    expect(notices(), ['c1']);
    // A snapshot that doesn't list c1 any more drops its notice, which
    // came before the previous snapshot... once one has passed.
    link.topic('workspaces').snapshot([
      wsJson('/a/app', [chatJson('c1', 'first chat')]),
    ]);
    await tester.pumpAndSettle();
    // A brand-new chat's notice arrives before a snapshot lists it.
    approval('c2');
    await tester.pumpAndSettle();
    link.topic('workspaces').snapshot([
      wsJson('/a/app', [chatJson('c9', 'another')]),
    ]);
    await tester.pumpAndSettle();
    // c1 is gone; c2's notice is newer than the snapshot before, so it
    // stays until a later snapshot leaves it out too.
    expect(notices(), ['c2']);
    link.topic('workspaces').snapshot([
      wsJson('/a/app', [chatJson('c9', 'another')]),
    ]);
    await tester.pumpAndSettle();
    expect(notices(), isEmpty);
  });

  testWidgets('rejected_topic_is_not_retried', (tester) async {
    final api = FakeLinkApi();
    FakeDesktops(api)
      ..add('d1', 'studio', [])
      // An older desktop without `notify`: the sub is refused, which ends
      // in `lost` before anything arrives.
      ..setup = (id, l) => l.topic('notify').hasInitial = false;
    await pumpPhone(tester, api);
    final notify = api.link('d1').topic('notify');
    expect(notify.subscribes, hasLength(1));
    notify.lose();
    await tester.pump(Inbox.resubscribeAfter * 5);
    await tester.pumpAndSettle();
    expect(notify.subscribes, hasLength(1));
  });

  testWidgets('notify_lost_after_initial_snapshot_is_resubscribed', (
    tester,
  ) async {
    final api = FakeLinkApi();
    FakeDesktops(api).add('d1', 'studio', []);
    await pumpPhone(tester, api);
    final notify = api.link('d1').topic('notify');
    // Only the initial empty snapshot has come: still a healthy topic.
    expect(notify.subscribes, hasLength(1));
    notify.lose();
    await tester.pump(Inbox.resubscribeAfter);
    await tester.pumpAndSettle();
    expect(notify.subscribes, hasLength(2));
    expect(notify.isLive, isTrue);
  });

  testWidgets('notify_lost_twice_is_resubscribed_twice', (tester) async {
    final api = FakeLinkApi();
    FakeDesktops(api).add('d1', 'studio', []);
    await pumpPhone(tester, api);
    final notify = api.link('d1').topic('notify');
    for (final n in [2, 3]) {
      // Each resubscribe gets a fresh initial snapshot first.
      notify.lose();
      await tester.pump(Inbox.resubscribeAfter);
      await tester.pumpAndSettle();
      expect(notify.subscribes, hasLength(n));
    }
    // And it still carries notices.
    notify.event({
      'kind': 'question',
      'project': '/a',
      'chat_id': 'c1',
      'title': 't',
      'message': 'm',
    });
    await tester.pumpAndSettle();
    expect(containerOf(tester).read(inboxProvider).of('d1').notices.keys, [
      'c1',
    ]);
  });

  testWidgets('closed_or_refused_link_is_not_retried', (tester) async {
    final api = FakeLinkApi();
    FakeDesktops(api).add('d1', 'studio', []);
    await pumpPhone(tester, api);
    final first = api.link('d1');
    final ws = first.topic('workspaces');

    // Refused: subscriptions end with `lost`; nothing resubscribes on it.
    first.isRefused = true;
    ws.lose();
    await tester.pump(Inbox.resubscribeAfter * 2);
    expect(ws.subscribes, hasLength(1));

    // Closed: the same.
    first.isRefused = false;
    await first.close();
    await tester.pump(Inbox.resubscribeAfter * 2);
    await tester.pumpAndSettle();
    expect(ws.subscribes, hasLength(1));
    expect(first.topic('notify').subscribes, hasLength(1));
  });

  testWidgets('project_selection_matches_the_machine', (tester) async {
    final api = FakeLinkApi();
    FakeDesktops(api)
      ..add('d1', 'alpha', [
        wsJson('/same/app', [chatJson('a1', 'alpha chat')]),
      ])
      ..add('d2', 'beta', [
        wsJson('/same/app', [chatJson('b1', 'beta chat')]),
      ]);
    // Expanded: the sidebar lists the projects with their headers.
    useScreen(tester, const Size(1366, 1024), ratio: 2);
    await tester.pumpWidget(shellApp(api));
    await tester.pumpAndSettle();
    containerOf(tester)
        .read(shellProvider.notifier)
        .openProject('d1', '/same/app');
    await tester.pumpAndSettle();
    bool selected(String key) => tester
        .widget<SaiPressable>(
          find
              .descendant(
                of: find.byKey(ValueKey(key)),
                matching: find.byType(SaiPressable),
              )
              .first,
        )
        .selected!;
    expect(selected('project-d1-/same/app'), isTrue);
    expect(selected('project-d2-/same/app'), isFalse);
  });
}
