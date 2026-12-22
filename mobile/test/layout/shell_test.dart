import 'dart:ui';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/layout/breakpoints.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/layout/views.dart';

import '../support/fake_link_api.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

const phone = Size(390, 844);
const foldable = Size(884, 1104);
const ipad = Size(1366, 1024);

/// One desktop with one project and two chats.
FakeLinkApi oneDesk() {
  final api = FakeLinkApi();
  FakeDesktops(api).add('d1', 'studio', [
    wsJson('/home/u/code/app', [
      chatJson('c1', 'fix the build', status: 'working'),
      chatJson('c2', 'old chat', modified: 1766300000),
    ]),
  ]);
  return api;
}

Future<void> pumpShell(WidgetTester tester, FakeLinkApi api, Size size) async {
  useScreen(tester, size, ratio: 2);
  await tester.pumpWidget(shellApp(api));
  await tester.pumpAndSettle();
}

ProviderContainer container(WidgetTester tester) =>
    ProviderScope.containerOf(tester.element(find.byKey(ShellKeys.root)));

Rect rectOf(WidgetTester tester, Key key) => tester.getRect(find.byKey(key));

void main() {
  test('breakpoints_by_width', () {
    expect(layoutFor(390), SaiLayout.compact);
    expect(layoutFor(599.9), SaiLayout.compact);
    expect(layoutFor(600), SaiLayout.medium);
    expect(layoutFor(1023), SaiLayout.medium);
    expect(layoutFor(1024), SaiLayout.expanded);
    expect(layoutFor(1366), SaiLayout.expanded);
  });

  testWidgets('compact_shows_bottom_strip', (tester) async {
    await pumpShell(tester, oneDesk(), phone);
    expect(find.byKey(ShellKeys.bottomStrip), findsOneWidget);
    for (final v in ['CHAT', 'FILES', 'CANVAS', 'TERMINAL', 'GIT', 'SEARCH']) {
      expect(
        find.descendant(
          of: find.byKey(ShellKeys.bottomStrip),
          matching: find.text(v),
        ),
        findsOneWidget,
        reason: v,
      );
    }
    expect(find.byKey(ShellKeys.sidebar), findsNothing);
    expect(find.byKey(ShellKeys.listPane), findsNothing);
    // Home is the inbox; the strip sits at the bottom edge.
    expect(find.text('fix the build'), findsOneWidget);
    expect(rectOf(tester, ShellKeys.bottomStrip).bottom, phone.height);
  });

  testWidgets('compact_opens_a_chat_and_goes_back', (tester) async {
    await pumpShell(tester, oneDesk(), phone);
    await tester.tap(find.text('fix the build'));
    await tester.pumpAndSettle();
    final s = container(tester).read(shellProvider);
    expect(s.machineId, 'd1');
    expect(s.project, '/home/u/code/app');
    expect(s.chatId, 'c1');
    expect(s.view, SaiView.chat);
    // The top bar names the place and the view.
    expect(find.text('studio / app'), findsOneWidget);
    expect(
      find.descendant(
        of: find.byKey(ShellKeys.topBar),
        matching: find.text('CHAT'),
      ),
      findsOneWidget,
    );
    // The chat slot's placeholder, until Task 7.
    expect(find.byKey(const ValueKey('slot-chat')), findsOneWidget);

    await tester.tap(find.byKey(ShellKeys.back));
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).project, isNull);
    expect(find.text('old chat'), findsOneWidget);
  });

  testWidgets('disabled_views_say_on_the_computer', (tester) async {
    await pumpShell(tester, oneDesk(), phone);
    await tester.tap(find.text('fix the build'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('TERMINAL'));
    await tester.pump();
    expect(find.textContaining('on the computer for now'), findsOneWidget);
    expect(container(tester).read(shellProvider).view, SaiView.chat);
    await tester.pump(const Duration(seconds: 5));
    expect(find.textContaining('on the computer for now'), findsNothing);

    await tester.tap(find.text('FILES'));
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).view, SaiView.files);
    expect(find.byKey(const ValueKey('slot-files')), findsOneWidget);
  });

  testWidgets('left_edge_swipe_opens_drawer', (tester) async {
    await pumpShell(tester, oneDesk(), phone);
    await tester.tap(find.text('fix the build'));
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsNothing);

    await tester.dragFrom(const Offset(4, 400), const Offset(260, 0));
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsOneWidget);
    final drawer = find.byKey(ShellKeys.drawer);
    for (final s in ['PROJECTS', 'CHATS', 'FILES']) {
      expect(
        find.descendant(of: drawer, matching: find.text(s)),
        findsOneWidget,
        reason: s,
      );
    }
    // Picking a chat there opens it and closes the drawer.
    await tester.tap(
      find.descendant(of: drawer, matching: find.text('old chat')),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsNothing);
    expect(container(tester).read(shellProvider).chatId, 'c2');

    // A swipe that starts mid-screen doesn't open it.
    await tester.dragFrom(const Offset(200, 400), const Offset(150, 0));
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsNothing);
  });

  testWidgets('medium_shows_two_panes', (tester) async {
    await pumpShell(tester, oneDesk(), foldable);
    expect(find.byKey(ShellKeys.listPane), findsOneWidget);
    expect(find.byKey(ShellKeys.contentPane), findsOneWidget);
    expect(find.byKey(ShellKeys.bottomStrip), findsNothing);
    expect(find.byKey(ShellKeys.sidebar), findsNothing);
    final list = rectOf(tester, ShellKeys.listPane);
    final content = rectOf(tester, ShellKeys.contentPane);
    expect(list.left, 0);
    expect(content.left, greaterThan(list.right - 0.01));
    expect(content.right, foldable.width);

    // The list pane lists chats; picking one fills the content pane.
    await tester.tap(find.text('fix the build'));
    await tester.pumpAndSettle();
    expect(
      find.descendant(
        of: find.byKey(ShellKeys.contentPane),
        matching: find.byKey(const ValueKey('slot-chat')),
      ),
      findsOneWidget,
    );
    expect(find.text('fix the build'), findsWidgets);
  });

  testWidgets('expanded_shows_sidebar_and_chat_pane', (tester) async {
    await pumpShell(tester, oneDesk(), ipad);
    expect(find.byKey(ShellKeys.sidebar), findsOneWidget);
    expect(find.byKey(ShellKeys.centre), findsOneWidget);
    expect(find.byKey(ShellKeys.chatPane), findsOneWidget);
    expect(find.byKey(ShellKeys.bottomStrip), findsNothing);
    final side = rectOf(tester, ShellKeys.sidebar);
    final centre = rectOf(tester, ShellKeys.centre);
    final chat = rectOf(tester, ShellKeys.chatPane);
    expect(side.left, 0);
    expect(centre.left, greaterThanOrEqualTo(side.right));
    expect(chat.left, greaterThanOrEqualTo(centre.right));
    expect(chat.right, ipad.width);

    // The centre has tabs; the chat pane holds the chat.
    final tabs = find.byKey(ShellKeys.centreTabs);
    for (final v in ['FILES', 'CANVAS', 'TERMINAL', 'GIT', 'SEARCH']) {
      expect(
        find.descendant(of: tabs, matching: find.text(v)),
        findsOneWidget,
        reason: v,
      );
    }
    await tester.tap(find.text('fix the build'));
    await tester.pumpAndSettle();
    expect(
      find.descendant(
        of: find.byKey(ShellKeys.chatPane),
        matching: find.byKey(const ValueKey('slot-chat')),
      ),
      findsOneWidget,
    );
    expect(
      find.descendant(
        of: find.byKey(ShellKeys.centre),
        matching: find.byKey(const ValueKey('slot-files')),
      ),
      findsOneWidget,
    );
    await tester.tap(find.descendant(of: tabs, matching: find.text('CANVAS')));
    await tester.pumpAndSettle();
    expect(
      find.descendant(
        of: find.byKey(ShellKeys.centre),
        matching: find.byKey(const ValueKey('slot-canvas')),
      ),
      findsOneWidget,
    );
  });

  testWidgets('hinge_content_avoids_display_feature', (tester) async {
    // A 10 dp hinge down the middle of an unfolded foldable.
    const hinge = Rect.fromLTWH(437, 0, 10, 1104);
    tester.view.displayFeatures = [
      const DisplayFeature(
        bounds: hinge,
        type: DisplayFeatureType.hinge,
        state: DisplayFeatureState.postureFlat,
      ),
    ];
    addTearDown(tester.view.resetDisplayFeatures);
    await pumpShell(tester, oneDesk(), foldable);

    final list = rectOf(tester, ShellKeys.listPane);
    final content = rectOf(tester, ShellKeys.contentPane);
    expect(list.left, 0);
    expect(list.right, lessThanOrEqualTo(hinge.left));
    expect(content.left, greaterThanOrEqualTo(hinge.right));
    expect(content.right, foldable.width);
    // No text straddles the hinge.
    for (final e in find.byType(Text).evaluate()) {
      final r = tester.getRect(find.byWidget(e.widget));
      expect(
        r.overlaps(hinge),
        isFalse,
        reason: '${(e.widget as Text).data} at $r',
      );
    }
  });

  testWidgets('hinge_in_expanded_splits_off_the_chat_pane', (tester) async {
    const size = Size(1400, 1000);
    const hinge = Rect.fromLTWH(800, 0, 20, 1000);
    tester.view.displayFeatures = [
      const DisplayFeature(
        bounds: hinge,
        type: DisplayFeatureType.hinge,
        state: DisplayFeatureState.postureFlat,
      ),
    ];
    addTearDown(tester.view.resetDisplayFeatures);
    await pumpShell(tester, oneDesk(), size);
    expect(rectOf(tester, ShellKeys.centre).right, lessThanOrEqualTo(800));
    expect(rectOf(tester, ShellKeys.chatPane).left, greaterThanOrEqualTo(820));
  });

  testWidgets('cmd_shortcuts_switch_views_and_new_chat', (tester) async {
    final api = oneDesk();
    await pumpShell(tester, api, ipad);
    await tester.tap(find.text('fix the build'));
    await tester.pumpAndSettle();
    final c = container(tester);

    Future<void> cmd(LogicalKeyboardKey k) async {
      await tester.sendKeyDownEvent(LogicalKeyboardKey.metaLeft);
      await tester.sendKeyEvent(k);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.metaLeft);
      await tester.pumpAndSettle();
    }

    await cmd(LogicalKeyboardKey.digit3);
    expect(c.read(shellProvider).view, SaiView.canvas);
    await cmd(LogicalKeyboardKey.digit2);
    expect(c.read(shellProvider).view, SaiView.files);
    await cmd(LogicalKeyboardKey.digit1);
    expect(c.read(shellProvider).view, SaiView.chat);

    await cmd(LogicalKeyboardKey.keyN);
    expect(c.read(shellProvider).newChat, isTrue);
    expect(c.read(shellProvider).chatId, isNull);
    expect(c.read(shellProvider).project, '/home/u/code/app');

    await cmd(LogicalKeyboardKey.keyK);
    expect(find.byKey(ShellKeys.switcher), findsOneWidget);
    await tester.tap(
      find.descendant(
        of: find.byKey(ShellKeys.switcher),
        matching: find.text('app'),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.switcher), findsNothing);
  });

  testWidgets('cmd_hold_lists_shortcuts', (tester) async {
    await pumpShell(tester, oneDesk(), ipad);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.metaLeft);
    await tester.pump(const Duration(milliseconds: 100));
    expect(find.byKey(ShellKeys.shortcuts), findsNothing);
    await tester.pump(const Duration(milliseconds: 600));
    expect(find.byKey(ShellKeys.shortcuts), findsOneWidget);
    for (final k in ['⌘N', '⌘K', '⌘1', '⌘2', '⌘3']) {
      expect(find.text(k), findsOneWidget, reason: k);
    }
    expect(find.text('NEW CHAT'), findsOneWidget);
    expect(find.text('SWITCH PROJECT'), findsOneWidget);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.metaLeft);
    await tester.pump();
    expect(find.byKey(ShellKeys.shortcuts), findsNothing);
  });

  testWidgets('shortcuts_need_no_focus_and_skip_pushed_screens', (
    tester,
  ) async {
    await pumpShell(tester, oneDesk(), ipad);
    // Nothing focused (as after the first-run pairing screen goes away).
    FocusManager.instance.primaryFocus?.unfocus();
    await tester.pump();
    final c = container(tester);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.metaLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.digit3);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.metaLeft);
    await tester.pumpAndSettle();
    expect(c.read(shellProvider).view, SaiView.canvas);

    await tester.tap(find.text('MACHINES'));
    await tester.pumpAndSettle();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.metaLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.digit2);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.metaLeft);
    await tester.pumpAndSettle();
    expect(c.read(shellProvider).view, SaiView.canvas);
  });

  testWidgets('super_key_counts_as_cmd_on_linux', (tester) async {
    await pumpShell(tester, oneDesk(), ipad);
    final c = container(tester);
    // GTK reports the ⌘/Windows key as Super (logical) on Meta Left
    // (physical); flutter_test can't simulate that, so feed the keyboard
    // directly.
    void send(KeyEvent e) => HardwareKeyboard.instance.handleKeyEvent(e);
    const superDown = KeyDownEvent(
      physicalKey: PhysicalKeyboardKey.metaLeft,
      logicalKey: LogicalKeyboardKey.superKey,
      timeStamp: Duration.zero,
    );
    send(superDown);
    send(
      const KeyDownEvent(
        physicalKey: PhysicalKeyboardKey.digit2,
        logicalKey: LogicalKeyboardKey.digit2,
        character: '2',
        timeStamp: Duration.zero,
      ),
    );
    send(
      const KeyUpEvent(
        physicalKey: PhysicalKeyboardKey.digit2,
        logicalKey: LogicalKeyboardKey.digit2,
        timeStamp: Duration.zero,
      ),
    );
    send(
      const KeyUpEvent(
        physicalKey: PhysicalKeyboardKey.metaLeft,
        logicalKey: LogicalKeyboardKey.superKey,
        timeStamp: Duration.zero,
      ),
    );
    await tester.pumpAndSettle();
    expect(c.read(shellProvider).view, SaiView.files);
  });
}
