//! sai-rs theme: cool near-black neutrals, hairline borders, one amber accent.
//!
//! Colours come from the approved mock (oklch ramp at hue 240, converted to sRGB).

use gpui::{Hsla, Rgba, rgb};

/// Monospace face for code and UI structure (bundled, OFL).
pub const FONT_MONO: &str = "Lilex";
/// Proportional face for chat prose (bundled, OFL).
pub const FONT_SANS: &str = "IBM Plex Sans";

/// Font files bundled into the binary.
pub const FONTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf"),
    include_bytes!("../../../assets/fonts/lilex/Lilex-Bold.ttf"),
    include_bytes!("../../../assets/fonts/lilex/Lilex-Italic.ttf"),
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf"),
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBold.ttf"),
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
        }
    }
}

impl gpui::Global for Theme {}

/// `#rrggbb` for a colour, for web pages that follow the theme.
pub fn css(c: Rgba) -> String {
    let b = |x: f32| (x.clamp(0., 1.) * 255.).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
}

#[cfg(test)]
mod tests {
    #[test]
    fn css_hex() {
        assert_eq!(super::css(gpui::rgb(0xc8943e)), "#c8943e");
    }
}

/// Convenience for places that want `Hsla`.
pub fn hsla(c: Rgba) -> Hsla {
    c.into()
}
