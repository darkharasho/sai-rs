//! Flat status cards for live things in the chat (CI runs, releases,
//! agents): a bordered box with a header strip, rows and a footer.
//! Square corners, hairlines, no shadows.

use gpui::{Div, IntoElement, ParentElement, Rgba, SharedString, Styled, div, px};
use sai_theme::{Theme, space};

use crate::TypeExt;

/// What a card, row or tag is saying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Waiting, skipped or plain info.
    Neutral,
    Running,
    Ok,
    Bad,
}

impl Tone {
    pub fn color(self, t: &Theme) -> Rgba {
        match self {
            Tone::Neutral => t.muted,
            Tone::Running => t.yellow,
            Tone::Ok => t.green,
            Tone::Bad => t.red,
        }
    }
}

/// `a` faded toward `b` (`f` = 0 keeps `a`).
pub fn mix(a: Rgba, b: Rgba, f: f32) -> Rgba {
    Rgba {
        r: a.r + (b.r - a.r) * f,
        g: a.g + (b.g - a.g) * f,
        b: a.b + (b.b - a.b) * f,
        a: 1.,
    }
}

/// The outer box.
pub fn frame(t: &Theme) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .bg(t.surface)
        .border_1()
        .border_color(t.line)
        .rounded(px(space::RADIUS))
        .overflow_hidden()
}

/// Outlined uppercase status tag, e.g. `RUNNING`.
pub fn tag(t: &Theme, text: impl Into<SharedString>, tone: Tone) -> Div {
    let text: SharedString = text.into();
    let color = tone.color(t);
    div()
        .caption(t)
        .strong()
        .flex_none()
        .text_color(color)
        .border_1()
        .border_color(mix(color, t.surface, 0.62))
        .px(px(space::XS))
        .child(SharedString::from(text.to_uppercase()))
}

/// Header strip: tag, title (truncated), and a faint note on the right.
pub fn header(
    t: &Theme,
    tag: impl IntoElement,
    title: impl IntoElement,
    note: Option<SharedString>,
) -> Div {
    div()
        .body(t)
        .flex()
        .items_center()
        .gap(px(space::S))
        .px(px(space::M))
        .py(px(space::XS))
        .bg(t.raised)
        .border_b_1()
        .border_color(t.line)
        .child(tag)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(t.fg)
                .child(title),
        )
        .children(note.map(|n| div().flex_none().text_color(t.faint).child(n)))
}

/// Padded body column.
pub fn body(t: &Theme) -> Div {
    div()
        .body(t)
        .flex()
        .flex_col()
        .px(px(space::M))
        .py(px(space::XS))
}

/// 8px status square. Running is an outline with a filled centre.
pub fn dot(t: &Theme, tone: Tone) -> Div {
    let c = tone.color(t);
    let d = div().flex_none().size(px(8.));
    match tone {
        Tone::Ok | Tone::Bad => d.bg(c),
        Tone::Running => d
            .border_1()
            .border_color(c)
            .flex()
            .items_center()
            .justify_center()
            .child(div().size(px(2.)).bg(c)),
        Tone::Neutral => d.border_1().border_color(t.faint),
    }
}

/// One status row: dot, name, and a right-aligned note in `note_tone`
/// (neutral notes are muted).
pub fn row(
    t: &Theme,
    tone: Tone,
    name: impl Into<SharedString>,
    note: impl Into<SharedString>,
    note_tone: Tone,
) -> Div {
    let active = matches!(tone, Tone::Running | Tone::Bad);
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .min_h(px(20.))
        .child(dot(t, tone))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(if active { t.fg } else { t.muted })
                .child(name.into()),
        )
        .child(
            div()
                .flex_none()
                .text_color(match note_tone {
                    Tone::Neutral => t.muted,
                    other => other.color(t),
                })
                .child(note.into()),
        )
}

/// 2px bar: done share in green, running share in dim yellow.
pub fn progress(t: &Theme, done: f32, running: f32) -> Div {
    let done = done.clamp(0., 1.);
    let running = running.clamp(0., 1. - done);
    div()
        .mt(px(space::XS))
        .h(px(2.))
        .w_full()
        .flex()
        .bg(t.line)
        .child(div().h_full().w(gpui::relative(done)).bg(t.green))
        .child(
            div()
                .h_full()
                .w(gpui::relative(running))
                .bg(mix(t.yellow, t.surface, 0.5)),
        )
}

/// Error excerpt: red left edge on a dark red ground.
pub fn excerpt(t: &Theme, text: impl Into<SharedString>) -> Div {
    div()
        .mt(px(space::XS))
        .px(px(space::S))
        .py(px(space::XS))
        .border_l_2()
        .border_color(t.red)
        .bg(mix(t.red, t.surface, 0.9))
        .text_color(mix(t.red, t.fg, 0.45))
        .child(text.into())
}

/// Footer strip: faint facts on the left; put an action last.
pub fn footer(t: &Theme) -> Div {
    div()
        .caption(t)
        .flex()
        .items_center()
        .gap(px(space::M))
        .px(px(space::M))
        .py(px(space::XS))
        .border_t_1()
        .border_color(t.line)
        .text_color(t.faint)
}

/// Accent-coloured action text for the footer (`open ↗`); add the click.
pub fn action(t: &Theme, text: impl Into<SharedString>) -> Div {
    div()
        .ml_auto()
        .flex_none()
        .text_color(t.accent)
        .cursor_pointer()
        .child(text.into())
}
