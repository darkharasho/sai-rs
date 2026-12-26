//! The rail and the sidebar beside it, with the file list.

use std::path::PathBuf;

use gpui::{Context, Focusable, Window, div, prelude::*, px, relative, uniform_list};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{Icon, icon};
use sai_ui::{keycap, panel_header};

use crate::actions::*;

use super::{RAIL_W, Shell, SidebarView, Tab};

impl Shell {
    pub(super) fn rail(
        &self,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex_none()
            .w(px(RAIL_W))
            .h_full()
            .bg(t.surface)
            .border_r_1()
            .border_color(t.line)
            .flex()
            .flex_col()
            .items_center()
            .pt(px(space::S))
            .gap(px(space::XXS))
            .children(SidebarView::ALL.into_iter().map(|v| {
                let on = if v == SidebarView::Terminal {
                    !self.settings_open
                        && matches!(self.tabs.get(self.active), Some(Tab::Terminal(_)))
                } else {
                    !self.settings_open && self.sidebar_visible && self.sidebar == v
                };
                let (bg, fg) = if on {
                    (t.fg, t.bg)
                } else {
                    (t.surface, t.faint)
                };
                let keys = crate::actions::keys_for(window, v.action().as_ref(), cx);
                div()
                    .id(v.short())
                    .tooltip(sai_ui::Tooltip::text(v.title(), Some(keys.into())))
                    .w(px(36.))
                    .h(px(t.ty.rail_item()))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .bg(bg)
                    .text_color(fg)
                    .when(!on, |d| d.hover(|d| d.bg(t.highlight).text_color(t.muted)))
                    .cursor_pointer()
                    .caption(t)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if v == SidebarView::Terminal {
                            this.show_terminal(&ShowTerminal, window, cx);
                        } else {
                            this.show(v, cx);
                            // Views with a text field take the keyboard.
                            if this.sidebar_visible {
                                let h = match v {
                                    SidebarView::Search => {
                                        Some(this.search.read(cx).focus_handle(cx))
                                    }
                                    SidebarView::Plugins => {
                                        Some(this.plugins.read(cx).focus_handle(cx))
                                    }
                                    _ => None,
                                };
                                if let Some(h) = h {
                                    window.focus(&h, cx);
                                }
                            }
                        }
                    }))
                    .child(v.number())
                    .child(v.short())
            }))
            .child(div().flex_1())
            .child({
                let on = self.settings_open;
                let (bg, fg) = if on {
                    (t.fg, t.bg)
                } else {
                    (t.surface, t.faint)
                };
                let keys = crate::actions::keys_for(window, &OpenSettings, cx);
                div()
                    .id("rail-settings")
                    .tooltip(sai_ui::Tooltip::text("Settings", Some(keys.into())))
                    .mb(px(space::S))
                    .w(px(36.))
                    .h(px(t.ty.rail_item()))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .bg(bg)
                    .text_color(fg)
                    .when(!on, |d| d.hover(|d| d.bg(t.highlight).text_color(t.muted)))
                    .cursor_pointer()
                    .caption(t)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettings), cx))
                    .child(icon(t, Icon::Settings))
                    .child("SET")
            })
    }

    pub(super) fn sidebar(
        &mut self,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let keys = crate::actions::keys_for(window, self.sidebar.action().as_ref(), cx);
        let _mono = t.ty.sm();
        let body = match self.sidebar {
            SidebarView::Files => self.file_list(t, cx).into_any_element(),
            // Terminal is a rail button for terminal tabs, never a sidebar.
            SidebarView::Chats | SidebarView::Terminal => self.chat_list(t, cx).into_any_element(),
            SidebarView::Git => div()
                .flex_1()
                .min_h(px(0.))
                .child(self.git.clone())
                .into_any_element(),
            SidebarView::Search => div()
                .flex_1()
                .min_h(px(0.))
                .child(self.search.clone())
                .into_any_element(),
            SidebarView::Plugins => div()
                .flex_1()
                .min_h(px(0.))
                .child(self.plugins.clone())
                .into_any_element(),
        };
        div()
            .flex_none()
            .w(px(self.sidebar_width))
            .h_full()
            .bg(t.surface)
            .flex()
            .flex_col()
            .overflow_hidden()
            .body(t)
            .child(panel_header(
                t,
                self.sidebar.number(),
                self.sidebar.title(),
                Some(keycap(t, keys)),
            ))
            .child(body)
    }

    fn file_list(&mut self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.tree.rows();
        let active_path = self.tabs.get(self.active).and_then(|tab| tab.path(cx));
        let t = *t;
        let count = rows.len();
        let root = self.tree.root.clone();
        let shell = cx.entity().downgrade();
        uniform_list(
            "file-tree",
            count,
            move |range: std::ops::Range<usize>, _, _| {
                range
                    .map(|ix| {
                        let r = &rows[ix];
                        let on = active_path.as_deref() == Some(r.path.as_path());
                        let path = r.path.clone();
                        let is_dir = r.is_dir;
                        // Added folders can be removed from their row.
                        let remove = (r.folder && r.path != root).then(|| {
                            let (shell, dir) = (shell.clone(), r.path.clone());
                            div()
                                .id(("tree-remove", ix))
                                .px(px(space::XS))
                                .text_color(t.faint)
                                .invisible()
                                .group_hover("tree-row", |d| d.visible())
                                .hover(|d| d.text_color(t.fg))
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ =
                                        shell.update(cx, |this, cx| this.remove_folder(&dir, cx));
                                })
                                .child(icon(&t, Icon::Close))
                        });
                        div()
                            .id(("tree", ix))
                            .group("tree-row")
                            .h(px(t.ty.row()))
                            .items_center()
                            .w_full()
                            .pl(px(10. + r.depth as f32 * 12.))
                            .pr(px(space::S))
                            .flex()
                            .gap(px(space::XS))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .cursor_pointer()
                            .when(on, |d| d.bg(t.highlight))
                            .hover(|d| d.bg(t.raised))
                            .on_click(move |_, window, cx| {
                                window.dispatch_action(
                                    Box::new(OpenPath {
                                        path: path.to_string_lossy().into_owned(),
                                        is_dir,
                                    }),
                                    cx,
                                )
                            })
                            .child(
                                icon(
                                    &t,
                                    match (r.folder, r.is_dir, r.expanded) {
                                        (true, _, true) => Icon::ChevronDown,
                                        (true, _, false) => Icon::ChevronRight,
                                        (_, true, true) => Icon::FolderOpen,
                                        (_, true, false) => Icon::Folder,
                                        _ => Icon::File,
                                    },
                                )
                                .text_color(if on {
                                    t.accent
                                } else {
                                    t.faint
                                }),
                            )
                            .child(
                                div()
                                    .when(r.folder, |d| d.flex_1().overflow_hidden())
                                    .text_color(if r.folder {
                                        t.accent
                                    } else if r.is_dir || on {
                                        t.fg
                                    } else {
                                        t.muted
                                    })
                                    .child(if r.folder {
                                        r.name.to_uppercase()
                                    } else {
                                        r.name.clone()
                                    }),
                            )
                            .children(remove)
                    })
                    .collect()
            },
        )
        .py(px(space::XS))
        .flex_1()
    }

    pub(super) fn open_path(&mut self, a: &OpenPath, window: &mut Window, cx: &mut Context<Self>) {
        let path = PathBuf::from(&a.path);
        if a.is_dir {
            self.tree.toggle(&path);
            cx.notify();
        } else {
            self.open_file(&path, window, cx);
        }
    }

    pub(super) fn chat(&self) -> impl IntoElement {
        div()
            .when(self.right_visible, |d| {
                d.flex_none().w(relative(self.chat_share))
            })
            .when(!self.right_visible, |d| d.flex_1().min_w(px(0.)))
            .h_full()
            .child(self.chat.clone())
    }
}
