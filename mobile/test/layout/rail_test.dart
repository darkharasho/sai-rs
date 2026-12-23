import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/chat/chat_screen.dart';
import 'package:sai_rs/chat/working.dart';
import 'package:sai_rs/inbox/machines_screen.dart';
import 'package:sai_rs/layout/sai_scaffold.dart';
import 'package:sai_rs/layout/screen.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/layout/views.dart';
import 'package:sai_rs/theme/tokens.g.dart';

import '../chat/chat_test.dart' show ChatDesk, container, item;
import '../chat/working_test.dart' show busySnap;
import '../chat/short_chat_test.dart';

/// iOS's answer on the Duo cover screen: the status bar runs down the
/// right-hand column, under the camera.
class _DuoScreen extends NativeScreenNotifier {
  @override
  NativeScreen build() => const NativeScreen(
    statusBar: Rect.fromLTWH(407, 0, 59, 230),
    safeArea: EdgeInsets.fromLTRB(0, 0, 59, 21),
  );
}

const duoRight = EdgeInsets.only(right: 59, bottom: 21);

/// The Duo's cover screen with the rail on the right, [desk]'s chat c1
/// open (a busy one by default).
Future<void> openDuoRight(
  WidgetTester tester, {
  Size size = duo,
  ChatDesk? desk,
  List<Override> overrides = const [],
}) => openChatOn(
  tester,
  desk ?? busyDesk(),
  size,
  insets: duoRight,
  overrides: [nativeScreenProvider.overrideWith(_DuoScreen.new), ...overrides],
);

void main() {
  testWidgets('rail_appears_for_a_trailing_column', (tester) async {
    await openDuoRight(tester);
    final rail = find.byKey(ShellKeys.rail);
    expect(rail, findsOneWidget);
    expect(tester.getRect(rail), const Rect.fromLTWH(407, 0, 59, 678));
    // Menu, then the clock, then the views at the foot; all below the
    // status bar.
    final menu = tester.getRect(find.byKey(ShellKeys.menu));
    expect(menu.top, greaterThanOrEqualTo(230));
    expect(menu.left, greaterThanOrEqualTo(407));
    final clock = find.descendant(of: rail, matching: find.text('34s'));
    expect(clock, findsOneWidget);
    expect(tester.getRect(clock).top, greaterThan(menu.top));
    final views = tester.getRect(find.byKey(ShellKeys.railViews));
    expect(views.bottom, lessThanOrEqualTo(678 - 21));
    expect(views.top, greaterThan(tester.getRect(clock).bottom));
    // Every label fits the column (the font decides which set).
    for (final e
        in find
            .descendant(
              of: find.byKey(ShellKeys.railViews),
              matching: find.byType(RichText),
            )
            .evaluate()) {
      final r = tester.getRect(find.byWidget(e.widget));
      expect(r.left, greaterThanOrEqualTo(407));
      expect(r.right, lessThanOrEqualTo(466));
    }
    // Each tab is a full touch target.
    for (final e
        in find
            .descendant(
              of: find.byKey(ShellKeys.railViews),
              matching: find.byType(GestureDetector),
            )
            .evaluate()) {
      expect(
        (e.renderObject! as RenderBox).size.height,
        greaterThanOrEqualTo(44),
      );
    }
    // The header has no menu, tabs or clock of its own; no strip.
    final header = find.byKey(ShellKeys.topBar);
    expect(
      find.descendant(of: header, matching: find.text('CHAT')),
      findsNothing,
    );
    expect(
      find.descendant(of: header, matching: find.byType(SpinnerGlyph)),
      findsNothing,
    );
    expect(find.byKey(ShellKeys.menu), findsOneWidget);
    expect(find.byKey(ShellKeys.bottomStrip), findsNothing);
    expect(tester.takeException(), isNull);
    // The menu opens the drawer.
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsOneWidget);
  });

  testWidgets('rail_appears_in_tall_windows_too', (tester) async {
    await openDuoRight(tester, size: const Size(466, 900));
    expect(find.byKey(ShellKeys.rail), findsOneWidget);
    expect(find.byKey(ShellKeys.bottomStrip), findsNothing);
    expect(find.byKey(ShellKeys.headerViews), findsNothing);
  });

  testWidgets('rail_tabs_switch_views', (tester) async {
    await openDuoRight(tester);
    await tester.tap(find.byKey(ShellKeys.railTab(SaiView.files)));
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).view, SaiView.files);
    await tester.tap(find.byKey(ShellKeys.railTab(SaiView.canvas)));
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).view, SaiView.canvas);
    await tester.tap(find.byKey(ShellKeys.railTab(SaiView.chat)));
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).view, SaiView.chat);
  });

  testWidgets('no_rail_without_a_side_column', (tester) async {
    await openShort(tester, busyDesk());
    expect(find.byKey(ShellKeys.rail), findsNothing);
    expect(find.byKey(ShellKeys.headerViews), findsOneWidget);
  });

  testWidgets('content_reaches_the_rail', (tester) async {
    await openDuoRight(tester);
    final rail = tester.getRect(find.byKey(ShellKeys.rail));
    final transcript = tester.getRect(find.byKey(ChatKeys.transcript));
    expect(transcript.right, rail.left);
    expect(transcript.left, 0);
    final send = tester.getRect(find.byKey(ChatKeys.send));
    expect(rail.left - send.right, SaiSpace.m);
    expect(tester.getRect(find.byKey(ShellKeys.topBar)).right, rail.left);
  });

  testWidgets('nothing_under_the_status_bar_part_of_the_column', (
    tester,
  ) async {
    await openDuoRight(tester);
    expect(overlapping(tester, const Rect.fromLTWH(407, 0, 59, 230)), isEmpty);
    expect(
      overlapping(tester, const Rect.fromLTWH(0, 678 - 21, 466, 21)),
      isEmpty,
    );
  });

  testWidgets('rail_labels_shorten_in_a_narrow_column', (tester) async {
    await openChatOn(
      tester,
      busyDesk(),
      duo,
      insets: const EdgeInsets.only(right: 34, bottom: 21),
    );
    final rail = find.byKey(ShellKeys.rail);
    expect(
      find.descendant(of: rail, matching: find.text('CANVAS')),
      findsNothing,
    );
    for (final e
        in find
            .descendant(of: rail, matching: find.byType(RichText))
            .evaluate()) {
      final r = tester.getRect(find.byWidget(e.widget));
      expect(r.right, lessThanOrEqualTo(466.5));
      expect(r.left, greaterThanOrEqualTo(466 - 34 - 0.5));
    }
  });

  testWidgets('screen_info_shows_insets', (tester) async {
    await openDuoRight(tester);
    showMachines(tester.element(find.byKey(ShellKeys.root)));
    await tester.pumpAndSettle();
    final info = find.byKey(MachinesKeys.screenInfo);
    expect(info, findsOneWidget);
    final text = tester
        .widget<Text>(find.descendant(of: info, matching: find.byType(Text)))
        .data!;
    expect(text, contains('466×678'));
    expect(text, contains('R59'));
    expect(text, contains('B21'));
    expect(text, contains('status bar 407,0 59×230'));
  });

  testWidgets('keyboard_frames_do_not_rebuild_the_scaffold', (tester) async {
    await openDuoRight(tester);
    final before = SaiScaffold.builds;
    for (var h = 50.0; h <= 300; h += 50) {
      tester.view.viewInsets = FakeViewPadding(bottom: h * 3);
      await tester.pump(const Duration(milliseconds: 16));
    }
    tester.view.resetViewInsets();
    await tester.pump();
    expect(SaiScaffold.builds, before);
  });

  testWidgets('rail_menu_toggles_the_drawer_and_tabs_close_it', (tester) async {
    await openDuoRight(tester);
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsOneWidget);
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsNothing);
    // Open again; a tab switches the view in front of a closed drawer.
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(ShellKeys.railTab(SaiView.files)));
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsNothing);
    expect(container(tester).read(shellProvider).view, SaiView.files);
  });

  testWidgets('rail_anchors_low_until_the_status_bar_is_known', (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    // iOS hasn't answered (or can't): no frame.
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      NativeScreenNotifier.channel,
      (call) async => <String, Object?>{},
    );
    try {
      await openChatOn(tester, busyDesk(), duo, insets: duoRight);
      final menu = tester.getRect(find.byKey(ShellKeys.menu));
      final views = tester.getRect(find.byKey(ShellKeys.railViews));
      // Low, with the tabs: well away from the top of the column.
      expect(menu.top, greaterThan(678 / 2));
      expect(views.top - menu.bottom, lessThan(80));
    } finally {
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        NativeScreenNotifier.channel,
        null,
      );
      debugDefaultTargetPlatformOverride = null;
    }
  });

  testWidgets('native_screen_refetches_after_first_frame_and_on_resume', (
    tester,
  ) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    var calls = 0;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      NativeScreenNotifier.channel,
      (call) async {
        calls++;
        return {
          'statusBarFrame': [407.0, 0.0, 59.0, 230.0],
          'safeAreaInsets': [0.0, 0.0, 21.0, 59.0],
        };
      },
    );
    try {
      await openChatOn(tester, busyDesk(), duo, insets: duoRight);
      // At start and once the first frame is up.
      expect(calls, greaterThanOrEqualTo(2));
      // Known now: the menu sits below the status bar, at the top.
      final menu = tester.getRect(find.byKey(ShellKeys.menu));
      expect(menu.top, greaterThanOrEqualTo(230));
      expect(menu.top, lessThan(300));
      // The keyboard moving doesn't ask again.
      final before = calls;
      tester.view.viewInsets = const FakeViewPadding(bottom: 600);
      await tester.pump();
      tester.view.resetViewInsets();
      await tester.pump();
      expect(calls, before);
      // Back to the front: asked again.
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pump();
      expect(calls, before + 1);
    } finally {
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        NativeScreenNotifier.channel,
        null,
      );
      debugDefaultTargetPlatformOverride = null;
    }
  });

  testWidgets('scroll_survives_rail_toggle', (tester) async {
    final desk = ChatDesk(
      busySnap([
        item('user', 'go'),
        for (var i = 0; i < 60; i++) item('notice', 'step $i'),
      ], elapsedMs: 1000),
    );
    await openChatOn(tester, desk, duo);
    await tester.drag(find.byKey(ChatKeys.transcript), const Offset(0, 400));
    await tester.pumpAndSettle();
    final state = tester.state(find.byType(ChatScreen));
    final offset = tester
        .state<ScrollableState>(
          find.descendant(
            of: find.byKey(ChatKeys.transcript),
            matching: find.byType(Scrollable),
          ),
        )
        .position
        .pixels;
    expect(offset, greaterThan(100));
    // The rail comes: the same screen, scrolled where it was.
    final pad = FakeViewPadding(right: 59 * 3, bottom: 21 * 3);
    tester.view.padding = pad;
    tester.view.viewPadding = pad;
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.rail), findsOneWidget);
    expect(tester.state(find.byType(ChatScreen)), same(state));
    expect(
      tester
          .state<ScrollableState>(
            find.descendant(
              of: find.byKey(ChatKeys.transcript),
              matching: find.byType(Scrollable),
            ),
          )
          .position
          .pixels,
      offset,
    );
  });

  test('empty_status_bar_frame_counts_as_unknown', () {
    const size = Size(466, 678);
    const vp = EdgeInsets.only(right: 59, bottom: 21);
    final empty = SideColumn.of(
      size,
      vp,
      const NativeScreen(statusBar: Rect.zero),
      native: true,
    )!;
    expect(empty.anchorLow, isTrue);
    final known = SideColumn.of(
      size,
      vp,
      const NativeScreen(statusBar: Rect.fromLTWH(407, 0, 59, 230)),
      native: true,
    )!;
    expect(known.anchorLow, isFalse);
    expect(known.top, 230);
    expect(
      NativeScreen.from({
        'statusBarFrame': [0, 0, 0, 0],
      }).statusBar!.isEmpty,
      isTrue,
    );
  });

  testWidgets('drawer_toggle_while_closing_reopens', (tester) async {
    await openDuoRight(tester);
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    // Shut it, and change your mind halfway.
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pump(const Duration(milliseconds: 40));
    expect(find.byKey(ShellKeys.drawer), findsOneWidget);
    await tester.tap(find.byKey(ShellKeys.menu));
    await tester.pumpAndSettle();
    expect(find.byKey(ShellKeys.drawer), findsOneWidget);
  });
}
