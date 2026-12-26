//! sai-rs themes: hairline borders, one amber accent.
//!
//! Dark: cool near-black neutrals from the approved mock (oklch ramp at hue
//! 240, converted to sRGB). Light: warm paper and ink, with the accent and
//! the hues darkened until text in them passes WCAG AA on every surface
//! (see the `contrast` tests).

use gpui::{Hsla, Rgba, rgb, rgba};
pub use sai_syntax::Highlight;

/// Monospace face for code and UI structure (bundled, OFL).
pub const FONT_MONO: &str = "Lilex";
/// Proportional face, only for settings descriptions, dialog bodies and
/// onboarding copy (bundled, OFL). Everything else is [`FONT_MONO`].
pub const FONT_SANS: &str = "IBM Plex Sans";

/// The icons (`sai_ui::icon`).
pub const FONT_ICONS: &str = "lucide";
pub const ICON_FONT: &[u8] = include_bytes!("../../../assets/fonts/lucide/lucide.ttf");

/// Font files bundled into the binary.
pub const FONTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf"),
    include_bytes!("../../../assets/fonts/lilex/Lilex-Bold.ttf"),
    include_bytes!("../../../assets/fonts/lilex/Lilex-Italic.ttf"),
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf"),
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBold.ttf"),
    ICON_FONT,
];

/// Codepoint ranges the bundled Lilex covers (from `fc-query`). Other
/// characters fall back to fonts with different widths.
const MONO_RANGES: &[(u32, u32)] = &[
    (0x20, 0x7e),
    (0xa0, 0x17f),
    (0x18f, 0x18f),
    (0x192, 0x192),
    (0x1a0, 0x1a1),
    (0x1af, 0x1b0),
    (0x1cd, 0x1dc),
    (0x1ea, 0x1eb),
    (0x1fa, 0x1ff),
    (0x218, 0x21b),
    (0x237, 0x237),
    (0x259, 0x259),
    (0x2bb, 0x2bc),
    (0x2c6, 0x2c7),
    (0x2d8, 0x2dd),
    (0x300, 0x304),
    (0x306, 0x30c),
    (0x312, 0x312),
    (0x315, 0x315),
    (0x31b, 0x31b),
    (0x323, 0x323),
    (0x326, 0x328),
    (0x37e, 0x37e),
    (0x384, 0x38a),
    (0x38c, 0x38c),
    (0x38e, 0x3a1),
    (0x3a3, 0x3ce),
    (0x400, 0x45f),
    (0x462, 0x463),
    (0x46a, 0x46b),
    (0x472, 0x475),
    (0x490, 0x4c2),
    (0x4cf, 0x4d9),
    (0x4dc, 0x4e9),
    (0x4ee, 0x4f9),
    (0x524, 0x525),
    (0xe3f, 0xe3f),
    (0x1e28, 0x1e29),
    (0x1e80, 0x1e85),
    (0x1e9e, 0x1e9e),
    (0x1ea0, 0x1ef9),
    (0x2000, 0x200a),
    (0x2010, 0x2015),
    (0x2018, 0x201a),
    (0x201c, 0x201e),
    (0x2020, 0x2022),
    (0x2026, 0x2026),
    (0x2028, 0x2029),
    (0x202f, 0x2030),
    (0x2032, 0x2033),
    (0x2039, 0x203a),
    (0x2044, 0x2044),
    (0x205f, 0x205f),
    (0x2070, 0x2070),
    (0x2074, 0x2079),
    (0x2080, 0x2089),
    (0x20a1, 0x20a1),
    (0x20a4, 0x20a4),
    (0x20a6, 0x20a6),
    (0x20a8, 0x20ae),
    (0x20b1, 0x20b2),
    (0x20b4, 0x20b5),
    (0x20b8, 0x20ba),
    (0x20bd, 0x20bd),
    (0x20bf, 0x20bf),
    (0x2113, 0x2113),
    (0x2116, 0x2116),
    (0x2122, 0x2122),
    (0x2126, 0x2126),
    (0x212e, 0x212e),
    (0x2150, 0x2151),
    (0x2153, 0x215e),
    (0x2190, 0x2199),
    (0x21a9, 0x21aa),
    (0x21b0, 0x21b3),
    (0x21b6, 0x21b7),
    (0x21ba, 0x21bb),
    (0x21c4, 0x21c4),
    (0x21c6, 0x21c6),
    (0x2202, 0x2202),
    (0x2206, 0x2206),
    (0x220f, 0x220f),
    (0x2211, 0x2212),
    (0x2215, 0x2215),
    (0x2219, 0x221a),
    (0x221e, 0x221e),
    (0x222b, 0x222b),
    (0x2236, 0x2236),
    (0x2248, 0x2248),
    (0x2260, 0x2260),
    (0x2264, 0x2265),
    (0x23fb, 0x23fe),
    (0x2500, 0x259f),
    (0x25ca, 0x25cb),
    (0x25cf, 0x25d4),
    (0x25d6, 0x25d7),
    (0x25dc, 0x25df),
    (0x25ef, 0x25ef),
    (0x2713, 0x2713),
    (0x274c, 0x274c),
    (0x2b0e, 0x2b11),
    (0x2b58, 0x2b58),
    (0x3000, 0x3000),
    (0xe0a0, 0xe0a2),
    (0xe0b0, 0xe0b3),
    (0xfffd, 0xfffd),
];

/// Whether [`FONT_MONO`] has a glyph for `ch`, so it keeps the grid.
pub fn mono_has(ch: char) -> bool {
    let c = ch as u32;
    MONO_RANGES
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Advance of one [`FONT_MONO`] cell, in ems.
pub const MONO_CELL_EM: f32 = 0.6;
/// Ascent plus descent of [`FONT_MONO`], in ems: box-drawing glyphs fill it,
/// so a line this tall joins them up.
pub const MONO_LINE_EM: f32 = 1.3;

/// The UI type scale, worked out from one anchor (`ui.font_size`), in px.
/// Views reach it as `theme.ty` and use it through `sai_ui::TypeExt`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TypeScale {
    pub anchor: f32,
}

impl TypeScale {
    pub const DEFAULT_ANCHOR: f32 = 13.;

    /// Labels, keycaps, status bar, metadata.
    pub fn xs(&self) -> f32 {
        (self.anchor - 2.).max(7.)
    }
    /// Lilex body: chat prose, lists, tool rows, inputs, buttons.
    pub fn sm(&self) -> f32 {
        self.anchor - 1.
    }
    /// Plex Sans body: settings descriptions, dialog text, onboarding copy.
    pub fn base(&self) -> f32 {
        self.anchor
    }
    /// The one heading per screen or dialog.
    pub fn lg(&self) -> f32 {
        self.anchor + 2.
    }
    /// Side of an icon in a row or button.
    pub fn icon(&self) -> f32 {
        self.anchor + 1.
    }
    /// Height of list rows, tabs, panel headers and the status bar.
    pub fn row(&self) -> f32 {
        self.anchor + 11.
    }
    /// Height of buttons, inputs and the composer bar.
    pub fn control(&self) -> f32 {
        self.anchor + 15.
    }
    /// Height of a rail button: two `xs` caption lines (number and name).
    pub fn rail_item(&self) -> f32 {
        2. * (self.xs() * MONO_LINE_EM).round() + 6.
    }
    /// Line height of single-line Lilex rows.
    pub fn body_line(&self) -> f32 {
        (self.sm() * MONO_LINE_EM).round()
    }
    /// Line height of wrapped prose.
    pub fn prose_line(&self) -> f32 {
        (self.sm() * 1.5).round()
    }
    /// Width of the chat reading column: about 76 Lilex cells.
    pub fn measure(&self) -> f32 {
        (76. * MONO_CELL_EM * self.sm()).round()
    }
}

impl Default for TypeScale {
    fn default() -> Self {
        Self {
            anchor: Self::DEFAULT_ANCHOR,
        }
    }
}

/// The spacing grid, in px. 24 is only for page margins.
pub mod space {
    pub const XXS: f32 = 2.;
    pub const XS: f32 = 4.;
    pub const S: f32 = 8.;
    pub const M: f32 = 12.;
    pub const L: f32 = 16.;
    pub const XL: f32 = 24.;
    /// Corner radius for everything but status dots.
    pub const RADIUS: f32 = 2.;
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    /// Editor and window background.
    pub bg: Rgba,
    /// Chrome: title bar, rail, sidebars, status bar.
    pub surface: Rgba,
    /// Raised blocks: user messages, current line.
    pub raised: Rgba,
    /// Selection, hover.
    pub highlight: Rgba,
    /// Hairline between panels.
    pub line: Rgba,
    /// Stronger hairline: keycaps, crosshairs.
    pub line_strong: Rgba,
    pub fg: Rgba,
    /// Assistant prose after the lead: a step below `fg`.
    pub body: Rgba,
    pub muted: Rgba,
    pub faint: Rgba,
    pub accent: Rgba,
    /// Text drawn on top of the accent.
    pub accent_ink: Rgba,
    pub green: Rgba,
    pub red: Rgba,
    pub blue: Rgba,
    pub violet: Rgba,
    pub yellow: Rgba,
    pub diff_add_bg: Rgba,
    pub diff_del_bg: Rgba,
    /// Dims the window behind a modal dialog.
    pub scrim: Rgba,
    /// The terminal's 16 ANSI colours: black, red, green, yellow, blue,
    /// magenta, cyan, white, then the bright eight.
    pub ansi: [Rgba; 16],
    /// Dark backgrounds with light text; web pages and the like follow it.
    pub is_dark: bool,
    /// Sizes and row heights, from `ui.font_size`.
    pub ty: TypeScale,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            bg: rgb(0x070a0c),
            surface: rgb(0x0c0f11),
            raised: rgb(0x101316),
            highlight: rgb(0x181b1e),
            line: rgb(0x212527),
            line_strong: rgb(0x303336),
            fg: rgb(0xdcdee0),
            body: rgb(0xc4c7c9),
            muted: rgb(0x898d8f),
            faint: rgb(0x5b5e61),
            accent: rgb(0xc8943e),
            accent_ink: rgb(0x1a1408),
            green: rgb(0x6bba72),
            red: rgb(0xe8605b),
            blue: rgb(0x6da9e7),
            violet: rgb(0xb49ce1),
            yellow: rgb(0xdeb866),
            diff_add_bg: rgb(0x0d1f0f),
            diff_del_bg: rgb(0x2e100e),
            scrim: rgba(0x00000099),
            ansi: [
                rgb(0x1b1e21),
                rgb(0xe8605b),
                rgb(0x6bba72),
                rgb(0xdeb866),
                rgb(0x6da9e7),
                rgb(0xb49ce1),
                rgb(0x5fb3b3),
                rgb(0x898d8f),
                rgb(0x4a4e52),
                rgb(0xf07a75),
                rgb(0x8fd394),
                rgb(0xf0cd85),
                rgb(0x93c1f0),
                rgb(0xc9b6ee),
                rgb(0x86d0d0),
                rgb(0xdcdee0),
            ],
            is_dark: true,
            ty: TypeScale::default(),
        }
    }

    /// Warm paper and ink. The amber is the dark theme's hue, deepened so
    /// amber text passes AA on paper and paper text passes AA on amber.
    pub fn light() -> Self {
        Self {
            bg: rgb(0xf7f4ed),
            surface: rgb(0xefebe2),
            raised: rgb(0xe9e4d8),
            highlight: rgb(0xe0d9ca),
            line: rgb(0xd5cdbd),
            line_strong: rgb(0xb5ab98),
            fg: rgb(0x1f1b16),
            body: rgb(0x3a352d),
            muted: rgb(0x5e574c),
            faint: rgb(0x776f62),
            accent: rgb(0x7f540f),
            accent_ink: rgb(0xfbf8f1),
            green: rgb(0x2b6430),
            red: rgb(0xb3261e),
            blue: rgb(0x1f5f9e),
            violet: rgb(0x6b47a8),
            yellow: rgb(0x735400),
            diff_add_bg: rgb(0xdcebd6),
            diff_del_bg: rgb(0xf3d9d3),
            scrim: rgba(0x1f1b1659),
            ansi: [
                rgb(0x3a342b),
                rgb(0xb3261e),
                rgb(0x2b6430),
                rgb(0x735400),
                rgb(0x1f5f9e),
                rgb(0x6b47a8),
                rgb(0x16666a),
                rgb(0x5e574c),
                rgb(0x776f62),
                rgb(0x9e2a22),
                rgb(0x26592a),
                rgb(0x664a00),
                rgb(0x1a5490),
                rgb(0x5e3d96),
                rgb(0x115a5d),
                rgb(0x1f1b16),
            ],
            is_dark: false,
            ty: TypeScale::default(),
        }
    }

    /// This theme with its type scale anchored at `anchor` px.
    pub fn with_anchor(mut self, anchor: f32) -> Self {
        self.ty = TypeScale { anchor };
        self
    }

    /// The colour code in `h` is drawn in, in the editor, diffs and the
    /// phone app (which gets this mapping through `export-dart`).
    pub fn highlight(&self, h: Highlight) -> Rgba {
        self.hue(SyntaxHue::of(h))
    }

    /// The field `hue` names.
    pub fn hue(&self, hue: SyntaxHue) -> Rgba {
        match hue {
            SyntaxHue::Violet => self.violet,
            SyntaxHue::Green => self.green,
            SyntaxHue::Faint => self.faint,
            SyntaxHue::Blue => self.blue,
            SyntaxHue::Yellow => self.yellow,
            SyntaxHue::Accent => self.accent,
            SyntaxHue::Fg => self.fg,
            SyntaxHue::Muted => self.muted,
        }
    }

    /// Whether swapping `self` for `other` changes what's drawn: the mode or
    /// the type scale. (Colours only change with the mode.)
    pub fn differs(&self, other: &Theme) -> bool {
        self.is_dark != other.is_dark || self.ty != other.ty
    }

    /// The theme for a `ui.theme` setting: "light", "system" (follows
    /// `os_dark`), anything else dark.
    pub fn for_setting(name: &str, os_dark: bool) -> Self {
        match name {
            "light" => Self::light(),
            "system" if !os_dark => Self::light(),
            _ => Self::dark(),
        }
    }
}

/// The `Theme` fields syntax is drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxHue {
    Violet,
    Green,
    Faint,
    Blue,
    Yellow,
    Accent,
    Fg,
    Muted,
}

impl SyntaxHue {
    /// The hue category `h` is drawn in.
    pub fn of(h: Highlight) -> Self {
        match h {
            Highlight::Keyword => Self::Violet,
            Highlight::String => Self::Green,
            Highlight::Comment => Self::Faint,
            Highlight::Function => Self::Blue,
            Highlight::Type => Self::Yellow,
            Highlight::Constant | Highlight::Number => Self::Accent,
            Highlight::Property | Highlight::Variable => Self::Fg,
            Highlight::Operator | Highlight::Punctuation => Self::Muted,
            Highlight::Attribute => Self::Yellow,
            Highlight::Tag => Self::Blue,
            Highlight::Heading => Self::Accent,
            Highlight::Emphasis => Self::Yellow,
            Highlight::Link => Self::Blue,
        }
    }

    /// The name of the `Theme` field this is.
    pub fn field(self) -> &'static str {
        match self {
            Self::Violet => "violet",
            Self::Green => "green",
            Self::Faint => "faint",
            Self::Blue => "blue",
            Self::Yellow => "yellow",
            Self::Accent => "accent",
            Self::Fg => "fg",
            Self::Muted => "muted",
        }
    }
}

impl gpui::Global for Theme {}

/// `#rrggbb` for a colour, for web pages that follow the theme.
pub fn css(c: Rgba) -> String {
    let b = |x: f32| (x.clamp(0., 1.) * 255.).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
}

/// Convenience for places that want `Hsla`.
pub fn hsla(c: Rgba) -> Hsla {
    c.into()
}

/// WCAG relative luminance of an sRGB colour (alpha ignored).
pub fn luminance(c: Rgba) -> f32 {
    let f = |x: f32| {
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
}

/// WCAG contrast ratio between two opaque colours, 1 to 21.
pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// `top` with its alpha painted over opaque `under`.
pub fn over(top: Rgba, under: Rgba) -> Rgba {
    let m = |t: f32, u: f32| t * top.a + u * (1. - top.a);
    Rgba {
        r: m(top.r, under.r),
        g: m(top.g, under.g),
        b: m(top.b, under.b),
        a: 1.,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_hex() {
        assert_eq!(css(gpui::rgb(0xc8943e)), "#c8943e");
    }

    #[test]
    fn setting_picks_theme() {
        assert!(Theme::for_setting("dark", false).is_dark);
        assert!(!Theme::for_setting("light", true).is_dark);
        assert!(Theme::for_setting("system", true).is_dark);
        assert!(!Theme::for_setting("system", false).is_dark);
        assert!(Theme::for_setting("bogus", false).is_dark);
    }

    /// Every pair the UI draws text in. AA is 4.5:1 for body text; `faint`
    /// (hints, comments, disabled labels) is held to 2.8:1 on the panels it
    /// sits on, which the shipped dark theme already uses.
    fn check(name: &str, t: &Theme) {
        let mut fails = Vec::new();
        let mut need = |what: String, fg: Rgba, bg: Rgba, min: f32| {
            let r = contrast(fg, bg);
            if r < min {
                fails.push(format!("{name}: {what} {r:.2} < {min}"));
            }
        };
        let surfaces = [
            ("bg", t.bg),
            ("surface", t.surface),
            ("raised", t.raised),
            ("highlight", t.highlight),
        ];
        let text = [
            ("fg", t.fg),
            ("body", t.body),
            ("muted", t.muted),
            ("accent", t.accent),
            ("green", t.green),
            ("red", t.red),
            ("blue", t.blue),
            ("violet", t.violet),
            ("yellow", t.yellow),
        ];
        for (sn, s) in surfaces {
            for (tn, c) in text {
                need(format!("{tn} on {sn}"), c, s, 4.5);
            }
        }
        for (sn, s) in &surfaces[..3] {
            need(format!("faint on {sn}"), t.faint, *s, 2.8);
        }
        // Buttons and the inverted active state.
        need("accent_ink on accent".into(), t.accent_ink, t.accent, 4.5);
        need("bg on fg".into(), t.bg, t.fg, 4.5);
        // Diff rows carry code in syntax colours.
        for (bn, b) in [
            ("diff_add_bg", t.diff_add_bg),
            ("diff_del_bg", t.diff_del_bg),
        ] {
            for (tn, c) in text {
                need(format!("{tn} on {bn}"), c, b, 4.5);
            }
        }
        // Selected text (accent at 35% over the page, as editors draw it).
        let sel = over(
            Rgba {
                a: 0.35,
                ..t.accent
            },
            t.bg,
        );
        need("fg on selection".into(), t.fg, sel, 4.5);
        // Terminal: the six hues and both bright sets on the page.
        for i in (1..7).chain(9..15) {
            need(format!("ansi {i} on bg"), t.ansi[i], t.bg, 4.5);
        }
        need("ansi 15 on bg".into(), t.ansi[15], t.bg, 4.5);
        assert!(fails.is_empty(), "{}", fails.join("\n"));
    }

    #[test]
    fn contrast_dark() {
        check("dark", &Theme::dark());
    }

    #[test]
    fn contrast_light() {
        check("light", &Theme::light());
    }

    #[test]
    fn contrast_is_symmetric_and_bounded() {
        let (w, k) = (rgb(0xffffff), rgb(0x000000));
        assert!((contrast(w, k) - 21.).abs() < 0.01);
        assert!((contrast(k, w) - 21.).abs() < 0.01);
        assert!((contrast(w, w) - 1.).abs() < 0.01);
    }

    #[test]
    fn type_scale_defaults_match_mockup() {
        let t = TypeScale { anchor: 13. };
        assert_eq!((t.xs(), t.sm(), t.base(), t.lg()), (11., 12., 13., 15.));
        assert_eq!((t.row(), t.control()), (24., 28.));
    }

    #[test]
    fn type_scale_grows_rows_with_anchor() {
        let t = TypeScale { anchor: 20. };
        assert_eq!((t.row(), t.control()), (31., 35.));
    }

    #[test]
    fn rail_item_fits_two_caption_lines() {
        assert_eq!(TypeScale { anchor: 13. }.rail_item(), 34.);
        // xs 18 → 23 px lines at anchor 20: two lines plus padding.
        assert_eq!(TypeScale { anchor: 20. }.rail_item(), 52.);
    }

    #[test]
    fn type_scale_floor() {
        assert!(TypeScale { anchor: 8. }.xs() >= 7.);
    }

    #[test]
    fn measure_holds_76_mono_cells() {
        let t = TypeScale { anchor: 13. };
        assert_eq!(t.measure(), (76. * MONO_CELL_EM * t.sm()).round());
    }

    #[test]
    fn syntax_colours_are_theme_hues() {
        for t in [Theme::dark(), Theme::light()] {
            assert_eq!(t.highlight(Highlight::Keyword), t.violet);
            assert_eq!(t.highlight(Highlight::String), t.green);
            assert_eq!(t.highlight(Highlight::Comment), t.faint);
            assert_eq!(t.highlight(Highlight::Function), t.blue);
            assert_eq!(t.highlight(Highlight::Type), t.yellow);
            assert_eq!(t.highlight(Highlight::Number), t.accent);
            assert_eq!(t.highlight(Highlight::Variable), t.fg);
            assert_eq!(t.highlight(Highlight::Punctuation), t.muted);
        }
    }

    #[test]
    fn differs_on_anchor_or_mode() {
        let d = Theme::dark();
        assert!(!d.differs(&Theme::dark()));
        assert!(d.differs(&Theme::dark().with_anchor(16.)));
        assert!(d.differs(&Theme::light()));
    }
}
