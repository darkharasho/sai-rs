//! Buttons and segmented controls, one look everywhere: hairline border,
//! square corners, an uppercase mono label. Primary is filled with the
//! accent; an "on" segment is inverted.

use gpui::{
    Div, ElementId, InteractiveElement, ParentElement, SharedString, Stateful, Styled, div,
    prelude::FluentBuilder, px,
};
use sai_theme::Theme;

use crate::label;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Normal,
    /// The main action of a group: filled with the accent.
    Primary,
    /// Drawn faint, with no hover or pointer. Leave out the click handler.
    Disabled,
}

impl Tone {
    /// `Disabled` when `disabled`, else `self`.
    pub fn unless(self, disabled: bool) -> Self {
        if disabled { Tone::Disabled } else { self }
    }
}

fn base(
    t: &Theme,
    id: ElementId,
    text: SharedString,
    tone: Tone,
    h: f32,
    pad: f32,
) -> Stateful<Div> {
    let ink = match tone {
        Tone::Normal => t.muted,
        Tone::Primary => t.accent_ink,
        Tone::Disabled => t.faint,
    };
    div()
        .id(id)
        .flex_none()
        .h(px(h))
        .px(px(pad))
        .flex()
        .items_center()
        .gap(px(6.))
        .border_1()
        .when(tone == Tone::Primary, |d| {
            d.bg(t.accent).border_color(t.accent)
        })
        .when(tone == Tone::Normal, |d| {
            d.border_color(t.line)
                .cursor_pointer()
                .hover(|d| d.bg(t.highlight))
        })
        .when(tone == Tone::Primary, |d| d.cursor_pointer())
        .when(tone == Tone::Disabled, |d| d.border_color(t.line))
        .child(label(text, ink))
}

/// A 22 px button.
pub fn button(
    t: &Theme,
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    tone: Tone,
) -> Stateful<Div> {
    base(t, id.into(), text.into(), tone, 22., 8.)
}

/// An 18 px button for dense rows.
pub fn small_button(
    t: &Theme,
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    tone: Tone,
) -> Stateful<Div> {
    base(t, id.into(), text.into(), tone, 18., 6.)
}

/// One cell of a segmented control (sit them side by side); `on` is drawn
/// inverted.
pub fn segment(
    t: &Theme,
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex_none()
        .h(px(22.))
        .px(px(8.))
        .flex()
        .items_center()
        .border_1()
        .border_color(t.line)
        .cursor_pointer()
        .when(on, |d| d.bg(t.fg))
        .when(!on, |d| d.hover(|d| d.bg(t.highlight)))
        .child(label(text, if on { t.bg } else { t.muted }))
}
