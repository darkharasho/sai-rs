//! The rail and the sidebar beside it: the file list and the chat list.

use std::{collections::HashMap, path::PathBuf, time::SystemTime};

use gpui::{Context, Focusable, Window, div, prelude::*, px, relative, uniform_list};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{keycap, label, panel_header};

use crate::{actions::*, chat_view::ChatStatus};

use super::{RAIL_W, Shell, SidebarView, Tab};

/// Where a chat sorts in the chat list. An idle chat sorts by its log's
/// modified time; a running one keeps the time it had when it was last
/// idle, since its log changes with every event.
fn list_time(
    held: &mut HashMap<String, SystemTime>,
    chat_id: &str,
    modified: SystemTime,
    busy: bool,
) -> SystemTime {
    if busy {
        *held.entry(chat_id.to_string()).or_insert(modified)
    } else {
        held.insert(chat_id.to_string(), modified);
        modified
    }
}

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
                    .child("⚙")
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
                                .child("×")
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
                            .child(div().w(px(8.)).text_color(t.faint).child(if r.is_dir {
                                if r.expanded { "▾" } else { "▸" }
                            } else {
                                ""
                            }))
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

    /// Re-read this project's chat list off the UI thread. A newer refresh
    /// replaces (cancels) one still running.
    pub(super) fn refresh_chats(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let task = cx.background_executor().spawn(async move {
            sai_chat::log::list(&sai_chat::log::chats_dir())
                .into_iter()
                .filter(|c| c.header.project == root)
                .collect::<Vec<_>>()
        });
        self._chats_task = Some(cx.spawn(async move |this, cx| {
            let chats = task.await;
            let _ = this.update(cx, |this, cx| {
                this.chats = chats;
                cx.notify();
            });
        }));
    }

    fn chat_list(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.chat.read(cx).chat_id().to_string();
        let mut chats: Vec<&sai_chat::log::ChatSummary> = self.chats.iter().collect();
        {
            let chat = self.chat.read(cx);
            let mut order = self.chat_order.borrow_mut();
            // Stable sort: `list` is already newest first.
            chats.sort_by_cached_key(|c| {
                let busy = matches!(
                    chat.chat_status(&c.header.chat_id, cx),
                    Some(ChatStatus::Running | ChatStatus::Background | ChatStatus::NeedsYou)
                );
                std::cmp::Reverse(list_time(&mut order, &c.header.chat_id, c.modified, busy))
            });
        }
        chats.truncate(200);
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("new-chat")
                    .mx(px(10.))
                    .my(px(8.))
                    .h(px(t.ty.row()))
                    .px(px(space::S))
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .border_1()
                    .border_color(t.line)
                    .cursor_pointer()
                    .hover(|d| d.bg(t.highlight))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.new_chat(&NewChat, window, cx)),
                    )
                    .child(label(t, "+ New chat", t.fg)),
            )
            .when(chats.is_empty(), |d| {
                d.child(
                    div()
                        .px(px(space::M))
                        .text_color(t.faint)
                        .child("No chats in this project yet."),
                )
            })
            .children(chats.into_iter().enumerate().map(|(i, c)| {
                let on = c.header.chat_id == current;
                let status = self.chat.read(cx).chat_status(&c.header.chat_id, cx);
                let path = c.path.clone();
                let title = c.title.clone();
                div()
                    .id(("chat-row", i))
                    .px(px(space::M))
                    .py(px(space::XS))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .when(on, |d| {
                        d.bg(t.highlight).border_l_2().border_color(t.accent)
                    })
                    .hover(|d| d.bg(t.raised))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chat.update(cx, |chat, cx| chat.open_saved(&path, cx));
                        cx.notify();
                    }))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(if on { t.fg } else { t.muted })
                            .child(title),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(space::XS))
                            .caption(t)
                            .text_color(t.faint)
                            .child(c.header.provider.to_uppercase())
                            // Started from a paired device (sai link).
                            .children(c.header.origin.as_ref().map(|o| {
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(t.faint)
                                    .child(format!("from {o}"))
                            }))
                            .children(status.map(|s| {
                                let (text, color) = match s {
                                    ChatStatus::NeedsYou => ("● NEEDS YOU", t.red),
                                    ChatStatus::Running => ("● RUNNING", t.accent),
                                    ChatStatus::Background => ("● BACKGROUND", t.muted),
                                    ChatStatus::Complete => ("● COMPLETE", t.green),
                                };
                                div().text_color(color).child(text)
                            })),
                    )
            }))
    }
}

#[cfg(test)]
mod list_order_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn running_chat_keeps_its_place_until_the_turn_ends() {
        let t = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let mut held = HashMap::new();
        assert_eq!(list_time(&mut held, "a", t(10), false), t(10));
        // Every logged event bumps the log's time; the place holds.
        assert_eq!(list_time(&mut held, "a", t(20), true), t(10));
        assert_eq!(list_time(&mut held, "a", t(30), true), t(10));
        // Turn over: it moves to its latest time.
        assert_eq!(list_time(&mut held, "a", t(40), false), t(40));
        // A chat first seen mid-turn sorts by its time then.
        assert_eq!(list_time(&mut held, "b", t(50), true), t(50));
        assert_eq!(list_time(&mut held, "b", t(60), true), t(50));
    }
}
