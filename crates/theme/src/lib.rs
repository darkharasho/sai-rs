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

/// Convenience for places that want `Hsla`.
pub fn hsla(c: Rgba) -> Hsla {
    c.into()
}
