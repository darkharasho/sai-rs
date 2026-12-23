import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/kit/icons.dart';

import '../support/harness.dart';

/// Glyphs that stood in for icons before Lucide: no string literal in
/// lib/ may start with one standing alone (`'↑'`, `'› '`, `'→ $a'`).
/// Text that uses them as text stays (`Settings › Devices`, `390×844`),
/// and comments may still name them.
const _iconGlyphs = ['☰', '‹', '›', '×', '↑', '■', '└', '●', '○', '→', '↓'];
const _boxes = ["'[x]'", "'[ ]'", "'[x] '", "'[ ] '", "'[!]'"];

/// [line] without a `//` comment (outside a string literal: good enough
/// for this code base, which has no `//` inside strings next to glyphs).
String _code(String line) {
  final t = line.trimLeft();
  if (t.startsWith('//')) return '';
  final i = line.indexOf(' //');
  return i < 0 ? line : line.substring(0, i);
}

void main() {
  test('icons_replace_glyphs', () {
    final hits = <String>[];
    final files = Directory('lib')
        .listSync(recursive: true)
        .whereType<File>()
        .where((f) => f.path.endsWith('.dart'))
        .where((f) => !f.path.contains('/src/rust/'));
    for (final f in files) {
      final lines = f.readAsLinesSync();
      for (final (i, raw) in lines.indexed) {
        final line = _code(raw);
        // Only inside string literals.
        final literals = RegExp(r"'([^'\\]|\\.)*'").allMatches(line);
        for (final m in literals) {
          final lit = m[0]!;
          final body = lit.substring(1, lit.length - 1).trimLeft();
          for (final g in _iconGlyphs) {
            if (body == g || body.startsWith('$g ')) {
              hits.add('${f.path}:${i + 1}: $lit');
            }
          }
          for (final b in _boxes) {
            if (lit == b) hits.add('${f.path}:${i + 1}: $lit');
          }
        }
      }
    }
    expect(hits, isEmpty, reason: hits.join('\n'));
  });

  test('tools_get_their_icons', () {
    expect(toolIcon('Bash'), SaiIcons.terminal);
    expect(toolIcon('exec_command'), SaiIcons.terminal);
    expect(toolIcon('Read'), SaiIcons.fileText);
    expect(toolIcon('read_file'), SaiIcons.fileText);
    expect(toolIcon('Edit'), SaiIcons.pencil);
    expect(toolIcon('Write'), SaiIcons.pencil);
    expect(toolIcon('apply_patch'), SaiIcons.pencil);
    expect(toolIcon('Grep'), SaiIcons.search);
    expect(toolIcon('Glob'), SaiIcons.search);
    expect(toolIcon('WebFetch'), SaiIcons.globe);
    expect(toolIcon('web_search'), SaiIcons.globe);
    expect(toolIcon('mcp__thing'), SaiIcons.wrench);
  });

  testWidgets('sai_icon_is_lucide_in_theme_colours', (tester) async {
    await tester.pumpWidget(wrap(const SaiIcon(SaiIcons.menu)));
    final icon = tester.widget<Icon>(find.byType(Icon));
    expect(icon.icon!.fontPackage, 'lucide_icons_flutter');
    expect(icon.size, SaiIcon.small);
    expect(icon.color, isNotNull);
  });

  test('lucide_isc_notice_is_registered', () async {
    registerLucideLicense();
    final entries = await LicenseRegistry.licenses.toList();
    final lucide = entries.where((e) => e.packages.contains('lucide'));
    expect(lucide, isNotEmpty);
    expect(
      lucide.first.paragraphs.map((p) => p.text).join('\n'),
      contains('ISC License'),
    );
  });
}
