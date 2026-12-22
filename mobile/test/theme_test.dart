import 'dart:ui' show Color;

import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/theme/tokens.g.dart';

void main() {
  test('tokens_match_rust_dark_theme', () {
    expect(SaiColors.dark.bg, const Color(0xff070a0c));
    expect(SaiColors.dark.accent, const Color(0xffc8943e));
    expect(SaiSpace.radius, 2);
    expect(SaiColors.dark.isDark, isTrue);
    // The scrim keeps its alpha.
    expect(SaiColors.dark.scrim, const Color(0x99000000));
    expect(SaiColors.dark.ansi, hasLength(16));
  });

  test('light_theme_is_paper_and_deep_amber', () {
    expect(SaiColors.light.bg, const Color(0xfff7f4ed));
    expect(SaiColors.light.accent, const Color(0xff7f540f));
    expect(SaiColors.light.isDark, isFalse);
  });

  test('type_scale_matches_rust_at_every_sampled_anchor', () {
    expect(SaiType.rustSamples, isNotEmpty);
    for (final s in SaiType.rustSamples) {
      final t = SaiType.fromAnchor(s.anchor);
      expect(
        [t.xs, t.sm, t.base, t.lg, t.row, t.control],
        [s.xs, s.sm, s.base, s.lg, s.row, s.control],
        reason: 'anchor ${s.anchor}',
      );
      expect(
        [t.railItem, t.bodyLine, t.proseLine, t.measure],
        [s.railItem, s.bodyLine, s.proseLine, s.measure],
        reason: 'anchor ${s.anchor}',
      );
    }
    final d = SaiType.fromAnchor(13);
    expect(
      [d.xs, d.sm, d.base, d.lg, d.row, d.control],
      [11, 12, 13, 15, 24, 28],
    );
  });

  test('syntax_colours_follow_the_desktop_editor', () {
    final c = SaiColors.dark;
    expect(SaiSyntax.color(c, SaiHighlight.keyword), c.violet);
    expect(SaiSyntax.color(c, SaiHighlight.string), c.green);
    expect(SaiSyntax.color(c, SaiHighlight.comment), c.faint);
    expect(SaiSyntax.color(c, SaiHighlight.number), c.accent);
    // Wire names (crates/app link_host files) map onto the enum.
    expect(SaiHighlight.fromWire('punctuation'), SaiHighlight.punctuation);
    expect(SaiHighlight.fromWire('nonsense'), isNull);
    expect(SaiHighlight.values, hasLength(16));
  });
}
