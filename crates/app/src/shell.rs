//! The window layout: title bar, rail, sidebar, chat, editor pane, status bar.

use gpui::{
    AnyView, Context, FontWeight, IntoElement, ParentElement, Render, SharedString, Styled, Window,
    div, prelude::*, px,
};
use sai_theme::{FONT_MONO, FONT_SANS, Theme};

use crate::ui::{keycap, label, panel_header};

pub struct Shell {
    /// Right-hand pane (editor spike, web spike, or placeholder).
    pub right: Option<AnyView>,
    pub right_title: &'static str,
    pub status: SharedString,
}

impl Shell {
    pub fn new(right: Option<AnyView>, right_title: &'static str) -> Self {
        Self { right, right_title, status: "spike".into() }
    }

    fn title_bar(&self, t: &Theme) -> impl IntoElement {
        div()
            .flex_none()
            .h(px(32.))
            .flex()
            .items_center()
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .w(px(48.))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_color(t.line)
                    .font_family(FONT_MONO)
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(12.))
                    .text_color(t.accent)
                    .child("S/"),
            )
            .child(
                div()
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .font_family(FONT_MONO)
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .child(div().text_color(t.fg).child("sai-rs"))
                    .child("/")
                    .child("main")
                    .child(keycap(t, "Ctrl P")),
            )
    }

    fn rail(&self, t: &Theme) -> impl IntoElement {
        let item = |n: &str, name: &str, on: bool| {
            let (bg, fg) = if on { (t.fg, t.bg) } else { (t.surface, t.faint) };
            div()
                .w(px(36.))
                .h(px(34.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .bg(bg)
                .text_color(fg)
                .font_family(FONT_MONO)
                .text_size(px(10.))
                .line_height(px(11.))
                .child(n.to_string())
                .child(name.to_string())
        };
        div()
            .flex_none()
            .w(px(48.))
            .h_full()
            .bg(t.surface)
            .border_r_1()
            .border_color(t.line)
            .flex()
            .flex_col()
            .items_center()
            .pt(px(8.))
            .gap(px(2.))
            .child(item("01", "CHT", true))
            .child(item("02", "FIL", false))
            .child(item("03", "GIT", false))
            .child(item("04", "SRC", false))
            .child(item("05", "TRM", false))
    }

    fn sidebar(&self, t: &Theme) -> impl IntoElement {
        let row = |text: &str, color, sel: bool| {
            div()
                .px(px(12.))
                .when(sel, |d| d.bg(t.highlight).border_l_2().border_color(t.accent))
                .text_color(color)
                .child(text.to_string())
        };
        div()
            .flex_none()
            .w(px(220.))
            .h_full()
            .bg(t.surface)
            .border_r_1()
            .border_color(t.line)
            .flex()
            .flex_col()
            .font_family(FONT_MONO)
            .text_size(px(12.))
            .line_height(px(20.))
            .child(panel_header(t, "02", "Files", Some(keycap(t, "Ctrl B"))))
            .child(
                div()
                    .py(px(6.))
                    .child(row("▾ crates", t.fg, false))
                    .child(row("  ▸ app", t.fg, false))
                    .child(row("  ▸ buffer", t.fg, false))
                    .child(row("  ▸ theme", t.fg, false))
                    .child(row("  ▸ webview", t.fg, true))
                    .child(row("  Cargo.toml", t.muted, false)),
            )
    }

    fn chat(&self, t: &Theme) -> impl IntoElement {
        div()
            .flex_1()
            .h_full()
            .border_r_1()
            .border_color(t.line)
            .flex()
            .flex_col()
            .child(panel_header(t, "01", "Chat", Some(keycap(t, "Ctrl L"))))
            .child(
                div()
                    .flex_1()
                    .p(px(22.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        div()
                            .p(px(12.))
                            .bg(t.raised)
                            .border_1()
                            .border_color(t.line)
                            .font_family(FONT_SANS)
                            .text_size(px(13.5))
                            .text_color(t.fg)
                            .child(label("You", t.fg).mb(px(6.)))
                            .child("Chat lands in phase 2. This pane is a placeholder for the spike."),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .font_family(FONT_MONO)
                            .text_size(px(11.5))
                            .text_color(t.muted)
                            .child(div().text_color(t.accent).child("[00:00.0]"))
                            .child("AWAITING PROVIDERS")
                            .child(div().w(px(7.)).h(px(13.)).bg(t.accent)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(28.))
                    .border_t_1()
                    .border_color(t.line)
                    .bg(t.surface)
                    .flex()
                    .items_center()
                    .child(label("Claude", t.muted).px(px(12.)))
                    .child(div().flex_1())
                    .child(
                        div()
                            .h_full()
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .bg(t.accent)
                            .child(label("Send", t.accent_ink)),
                    ),
            )
    }

    fn right_pane(&self, t: &Theme) -> impl IntoElement {
        div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .child(panel_header(t, "06", self.right_title, None::<gpui::Div>))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .children(self.right.clone())
                    .when(self.right.is_none(), |d| {
                        d.p(px(22.))
                            .font_family(FONT_MONO)
                            .text_size(px(12.))
                            .text_color(t.faint)
                            .child("no pane")
                    }),
            )
    }

    fn status_bar(&self, t: &Theme) -> impl IntoElement {
        let seg = |s: SharedString| {
            div()
                .h_full()
                .px(px(10.))
                .flex()
                .items_center()
                .border_r_1()
                .border_color(t.line)
                .child(s)
        };
        div()
            .flex_none()
            .h(px(22.))
            .flex()
            .items_center()
            .bg(t.surface)
            .border_t_1()
            .border_color(t.line)
            .font_family(FONT_MONO)
            .text_size(px(10.5))
            .text_color(t.muted)
            .child(
                div()
                    .h_full()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .bg(t.accent)
                    .child(label("Normal", t.accent_ink).font_weight(FontWeight::BOLD)),
            )
            .child(seg("main".into()))
            .child(div().flex_1())
            .child(seg(self.status.clone()))
            .child(seg(SharedString::from(env!("CARGO_PKG_VERSION"))))
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.fg)
            .child(self.title_bar(&t))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .overflow_hidden()
                    .child(self.rail(&t))
                    .child(self.sidebar(&t))
                    .child(self.chat(&t))
                    .child(self.right_pane(&t)),
            )
            .child(self.status_bar(&t))
    }
}
