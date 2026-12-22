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
}
