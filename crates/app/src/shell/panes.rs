//! The right pane: its tab strip, and the strip it collapses to.

use gpui::{Context, Window, div, prelude::*, px, svg};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{Icon, icon};
use sai_ui::{keycap, panel_header};

use crate::actions::*;

use super::{Shell, Tab};

/// "EDIT" turned 90° clockwise, for the collapsed right pane. Drawn as a mask
/// in the element's text colour; Lilex comes from the app's asset source.
const EDIT_LABEL: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="11" height="30" viewBox="0 0 11 30"><text transform="translate(2.5 1.5) rotate(90)" font-family="Lilex" font-size="10" letter-spacing="1">EDIT</text></svg>"#;

/// Widest a tab's title gets; a longer one is cut off (its tooltip has the
/// rest), so a tab's ✕ is always in reach.
const TAB_TITLE_MAX: f32 = 200.;

impl Shell {
    fn tab_strip(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("tabs")
            .flex_none()
            .h(px(t.ty.row()))
            .flex()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(t.line)
            .bg(t.surface)
            .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                let on = ix == self.active;
                let dirty = tab.dirty(cx);
                let title = tab.title(cx);
                div()
                    .id(("tab", ix))
                    .h_full()
                    .px(px(space::M))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(space::S))
                    .border_r_1()
                    .border_color(t.line)
                    .body(t)
                    .cursor_pointer()
                    .when(on, |d| d.bg(t.bg).border_t_2().border_color(t.accent))
                    .when(!on, |d| d.hover(|d| d.bg(t.raised)))
                    .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
                    .child(
                        div()
                            .id(("tab-title", ix))
                            .max_w(px(TAB_TITLE_MAX))
                            .truncate()
                            // A shell's title ends in its folder: keep that.
                            .when(matches!(tab, Tab::Terminal(_)), |d| d.text_ellipsis_start())
                            .text_color(if on { t.fg } else { t.muted })
                            .tooltip(sai_ui::Tooltip::text(title.clone(), None))
                            .child(title),
                    )
                    .child(
                        div()
                            .id(("tab-close", ix))
                            .flex_none()
                            .w(px(14.))
                            .flex()
                            .justify_center()
                            .text_color(if dirty { t.accent } else { t.faint })
                            .hover(|d| d.text_color(t.fg))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab_at(ix, window, cx);
                            }))
                            .items_center()
                            .child(if dirty {
                                "●".into_any_element()
                            } else {
                                icon(t, Icon::Close).into_any_element()
                            }),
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
            .gap(px(space::S))
            .border_l_1()
            .border_color(t.line)
            .bg(t.surface)
            .cursor_pointer()
            .hover(|d| d.bg(t.highlight))
            .caption(t)
            .text_color(t.muted)
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_right_pane(&ToggleRightPane, window, cx)
            }))
            .child(
                div()
                    .h(px(t.ty.row()))
                    .flex()
                    .items_center()
                    .body(t)
                    .child(icon(t, Icon::ChevronsLeft)),
            )
            .child(div().text_color(t.accent).child("07"))
            .child(
                svg()
                    .data(EDIT_LABEL)
                    .flex_none()
                    .w(px(11.))
                    .h(px(t.ty.row()))
                    .text_color(t.muted),
            )
            .when(count > 0, |d| {
                d.child(
                    div()
                        .mt(px(space::XS))
                        .text_color(t.fg)
                        .child(count.to_string()),
                )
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
                            .h(px(t.ty.row()))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_b_1()
                            .border_l_1()
                            .border_color(t.line)
                            .bg(t.surface)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .body(t)
                            .text_color(t.muted)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(ToggleRightPane), cx)
                            })
                            .child(icon(t, Icon::ChevronsRight)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .children(active)
                    .when(self.tabs.is_empty(), |d| {
                        d.p(px(space::XL))
                            .flex()
                            .flex_col()
                            .gap(px(space::S))
                            .body(t)
                            .text_color(t.faint)
                            .child(
                                div()
                                    .flex()
                                    .gap(px(space::S))
                                    .child("Open a file")
                                    .child(keycap(t, quick)),
                            )
                            .child("or pick one in the Files sidebar.")
                    }),
            )
    }
}
