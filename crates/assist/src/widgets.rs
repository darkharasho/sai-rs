//! Building blocks for the helper window: bigger, friendlier cousins of the
//! sai-ui controls (this window is for non-technical people, not editor
//! chrome), in the same palette.

use gpui::{
    Div, ElementId, Hsla, InteractiveElement, ParentElement, Rgba, SharedString, Stateful, Styled,
    div, prelude::FluentBuilder, px, svg,
};
use sai_theme::{FONT_MONO, FONT_SANS, Theme, hsla};
use sai_ui::card::mix;

pub const RADIUS: f32 = 6.;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// The one thing we want clicked: amber.
    Primary,
    Neutral,
    /// Ends something: red.
    Danger,
}

/// Plain readable text in the friendly face.
pub fn prose(t: &Theme, size: f32) -> Div {
    div()
        .font_family(FONT_SANS)
        .text_size(px(size))
        .line_height(px((size * 1.45).round()))
        .text_color(t.body)
}

pub fn mono(size: f32) -> Div {
    div().font_family(FONT_MONO).text_size(px(size))
}

pub fn color(c: Rgba) -> Hsla {
    hsla(c)
}

/// A large button. `h` is its height in px.
pub fn button(
    t: &Theme,
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    kind: Kind,
    h: f32,
) -> Stateful<Div> {
    let (bg, ink, border, hover) = match kind {
        Kind::Primary => (t.accent, t.accent_ink, t.accent, mix(t.accent, t.fg, 0.12)),
        Kind::Neutral => (t.surface, t.fg, t.line_strong, t.highlight),
        Kind::Danger => (
            t.red,
            Rgba {
                r: 1.,
                g: 1.,
                b: 1.,
                a: 1.,
            },
            t.red,
            mix(t.red, t.fg, 0.12),
        ),
    };
    div()
        .id(id.into())
        .flex_none()
        .h(px(h))
        .px(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(RADIUS))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(ink)
        .font_family(FONT_SANS)
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_size(px(if h >= 44. { 16. } else { 14. }))
        .cursor_pointer()
        .hover(move |d| d.bg(hover))
        .child(text.into())
}

/// A smaller button for rows.
pub fn small_button(
    t: &Theme,
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    kind: Kind,
) -> Stateful<Div> {
    button(t, id, text, kind, 28.)
        .px(px(14.))
        .text_size(px(13.))
}

/// The sai mark: the 才 strokes on an amber block.
pub fn mark(t: &Theme, size: f32) -> Div {
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(size * 0.16))
        .bg(t.accent)
        .overflow_hidden()
        .child(
            svg()
                .path("mark.svg")
                .size(px(size))
                .text_color(color(t.accent_ink)),
        )
}

/// Logo, wordmark and one-line tagline.
pub fn header(t: &Theme) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(14.))
        .px(px(28.))
        .h(px(88.))
        .border_b_1()
        .border_color(t.line)
        .child(mark(t, 44.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    mono(20.)
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(t.fg)
                        .child("sai-assist"),
                )
                .child(
                    prose(t, 13.)
                        .text_color(t.muted)
                        .child("Let a friend help with your computer"),
                ),
        )
}

/// A round badge holding a glyph, tinted by `c`.
pub fn badge(t: &Theme, c: Rgba, size: f32, glyph: &str) -> Div {
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(mix(c, t.bg, 0.82))
        .border_1()
        .border_color(mix(c, t.bg, 0.5))
        .text_color(c)
        .font_family(FONT_MONO)
        .font_weight(gpui::FontWeight::BOLD)
        .text_size(px(size * 0.68))
        .line_height(px(size * 0.8))
        .child(glyph.to_string())
}

/// A small filled dot.
pub fn dot(c: Rgba, size: f32) -> Div {
    div().flex_none().size(px(size)).rounded_full().bg(c)
}

/// A drawn checkmark (the bundled fonts have no one).
pub fn check(size: f32, c: Rgba) -> gpui::Svg {
    svg().path("check.svg").size(px(size)).text_color(color(c))
}

/// A checkbox with a label, drawn by hand.
pub fn checkbox(t: &Theme, id: impl Into<ElementId>, on: bool, text: &str) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .items_center()
        .gap(px(10.))
        .cursor_pointer()
        .child(
            div()
                .flex_none()
                .size(px(20.))
                .rounded(px(4.))
                .border_1()
                .flex()
                .items_center()
                .justify_center()
                .when(on, |d| {
                    d.bg(t.accent)
                        .border_color(t.accent)
                        .text_color(t.accent_ink)
                        .child(check(13., t.accent_ink))
                })
                .when(!on, |d| d.border_color(t.line_strong).bg(t.surface)),
        )
        .child(prose(t, 14.).text_color(t.fg).child(text.to_string()))
}

/// 1:23 or 1:02:03.
pub fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::clock;

    #[test]
    fn clock_formats() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(872), "14:32");
        assert_eq!(clock(3723), "1:02:03");
    }
}
