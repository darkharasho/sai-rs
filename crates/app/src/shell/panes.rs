//! The right pane: its tab strip, and the strip it collapses to.

use gpui::{Context, Window, div, prelude::*, px, svg};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::{keycap, panel_header};

use crate::actions::*;

use super::{Shell, Tab};

/// "EDIT" turned 90° clockwise, for the collapsed right pane. Drawn as a mask
/// in the element's text colour; Lilex comes from the app's asset source.
const EDIT_LABEL: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="11" height="30" viewBox="0 0 11 30"><text transform="translate(2.5 1.5) rotate(90)" font-family="Lilex" font-size="10" letter-spacing="1">EDIT</text></svg>"#;

impl Shell {
    fn tab_strip(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("tabs")
            .flex_none()
            .h(px(30.))
            .flex()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(t.line)
            .bg(t.surface)
            .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                let on = ix == self.active;
                let dirty = tab.dirty(cx);
                div()
                    .id(("tab", ix))
                    .h_full()
                    .px(px(12.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .border_r_1()
                    .border_color(t.line)
                    .font_family(FONT_MONO)
                    .text_size(px(11.5))
                    .cursor_pointer()
                    .when(on, |d| d.bg(t.bg).border_t_2().border_color(t.accent))
                    .when(!on, |d| d.hover(|d| d.bg(t.raised)))
                    .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
                    .child(
                        div()
                            .text_color(if on { t.fg } else { t.muted })
                            .child(tab.title(cx)),
                    )
                    .child(
                        div()
                            .id(("tab-close", ix))
                            .w(px(14.))
                            .flex()
                            .justify_center()
                            .text_color(if dirty { t.accent } else { t.faint })
                            .hover(|d| d.text_color(t.fg))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab_at(ix, window, cx);
                            }))
                            .child(if dirty { "●" } else { "✕" }),
                    )
            }))
    }

    /// The thin strip left when the right pane is collapsed. Its "EDIT" label
    /// runs sideways (top to bottom); GPUI can only rotate SVGs, so it is SVG text.
    pub(super) fn collapsed_right(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.tabs.len();
        div()
            .id("expand-right")
            .flex_none()
            .w(px(30.))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .border_l_1()
            .border_color(t.line)
            .bg(t.surface)
            .cursor_pointer()
            .hover(|d| d.bg(t.highlight))
            .font_family(FONT_MONO)
            .text_size(px(10.))
            .text_color(t.muted)
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_right_pane(&ToggleRightPane, window, cx)
            }))
            .child(
                div()
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .child("«"),
            )
            .child(div().text_color(t.accent).child("07"))
            .child(
                svg()
                    .data(EDIT_LABEL)
                    .flex_none()
                    .w(px(11.))
                    .h(px(30.))
                    .text_color(t.muted),
            )
            .when(count > 0, |d| {
                d.child(div().mt(px(6.)).text_color(t.fg).child(count.to_string()))
            })
    }

    pub(super) fn right_pane(
        &self,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let quick = crate::actions::keys_for(window, &QuickOpen, cx);
        let active = self.tabs.get(self.active).and_then(Tab::view);
        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .when(self.tabs.is_empty(), |d| {
                        d.child(div().flex_1().child(panel_header(
                            t,
                            "07",
                            "Editor",
                            None::<gpui::Div>,
                        )))
                    })
                    .when(!self.tabs.is_empty(), |d| {
                        d.child(div().flex_1().min_w(px(0.)).child(self.tab_strip(t, cx)))
                    })
                    .child(
                        div()
                            .id("collapse-right")
                            .flex_none()
                            .w(px(30.))
                            .h(px(30.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_b_1()
                            .border_l_1()
                            .border_color(t.line)
                            .bg(t.surface)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .font_family(FONT_MONO)
                            .text_size(px(12.))
                            .text_color(t.muted)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(ToggleRightPane), cx)
                            })
                            .child("»"),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .children(active)
                    .when(self.tabs.is_empty(), |d| {
                        d.p(px(22.))
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .font_family(FONT_MONO)
                            .text_size(px(12.))
                            .text_color(t.faint)
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .child("Open a file")
                                    .child(keycap(t, quick)),
                            )
                            .child("or pick one in the Files sidebar.")
                    }),
            )
    }
}
