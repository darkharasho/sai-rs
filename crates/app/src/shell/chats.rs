//! The chat list in the sidebar: the project's chats, the archived ones in
//! a collapsible list at the bottom, and each chat's right-click menu.

use std::{collections::HashMap, path::PathBuf, time::SystemTime};

use gpui::{
    AnyElement, ClipboardItem, Context, Entity, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, Pixels, Point, PromptLevel, Subscription, Window, div, prelude::*, px,
    relative,
};
use sai_chat::{archive, log::ChatSummary};
use sai_theme::{Theme, space};
use sai_ui::{
    TypeExt,
    context_menu::{self as cm, Entry, Item},
    label,
    text_input::{InputEvent, TextInput},
};

use crate::{
    actions::*,
    app_settings::AppSettings,
    chat_view::{self, ChatStatus, WorktreeFate},
    palette::Command,
    project_model::ProjectEvent,
    swarm,
};

use super::{Shell, pickers::PickerKind};

/// Rows drawn at most, in each of the two lists.
const MAX_ROWS: usize = 200;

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

/// What the chat list shows beyond the chats themselves.
#[derive(Default)]
pub(super) struct ChatListUi {
    /// The right-click menu: where, and for which chat.
    menu: Option<(Point<Pixels>, String)>,
    /// The chat being renamed, and its field.
    rename: Option<(String, Entity<TextInput>, [Subscription; 2])>,
    archived_open: bool,
}

fn working(s: Option<ChatStatus>) -> bool {
    matches!(
        s,
        Some(ChatStatus::Running | ChatStatus::Background | ChatStatus::NeedsYou)
    )
}

impl Shell {
    /// Re-read this project's chat list off the UI thread. A newer refresh
    /// replaces (cancels) one still running.
    pub(super) fn refresh_chats(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let task = cx.background_executor().spawn(async move {
            let mut same = crate::workspace::same_project(&root);
            sai_chat::log::list(&sai_chat::log::chats_dir())
                .into_iter()
                .filter(|c| same(&c.header.project))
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

    pub(super) fn chat_list(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let mut chats: Vec<&ChatSummary> = self.chats.iter().collect();
        let (mut current, mut archived) = {
            let chat = self.chat.read(cx);
            let status = |c: &ChatSummary| chat.chat_status(&c.header.chat_id, cx);
            let mut order = self.chat_order.borrow_mut();
            // Stable sort: `list` is already newest first.
            chats.sort_by_cached_key(|c| {
                let busy = working(status(c));
                std::cmp::Reverse(list_time(&mut order, &c.header.chat_id, c.modified, busy))
            });
            let days = AppSettings::get(cx).chat.auto_archive_days;
            let now = SystemTime::now();
            // One at work is never out of sight.
            let (archived, current): (Vec<_>, Vec<_>) = chats
                .into_iter()
                .partition(|c| c.archived(days, now) && !working(status(c)));
            (current, archived)
        };
        let archived_count = archived.len();
        current.truncate(MAX_ROWS);
        archived.truncate(MAX_ROWS);
        let empty = current.is_empty();
        let rows: Vec<AnyElement> = current
            .into_iter()
            .map(|c| self.chat_row(c, false, t, cx))
            .collect();
        let open = self.chat_ui.archived_open;
        let archived_rows: Vec<AnyElement> = archived
            .into_iter()
            .filter(|_| open)
            .map(|c| self.chat_row(c, true, t, cx))
            .collect();
        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("new-chat")
                    .flex_none()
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
            .child(
                div()
                    .id("chat-list")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .when(empty, |d| {
                        d.child(div().px(px(space::M)).text_color(t.faint).child(
                            if archived_count > 0 {
                                "Every chat is archived."
                            } else {
                                "No chats in this project yet."
                            },
                        ))
                    })
                    .children(rows),
            )
            .when(archived_count > 0, |d| {
                d.child(
                    div()
                        .id("archived-chats")
                        .flex_none()
                        .h(px(t.ty.row()))
                        .px(px(space::M))
                        .flex()
                        .items_center()
                        .gap(px(space::S))
                        .border_t_1()
                        .border_color(t.line)
                        .cursor_pointer()
                        .hover(|d| d.bg(t.highlight))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.chat_ui.archived_open = !this.chat_ui.archived_open;
                            cx.notify();
                        }))
                        .child(div().w(px(8.)).text_color(t.faint).child(if open {
                            "▾"
                        } else {
                            "▸"
                        }))
                        .child(label(t, "Archived", t.faint))
                        .child(
                            div()
                                .caption(t)
                                .text_color(t.faint)
                                .child(archived_count.to_string()),
                        ),
                )
            })
            .when(!archived_rows.is_empty(), |d| {
                d.child(
                    div()
                        .id("archived-list")
                        .flex_none()
                        .max_h(relative(0.4))
                        .overflow_y_scroll()
                        .children(archived_rows),
                )
            })
            .children(self.chat_menu(t, cx))
    }

    fn chat_row(
        &self,
        c: &ChatSummary,
        archived: bool,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = c.header.chat_id.clone();
        let on = id == self.chat.read(cx).chat_id();
        let status = self.chat.read(cx).chat_status(&id, cx);
        let path = c.path.clone();
        let renaming = self
            .chat_ui
            .rename
            .as_ref()
            .filter(|(r, ..)| *r == id)
            .map(|(_, input, _)| input.clone());
        let menu_id = id.clone();
        div()
            .id(gpui::SharedString::from(format!("chat-row-{id}")))
            .px(px(space::M))
            .py(px(space::XS))
            .flex()
            .flex_col()
            .cursor_pointer()
            .when(on, |d| {
                d.bg(t.highlight).border_l_2().border_color(t.accent)
            })
            .hover(|d| d.bg(t.raised))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    this.chat_ui.menu = Some((ev.position, menu_id.clone()));
                    cx.notify();
                }),
            )
            .when(renaming.is_none(), |d| {
                d.on_click(cx.listener(move |this, _, _, cx| {
                    this.chat.update(cx, |chat, cx| chat.open_saved(&path, cx));
                    cx.notify();
                }))
            })
            .child(match renaming {
                Some(input) => div()
                    .px(px(space::XS))
                    .border_1()
                    .border_color(t.accent)
                    .text_color(t.fg)
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                        if ev.keystroke.key == "escape" {
                            this.end_rename(false, window, cx);
                        }
                    }))
                    .child(input),
                None => div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(match (on, archived) {
                        (true, _) => t.fg,
                        (_, true) => t.faint,
                        _ => t.muted,
                    })
                    .child(c.title.clone()),
            })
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
            .into_any_element()
    }

    fn chat_menu(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (pos, id) = self.chat_ui.menu.clone()?;
        let c = self.chats.iter().find(|c| c.header.chat_id == id)?;
        let this = cx.entity().downgrade();
        let chat = self.chat.read(cx);
        let status = chat.chat_status(&id, cx);
        let settling = chat.settling(&id);
        let days = AppSettings::get(cx).chat.auto_archive_days;
        let archived = c.archived(days, SystemTime::now()) && !working(status);
        let path = c.path.clone();
        let mut out = vec![
            Entry::Item(Item::new("Open", {
                let path = path.clone();
                Some(cm::on(&this, move |me: &mut Self, _, cx| {
                    me.chat.update(cx, |chat, cx| chat.open_saved(&path, cx))
                }))
            })),
            Entry::Item(Item::new("Rename…", {
                let id = id.clone();
                Some(cm::on(&this, move |me: &mut Self, window, cx| {
                    me.start_rename(&id, window, cx)
                }))
            })),
        ];
        if matches!(status, Some(ChatStatus::Running | ChatStatus::NeedsYou)) {
            let id = id.clone();
            out.push(Entry::Item(Item::new(
                "Stop",
                Some(cm::on(&this, move |me: &mut Self, _, cx| {
                    let model = me.chat.read(cx).project_model().clone();
                    model.update(cx, |m, cx| m.interrupt(&id, None, cx));
                })),
            )));
        }
        out.push(Entry::Separator);
        out.push(Entry::Item(Item::new("Copy Chat ID", {
            let id = id.clone();
            Some(cm::on(&this, move |_: &mut Self, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(id.clone()))
            }))
        })));
        out.push(Entry::Item(Item::new(
            "Show Log File",
            Some(cm::on(&this, move |_: &mut Self, _, cx| {
                cx.reveal_path(&path)
            })),
        )));
        out.push(Entry::Separator);
        out.push(Entry::Item(Item::new(
            if archived { "Unarchive" } else { "Archive" },
            (!working(status)).then(|| {
                let id = id.clone();
                cm::on(&this, move |me: &mut Self, _, cx| {
                    me.archive_chat(&id, !archived, cx)
                })
            }),
        )));
        out.push(Entry::Item(Item::new(
            "Delete…",
            // Its worktree is being made, merged or discarded.
            (!settling).then(|| {
                cm::on(&this, move |me: &mut Self, window, cx| {
                    me.ask_delete_chat(&id, window, cx)
                })
            }),
        )));
        let dismiss = cm::on(&this, |me: &mut Self, _, cx| {
            me.chat_ui.menu = None;
            cx.notify();
        });
        Some(cm::render(t, pos, out, dismiss))
    }

    /// Tell everything that lists chats (other windows, phones) to look
    /// again.
    fn chats_changed(&mut self, cx: &mut Context<Self>) {
        let model = self.chat.read(cx).project_model().clone();
        model.update(cx, |_, cx| cx.emit(ProjectEvent::ChatsChanged));
    }

    fn archive_chat(&mut self, id: &str, archived: bool, cx: &mut Context<Self>) {
        if let Err(e) = archive::set(&sai_chat::log::chats_dir(), id, archived) {
            self.set_notice(format!("Couldn't archive the chat: {e}"), cx);
        }
        self.chats_changed(cx);
    }

    fn start_rename(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.chats.iter().find(|c| c.header.chat_id == id) else {
            return;
        };
        let title = c.title.clone();
        let input = cx.new(|cx| {
            let mut i = TextInput::new("Chat title", cx);
            i.set_text(title, cx);
            i
        });
        let focus = input.focus_handle(cx);
        let subs = [
            cx.subscribe_in(&input, window, |this, _, ev, window, cx| {
                if matches!(ev, InputEvent::Submit) {
                    this.end_rename(true, window, cx);
                }
            }),
            // Clicking elsewhere keeps what was typed, as Enter does.
            cx.on_blur(&focus, window, |this, window, cx| {
                this.end_rename(true, window, cx)
            }),
        ];
        self.chat_ui.rename = Some((id.to_string(), input, subs));
        window.focus(&focus, cx);
        cx.notify();
    }

    fn end_rename(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, input, _subs)) = self.chat_ui.rename.take() else {
            return;
        };
        if input.focus_handle(cx).is_focused(window) {
            let h = self.chat.read(cx).composer_focus(cx);
            window.focus(&h, cx);
        }
        cx.notify();
        let title = input.read(cx).text().trim().to_string();
        let old = self.chats.iter().find(|c| c.header.chat_id == id);
        if !keep || title.is_empty() || old.is_none_or(|c| c.title == title) {
            return;
        }
        if let Err(e) = sai_chat::title::write(&sai_chat::log::chats_dir(), &id, &title) {
            self.set_notice(format!("Couldn't rename the chat: {e}"), cx);
            return;
        }
        // Shown at once; the list is read again after.
        if let Some(c) = self.chats.iter_mut().find(|c| c.header.chat_id == id) {
            c.title = title;
        }
        self.chats_changed(cx);
    }

    /// Say what deleting the chat does to its agent and worktree, then do
    /// it if the user agrees.
    fn ask_delete_chat(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.chats.iter().find(|c| c.header.chat_id == id) else {
            return;
        };
        let (title, path) = (c.title.clone(), c.path.clone());
        let id = id.to_string();
        let look = cx
            .background_executor()
            .spawn(async move { chat_view::worktree_fate(&path) });
        cx.spawn_in(window, async move |this, cx| {
            let fate = look.await;
            let Ok(answer) = this.update_in(cx, |this, window, cx| {
                let status = this.chat.read(cx).chat_status(&id, cx);
                let mut detail = String::new();
                if working(status) {
                    detail.push_str("It's still working and will be stopped. ");
                }
                let on: Vec<&str> = swarm::jobs::of_chat(&id, cx)
                    .map(|j| j.watch.machine.as_str())
                    .collect();
                if !on.is_empty() {
                    detail.push_str(&format!(
                        "Its work on {} keeps running there, but the result won't come back. ",
                        on.join(" and ")
                    ));
                }
                if let WorktreeFate::Stays { files, branch } = &fate {
                    let n = match files {
                        0 => String::new(),
                        1 => " (1 file)".into(),
                        n => format!(" ({n} files)"),
                    };
                    detail.push_str(&format!(
                        "Its changes aren't merged{n}, so its worktree and branch {branch} stay. "
                    ));
                }
                detail.push_str(
                    "You can bring the chat back for 30 days with \"Restore deleted chat\" in the command palette.",
                );
                window.prompt(
                    PromptLevel::Warning,
                    &format!("Delete \"{title}\"?"),
                    Some(&detail),
                    &["Delete", "Cancel"],
                    cx,
                )
            }) else {
                return;
            };
            if answer.await == Ok(0) {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.delete_chat(id, title, window, cx)
                });
            }
        })
        .detach();
    }

    fn delete_chat(
        &mut self,
        id: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat.read(cx).settling(&id) {
            return;
        }
        let model = self.chat.read(cx).project_model().clone();
        // Every pane lets go of it, then its log closes and moves.
        model.update(cx, |m, cx| m.begin_delete(&id, cx));
        let dir = sai_chat::log::chats_dir();
        let link = crate::link_host::link_dir(cx);
        let jobs: Vec<(String, String)> = swarm::jobs::of_chat(&id, cx)
            .map(|j| (j.watch.machine.clone(), j.watch.chat_id.clone()))
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            let gone = model.update(cx, |m, cx| m.finish_delete(&id, cx));
            // Unsaved edits in an editor tab keep the worktree too.
            let unsaved = this
                .update(cx, |this, cx| {
                    gone.as_ref().is_some_and(|w| this.dirty_under(&w.path, cx))
                })
                .unwrap_or(true);
            let path = dir.join(format!("{id}.jsonl"));
            let (deleted, removed) = cx
                .background_executor()
                .spawn(async move {
                    for (machine, chat) in jobs {
                        swarm::watch::disarm(&link, &machine, &chat);
                    }
                    let removed = if unsaved {
                        None
                    } else {
                        chat_view::remove_clean_worktree(&path)
                    };
                    (archive::delete(&dir, &id), removed)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(dir) = removed {
                    this.close_worktree_tabs(&dir, None, window, cx);
                }
                this.set_notice(
                    match deleted {
                        Ok(()) => format!("Deleted \"{title}\""),
                        Err(e) => format!("Couldn't delete \"{title}\": {e}"),
                    },
                    cx,
                );
                this.chats_changed(cx);
            });
        })
        .detach();
    }

    /// Pick one of the project's deleted chats to bring back.
    pub(super) fn restore_deleted_chat(
        &mut self,
        _: &RestoreDeletedChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.root.clone();
        let listing = cx.background_executor().spawn(async move {
            let mut same = crate::workspace::same_project(&root);
            archive::deleted(&sai_chat::log::chats_dir())
                .into_iter()
                .filter(|c| same(&c.header.project))
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let chats = listing.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if chats.is_empty() {
                    this.set_notice("No deleted chats to restore in this project", cx);
                    return;
                }
                let items = chats
                    .iter()
                    .map(|c| Command {
                        action: Box::new(RestoreDeletedChat),
                        title: c.title.clone().into(),
                        id: "".into(),
                        keys: None,
                    })
                    .collect();
                let ids = chats.into_iter().map(|c| c.header.chat_id).collect();
                this.open_picker(
                    items,
                    "Restore deleted chat…",
                    PickerKind::DeletedChats(ids),
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    pub(super) fn restore_chat(&mut self, id: &str, cx: &mut Context<Self>) {
        let dir = sai_chat::log::chats_dir();
        match archive::restore(&dir, id) {
            Ok(()) => {
                let path: PathBuf = dir.join(format!("{id}.jsonl"));
                self.chat.update(cx, |c, cx| c.open_saved(&path, cx));
            }
            Err(e) => self.set_notice(format!("Couldn't restore the chat: {e}"), cx),
        }
        self.chats_changed(cx);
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
