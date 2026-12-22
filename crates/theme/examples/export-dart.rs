//! Writes the phone app's theme tokens, `mobile/lib/theme/tokens.g.dart`,
//! from this crate: both palettes, the spacing grid, the type scale and the
//! syntax colours. CI runs it and fails if the file changes.
//!
//! `cargo run -p sai-theme --example export-dart [OUT]` (default: the
//! file in mobile/).

use std::fmt::Write as _;
use std::path::PathBuf;

use gpui::Rgba;
use sai_theme::{
    FONT_MONO, FONT_SANS, Highlight, MONO_CELL_EM, MONO_LINE_EM, SyntaxHue, Theme, TypeScale, space,
};

/// Anchors the Dart type scale is checked against (its test compares).
/// 16 makes `sm * 1.3` land on a half, where f32 and f64 round apart.
const SAMPLE_ANCHORS: &[f32] = &[8., 10., 12., 13., 14., 15., 16., 17., 18., 20., 13.5];

fn main() {
    let out = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../mobile/lib/theme/tokens.g.dart")
        });
    let dart = render();
    std::fs::write(&out, dart).unwrap_or_else(|e| panic!("write {}: {e}", out.display()));
    eprintln!("wrote {}", out.display());
}

/// `0xAARRGGBB`.
fn argb(c: Rgba) -> String {
    let b = |x: f32| (x.clamp(0., 1.) * 255.).round() as u8;
    format!(
        "Color(0x{:02x}{:02x}{:02x}{:02x})",
        b(c.a),
        b(c.r),
        b(c.g),
        b(c.b)
    )
}

/// `line_strong` → `lineStrong`.
fn camel(s: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for ch in s.chars() {
        if ch == '_' {
            up = true;
        } else if up {
            out.extend(ch.to_uppercase());
            up = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// A float as a Dart double literal.
fn num(x: f32) -> String {
    if x.fract() == 0. {
        format!("{x:.0}.0")
    } else {
        format!("{x}")
    }
}

/// A colour field: its Rust name, a doc line for Dart, its value.
type Field = (&'static str, &'static str, Rgba);

/// Every colour field of `t`, with its doc line. The destructure has no
/// `..`, so a new `Theme` field fails to build here until it's exported.
fn colours(t: &Theme) -> (Vec<Field>, [Rgba; 16], bool) {
    let Theme {
        bg,
        surface,
        raised,
        highlight,
        line,
        line_strong,
        fg,
        body,
        muted,
        faint,
        accent,
        accent_ink,
        green,
        red,
        blue,
        violet,
        yellow,
        diff_add_bg,
        diff_del_bg,
        scrim,
        ansi,
        is_dark,
        // The type scale is exported on its own (`SaiType`).
        ty: _,
    } = *t;
    let named = vec![
        ("bg", "Page and editor background.", bg),
        ("surface", "Chrome: bars, sidebars, sheets.", surface),
        (
            "raised",
            "Raised blocks: user messages, current line.",
            raised,
        ),
        (
            "highlight",
            "Selection, hover, the selected row.",
            highlight,
        ),
        ("line", "Hairline between panels.", line),
        (
            "line_strong",
            "Stronger hairline: keycaps, crosshairs.",
            line_strong,
        ),
        ("fg", "Main text.", fg),
        (
            "body",
            "Assistant prose after the lead: a step below `fg`.",
            body,
        ),
        ("muted", "Secondary text and labels.", muted),
        ("faint", "Hints, comments, disabled.", faint),
        ("accent", "The one amber accent.", accent),
        ("accent_ink", "Text drawn on top of the accent.", accent_ink),
        ("green", "", green),
        ("red", "", red),
        ("blue", "", blue),
        ("violet", "", violet),
        ("yellow", "", yellow),
        ("diff_add_bg", "", diff_add_bg),
        ("diff_del_bg", "", diff_del_bg),
        ("scrim", "Dims what's behind a modal.", scrim),
    ];
    (named, ansi, is_dark)
}

/// The colour field `h` is drawn in (`SyntaxHue`), checked against the
/// exported fields of both themes.
fn syntax_field(h: Highlight) -> &'static str {
    let hue = SyntaxHue::of(h);
    for t in [Theme::dark(), Theme::light()] {
        let (named, _, _) = colours(&t);
        let found = named.iter().find(|(name, _, _)| *name == hue.field());
        let (_, _, c) =
            found.unwrap_or_else(|| panic!("{hue:?}: no exported field {}", hue.field()));
        assert_eq!(
            *c,
            t.hue(hue),
            "{hue:?}: field {} isn't its colour",
            hue.field()
        );
    }
    hue.field()
}

fn palette(out: &mut String, name: &str, t: &Theme) {
    let (named, ansi, is_dark) = colours(t);
    writeln!(out, "  static const {name} = SaiColors._(").unwrap();
    for (field, _, c) in &named {
        writeln!(out, "    {}: {},", camel(field), argb(*c)).unwrap();
    }
    writeln!(out, "    ansi: [").unwrap();
    for c in ansi {
        writeln!(out, "      {},", argb(c)).unwrap();
    }
    writeln!(out, "    ],").unwrap();
    writeln!(out, "    isDark: {is_dark},").unwrap();
    writeln!(out, "  );").unwrap();
}

fn render() -> String {
    let mut o = String::new();
    o.push_str(HEADER);

    // Fonts.
    writeln!(
        o,
        "/// The bundled faces (`pubspec.yaml`): Lilex for everything, Plex Sans
/// only for long explanatory text.
abstract final class SaiFonts {{
  static const mono = '{FONT_MONO}';
  static const sans = '{FONT_SANS}';

  /// Advance of one mono cell, in ems.
  static const monoCellEm = {};

  /// Ascent plus descent of the mono face, in ems.
  static const monoLineEm = {};
}}
",
        num(MONO_CELL_EM),
        num(MONO_LINE_EM)
    )
    .unwrap();

    // Colours.
    let (fields, _, _) = colours(&Theme::dark());
    o.push_str(
        "/// The dark and light palettes.\nfinal class SaiColors {\n  const SaiColors._({\n",
    );
    for (f, _, _) in &fields {
        writeln!(o, "    required this.{},", camel(f)).unwrap();
    }
    o.push_str("    required this.ansi,\n    required this.isDark,\n  });\n\n");
    for (i, (f, doc, _)) in fields.iter().enumerate() {
        // dart format's layout: a blank line before each doc comment.
        if !doc.is_empty() {
            if i > 0 {
                o.push('\n');
            }
            writeln!(o, "  /// {doc}").unwrap();
        }
        writeln!(o, "  final Color {};", camel(f)).unwrap();
    }
    o.push_str(
        "\n  /// The terminal's 16 ANSI colours: black, red, green, yellow, blue,\n  \
         /// magenta, cyan, white, then the bright eight.\n  final List<Color> ansi;\n\n  \
         /// Dark backgrounds with light text.\n  final bool isDark;\n\n",
    );
    palette(&mut o, "dark", &Theme::dark());
    o.push('\n');
    palette(&mut o, "light", &Theme::light());
    o.push_str("}\n\n");

    // Spacing.
    writeln!(
        o,
        "/// The spacing grid, in logical px. `xl` is only for page margins.
abstract final class SaiSpace {{
  static const xxs = {};
  static const xs = {};
  static const s = {};
  static const m = {};
  static const l = {};
  static const xl = {};

  /// Corner radius for everything but status dots.
  static const radius = {};
}}
",
        num(space::XXS),
        num(space::XS),
        num(space::S),
        num(space::M),
        num(space::L),
        num(space::XL),
        num(space::RADIUS),
    )
    .unwrap();

    // Type scale: the formulas of `TypeScale`, with Rust's f32 rounding.
    o.push_str(TYPE_SCALE);
    o.push_str("  /// Rust's values at a few anchors, for the parity test.\n");
    o.push_str("  static const rustSamples = <SaiTypeSample>[\n");
    for &anchor in SAMPLE_ANCHORS {
        let t = TypeScale { anchor };
        o.push_str("    SaiTypeSample(\n");
        for (k, v) in [
            ("anchor", anchor),
            ("xs", t.xs()),
            ("sm", t.sm()),
            ("base", t.base()),
            ("lg", t.lg()),
            ("row", t.row()),
            ("control", t.control()),
            ("railItem", t.rail_item()),
            ("bodyLine", t.body_line()),
            ("proseLine", t.prose_line()),
            ("measure", t.measure()),
        ] {
            writeln!(o, "      {k}: {},", num(v)).unwrap();
        }
        o.push_str("    ),\n");
    }
    o.push_str("  ];\n}\n\n");
    o.push_str(TYPE_SAMPLE);

    // Syntax.
    o.push_str(
        "/// Highlight categories; `wire` is the name the desktop sends in\n\
         /// highlight spans.\nenum SaiHighlight {\n",
    );
    for (i, h) in Highlight::ALL.iter().enumerate() {
        let end = if i + 1 == Highlight::ALL.len() {
            ';'
        } else {
            ','
        };
        writeln!(o, "  {}('{}'){end}", camel(h.name()), h.name()).unwrap();
    }
    o.push_str(
        "\n  const SaiHighlight(this.wire);\n\n  final String wire;\n\n  \
         /// The category named `wire`, or null for one this build doesn't know.\n  \
         static SaiHighlight? fromWire(String wire) {\n    \
         for (final h in values) {\n      if (h.wire == wire) return h;\n    }\n    \
         return null;\n  }\n}\n\n",
    );
    o.push_str(
        "/// The colour each category is drawn in (`Theme::highlight`).\n\
         abstract final class SaiSyntax {\n  \
         static Color color(SaiColors c, SaiHighlight h) => switch (h) {\n",
    );
    for h in Highlight::ALL {
        writeln!(
            o,
            "    SaiHighlight.{} => c.{},",
            camel(h.name()),
            camel(syntax_field(h))
        )
        .unwrap();
    }
    o.push_str("  };\n}\n");
    o
}

const HEADER: &str = "\
// GENERATED by `cargo run -p sai-theme --example export-dart` from
// crates/theme. Don't edit: CI fails when this file is stale.

import 'dart:math' as math;
import 'dart:typed_data';
import 'dart:ui' show Color;

";

const TYPE_SCALE: &str = "\
/// The UI type scale, worked out from one anchor, in logical px (Rust's
/// `TypeScale`, including its f32 rounding).
final class SaiType {
  const SaiType.fromAnchor(this.anchor);

  static const defaultAnchor = 13.0;

  final double anchor;

  /// Labels, keycaps, status bar, metadata.
  double get xs => math.max(anchor - 2, 7.0);

  /// Lilex body: chat prose, lists, tool rows, inputs, buttons.
  double get sm => anchor - 1;

  /// Plex Sans body: settings descriptions, dialog text, onboarding copy.
  double get base => anchor;

  /// The one heading per screen or dialog.
  double get lg => anchor + 2;

  /// Height of list rows, tabs, panel headers and the status bar.
  double get row => anchor + 11;

  /// Height of buttons, inputs and the composer bar.
  double get control => anchor + 15;

  /// Height of a rail button: two `xs` caption lines.
  double get railItem => 2 * _mul(xs, SaiFonts.monoLineEm).roundToDouble() + 6;

  /// Line height of single-line Lilex rows.
  double get bodyLine => _mul(sm, SaiFonts.monoLineEm).roundToDouble();

  /// Line height of wrapped prose.
  double get proseLine => _mul(sm, 1.5).roundToDouble();

  /// Width of the chat reading column: about 76 Lilex cells.
  double get measure =>
      _mul(_mul(76.0, SaiFonts.monoCellEm), sm).roundToDouble();

  @override
  bool operator ==(Object other) => other is SaiType && other.anchor == anchor;

  @override
  int get hashCode => anchor.hashCode;

";

const TYPE_SAMPLE: &str = "\
/// One row of [SaiType.rustSamples].
final class SaiTypeSample {
  const SaiTypeSample({
    required this.anchor,
    required this.xs,
    required this.sm,
    required this.base,
    required this.lg,
    required this.row,
    required this.control,
    required this.railItem,
    required this.bodyLine,
    required this.proseLine,
    required this.measure,
  });

  final double anchor, xs, sm, base, lg, row, control;
  final double railItem, bodyLine, proseLine, measure;
}

/// `a * b` as Rust's f32 arithmetic gives it.
double _mul(double a, double b) => _f32(_f32(a) * _f32(b));

double _f32(double x) => (Float32List(1)..[0] = x)[0];

";
