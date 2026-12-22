import 'dart:ui';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/layout/breakpoints.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/kit/kit.dart';
import 'package:sai_rs/layout/views.dart';
import 'package:sai_rs/link/connections.dart';
import 'package:sai_rs/pairing/pair_screen.dart';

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
    debugDefaultTargetPlatformOverride = TargetPlatform.linux;
    addTearDown(() => debugDefaultTargetPlatformOverride = null);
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

  testWidgets('super_is_not_cmd_off_linux', (tester) async {
    await pumpShell(tester, oneDesk(), ipad);
    final c = container(tester);
    void send(KeyEvent e) => HardwareKeyboard.instance.handleKeyEvent(e);
    send(
      const KeyDownEvent(
        physicalKey: PhysicalKeyboardKey.metaLeft,
        logicalKey: LogicalKeyboardKey.superKey,
        timeStamp: Duration.zero,
      ),
    );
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
    expect(c.read(shellProvider).view, SaiView.chat);
  });

  testWidgets('cmd_hold_overlay_hides_on_lifecycle_change', (tester) async {
    await pumpShell(tester, oneDesk(), ipad);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.metaLeft);
    await tester.pump(const Duration(milliseconds: 600));
    expect(find.byKey(ShellKeys.shortcuts), findsOneWidget);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    expect(find.byKey(ShellKeys.shortcuts), findsNothing);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.metaLeft);
  });

  testWidgets('menu_button_opens_drawer', (tester) async {
    await pumpShell(tester, oneDesk(), phone);
    expect(
      find.bySemanticsLabel('Open projects, chats and files'),
      findsOneWidget,
    );
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsOneWidget);
  });

  testWidgets('medium_strip_lists_only_available_views', (tester) async {
    await pumpShell(tester, oneDesk(), foldable);
    final list = find.byKey(ShellKeys.listPane);
    for (final v in ['CHAT', 'FILES', 'CANVAS']) {
      expect(find.descendant(of: list, matching: find.text(v)), findsOneWidget);
    }
    for (final v in ['TERMINAL', 'GIT', 'SEARCH']) {
      expect(find.descendant(of: list, matching: find.text(v)), findsNothing);
    }
  });

  testWidgets('forgetting_the_current_machine_goes_home', (tester) async {
    final api = FakeLinkApi();
    FakeDesktops(api)
      ..add('d1', 'studio', [
        wsJson('/home/u/code/app', [chatJson('c1', 'fix the build')]),
      ])
      ..add('d2', 'laptop', [
        wsJson('/home/u/notes', [chatJson('n1', 'weekly summary')]),
      ]);
    await pumpShell(tester, api, phone);
    await tester.tap(find.text('fix the build'));
    await tester.pumpAndSettle();
    final c = container(tester);
    expect(c.read(shellProvider).machineId, 'd1');

    // Forgetting another computer keeps the place.
    await c.read(connectionsProvider.notifier).forget('d2');
    await tester.pumpAndSettle();
    expect(c.read(shellProvider).chatId, 'c1');

    await c.read(connectionsProvider.notifier).forget('d1');
    await tester.pumpAndSettle();
    final s = c.read(shellProvider);
    expect(s.machineId, isNull);
    expect(s.project, isNull);
    expect(s.chatId, isNull);
    // The pairing screen takes over (no computers left).
    expect(find.byType(PairScreen), findsOneWidget);
  });

  group('hinge', () {
    void feature(WidgetTester tester, Rect bounds, DisplayFeatureType type) {
      tester.view.displayFeatures = [
        DisplayFeature(
          bounds: bounds,
          type: type,
          // Cutouts have no posture.
          state: type == DisplayFeatureType.cutout
              ? DisplayFeatureState.unknown
              : DisplayFeatureState.postureHalfOpened,
        ),
      ];
      addTearDown(tester.view.resetDisplayFeatures);
    }

    testWidgets('horizontal_hinge_in_medium_stacks_panes', (tester) async {
      const hinge = Rect.fromLTWH(0, 547, 884, 10);
      feature(tester, hinge, DisplayFeatureType.hinge);
      await pumpShell(tester, oneDesk(), foldable);
      final list = rectOf(tester, ShellKeys.listPane);
      final content = rectOf(tester, ShellKeys.contentPane);
      expect(list.top, 0);
      expect(list.bottom, lessThanOrEqualTo(hinge.top));
      expect(list.width, foldable.width);
      expect(content.top, greaterThanOrEqualTo(hinge.bottom));
      expect(content.bottom, foldable.height);
    });

    testWidgets('horizontal_hinge_in_expanded_puts_chat_below', (tester) async {
      const size = Size(1104, 884);
      const hinge = Rect.fromLTWH(0, 437, 1104, 10);
      feature(tester, hinge, DisplayFeatureType.fold);
      await pumpShell(tester, oneDesk(), size);
      expect(
        rectOf(tester, ShellKeys.sidebar).bottom,
        lessThanOrEqualTo(hinge.top),
      );
      expect(
        rectOf(tester, ShellKeys.centre).bottom,
        lessThanOrEqualTo(hinge.top),
      );
      final chat = rectOf(tester, ShellKeys.chatPane);
      expect(chat.top, greaterThanOrEqualTo(hinge.bottom));
      expect(chat.width, size.width);
    });

    testWidgets('a_cutout_does_not_split_panes', (tester) async {
      feature(
        tester,
        const Rect.fromLTWH(400, 0, 84, 30),
        DisplayFeatureType.cutout,
      );
      await pumpShell(tester, oneDesk(), foldable);
      final list = rectOf(tester, ShellKeys.listPane);
      expect(list.width, 320);
      expect(rectOf(tester, ShellKeys.contentPane).right, foldable.width);
    });
  });

  testWidgets('shortcuts_leave_a_focused_text_field_alone', (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    addTearDown(() => debugDefaultTargetPlatformOverride = null);
    final text = TextEditingController();
    addTearDown(text.dispose);
    final copied = <String>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'Clipboard.setData') {
          copied.add((call.arguments as Map)['text'] as String);
        }
        return null;
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      ),
    );
    useScreen(tester, ipad, ratio: 2);
    await tester.pumpWidget(
      shellApp(
        oneDesk(),
        overrides: [
          viewSlotsProvider.overrideWithValue({
            SaiView.chat: ViewSlot(
              content: (context, place) => Center(
                child: SizedBox(
                  width: 300,
                  child: SaiTextField(controller: text),
                ),
              ),
            ),
          }),
        ],
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text('fix the build'));
    await tester.pumpAndSettle();
    final c = container(tester);
    await tester.tap(find.byType(SaiTextField));
    await tester.enterText(find.byType(SaiTextField), '123');
    // Plain digits go to the field, not the views.
    await tester.sendKeyEvent(LogicalKeyboardKey.digit2);
    await tester.pumpAndSettle();
    expect(c.read(shellProvider).view, SaiView.chat);
    expect(text.text, '123');

    // ⌘C still copies.
    text.selection = const TextSelection(baseOffset: 0, extentOffset: 3);
    await tester.pump();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.metaLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyC);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.metaLeft);
    await tester.pumpAndSettle();
    expect(copied, ['123']);
    expect(c.read(shellProvider).view, SaiView.chat);
  });
}
