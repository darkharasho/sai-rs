import 'package:flutter/widgets.dart';
import 'package:markdown/markdown.dart' as md;

import '../kit/kit.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';

/// Chat Markdown (GitHub flavoured) drawn with the kit: Lilex text,
/// hairline code blocks and quotes, no Material. Links are shown, not
/// followed (the phone has nothing to open them with yet).
class SaiMarkdown extends StatelessWidget {
  const SaiMarkdown(this.text, {super.key, this.color});

  final String text;

  /// The prose colour (defaults to `fg`).
  final Color? color;

  /// Parsed documents by text, so a rebuild (a streamed delta elsewhere,
  /// a layout change) doesn't parse again.
  static final _cache = <String, List<md.Node>>{};

  static List<md.Node> parse(String text) {
    final hit = _cache.remove(text);
    if (hit != null) return _cache[text] = hit;
    final nodes = md.Document(
      extensionSet: md.ExtensionSet.gitHubFlavored,
      encodeHtml: false,
    ).parse(text);
    if (_cache.length >= 64) _cache.remove(_cache.keys.first);
    return _cache[text] = nodes;
  }

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final r = _Renderer(t, t.body.copyWith(color: color ?? t.colors.fg));
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: r.blocks(parse(text)),
    );
  }
}

class _Renderer {
  _Renderer(this.t, this.base);

  final SaiThemeData t;
  final TextStyle base;

  SaiColors get c => t.colors;

  static bool _isInline(md.Node n) =>
      n is md.Text || (n is md.Element && _inlineTags.contains(n.tag));

  /// [nodes] as blocks; a run of inline nodes (a tight list item's text)
  /// is one paragraph.
  List<Widget> blocks(List<md.Node> nodes, {TextStyle? style}) {
    final s = style ?? base;
    final out = <Widget>[];
    void add(Widget? w) {
      if (w == null) return;
      if (out.isNotEmpty) out.add(const SizedBox(height: SaiSpace.s));
      out.add(w);
    }

    var run = <md.Node>[];
    void flush() {
      if (run.isEmpty) return;
      if (run.any((n) => n is! md.Text || n.text.trim().isNotEmpty)) {
        add(_rich(run, s));
      }
      run = [];
    }

    for (final n in nodes) {
      if (_isInline(n)) {
        run.add(n);
        continue;
      }
      flush();
      add(block(n, s));
    }
    flush();
    return out;
  }

  Widget? block(md.Node n, TextStyle style) {
    if (n is md.Text) {
      final s = n.text.trim();
      return s.isEmpty ? null : Text(s, style: style);
    }
    if (n is! md.Element) return null;
    switch (n.tag) {
      case 'p':
        return _rich(n.children, style);
      case 'h1' || 'h2' || 'h3' || 'h4' || 'h5' || 'h6':
        return _rich(
          n.children,
          style.copyWith(
            fontWeight: FontWeight.bold,
            color: n.tag == 'h1' || n.tag == 'h2' ? c.fg : style.color,
          ),
        );
      case 'pre':
        return _code(n.textContent);
      case 'blockquote':
        return DecoratedBox(
          decoration: BoxDecoration(
            border: Border(left: BorderSide(color: c.lineStrong, width: 2)),
          ),
          child: Padding(
            padding: const EdgeInsets.only(left: SaiSpace.s),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: blocks(
                n.children ?? const [],
                style: style.copyWith(color: c.muted),
              ),
            ),
          ),
        );
      case 'ul' || 'ol':
        return _list(n, style);
      case 'hr':
        return const Hairline();
      case 'table':
        return _table(n, style);
      default:
        // Unknown blocks (html, footnotes): their text.
        final s = n.textContent.trim();
        return s.isEmpty ? null : Text(s, style: style);
    }
  }

  Widget _code(String code) {
    final text = code.endsWith('\n')
        ? code.substring(0, code.length - 1)
        : code;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.surface,
        border: Border.all(color: c.line),
        borderRadius: BorderRadius.circular(SaiSpace.radius),
      ),
      child: SingleChildScrollView(
        scrollDirection: Axis.horizontal,
        padding: const EdgeInsets.all(SaiSpace.s),
        child: Text(
          text,
          softWrap: false,
          style: t.body.copyWith(color: c.fg, fontFamily: SaiFonts.mono),
        ),
      ),
    );
  }

  Widget _list(md.Element n, TextStyle style) {
    final ordered = n.tag == 'ol';
    var number = int.tryParse(n.attributes['start'] ?? '') ?? 1;
    final rows = <Widget>[];
    for (final li in n.children ?? const <md.Node>[]) {
      if (li is! md.Element) continue;
      final kids = li.children ?? const <md.Node>[];
      // Task lists: a checkbox first.
      bool? box;
      final rest = <md.Node>[];
      for (final k in kids) {
        if (k is md.Element && k.tag == 'input') {
          box = k.attributes['checked'] != null;
        } else {
          rest.add(k);
        }
      }
      final mark = ordered ? '${number++}.' : '•';
      final body = Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: blocks(rest, style: style),
      );
      if (rows.isNotEmpty) rows.add(const SizedBox(height: SaiSpace.xxs));
      rows.add(
        Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            SizedBox(
              width: ordered || box != null ? 28 : 14,
              child: box != null
                  ? Align(
                      alignment: Alignment.topLeft,
                      child: SizedBox(
                        height: (style.fontSize ?? 13) * (style.height ?? 1.4),
                        child: SaiIcon(
                          box ? SaiIcons.boxChecked : SaiIcons.box,
                          color: box ? c.green : c.faint,
                        ),
                      ),
                    )
                  : Text(mark, style: style.copyWith(color: c.faint)),
            ),
            Expanded(child: body),
          ],
        ),
      );
    }
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: rows,
    );
  }

  Widget _table(md.Element n, TextStyle style) {
    final rows = <TableRow>[];
    void addRows(md.Element section, bool head) {
      for (final tr in section.children ?? const <md.Node>[]) {
        if (tr is! md.Element || tr.tag != 'tr') continue;
        rows.add(
          TableRow(
            children: [
              for (final cell in tr.children ?? const <md.Node>[])
                if (cell is md.Element)
                  Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: SaiSpace.s,
                      vertical: SaiSpace.xxs,
                    ),
                    child: _rich(
                      cell.children,
                      head
                          ? style.copyWith(fontWeight: FontWeight.bold)
                          : style,
                    ),
                  ),
            ],
          ),
        );
      }
    }

    for (final s in n.children ?? const <md.Node>[]) {
      if (s is md.Element) addRows(s, s.tag == 'thead');
    }
    final cols = rows.isEmpty ? 0 : rows.first.children.length;
    // A ragged table (cells missing) can't be a Table: its text.
    if (cols == 0 || rows.any((r) => r.children.length != cols)) {
      return Text(n.textContent, style: style);
    }
    return SingleChildScrollView(
      scrollDirection: Axis.horizontal,
      child: Table(
        defaultColumnWidth: const IntrinsicColumnWidth(),
        border: TableBorder.all(color: c.line),
        children: rows,
      ),
    );
  }

  static const _inlineTags = {
    'strong',
    'em',
    'code',
    'a',
    'del',
    'br',
    'img',
    'span',
    'input',
  };

  Widget _rich(List<md.Node>? nodes, TextStyle style) =>
      Text.rich(TextSpan(style: style, children: inline(nodes, style)));

  List<InlineSpan> inline(List<md.Node>? nodes, TextStyle style) {
    final out = <InlineSpan>[];
    for (final n in nodes ?? const <md.Node>[]) {
      if (n is md.Text) {
        out.add(TextSpan(text: n.text));
        continue;
      }
      if (n is! md.Element) continue;
      switch (n.tag) {
        case 'strong':
          out.add(
            TextSpan(
              style: const TextStyle(fontWeight: FontWeight.bold),
              children: inline(n.children, style),
            ),
          );
        case 'em':
          out.add(
            TextSpan(
              style: const TextStyle(fontStyle: FontStyle.italic),
              children: inline(n.children, style),
            ),
          );
        case 'del':
          out.add(
            TextSpan(
              style: const TextStyle(decoration: TextDecoration.lineThrough),
              children: inline(n.children, style),
            ),
          );
        case 'code':
          out.add(
            TextSpan(
              text: n.textContent,
              style: TextStyle(color: c.accent, backgroundColor: c.raised),
            ),
          );
        case 'a':
          out.add(
            TextSpan(
              style: TextStyle(
                color: c.blue,
                decoration: TextDecoration.underline,
                decorationColor: c.blue,
              ),
              children: inline(n.children, style),
            ),
          );
        case 'br':
          out.add(const TextSpan(text: '\n'));
        case 'img':
          out.add(TextSpan(text: n.attributes['alt'] ?? ''));
        case 'input':
          final on = n.attributes['checked'] != null;
          out.add(
            WidgetSpan(
              alignment: PlaceholderAlignment.middle,
              child: Padding(
                padding: const EdgeInsets.only(right: SaiSpace.xs),
                child: SaiIcon(
                  on ? SaiIcons.boxChecked : SaiIcons.box,
                  color: on ? c.green : c.faint,
                ),
              ),
            ),
          );
        default:
          out.add(TextSpan(text: n.textContent));
      }
    }
    return out;
  }
}
