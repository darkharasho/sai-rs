import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoTheme, cupertinoTextSelectionHandleControls;
import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/kit/kit.dart';
import 'package:sai_rs/theme/tokens.g.dart';

import 'support/harness.dart';

const c = SaiColors.dark;

TextStyle styleOf(WidgetTester tester, String text) =>
    tester.widget<Text>(find.text(text)).style!;

BoxDecoration boxAround(WidgetTester tester, String text) {
  final box = tester.widget<DecoratedBox>(
    find
        .ancestor(of: find.text(text), matching: find.byType(DecoratedBox))
        .first,
  );
  return box.decoration as BoxDecoration;
}

void main() {
  testWidgets('label_is_uppercase_mono', (tester) async {
    await tester.pumpWidget(wrap(const SaiLabel('machines')));
    expect(find.text('MACHINES'), findsOneWidget);
    expect(find.text('machines'), findsNothing);
    final s = styleOf(tester, 'MACHINES');
    expect(s.fontFamily, SaiFonts.mono);
    expect(s.fontSize, SaiType.fromAnchor(13).xs);
    expect(s.color, c.muted);
  });

  testWidgets('chip_inverts_when_active', (tester) async {
    await tester.pumpWidget(
      wrap(
        const Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            SaiChip(label: 'on', active: true),
            SaiChip(label: 'off', active: false),
          ],
        ),
      ),
    );
    // Active: fg fill, page-coloured text.
    expect(boxAround(tester, 'ON').color, c.fg);
    expect(styleOf(tester, 'ON').color, c.bg);
    // Inactive: hairline only, muted text.
    final off = boxAround(tester, 'OFF');
    expect(off.color, isNull);
    expect((off.border! as Border).top.color, c.line);
    expect(styleOf(tester, 'OFF').color, c.muted);
  });

  testWidgets('chip_taps_report', (tester) async {
    var taps = 0;
    await tester.pumpWidget(
      wrap(SaiChip(label: 'all', active: false, onTap: () => taps++)),
    );
    await tester.tap(find.text('ALL'));
    expect(taps, 1);
  });

  testWidgets('button_tones', (tester) async {
    var pressed = 0;
    await tester.pumpWidget(
      wrap(
        Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            SaiButton(label: 'pair', onPressed: () => pressed++),
            SaiButton(label: 'later', tone: SaiTone.ghost, onPressed: () {}),
            SaiButton(label: 'forget', tone: SaiTone.danger, onPressed: () {}),
            const SaiButton(label: 'off', onPressed: null),
          ],
        ),
      ),
    );
    // Primary: amber fill with accent ink.
    expect(boxAround(tester, 'PAIR').color, c.accent);
    expect(styleOf(tester, 'PAIR').color, c.accentInk);
    // Ghost: no fill, hairline, muted.
    expect(boxAround(tester, 'LATER').color, isNull);
    expect(styleOf(tester, 'LATER').color, c.muted);
    // Danger: red text and border.
    expect(styleOf(tester, 'FORGET').color, c.red);
    expect((boxAround(tester, 'FORGET').border! as Border).top.color, c.red);
    // Disabled: faint, and taps do nothing.
    expect(styleOf(tester, 'OFF').color, c.faint);
    await tester.tap(find.text('PAIR'));
    expect(pressed, 1);
    // The disabled one swallows the tap: nothing fires, nothing throws.
    await tester.tap(find.text('OFF'));
    await tester.pump(const Duration(milliseconds: 200));
    expect(pressed, 1);
    expect(boxAround(tester, 'OFF').color, isNull);
    // Touch target stays tappable even though the box is dense.
    expect(
      tester.getSize(find.byType(SaiButton).first).height,
      greaterThanOrEqualTo(SaiKit.minTouch),
    );
  });

  testWidgets('button_expands_when_asked', (tester) async {
    await tester.pumpWidget(
      wrap(
        SizedBox(
          width: 300,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              SaiButton(label: 'wide', expand: true, onPressed: () {}),
              SaiButton(label: 'snug', onPressed: () {}),
            ],
          ),
        ),
      ),
    );
    Finder box(String s) =>
        find.ancestor(of: find.text(s), matching: find.byType(DecoratedBox));
    expect(tester.getSize(box('WIDE').first).width, 300);
    expect(tester.getSize(box('SNUG').first).width, lessThan(300));
  });

  testWidgets('corners_are_two_px', (tester) async {
    await tester.pumpWidget(wrap(const KeycapHint('⌘K')));
    final d = boxAround(tester, '⌘K');
    expect(d.borderRadius, BorderRadius.circular(SaiSpace.radius));
    expect((d.border! as Border).top.color, c.lineStrong);
    expect(styleOf(tester, '⌘K').fontFamily, SaiFonts.mono);
  });

  testWidgets('hairline_is_one_px_in_line_colour', (tester) async {
    await tester.pumpWidget(
      wrap(const SizedBox(width: 100, child: Hairline())),
    );
    expect(tester.getSize(find.byType(Hairline)).height, 1);
    final box = tester.widget<ColoredBox>(
      find.descendant(
        of: find.byType(Hairline),
        matching: find.byType(ColoredBox),
      ),
    );
    expect(box.color, c.line);
  });

  testWidgets('row_shows_title_and_selection', (tester) async {
    var taps = 0;
    await tester.pumpWidget(
      wrap(
        SizedBox(
          width: 300,
          child: SaiRow(
            title: 'sai-rs',
            detail: 'lan',
            selected: true,
            onTap: () => taps++,
          ),
        ),
      ),
    );
    expect(find.text('sai-rs'), findsOneWidget);
    expect(find.text('lan'), findsOneWidget);
    expect(boxAround(tester, 'sai-rs').color, c.highlight);
    await tester.tap(find.text('sai-rs'));
    expect(taps, 1);
  });

  testWidgets('sheet_has_label_and_surface', (tester) async {
    await tester.pumpWidget(
      wrap(const SaiSheet(title: 'pair', child: Text('body'))),
    );
    expect(find.text('PAIR'), findsOneWidget);
    expect(find.text('body'), findsOneWidget);
    expect(boxAround(tester, 'body').color, c.surface);
  });

  testWidgets('text_field_edits_with_mono_style', (tester) async {
    final controller = TextEditingController();
    addTearDown(controller.dispose);
    await tester.pumpWidget(
      wrap(
        SizedBox(
          width: 300,
          child: SaiTextField(controller: controller, placeholder: 'code'),
        ),
      ),
    );
    expect(find.text('code'), findsOneWidget);
    await tester.enterText(find.byType(EditableText), 'ab12cd');
    expect(controller.text, 'ab12cd');
    await tester.pump();
    expect(find.text('code'), findsNothing);
    final e = tester.widget<EditableText>(find.byType(EditableText));
    expect(e.style.fontFamily, SaiFonts.mono);
    expect(e.cursorColor, c.accent);
  });

  testWidgets('ios_selection_handles_are_amber', (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final controller = TextEditingController(text: 'abc');
    addTearDown(controller.dispose);
    try {
      await tester.pumpWidget(
        wrap(SizedBox(width: 300, child: SaiTextField(controller: controller))),
      );
      final e = tester.widget<EditableText>(find.byType(EditableText));
      expect(e.selectionControls, same(cupertinoTextSelectionHandleControls));
      final ctx = tester.element(find.byType(EditableText));
      expect(CupertinoTheme.of(ctx).primaryColor, c.accent);
      expect(CupertinoTheme.of(ctx).brightness, Brightness.dark);
      expect(CupertinoTheme.of(ctx).selectionHandleColor, c.accent);
      // Select a word for real and check what the shown handles paint with.
      // On the text itself ('abc' sits at the left).
      final field =
          tester.getTopLeft(find.byType(EditableText)) + const Offset(10, 8);
      await tester.tapAt(field);
      await tester.pump(const Duration(milliseconds: 50));
      await tester.tapAt(field);
      await tester.pumpAndSettle();
      expect(controller.selection.isCollapsed, isFalse);
      final handles = tester
          .widgetList<CustomPaint>(find.byType(CustomPaint))
          .map((p) => p.painter)
          .where((p) => '${p.runtimeType}'.contains('SelectionHandlePainter'))
          .toList();
      expect(handles, hasLength(2));
      for (final h in handles) {
        expect((h as dynamic).color, c.accent);
      }
    } finally {
      debugDefaultTargetPlatformOverride = null;
    }
  });

  testWidgets('press_shows_after_a_rest_and_not_on_scroll', (tester) async {
    Color? fill() => boxAround(tester, 'row 0').color;
    await tester.pumpWidget(
      wrap(
        SizedBox(
          width: 300,
          height: 400,
          child: ListView(
            children: [
              for (var i = 0; i < 20; i++)
                SaiRow(title: 'row $i', onTap: () {}),
            ],
          ),
        ),
      ),
    );
    // A resting finger: nothing at first, the highlight after the delay.
    var g = await tester.startGesture(tester.getCenter(find.text('row 0')));
    await tester.pump(const Duration(milliseconds: 50));
    expect(fill(), isNull);
    await tester.pump(const Duration(milliseconds: 80));
    expect(fill(), c.highlight);
    await g.up();
    await tester.pump();
    expect(fill(), isNull);
    // A scroll that starts at once never lights the row.
    g = await tester.startGesture(tester.getCenter(find.text('row 0')));
    await g.moveBy(const Offset(0, -40));
    await tester.pump(const Duration(milliseconds: 200));
    expect(fill(), isNull);
    await g.up();
    await tester.pumpAndSettle();
  });
}
