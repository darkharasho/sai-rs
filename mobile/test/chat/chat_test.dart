import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:sai_rs/chat/chat_data.dart';
import 'package:sai_rs/chat/chat_screen.dart';
import 'package:sai_rs/chat/transcript.dart';
import 'package:sai_rs/layout/views.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/link/link_api.dart';

import '../support/fake_link_api.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

const root = '/home/u/code/app';

/// A chat snapshot (docs/link-protocol.md, `chat/<id>`).
Map<String, Object?> snap(
  List<Map<String, Object?>> items, {
  bool working = false,
  int firstIndex = 0,
  List<String> queued = const [],
  String id = 'c1',
}) => {
  'header': {
    'chat_id': id,
    'provider': 'claude',
    'project': root,
    'created': 1766400000,
  },
  'items': items,
  'first_index': firstIndex,
  'working': working,
  'queued': queued,
};

Map<String, Object?> item(String kind, Object? value) => {
  'kind': kind,
  'value': value,
};

Map<String, Object?> batch(
  List<Map<String, Object?>> events, {
  List<String> queued = const [],
}) => {'events': events, 'queued': queued};

/// One desktop `d1` with project [root] and chat `c1`, whose topic sends
/// [first] on every subscribe. [setup] runs on each fresh link.
class ChatDesk {
  ChatDesk(Map<String, Object?> first, {void Function(FakeLink)? setup}) {
    desks = FakeDesktops(api)
      ..add('d1', 'studio', [
        wsJson(root, [chatJson('c1', 'fix the build', status: 'working')]),
      ])
      ..setup = (id, link) {
        link.topic('chat/c1').snapshotOnSubscribe(first);
        link.reply('chat.respond', <String, Object?>{});
        link.reply('chat.answer', <String, Object?>{});
        link.reply('chat.interrupt', <String, Object?>{});
        link.reply('chat.unqueue', <String, Object?>{});
        link.reply('chat.queue', <String, Object?>{});
        link.reply('chat.send', {'queued': false});
        setup?.call(link);
      };
  }

  final api = FakeLinkApi();
  late final FakeDesktops desks;

  FakeLink get link => api.link('d1');
  FakeTopic get topic => link.topic('chat/c1');
}

ProviderContainer container(WidgetTester tester) =>
    ProviderScope.containerOf(tester.element(find.byKey(ShellKeys.root)));

/// The app on a phone, with chat `c1` open.
Future<void> openChat(
  WidgetTester tester,
  ChatDesk desk, {
  List<Override> overrides = const [],
}) async {
  usePhone(tester);
  await tester.pumpWidget(shellApp(desk.api, overrides: overrides));
  await tester.pumpAndSettle();
  container(tester).read(shellProvider.notifier).openChat('d1', root, 'c1');
  await tester.pumpAndSettle();
}

/// Records haptic calls.
List<String> recordHaptics(WidgetTester tester) {
  final calls = <String>[];
  tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
    SystemChannels.platform,
    (call) async {
      if (call.method.startsWith('HapticFeedback')) calls.add(call.method);
      return null;
    },
  );
  addTearDown(
    () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      null,
    ),
  );
  return calls;
}

void main() {
  testWidgets('shows_items_and_streams_events', (tester) async {
    final desk = ChatDesk(
      snap([
        item('user', 'fix the build'),
        item('thinking', 'look at the error first\nthen fix it'),
        item('notice', 'rate limited, retrying'),
        item('error', 'agent exited'),
        item('assistant', 'Looking at **it** now.'),
      ], working: true),
    );
    await openChat(tester, desk);
    expect(find.text('fix the build'), findsWidgets);
    expect(find.textContaining('Looking at', findRichText: true), findsOne);
    expect(find.text('— rate limited, retrying'), findsOneWidget);
    expect(find.text('agent exited'), findsOneWidget);
    // Thinking is collapsed to its first line.
    expect(find.textContaining('then fix it'), findsNothing);
    desk.topic.event(
      batch([
        {'kind': 'text_delta', 'text': ' Done.'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(
      find.textContaining('now. Done.', findRichText: true),
      findsOneWidget,
    );
  });

  testWidgets('restart_notes_in_a_row_are_one_card', (tester) async {
    const note = '$restartNote while you were working. Pick up.';
    final desk = ChatDesk(
      snap([
        item('user', 'go'),
        item('user', note),
        item('user', note),
        item('user', note),
        item('assistant', 'Picking up.'),
      ]),
    );
    await openChat(tester, desk);
    final card = find.text('Resumed after a restart');
    expect(card, findsOneWidget);
    expect(find.textContaining('Pick up.'), findsNothing);
    await tester.tap(card);
    await tester.pumpAndSettle();
    expect(find.textContaining('Pick up.'), findsOneWidget);
  });

  testWidgets('a_pause_for_a_restart_is_a_card', (tester) async {
    final desk = ChatDesk(
      snap([
        item('user', 'go'),
        item('user', '$restartPause working chats to pause first.'),
        item('assistant', 'Stopped after the tests.'),
        item('user', '$restartCalledOff the user called it off.'),
      ]),
    );
    await openChat(tester, desk);
    expect(find.text('Asked to pause for a restart'), findsOneWidget);
    expect(find.text('Restart called off'), findsOneWidget);
    expect(find.textContaining('chats to pause first'), findsNothing);
  });

  testWidgets('messages_from_another_computer_name_it', (tester) async {
    const news = '[sai-rs] The chat on titan (chat_id c1)';
    final long = [for (var i = 0; i < 30; i++) 'step $i'].join('\n\n');
    final desk = ChatDesk(
      snap([
        item('user', '[sai-rs] From the agent on venus:\n\nrun the tests'),
        item(
          'user',
          '$news finished its turn.\n\nIts report:\n\nAll green.\n\n'
              'No commits.\n\nFollow up with peer_chat_send {"machine": "titan"}',
        ),
        item('user', '[sai-rs] From the agent on mars:\n\n$long'),
      ]),
    );
    await openChat(tester, desk);
    expect(find.text('YOU'), findsNothing);
    expect(find.text('mars'), findsOneWidget);
    expect(find.textContaining('step 29'), findsNothing);
    await tester.tap(find.text('mars'));
    await tester.pumpAndSettle();
    expect(find.textContaining('step 29', skipOffstage: false), findsWidgets);
    await tester.drag(find.byType(Scrollable).first, const Offset(0, 3000));
    await tester.pumpAndSettle();
    expect(find.text('venus'), findsOneWidget);
    expect(find.textContaining('[sai-rs]'), findsNothing);
    expect(find.textContaining('peer_chat_send'), findsNothing);
  });

  test('peer_messages_parse', () {
    final m = PeerMessage.parse(
      '[sai-rs] The chat on titan (chat_id c1) finished its turn.\n\n'
      'Its report:\n\nAll green.\n\nNo commits.\n\n'
      'Follow up with peer_chat_send {}',
    )!;
    expect((m.machine, m.says), ('titan', 'Finished'));
    expect(m.body, 'All green.\n\nNo commits.');
    final stopped = PeerMessage.parse(
      '[sai-rs] The user stopped the chat on titan (chat_id c1). No result.',
    )!;
    expect((stopped.says, stopped.body), ('Stopped', ''));
    expect(PeerMessage.parse('[sai-rs] is neat'), isNull);
  });

  testWidgets('approval_allow_sends_respond', (tester) async {
    final desk = ChatDesk(
      snap([
        item('user', 'clean up'),
        item('approval', {
          'id': 'a1',
          'title': 'Run rm',
          'detail': 'rm -rf target',
          'state': 'pending',
        }),
      ], working: true),
    );
    final haptics = recordHaptics(tester);
    await openChat(tester, desk);
    expect(find.text('rm -rf target'), findsOneWidget);
    await tester.tap(find.text('ALLOW'));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.respond').single.args, {
      'chat_id': 'c1',
      'approval_id': 'a1',
      'allow': true,
    });
    expect(haptics, isNotEmpty);
    desk.topic.event(
      batch([
        {'kind': 'approval_answered', 'id': 'a1', 'allow': true},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.text('ALLOW'), findsNothing);
    expect(find.text('ALLOWED'), findsOneWidget);
  });

  testWidgets('approval_deny_sends_respond', (tester) async {
    final desk = ChatDesk(
      snap([
        item('approval', {
          'id': 'a2',
          'title': 'Edit',
          'detail': '',
          'state': 'pending',
        }),
      ], working: true),
    );
    await openChat(tester, desk);
    await tester.tap(find.text('DENY'));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.respond').single.args, {
      'chat_id': 'c1',
      'approval_id': 'a2',
      'allow': false,
    });
  });

  testWidgets('question_multiselect_answers', (tester) async {
    final desk = ChatDesk(
      snap([
        item('question', {
          'id': 'q1',
          'questions': [
            {
              'question': 'Which files?',
              'header': 'Files',
              'options': [
                {'label': 'a.rs', 'description': 'the first'},
                {'label': 'b.rs', 'description': ''},
                {'label': 'c.rs', 'description': ''},
              ],
              'multiSelect': true,
            },
            {
              'question': 'Which fix?',
              'header': 'Fix',
              'options': [
                {'label': 'Import', 'description': ''},
                {'label': 'Rename', 'description': ''},
              ],
              'multiSelect': false,
            },
          ],
          'answers': null,
          'reply': null,
        }),
      ], working: true),
    );
    await openChat(tester, desk);
    expect(find.text('Which files?'), findsOneWidget);
    // Not ready until each question has a pick.
    await tester.tap(find.text('SUBMIT'));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.answer'), isEmpty);
    await tester.tap(find.text('c.rs'));
    await tester.tap(find.text('a.rs'));
    await tester.tap(find.text('b.rs'));
    await tester.tap(find.text('b.rs')); // and off again
    await tester.tap(find.text('Rename'));
    await tester.tap(find.text('Import'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('SUBMIT'));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.answer').single.args, {
      'chat_id': 'c1',
      'question_id': 'q1',
      'answers': ['a.rs, c.rs', 'Import'],
      'reply': null,
    });
    desk.topic.event(
      batch([
        {
          'kind': 'question_answered',
          'id': 'q1',
          'answers': ['a.rs, c.rs', 'Import'],
        },
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.text('a.rs, c.rs'), findsOneWidget);
    expect(find.text('SUBMIT'), findsNothing);
  });

  testWidgets('question_typed_reply_and_lone_pick', (tester) async {
    final desk = ChatDesk(
      snap([
        item('question', {
          'id': 'q1',
          'questions': [
            {
              'question': 'Why?',
              'header': '',
              'options': [
                {'label': 'Because', 'description': ''},
              ],
              'multiSelect': false,
            },
          ],
          'answers': null,
          'reply': null,
        }),
        item('question', {
          'id': 'q2',
          'questions': [
            {
              'question': 'Pick one',
              'header': '',
              'options': [
                {'label': 'Left', 'description': ''},
                {'label': 'Right', 'description': ''},
              ],
              'multiSelect': false,
            },
          ],
          'answers': null,
          'reply': null,
        }),
      ], working: true),
    );
    await openChat(tester, desk);
    // A lone single-choice question answers on tap.
    await tester.tap(find.text('Right'));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.answer').single.args, {
      'chat_id': 'c1',
      'question_id': 'q2',
      'answers': ['Right'],
      'reply': null,
    });
    // The list runs newest first: q1's button is the last one.
    await tester.tap(find.text('TYPE A REPLY').last);
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(ChatKeys.questionReply('q1')), 'no idea');
    await tester.tap(find.byKey(ChatKeys.questionReplySend('q1')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.answer').last.args, {
      'chat_id': 'c1',
      'question_id': 'q1',
      'answers': [''],
      'reply': 'no idea',
    });
  });

  testWidgets('queued_messages_say_who_they_are_from', (tester) async {
    final desk = ChatDesk(
      snap(
        [item('user', 'go')],
        working: true,
        queued: [
          '$restartCalledOff the user called it off. Carry on.',
          '[sai-rs] From the agent on titan:\n\nnow run clippy',
        ],
      ),
    );
    await openChat(tester, desk);
    expect(find.text('Restart called off'), findsOneWidget);
    expect(find.text('sai-rs'), findsWidgets);
    expect(find.text('titan'), findsOneWidget);
    expect(find.text('now run clippy'), findsOneWidget);
    expect(find.textContaining('Carry on.'), findsNothing);
  });

  testWidgets('older_desktop_hides_queued_remove', (tester) async {
    final desk = ChatDesk(
      snap([item('user', 'go')], working: true, queued: ['then run clippy']),
      setup: (link) => link.hostInfo = const HostInfo(
        name: 'studio',
        appVersion: '0.8.0',
        features: ['chat', 'workspaces', 'notify'],
      ),
    );
    await openChat(tester, desk);
    expect(find.text('then run clippy'), findsOneWidget);
    // No `chat_unqueue`: no remove button to fail with `unknown op`.
    expect(find.byKey(ChatKeys.unqueue(0)), findsNothing);
  });

  testWidgets('send_while_busy_queues', (tester) async {
    final desk = ChatDesk(snap([item('user', 'go')], working: true));
    await openChat(tester, desk);
    await tester.enterText(find.byKey(ChatKeys.composer), 'then run clippy');
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.queue').single.args, {
      'chat_id': 'c1',
      'text': 'then run clippy',
    });
    expect(desk.link.sent('chat.send'), isEmpty);
    // The composer is cleared at once; the message shows at the end of
    // the transcript until the computer's queue lists it.
    expect(
      tester.widget<EditableText>(find.byType(EditableText)).controller.text,
      '',
    );
    final inTranscript = find.descendant(
      of: find.byKey(ChatKeys.transcript),
      matching: find.textContaining('then run clippy', findRichText: true),
    );
    expect(inTranscript, findsOneWidget);
    desk.topic.event(batch([], queued: ['then run clippy', 'and fmt']));
    await tester.pumpAndSettle();
    expect(inTranscript, findsNothing);
    expect(find.text('then run clippy'), findsOneWidget);
    expect(find.text('and fmt'), findsOneWidget);
    await tester.tap(find.byKey(ChatKeys.unqueue(1)));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.unqueue').single.args, {
      'chat_id': 'c1',
      'index': 1,
      'text': 'and fmt',
    });
    // Stop ends the turn.
    await tester.tap(find.byKey(ChatKeys.stop));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.interrupt').single.args, {'chat_id': 'c1'});
    // Once the turn is over, a message is sent.
    desk.topic.event(
      batch([
        {'kind': 'turn_done'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.stop), findsNothing);
    await tester.enterText(find.byKey(ChatKeys.composer), 'next');
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.send').single.args, {
      'chat_id': 'c1',
      'text': 'next',
    });
  });

  testWidgets('failed_send_keeps_the_message', (tester) async {
    final desk = ChatDesk(
      snap([item('user', 'go')]),
      setup: (link) => link.on(
        'chat.send',
        (_) => throw const LinkError(LinkErrorKind.failed, 'agent missing'),
      ),
    );
    await openChat(tester, desk);
    await tester.enterText(find.byKey(ChatKeys.composer), 'hello');
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    // Kept in the transcript, to send again.
    expect(
      find.descendant(
        of: find.byKey(ChatKeys.transcript),
        matching: find.textContaining('hello', findRichText: true),
      ),
      findsOneWidget,
    );
    expect(find.text('not sent · retry'), findsOneWidget);
    expect(find.textContaining('agent missing'), findsOneWidget);
  });

  testWidgets('large_tool_output_collapsed', (tester) async {
    final output = [for (var i = 1; i <= 100; i++) 'line $i'].join('\n');
    final desk = ChatDesk(
      snap([
        item('tool', {
          'id': 't1',
          'name': 'Bash',
          'input': {'command': 'cargo test'},
          'output': output,
          'status': 'done',
        }),
      ]),
    );
    await openChat(tester, desk);
    // Collapsed: the call, no output.
    expect(find.text('Bash'), findsOneWidget);
    expect(find.text('cargo test'), findsOneWidget);
    expect(find.textContaining('line 100'), findsNothing);
    await tester.tap(find.byKey(ChatKeys.tool('t1')));
    await tester.pumpAndSettle();
    // Open: the last 20 lines, the rest behind a note.
    expect(find.textContaining('line 100'), findsOneWidget);
    expect(find.textContaining('line 81'), findsOneWidget);
    expect(find.textContaining('line 80\n'), findsNothing);
    expect(find.text('… +80 lines'), findsOneWidget);
    await tester.tap(find.text('… +80 lines'));
    await tester.pumpAndSettle();
    expect(find.textContaining('line 1\n'), findsOneWidget);
    expect(find.text('… +80 lines'), findsNothing);
  });

  testWidgets('resumes_after_lost', (tester) async {
    final desk = ChatDesk(snap([item('assistant', 'old reply')]));
    await openChat(tester, desk);
    expect(find.textContaining('old reply', findRichText: true), findsOne);
    expect(find.text('Reconnecting…'), findsNothing);
    // The next subscribe gets a newer snapshot.
    desk.topic.snapshotOnSubscribe(snap([item('assistant', 'new reply')]));
    desk.topic.lose();
    await tester.pump();
    await tester.pump();
    // The screen stays, saying so.
    expect(find.text('Reconnecting…'), findsOneWidget);
    expect(find.textContaining('old reply', findRichText: true), findsOne);
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpAndSettle();
    expect(desk.topic.subscribes.length, 2);
    expect(find.text('Reconnecting…'), findsNothing);
    expect(find.textContaining('old reply', findRichText: true), findsNothing);
    expect(find.textContaining('new reply', findRichText: true), findsOne);
  });

  testWidgets('pages_older_items_on_scroll_top', (tester) async {
    final recent = [
      for (var i = 100; i < 140; i++) item('notice', 'recent $i'),
    ];
    final desk = ChatDesk(
      snap(recent, firstIndex: 100),
      // Pages as the desktop does: up to `limit` items before `before`.
      setup: (link) => link.on('chat.page', (args) {
        final a = args! as Map;
        final before = a['before'] as int;
        final from = (before - 40).clamp(0, before);
        return {
          'items': [
            for (var i = from; i < before; i++) item('notice', 'older $i'),
          ],
          'first_index': from,
        };
      }),
    );
    await openChat(tester, desk);
    // Opens at the newest.
    expect(find.text('— recent 139'), findsOneWidget);
    expect(desk.link.sent('chat.page'), isEmpty);
    for (var i = 0; i < 5; i++) {
      await tester.fling(
        find.byKey(ChatKeys.transcript),
        const Offset(0, 3000),
        5000,
      );
      await tester.pumpAndSettle();
    }
    expect(desk.link.sent('chat.page').first.args, {
      'chat_id': 'c1',
      'before': 100,
      'limit': 100,
    });
    for (var i = 0; i < 5; i++) {
      await tester.fling(
        find.byKey(ChatKeys.transcript),
        const Offset(0, 3000),
        5000,
      );
      await tester.pumpAndSettle();
    }
    // Paged back to the first item, then no more.
    expect(find.text('— older 0'), findsOneWidget);
    expect(
      [for (final r in desk.link.sent('chat.page')) r.args],
      [
        {'chat_id': 'c1', 'before': 100, 'limit': 100},
        {'chat_id': 'c1', 'before': 60, 'limit': 100},
        {'chat_id': 'c1', 'before': 20, 'limit': 100},
      ],
    );
  });

  testWidgets('new_chat_defaults_to_ask', (tester) async {
    final desk = ChatDesk(
      snap([]),
      setup: (link) {
        link.reply('chat.new', {'chat_id': 'c9'});
        link.topic('chat/c9').snapshotOnSubscribe(snap([], id: 'c9'));
      },
    );
    usePhone(tester);
    await tester.pumpWidget(shellApp(desk.api));
    await tester.pumpAndSettle();
    final shell = container(tester).read(shellProvider.notifier);
    shell.openProject('d1', root);
    shell.newChat();
    await tester.pumpAndSettle();
    expect(find.text('CLAUDE'), findsOneWidget);
    expect(find.text('ASK'), findsOneWidget);
    await tester.tap(find.text('CODEX'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('CLAUDE'));
    await tester.enterText(find.byKey(ChatKeys.composer), 'say hi');
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.new').single.args, {
      'project': root,
      'provider': 'claude',
      'approval_mode': 'ask',
    });
    expect(desk.link.sent('chat.send').single.args, {
      'chat_id': 'c9',
      'text': 'say hi',
    });
    final s = container(tester).read(shellProvider);
    expect(s.chatId, 'c9');
    expect(s.newChat, isFalse);
    // An open chat has no pickers.
    expect(find.text('CODEX'), findsNothing);
  });

  /// Flings the transcript towards its oldest items, [n] times.
  Future<void> toTop(WidgetTester tester, [int n = 3]) async {
    for (var i = 0; i < n; i++) {
      await tester.fling(
        find.byKey(ChatKeys.transcript),
        const Offset(0, 3000),
        5000,
      );
      await tester.pumpAndSettle();
    }
  }

  ChatState chatState(WidgetTester tester) =>
      container(tester).read(chatProvider(const ChatKey('d1', 'c1')));

  testWidgets('page_during_isolate_fold_is_kept', (tester) async {
    // A big batch's fold is held "on the isolate" until the test lets go;
    // like compute, it hands back a folded copy.
    final gate = Completer<void>();
    var folds = 0;
    Future<Transcript> held(Transcript t, List<Object?> events) async {
      folds++;
      final copy = t.copy();
      await gate.future;
      return copy..applyAll(events);
    }

    final desk = ChatDesk(
      snap(
        [for (var i = 100; i < 140; i++) item('notice', 'recent $i')],
        firstIndex: 100,
        working: true,
      ),
      setup: (link) => link.on('chat.page', (args) {
        final before = (args! as Map)['before'] as int;
        return {
          'items': [
            for (var i = before - 40; i < before; i++)
              item('notice', 'older $i'),
          ],
          'first_index': before - 40,
        };
      }),
    );
    await openChat(
      tester,
      desk,
      overrides: [batchFolderProvider.overrideWithValue(held)],
    );
    desk.topic.event(
      batch([
        for (var i = 0; i < Transcript.isolateBatch + 50; i++)
          {'kind': 'text_delta', 'text': 'x'},
      ]),
    );
    await tester.pump();
    expect(folds, 1);
    // A page lands while the fold is in flight.
    await toTop(tester, 1);
    expect(desk.link.sent('chat.page'), hasLength(1));
    gate.complete();
    await tester.pumpAndSettle();
    final s = chatState(tester);
    expect(s.firstIndex, 60);
    expect(s.items, hasLength(40 + 40 + 1));
    expect((s.items.first as NoticeItem).text, 'older 60');
    expect((s.items[40] as NoticeItem).text, 'recent 100');
    expect(
      (s.items.last as AssistantItem).text,
      'x' * (Transcript.isolateBatch + 50),
    );
  });

  testWidgets('a_failing_step_does_not_stall_later_ones', (tester) async {
    // The isolate fold of a big batch throws; the events after it still
    // land.
    Future<Transcript> broken(Transcript t, List<Object?> events) async =>
        throw StateError('isolate died');
    final desk = ChatDesk(snap([item('user', 'go')], working: true));
    await openChat(
      tester,
      desk,
      overrides: [batchFolderProvider.overrideWithValue(broken)],
    );
    desk.topic.event(
      batch([
        for (var i = 0; i < Transcript.isolateBatch + 1; i++)
          {'kind': 'text_delta', 'text': 'x'},
      ]),
    );
    await tester.pump();
    desk.topic.event(
      batch(
        [
          {'kind': 'text_delta', 'text': 'still here'},
        ],
        queued: ['next'],
      ),
    );
    await tester.pumpAndSettle();
    final s = chatState(tester);
    expect((s.items.last as AssistantItem).text, 'still here');
    expect(s.queued, ['next']);
  });

  testWidgets('paging_stops_after_empty_page_or_failure', (tester) async {
    var fail = true;
    final desk = ChatDesk(
      snap([
        for (var i = 100; i < 140; i++) item('notice', 'recent $i'),
      ], firstIndex: 100),
      setup: (link) => link.on('chat.page', (args) {
        if (fail) throw const LinkError(LinkErrorKind.failed, 'busy');
        return {'items': <Object?>[], 'first_index': 100};
      }),
    );
    await openChat(tester, desk);
    await toTop(tester, 4);
    // A failure stops it: no loop of requests.
    expect(desk.link.sent('chat.page'), hasLength(1));
    expect(find.byKey(ChatKeys.pageRetry), findsOneWidget);
    // A retry waits out the backoff.
    fail = false;
    await tester.tap(find.byKey(ChatKeys.pageRetry));
    await tester.pump(const Duration(milliseconds: 500));
    expect(desk.link.sent('chat.page'), hasLength(1));
    await tester.pump(ChatController.pageRetryFirst);
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.page'), hasLength(2));
    // An empty page stops it too.
    await toTop(tester, 4);
    expect(desk.link.sent('chat.page'), hasLength(2));
    // A fresh snapshot starts over.
    desk.topic.snapshot(
      snap([
        for (var i = 100; i < 140; i++) item('notice', 'recent $i'),
      ], firstIndex: 100),
    );
    await tester.pumpAndSettle();
    await toTop(tester, 2);
    expect(desk.link.sent('chat.page'), hasLength(3));
  });

  testWidgets('question_reply_survives_rebuild', (tester) async {
    final desk = ChatDesk(
      snap([
        item('question', {
          'id': 'q1',
          'questions': [
            {
              'question': 'Why?',
              'header': '',
              'options': [],
              'multiSelect': false,
            },
          ],
          'answers': null,
          'reply': null,
        }),
      ], working: true),
    );
    await openChat(tester, desk);
    await tester.tap(find.text('TYPE A REPLY'));
    await tester.pumpAndSettle();
    await tester.enterText(
      find.byKey(ChatKeys.questionReply('q1')),
      'half typed',
    );
    // Another view and back: the chat screen is built again.
    final shell = container(tester).read(shellProvider.notifier);
    shell.setView(SaiView.files);
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.questionReply('q1')), findsNothing);
    shell.setView(SaiView.chat);
    await tester.pumpAndSettle();
    if (find.byKey(ChatKeys.questionReply('q1')).evaluate().isEmpty) {
      await tester.tap(find.text('TYPE A REPLY'));
      await tester.pumpAndSettle();
    }
    expect(find.text('half typed'), findsOneWidget);
  });

  testWidgets('new_chat_retry_sends_to_the_same_chat', (tester) async {
    var sends = 0;
    final desk = ChatDesk(
      snap([]),
      setup: (link) {
        var made = 0;
        link.on('chat.new', (_) => {'chat_id': 'c${9 + made++}'});
        link.on('chat.send', (_) {
          if (sends++ == 0) {
            throw const LinkError(LinkErrorKind.failed, 'agent busy');
          }
          return {'queued': false};
        });
        link.topic('chat/c9').snapshotOnSubscribe(snap([], id: 'c9'));
      },
    );
    usePhone(tester);
    await tester.pumpWidget(shellApp(desk.api));
    await tester.pumpAndSettle();
    final shell = container(tester).read(shellProvider.notifier);
    shell.openProject('d1', root);
    shell.newChat();
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(ChatKeys.composer), 'hello');
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    expect(find.textContaining('agent busy'), findsOneWidget);
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.new'), hasLength(1));
    expect(
      [for (final r in desk.link.sent('chat.send')) r.args],
      [
        {'chat_id': 'c9', 'text': 'hello'},
        {'chat_id': 'c9', 'text': 'hello'},
      ],
    );
    expect(container(tester).read(shellProvider).chatId, 'c9');
  });

  testWidgets('reused_tool_ids_open_separately', (tester) async {
    Map<String, Object?> tool(String cmd) => item('tool', {
      'id': 't1',
      'name': 'Bash',
      'input': {'command': cmd},
      'output': 'out of $cmd\nsecond line',
      'status': 'done',
    });
    final desk = ChatDesk(snap([tool('first'), tool('second')]));
    await openChat(tester, desk);
    // Newest first in the tree: .last is the older card.
    await tester.tap(find.byKey(ChatKeys.tool('t1')).last);
    await tester.pumpAndSettle();
    expect(find.textContaining('out of first'), findsOneWidget);
    expect(find.textContaining('out of second'), findsNothing);
  });
}
