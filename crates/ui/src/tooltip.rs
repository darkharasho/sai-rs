//! A small hover label with an optional keycap, for icon-like buttons.

use gpui::{
    AnyView, App, AppContext, Context, IntoElement, ParentElement, Render, SharedString, Styled,
    Window, div, px,
};
use sai_theme::{FONT_MONO, Theme};

use crate::keycap;

pub struct Tooltip {
    text: SharedString,
    keys: Option<SharedString>,
}

impl Tooltip {
    /// A builder for `.tooltip(…)`: `text`, then `keys` in a keycap.
    pub fn text(
        text: impl Into<SharedString>,
        keys: Option<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let text = text.into();
        move |_, cx| {
            cx.new(|_| Tooltip {
                text: text.clone(),
                keys: keys.clone(),
            })
            .into()
        }
    }
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        div()
            .px(px(6.))
            .py(px(3.))
            .flex()
            .items_center()
            .gap(px(6.))
            .bg(t.raised)
            .border_1()
            .border_color(t.line_strong)
            .font_family(FONT_MONO)
            .text_size(px(11.))
            .text_color(t.fg)
            .child(self.text.clone())
            .children(self.keys.clone().map(|k| keycap(&t, k)))
    }
}
