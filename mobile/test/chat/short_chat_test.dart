import 'dart:async';

import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/chat/chat_data.dart' show isEchoOf;
import 'package:sai_rs/chat/chat_screen.dart';
import 'package:sai_rs/chat/working.dart';
import 'package:sai_rs/kit/kit.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/layout/views.dart';
import 'package:sai_rs/link/link_api.dart';
import 'package:sai_rs/theme/tokens.g.dart';

import '../support/link_harness.dart';
import '../support/shell_harness.dart';
import 'chat_test.dart' show ChatDesk, batch, container, item, root, snap;
import 'working_test.dart' show busySnap, tool;

/// The iPhone Duo's cover screen (portrait), in points.
const duo = Size(466, 678);

/// Its status bar and camera, and the home indicator, in points.
const duoTop = 59.0;
const duoBottom = 21.0;

/// The app on [size] with the given safe-area insets (points), chat c1
/// open.
Future<void> openChatOn(
  WidgetTester tester,
  ChatDesk desk,
  Size size, {
  EdgeInsets insets = EdgeInsets.zero,
  List<Override> overrides = const [],
}) async {
  useScreen(tester, size);
  const r = 3.0;
  final pad = FakeViewPadding(
    left: insets.left * r,
    top: insets.top * r,
    right: insets.right * r,
    bottom: insets.bottom * r,
  );
  tester.view.padding = pad;
  tester.view.viewPadding = pad;
  addTearDown(tester.view.resetPadding);
  addTearDown(tester.view.resetViewPadding);
  await tester.pumpWidget(shellApp(desk.api, overrides: overrides));
  await tester.pumpAndSettle();
  container(tester).read(shellProvider.notifier).openChat('d1', root, 'c1');
  await tester.pumpAndSettle();
}

Future<void> openShort(WidgetTester tester, ChatDesk desk) => openChatOn(
  tester,
  desk,
  duo,
  insets: const EdgeInsets.only(top: duoTop, bottom: duoBottom),
);

/// A chat with one of most things the short layout changes: a running
/// tool, a pending approval, a queued message.
ChatDesk busyDesk() => ChatDesk(
  busySnap(
    [
      item('user', 'fix the build'),
      item('assistant', 'Looking at it now.'),
      tool('t1', 'Bash', {'command': 'cargo build'}, status: 'failed'),
      tool('t2', 'Read', {'file_path': 'src/main.rs'}, status: 'done'),
      item('approval', {
        'id': 'a1',
        'title': 'Edit main.rs',
        'detail': 'src/main.rs: add use crate::cfg;\nand re-export it',
        'state': 'pending',
      }),
    ],
    elapsedMs: 34000,
    queued: ['then run clippy'],
  ),
);

/// Where [r] is visible: clipped by every scroll view above it.
Rect visibleRect(RenderBox r) {
  var rect = MatrixUtils.transformRect(
    r.getTransformTo(null),
    Offset.zero & r.size,
  );
  RenderObject? p = r.parent;
  while (p != null) {
    if (p is RenderViewportBase) {
      final clip = MatrixUtils.transformRect(
        p.getTransformTo(null),
        Offset.zero & p.size,
      );
      rect = rect.intersect(clip);
      if (rect.isEmpty || rect.width <= 0 || rect.height <= 0) {
        return Rect.zero;
      }
    }
    p = p.parent;
  }
  return rect;
}

/// Every text and control on screen that overlaps [region].
List<String> overlapping(WidgetTester tester, Rect region) {
  final hits = <String>[];
  void check(Finder f, String what) {
    for (final e in f.evaluate()) {
      final r = e.renderObject;
      if (r is! RenderBox || !r.hasSize || !r.attached) continue;
      final v = visibleRect(r);
      if (v == Rect.zero || v.isEmpty) continue;
      final o = v.intersect(region);
      if (o.width > 0.5 && o.height > 0.5) {
        hits.add('$what ${e.widget.toStringShort()} at $v');
      }
    }
  }

  check(find.byType(RichText), 'text');
  check(find.byType(EditableText), 'field');
  check(find.byType(SaiPressable), 'control');
  check(find.byType(SpinnerGlyph), 'spinner');
  return hits;
}

void main() {
  testWidgets('short_layout_has_no_bottom_strip_or_status_row', (tester) async {
    await openShort(tester, busyDesk());
    expect(find.byKey(ShellKeys.bottomStrip), findsNothing);
    expect(find.byKey(ChatKeys.statusRow), findsNothing);
    // The views are in the header, with the live elapsed time.
    final header = find.byKey(ShellKeys.topBar);
    expect(
      find.descendant(of: header, matching: find.byKey(ShellKeys.headerViews)),
      findsOneWidget,
    );
    for (final v in ['CHAT', 'FILES', 'CANVAS']) {
      expect(
        find.descendant(of: header, matching: find.text(v)),
        findsOneWidget,
      );
    }
    for (final v in ['TERMINAL', 'GIT', 'SEARCH']) {
      expect(find.text(v), findsNothing);
    }
    expect(
      find.descendant(of: header, matching: find.text('34s')),
      findsOneWidget,
    );
    expect(
      find.descendant(of: header, matching: find.byType(SpinnerGlyph)),
      findsOneWidget,
    );
    // One-row composer: square Stop and Send beside the field.
    final field = tester.getRect(find.byKey(ChatKeys.composer));
    final send = tester.getRect(find.byKey(ChatKeys.send));
    final stop = tester.getRect(find.byKey(ChatKeys.stop));
    expect(send.center.dy, moreOrLessEquals(field.center.dy, epsilon: 2));
    expect(stop.center.dy, moreOrLessEquals(field.center.dy, epsilon: 2));
    expect(find.text('QUEUE'), findsNothing);
    expect(find.text('STOP'), findsNothing);
    // The paperclip before the field, its icon on the transcript's
    // margin.
    final attach = tester.getRect(find.byKey(ChatKeys.attach));
    expect(attach.right, lessThanOrEqualTo(field.left));
    expect(attach.center.dy, moreOrLessEquals(field.center.dy, epsilon: 2));
    expect(attach.left, SaiSpace.m);
    // Its icon on the transcript's text margin.
    final icon = tester.getRect(
      find.descendant(
        of: find.byKey(ChatKeys.attach),
        matching: find.byType(Icon),
      ),
    );
    expect(icon.left, SaiSpace.m);
  });

  testWidgets('tall_compact_keeps_strip', (tester) async {
    await openChatOn(
      tester,
      busyDesk(),
      const Size(440, 956),
      insets: const EdgeInsets.only(top: 62, bottom: 34),
    );
    expect(find.byKey(ShellKeys.bottomStrip), findsOneWidget);
    expect(find.byKey(ChatKeys.statusRow), findsOneWidget);
    expect(find.byKey(ShellKeys.headerViews), findsNothing);
    // The working line shows in every layout.
    expect(find.byKey(ChatKeys.working), findsOneWidget);
    expect(find.text('(34s · 2 tools)'), findsOneWidget);
    // Queued stays in its bar over the composer.
    expect(
      find.descendant(
        of: find.byKey(ChatKeys.transcript),
        matching: find.text('then run clippy'),
      ),
      findsNothing,
    );
    expect(find.text('then run clippy'), findsOneWidget);
  });

  testWidgets('header_switches_views_in_short_layout', (tester) async {
    await openShort(tester, busyDesk());
    final header = find.byKey(ShellKeys.topBar);
    await tester.tap(find.descendant(of: header, matching: find.text('FILES')));
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).view, SaiView.files);
    await tester.tap(
      find.descendant(of: header, matching: find.text('CANVAS')),
    );
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).view, SaiView.canvas);
    await tester.tap(find.descendant(of: header, matching: find.text('CHAT')));
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).view, SaiView.chat);
    expect(find.byKey(ChatKeys.transcript), findsOneWidget);
    // Terminal, git and search are in the drawer, saying where they are
    // (terminal: a computer without it says to update).
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    final drawer = find.byKey(ShellKeys.drawer);
    expect(
      find.descendant(of: drawer, matching: find.text('TERMINAL')),
      findsOneWidget,
    );
    await tester.tap(find.descendant(of: drawer, matching: find.text('GIT')));
    await tester.pump();
    expect(find.text('Git is on the computer for now.'), findsOneWidget);
    expect(container(tester).read(shellProvider).view, SaiView.chat);
    await tester.pump(const Duration(seconds: 4));
  });

  testWidgets('long_project_name_truncates_before_the_views', (tester) async {
    final desk = busyDesk();
    desk.desks.workspaces['d1'] = [
      wsJson(root, [
        chatJson('c1', 'fix the build', status: 'working'),
      ], name: 'a-really-long-project-name-that-does-not-fit-anywhere'),
    ];
    await openShort(tester, desk);
    expect(tester.takeException(), isNull);
    final header = find.byKey(ShellKeys.topBar);
    for (final v in ['CHAT', 'FILES', 'CANVAS']) {
      final r = tester.getRect(
        find.descendant(of: header, matching: find.text(v)),
      );
      expect(r.right, lessThanOrEqualTo(duo.width));
    }
  });

  testWidgets('nothing_under_the_cutout', (tester) async {
    // Portrait: the status bar and camera on top, the home indicator
    // below.
    await openShort(tester, busyDesk());
    expect(
      overlapping(tester, const Rect.fromLTWH(0, 0, 466, duoTop)),
      isEmpty,
    );
    expect(
      overlapping(
        tester,
        const Rect.fromLTWH(0, 678 - duoBottom, 466, duoBottom),
      ),
      isEmpty,
    );
    // The drawer too.
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    expect(
      overlapping(tester, const Rect.fromLTWH(0, 0, 466, duoTop)),
      isEmpty,
    );
    expect(
      overlapping(
        tester,
        const Rect.fromLTWH(0, 678 - duoBottom, 466, duoBottom),
      ),
      isEmpty,
    );
  });

  testWidgets('nothing_under_the_cutout_landscape', (tester) async {
    // A phone turned: the camera's side and the other alike (no rail).
    await openChatOn(
      tester,
      busyDesk(),
      const Size(678, 466),
      insets: const EdgeInsets.only(
        left: duoTop,
        right: duoTop,
        bottom: duoBottom,
      ),
    );
    expect(find.byKey(ShellKeys.rail), findsNothing);
    for (final band in [
      const Rect.fromLTWH(0, 0, duoTop, 466),
      const Rect.fromLTWH(678 - duoTop, 0, duoTop, 466),
      const Rect.fromLTWH(0, 466 - duoBottom, 678, duoBottom),
    ]) {
      expect(overlapping(tester, band), isEmpty, reason: '$band');
    }
  });

  testWidgets('queued_messages_render_in_transcript_short', (tester) async {
    final desk = busyDesk();
    await openShort(tester, desk);
    final transcript = find.byKey(ChatKeys.transcript);
    expect(
      find.descendant(of: transcript, matching: find.text('YOU · QUEUED')),
      findsOneWidget,
    );
    expect(
      find.descendant(of: transcript, matching: find.text('then run clippy')),
      findsOneWidget,
    );
    // After the last item, before the working line.
    final queued = tester.getRect(find.text('then run clippy'));
    expect(
      queued.top,
      greaterThan(tester.getRect(find.text('EDIT MAIN.RS')).bottom),
    );
    expect(
      queued.bottom,
      lessThanOrEqualTo(tester.getRect(find.byKey(ChatKeys.working)).top),
    );
    await tester.tap(find.byKey(ChatKeys.unqueue(0)));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.unqueue').single.args, {
      'chat_id': 'c1',
      'index': 0,
      'text': 'then run clippy',
    });
    desk.topic.event(batch([]));
    await tester.pumpAndSettle();
    expect(find.text('then run clippy'), findsNothing);
  });

  testWidgets('approval_collapses_to_one_row_short', (tester) async {
    final desk = busyDesk();
    await openShort(tester, desk);
    final title = tester.getRect(find.text('EDIT MAIN.RS'));
    final allow = tester.getRect(find.text('ALLOW'));
    final deny = tester.getRect(find.text('DENY'));
    // One row: the buttons beside the title, on the right.
    expect(allow.left, greaterThan(title.right));
    expect(deny.left, greaterThan(allow.right));
    final card = tester.getRect(find.byKey(ChatKeys.approval('a1')));
    expect(card.height, lessThan(56));
    expect(allow.center.dy, moreOrLessEquals(card.center.dy, epsilon: 4));
    // The summary is the detail's first line; the rest opens on a tap.
    expect(find.text('src/main.rs: add use crate::cfg;'), findsOneWidget);
    expect(find.textContaining('re-export'), findsNothing);
    await tester.tap(find.text('EDIT MAIN.RS'));
    await tester.pumpAndSettle();
    expect(find.textContaining('re-export'), findsOneWidget);
    await tester.tap(find.text('ALLOW'));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.respond').single.args, {
      'chat_id': 'c1',
      'approval_id': 'a1',
      'allow': true,
    });
  });

  testWidgets('instant_send_shows_sending_then_confirms', (tester) async {
    final replies = <Completer<Object?>>[];
    final desk = ChatDesk(
      snap([item('user', 'go'), item('assistant', 'done')]),
      setup: (link) => link.on('chat.send', (_) {
        final c = Completer<Object?>();
        replies.add(c);
        return c.future;
      }),
    );
    await openShort(tester, desk);
    await tester.enterText(find.byKey(ChatKeys.composer), 'hello');
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pump();
    // At once: the box is cleared and the message is in the transcript.
    final transcript = find.byKey(ChatKeys.transcript);
    expect(
      tester.widget<EditableText>(find.byType(EditableText)).controller.text,
      '',
    );
    expect(find.text('sending…'), findsOneWidget);
    expect(
      find.descendant(
        of: transcript,
        matching: find.textContaining('hello', findRichText: true),
      ),
      findsOneWidget,
    );
    // The desktop's `user` event confirms it.
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': 'hello'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.text('sending…'), findsNothing);
    expect(
      find.descendant(
        of: transcript,
        matching: find.textContaining('hello', findRichText: true),
      ),
      findsOneWidget,
    );
    replies.single.complete({'queued': false});
    await tester.pumpAndSettle();
    expect(
      find.descendant(
        of: transcript,
        matching: find.textContaining('hello', findRichText: true),
      ),
      findsOneWidget,
    );
    // The reply first, then the event: no gap and no double.
    desk.topic.event(
      batch([
        {'kind': 'turn_done'},
      ]),
    );
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(ChatKeys.composer), 'again');
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pump();
    replies.last.complete({'queued': false});
    await tester.pumpAndSettle();
    expect(find.text('sending…'), findsNothing);
    expect(find.textContaining('again', findRichText: true), findsOneWidget);
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': 'again'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('again', findRichText: true), findsOneWidget);
    await tester.pumpAndSettle();
  });

  testWidgets('send_failure_shows_retry_and_resends', (tester) async {
    var fail = true;
    final desk = ChatDesk(
      snap([item('user', 'go'), item('assistant', 'done')]),
      setup: (link) => link.on('chat.send', (_) {
        if (fail) {
          throw const LinkError(LinkErrorKind.failed, 'agent missing');
        }
        return {'queued': false};
      }),
    );
    await openShort(tester, desk);
    await tester.enterText(find.byKey(ChatKeys.composer), 'hello');
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    expect(find.text('sending…'), findsNothing);
    expect(find.text('not sent · retry'), findsOneWidget);
    expect(find.textContaining('agent missing'), findsOneWidget);
    fail = false;
    await tester.tap(find.text('not sent · retry'));
    await tester.pumpAndSettle();
    expect(
      [for (final r in desk.link.sent('chat.send')) r.args],
      [
        {'chat_id': 'c1', 'text': 'hello'},
        {'chat_id': 'c1', 'text': 'hello'},
      ],
    );
    expect(find.text('not sent · retry'), findsNothing);
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': 'hello'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('hello', findRichText: true), findsOneWidget);
  });

  testWidgets('short_medium_pane_uses_short_chat', (tester) async {
    // The Duo's cover screen turned: 678 wide is the medium layout, but
    // short, so the chat pane gets the short chat chrome.
    final desk = busyDesk();
    await openChatOn(
      tester,
      desk,
      const Size(678, 466),
      insets: const EdgeInsets.only(left: duoTop, bottom: duoBottom),
    );
    expect(find.byKey(ShellKeys.contentPane), findsOneWidget);
    expect(find.byKey(ChatKeys.statusRow), findsNothing);
    // The agent and the turn's clock are in the pane header.
    final pane = find.byKey(ShellKeys.contentPane);
    final header = find.byKey(ShellKeys.chatStatus);
    expect(find.descendant(of: pane, matching: header), findsOneWidget);
    expect(
      find.descendant(of: header, matching: find.text('CLAUDE')),
      findsOneWidget,
    );
    expect(
      find.descendant(of: header, matching: find.text('34s')),
      findsOneWidget,
    );
    // Queued inline, approvals on one row, icon buttons, tight tools.
    expect(
      find.descendant(
        of: find.byKey(ChatKeys.transcript),
        matching: find.text('YOU · QUEUED'),
      ),
      findsOneWidget,
    );
    expect(
      tester.getRect(find.text('ALLOW')).left,
      greaterThan(tester.getRect(find.text('EDIT MAIN.RS')).right),
    );
    expect(find.text('STOP'), findsNothing);
    expect(find.text('QUEUE'), findsNothing);
    expect(
      tester.getSize(find.byKey(ChatKeys.tool('t2'))).height,
      lessThan(40),
    );
    // Still the medium layout: no compact header switch.
    expect(find.byKey(ShellKeys.headerViews), findsNothing);
  });

  testWidgets('composer_has_equal_side_margins', (tester) async {
    for (final (size, insets, short) in [
      (const Size(390, 844), const EdgeInsets.only(top: 47, bottom: 34), false),
      (duo, const EdgeInsets.only(top: duoTop, bottom: duoBottom), true),
      (const Size(626, 890), const EdgeInsets.only(top: 24, bottom: 20), false),
      (
        const Size(678, 466),
        const EdgeInsets.only(left: duoTop, bottom: duoBottom),
        true,
      ),
      (const Size(1366, 1024), const EdgeInsets.only(top: 24), false),
    ]) {
      await tester.pumpWidget(const SizedBox());
      await openChatOn(tester, busyDesk(), size, insets: insets);
      final pane = tester.getRect(find.byKey(ChatKeys.transcript));
      // The composer's first control is the paperclip.
      final first = tester.getRect(find.byKey(ChatKeys.attach));
      final send = tester.getRect(find.byKey(ChatKeys.send));
      final why = '$size';
      expect(first.left - pane.left, SaiSpace.m, reason: why);
      expect(pane.right - send.right, SaiSpace.m, reason: why);
      // The tall windows keep the normal chrome (the inner screen too).
      expect(
        find.byKey(ChatKeys.statusRow),
        short ? findsNothing : findsOneWidget,
        reason: why,
      );
    }
  });

  Future<void> sendText(WidgetTester tester, String text) async {
    await tester.enterText(find.byKey(ChatKeys.composer), text);
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pump();
  }

  Finder inTranscript(String text) => find.descendant(
    of: find.byKey(ChatKeys.transcript),
    matching: find.textContaining(text, findRichText: true),
  );

  const tick = '\n\n[Canvas update] plan: checked "add the use"';

  testWidgets('outbox_clears_on_a_ticked_echo', (tester) async {
    // The computer appends canvas updates to what it sends on.
    final desk = ChatDesk(snap([item('user', 'go'), item('assistant', 'ok')]));
    await openShort(tester, desk);
    await sendText(tester, 'hello');
    await tester.pumpAndSettle();
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': 'hello$tick'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.text('sending…'), findsNothing);
    expect(inTranscript('hello'), findsOneWidget);
    // And in the queue, while working.
    desk.topic.event(batch([], queued: []));
    await sendText(tester, 'then fmt');
    await tester.pumpAndSettle();
    desk.topic.event(batch([], queued: ['then fmt$tick']));
    await tester.pumpAndSettle();
    expect(find.text('YOU · QUEUED'), findsOneWidget);
    expect(inTranscript('then fmt'), findsOneWidget);
  });

  testWidgets('outbox_reconciles_with_a_snapshot_mid_send', (tester) async {
    final hold = Completer<Object?>();
    final desk = ChatDesk(
      snap([item('user', 'go'), item('assistant', 'ok')]),
      setup: (link) => link.on('chat.send', (_) => hold.future),
    );
    await openShort(tester, desk);
    await sendText(tester, 'hello');
    expect(find.text('sending…'), findsOneWidget);
    // The link drops; the next snapshot already has the message.
    desk.topic.snapshotOnSubscribe(
      snap([
        item('user', 'go'),
        item('assistant', 'ok'),
        item('user', 'hello$tick'),
      ]),
    );
    desk.topic.lose();
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpAndSettle();
    expect(find.text('sending…'), findsNothing);
    expect(inTranscript('hello'), findsOneWidget);
    hold.complete({'queued': false});
    await tester.pumpAndSettle();
    expect(inTranscript('hello'), findsOneWidget);
  });

  testWidgets('failed_then_echoed_is_not_sent_twice', (tester) async {
    final desk = ChatDesk(
      snap([item('user', 'go'), item('assistant', 'ok')]),
      setup: (link) => link.on(
        'chat.send',
        (_) => throw const LinkError(LinkErrorKind.offline, 'timed out'),
      ),
    );
    await openShort(tester, desk);
    await sendText(tester, 'hello');
    await tester.pumpAndSettle();
    expect(find.text('not sent · retry'), findsOneWidget);
    // An unrelated event leaves it failed.
    desk.topic.event(
      batch([
        {'kind': 'notice', 'text': 'rate limited'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.text('not sent · retry'), findsOneWidget);
    // It got there after all: no retry left to tap.
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': 'hello'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.text('not sent · retry'), findsNothing);
    expect(inTranscript('hello'), findsOneWidget);
    expect(desk.link.sent('chat.send').length, 1);
  });

  testWidgets('failed_band_is_one_retry_target', (tester) async {
    var fail = true;
    final desk = ChatDesk(
      snap([item('user', 'go'), item('assistant', 'ok')]),
      setup: (link) => link.on('chat.send', (_) {
        if (fail) throw const LinkError(LinkErrorKind.failed, 'nope');
        return {'queued': false};
      }),
    );
    await openShort(tester, desk);
    await sendText(tester, 'hello');
    await tester.pumpAndSettle();
    final target = find.byKey(ChatKeys.retry(0));
    expect(tester.getSize(target).height, greaterThanOrEqualTo(44));
    // × is its own target: it discards.
    fail = false;
    await tester.tapAt(tester.getRect(target).center);
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.send').length, 2);
  });

  testWidgets('queued_message_starting_next_turn_restarts_clock', (
    tester,
  ) async {
    final desk = ChatDesk(
      busySnap([
        item('user', 'fix the build'),
        item('assistant', 'Fixed.'),
      ], elapsedMs: 60000),
    );
    await openShort(tester, desk);
    expect(find.textContaining('(1m 0s'), findsOneWidget);
    // The desktop ends the turn and sends the queue's next in one batch.
    desk.topic.event(
      batch([
        {'kind': 'turn_done'},
        {'kind': 'user', 'text': 'then run clippy'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.working), findsOneWidget);
    expect(find.byKey(ChatKeys.worked), findsNothing);
    expect(find.textContaining('(0s'), findsOneWidget);
    // A bare turn_done still ends it.
    desk.topic.event(
      batch([
        {'kind': 'turn_done'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.worked), findsOneWidget);
  });

  testWidgets('identical_queued_texts_clear_one_row_each', (tester) async {
    var calls = 0;
    final desk = ChatDesk(
      busySnap([item('user', 'go')], elapsedMs: 1000),
      setup: (link) => link.on('chat.queue', (_) {
        // The third send fails.
        if (++calls == 3) {
          throw const LinkError(LinkErrorKind.failed, 'nope');
        }
        return <String, Object?>{};
      }),
    );
    await openShort(tester, desk);
    for (var i = 0; i < 3; i++) {
      await sendText(tester, 'again');
      await tester.pumpAndSettle();
    }
    expect(find.text('not sent · retry'), findsOneWidget);
    // One queued so far: one row cleared.
    desk.topic.event(batch([], queued: ['again']));
    await tester.pumpAndSettle();
    expect(find.text('YOU · QUEUED'), findsOneWidget);
    // 'go' and the two rows still out.
    expect(find.text('YOU'), findsNWidgets(3));
    // Both that got there: two cleared; the failure stays.
    desk.topic.event(batch([], queued: ['again', 'again']));
    await tester.pumpAndSettle();
    expect(find.text('YOU · QUEUED'), findsNWidgets(2));
    expect(find.text('not sent · retry'), findsOneWidget);
  });

  testWidgets('keyboard_up_composer_sits_on_the_keyboard', (tester) async {
    useScreen(tester, duo);
    tester.view.padding = const FakeViewPadding(top: duoTop * 3);
    tester.view.viewPadding = const FakeViewPadding(
      top: duoTop * 3,
      bottom: duoBottom * 3,
    );
    tester.view.viewInsets = const FakeViewPadding(bottom: 300 * 3);
    addTearDown(tester.view.resetPadding);
    addTearDown(tester.view.resetViewPadding);
    addTearDown(tester.view.resetViewInsets);
    final desk = busyDesk();
    await tester.pumpWidget(shellApp(desk.api));
    await tester.pumpAndSettle();
    container(tester).read(shellProvider.notifier).openChat('d1', root, 'c1');
    await tester.pumpAndSettle();
    const kbTop = 678.0 - 300;
    final field = tester.getRect(find.byKey(ChatKeys.composer));
    final send = tester.getRect(find.byKey(ChatKeys.send));
    expect(field.bottom, lessThanOrEqualTo(kbTop));
    expect(field.bottom, greaterThan(kbTop - 16));
    expect(send.bottom, lessThanOrEqualTo(kbTop));
    expect(
      overlapping(tester, const Rect.fromLTWH(0, kbTop, 466, 300)),
      isEmpty,
    );
    expect(
      overlapping(tester, const Rect.fromLTWH(0, 0, 466, duoTop)),
      isEmpty,
    );
  });

  testWidgets('outbox_needs_the_exact_text_or_canvas_ticks', (tester) async {
    final desk = ChatDesk(snap([item('user', 'go'), item('assistant', 'ok')]));
    await openShort(tester, desk);
    await sendText(tester, 'fix');
    await tester.pumpAndSettle();
    // A longer message that only starts with it isn't it.
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': 'fix the build please'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(
      find.descendant(
        of: find.byKey(ChatKeys.transcript),
        matching: find.text('YOU'),
      ),
      findsNWidgets(3),
    );
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': 'fix'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.text('YOU'), findsNWidgets(3));
    expect(isEchoOf('fix$tick', 'fix'), isTrue);
    expect(isEchoOf('fix the build', 'fix'), isFalse);
    expect(isEchoOf('fix\n\nmore', 'fix'), isFalse);
  });

  testWidgets('retyped_identical_text_keeps_the_failed_row', (tester) async {
    var calls = 0;
    final desk = ChatDesk(
      snap([item('user', 'go'), item('assistant', 'ok')]),
      setup: (link) => link.on('chat.send', (_) {
        if (++calls == 1) {
          throw const LinkError(LinkErrorKind.failed, 'nope');
        }
        return {'queued': false};
      }),
    );
    await openShort(tester, desk);
    await sendText(tester, 'hello');
    await tester.pumpAndSettle();
    expect(find.text('not sent · retry'), findsOneWidget);
    // Typed again; that one gets there.
    await sendText(tester, 'hello');
    await tester.pumpAndSettle();
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': 'hello'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.text('not sent · retry'), findsOneWidget);
    expect(find.text('sending…'), findsNothing);
  });
}
