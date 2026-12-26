//! Building blocks shared across sai-rs views: labels, keycaps, buttons,
//! panel headers, the text field and fuzzy matching.

pub mod button;
pub mod card;
pub mod context_menu;
pub mod fuzzy;
pub mod icon;
pub mod markdown;
pub mod selection;
pub mod text;
pub mod text_input;
pub mod tooltip;

pub use button::{Tone, button, segment, small_button};
pub use icon::{Icon, caret, icon};
pub use text::TypeExt;
pub use text_input::{InputEvent, TextInput};
pub use tooltip::Tooltip;

use gpui::{Div, IntoElement, ParentElement, Rgba, SharedString, Styled, div, px};
use sai_theme::{Theme, space};

/// Uppercase `caption` label, the artcraft-style panel/section voice.
pub fn label(t: &Theme, text: impl Into<SharedString>, color: Rgba) -> Div {
    let text: SharedString = text.into();
    div()
        .caption(t)
        .text_color(color)
        .child(SharedString::from(text.to_uppercase()))
}

/// Boxed shortcut hint, e.g. `⌘P`.
pub fn keycap(t: &Theme, text: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .caption(t)
        .text_color(t.muted)
        .border_1()
        .border_color(t.line_strong)
        .rounded(px(space::RADIUS))
        .px(px(space::XS))
        .child(text.into())
}

/// `01/ CHAT` style header strip with an optional keycap on the right.
pub fn panel_header(t: &Theme, number: &str, title: &str, right: Option<impl IntoElement>) -> Div {
    div()
        .flex_none()
        .h(px(t.ty.row()))
        .px(px(space::M))
        .flex()
        .items_center()
        .gap(px(space::S))
        .border_b_1()
        .border_color(t.line)
        .child(
            div()
                .flex()
                .gap(px(space::XS))
                .child(label(t, format!("{number}/"), t.accent))
                .child(label(t, title.to_string(), t.muted)),
        )
        .child(div().flex_1())
        .children(right)
}

/// Small `+` mark drawn where hairlines meet (the zed/delta grid motif).
/// Position it absolutely; it is 9x9 px and centred on its origin.
pub fn crosshair(t: &Theme) -> Div {
    div()
        .absolute()
        .size(px(9.))
        .child(
            div()
                .absolute()
                .left(px(4.))
                .top_0()
                .w(px(1.))
                .h(px(9.))
                .bg(t.line_strong),
        )
        .child(
            div()
                .absolute()
                .top(px(4.))
                .left_0()
                .h(px(1.))
                .w(px(9.))
                .bg(t.line_strong),
        )
}
