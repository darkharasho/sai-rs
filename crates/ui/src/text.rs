//! Text roles: the only place views get a font, size or weight from.
//!
//! Lilex is the UI font. Plex Sans is only for long explanatory text
//! (settings descriptions, dialog bodies, onboarding copy): use `prose`.

use gpui::{FontWeight, Styled, px};
use sai_theme::{FONT_MONO, FONT_SANS, MONO_LINE_EM, Theme};

/// Text roles on any element. Pick by what the text is:
/// labels, metadata, keycaps, status → `caption`; other UI text → `body`;
/// explanatory paragraphs → `prose`; the one heading per screen → `title`.
pub trait TypeExt: Styled + Sized {
    /// Lilex at `xs`: labels, keycaps, status bar, metadata.
    fn caption(self, t: &Theme) -> Self {
        let size = t.ty.xs();
        self.font_family(FONT_MONO)
            .text_size(px(size))
            .line_height(px((size * MONO_LINE_EM).round()))
    }

    /// Lilex at `sm`: chat text, lists, tool rows, inputs, buttons.
    fn body(self, t: &Theme) -> Self {
        self.font_family(FONT_MONO)
            .text_size(px(t.ty.sm()))
            .line_height(px(t.ty.body_line()))
    }

    /// Plex Sans at `base`, for long explanatory text only.
    fn prose(self, t: &Theme) -> Self {
        let size = t.ty.base();
        self.font_family(FONT_SANS)
            .text_size(px(size))
            .line_height(px((size * 1.5).round()))
    }

    /// Bold Lilex at `lg`: the one heading per screen or dialog.
    fn title(self, t: &Theme) -> Self {
        self.font_family(FONT_MONO)
            .text_size(px(t.ty.lg()))
            .font_weight(FontWeight::BOLD)
    }

    /// Emphasis in Lilex (its bundled Bold).
    fn strong(self) -> Self {
        self.font_weight(FontWeight::BOLD)
    }

    /// Emphasis in Plex Sans (its bundled SemiBold).
    fn prose_strong(self) -> Self {
        self.font_weight(FontWeight::SEMIBOLD)
    }
}

impl<E: Styled> TypeExt for E {}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{FontWeight, div, px};
    use sai_theme::{FONT_MONO, FONT_SANS, Theme};

    #[test]
    fn roles_follow_the_scale() {
        let t = Theme::dark().with_anchor(13.);
        let mut d = div().body(&t);
        assert_eq!(d.style().text.font_size, Some(px(12.).into()));
        assert_eq!(d.style().text.font_family.as_deref(), Some(FONT_MONO));
        let mut d = div().prose(&t);
        assert_eq!(d.style().text.font_family.as_deref(), Some(FONT_SANS));
        assert_eq!(d.style().text.font_size, Some(px(13.).into()));
        assert_eq!(
            div().caption(&t).style().text.font_size,
            Some(px(11.).into())
        );
        let mut d = div().title(&t);
        assert_eq!(d.style().text.font_weight, Some(FontWeight::BOLD));
        assert_eq!(d.style().text.font_size, Some(px(15.).into()));
    }

    #[test]
    fn roles_scale_with_anchor() {
        let t = Theme::dark().with_anchor(16.);
        assert_eq!(div().body(&t).style().text.font_size, Some(px(15.).into()));
    }

    #[test]
    fn strong_weights_are_bundled_faces() {
        assert_eq!(
            div().strong().style().text.font_weight,
            Some(FontWeight::BOLD)
        );
        assert_eq!(
            div().prose_strong().style().text.font_weight,
            Some(FontWeight::SEMIBOLD)
        );
    }
}
