//! The chat list in the sidebar: the project's chats, the archived ones in
//! a collapsible list at the bottom, and each chat's right-click menu.

use std::{
    cmp::Reverse,
    collections::HashMap,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use gpui::{
    AnyElement, ClipboardItem, Context, Entity, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, Pixels, Point, PromptLevel, Subscription, Window, div, prelude::*, px,
    relative,
};
use sai_chat::{
    archive,
    log::ChatSummary,
    standing::{self, Standing},
};
use sai_theme::{Theme, space};
use sai_ui::{Icon, caret, icon};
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

/// How often the list is redrawn for time passing.
const TICK: Duration = Duration::from_secs(60);

/// The chat list's groups, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Pinned,
    Working,
    /// Its turn is over, and the user is likely to come back to it.
    YourMove,
    Earlier,
}

impl Group {
    fn name(self) -> &'static str {
        match self {
            Group::Pinned => "Pinned",
            Group::Working => "Working",
            Group::YourMove => "Your move",
            Group::Earlier => "Earlier",
        }
    }
}

/// What a chat's log and worktree say about it, read with the list.
#[derive(Clone, Default)]
struct ChatInfo {
    standing: Standing,
    /// Its worktree holds work that isn't merged.
    unmerged: bool,
}

fn group(c: &ChatSummary, info: &ChatInfo, status: Option<ChatStatus>, now: SystemTime) -> Group {
    if c.pinned {
        Group::Pinned
    } else if working(status) {
        Group::Working
    } else if status == Some(ChatStatus::Complete)
        || info.standing.open(c.active(), info.unmerged, now)
    {
        Group::YourMove
    } else {
        Group::Earlier
    }
}

/// Where a chat sorts in its group: by when the user last wrote in it, so
/// chats don't trade places as their agents work and finish.
fn place(c: &ChatSummary, info: &ChatInfo) -> SystemTime {
    info.standing.last_wrote.unwrap_or(c.modified)
}

/// Read what the list needs to know about `c`. Runs git for a chat with a
/// worktree, unless the chat is too old for the answer to matter.
fn chat_info(c: &ChatSummary) -> ChatInfo {
    let standing = standing::read(&c.path).unwrap_or_default();
    let recent = c.active().elapsed().map_or(true, |d| d < standing::HOLD);
    let unmerged = recent
        && standing
            .worktree
            .as_ref()
            .is_some_and(|w| chat_view::has_unmerged_work(&c.header.project, &w.path));
    ChatInfo { standing, unmerged }
}

/// `now`, `5m`, `2h`, `3d`.
fn age(t: SystemTime, now: SystemTime) -> String {
    match now.duration_since(t).map_or(0, |d| d.as_secs()) {
        0..60 => "now".into(),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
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
    /// By chat id.
    info: HashMap<String, ChatInfo>,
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
                .map(|c| {
                    let info = chat_info(&c);
                    (c, info)
                })
                .collect::<Vec<_>>()
        });
        self._chats_task = Some(cx.spawn(async move |this, cx| {
            let chats = task.await;
            let _ = this.update(cx, |this, cx| {
                this.chat_ui.info = chats
                    .iter()
                    .map(|(c, i)| (c.header.chat_id.clone(), i.clone()))
                    .collect();
                this.chats = chats.into_iter().map(|(c, _)| c).collect();
                cx.notify();
            });
        }));
    }

    /// Redraw the chat list now and then: chats cool with time alone.
    pub(super) fn tick_chats(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let there = this.update(cx, |this, cx| {
                    if this.sidebar_visible && this.sidebar == super::SidebarView::Chats {
                        cx.notify();
                    }
                });
                if there.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    pub(super) fn chat_list(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let now = SystemTime::now();
        let days = AppSettings::get(cx).chat.auto_archive_days;
        let none = ChatInfo::default();
        let (mut current, mut archived) = (Vec::new(), Vec::new());
        {
            let chat = self.chat.read(cx);
            for c in &self.chats {
                let status = chat.chat_status(&c.header.chat_id, cx);
                let info = self.chat_ui.info.get(&c.header.chat_id).unwrap_or(&none);
                // One at work is never out of sight.
                if c.archived(days, now) && !working(status) {
                    archived.push(c);
                } else {
                    current.push((group(c, info, status, now), Reverse(place(c, info)), c));
                }
            }
        }
        // Stable: `list` is already newest first.
        current.sort_by_key(|(g, at, _)| (*g, *at));
        let archived_count = archived.len();
        current.truncate(MAX_ROWS);
        archived.truncate(MAX_ROWS);
        let empty = current.is_empty();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut last = None;
        for (g, _, c) in current {
            if last.replace(g) != Some(g) {
                rows.push(
                    div()
                        .px(px(space::M))
                        .pt(px(if rows.is_empty() { 0. } else { space::M }))
                        .pb(px(space::XXS))
                        .child(label(t, g.name(), t.faint))
                        .into_any_element(),
                );
            }
            rows.push(self.chat_row(c, Some(g), t, cx));
        }
        let open = self.chat_ui.archived_open;
        let archived_rows: Vec<AnyElement> = archived
            .into_iter()
            .filter(|_| open)
            .map(|c| self.chat_row(c, None, t, cx))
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
                    .child(icon(t, Icon::Plus))
                    .child(label(t, "New chat", t.fg)),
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
                        .child(caret(t, open).text_color(t.faint))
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

    /// A chat's row in `group`; `None` for an archived one.
    fn chat_row(
        &self,
        c: &ChatSummary,
        group: Option<Group>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = c.header.chat_id.clone();
        let on = id == self.chat.read(cx).chat_id();
        let status = self.chat.read(cx).chat_status(&id, cx);
        let idle = !working(status);
        // Why it's still here, for one that isn't at work.
        let waits = self
            .chat_ui
            .info
            .get(&id)
            .filter(|_| idle && matches!(group, Some(Group::Pinned | Group::YourMove)))
            .and_then(|i| {
                if i.standing.asks {
                    Some("asked you")
                } else {
                    i.unmerged.then_some("not merged")
                }
            });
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
                    .text_color(match (on, group) {
                        (true, _) => t.fg,
                        (_, None) => t.faint,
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
                    }))
                    .children(waits.map(|w| div().flex_none().text_color(t.muted).child(w)))
                    .when(idle, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .ml_auto()
                                .child(age(c.active(), SystemTime::now())),
                        )
                    }),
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
        let pinned = c.pinned;
        out.push(Entry::Item(Item::new(
            if pinned { "Unpin" } else { "Pin" },
            Some({
                let id = id.clone();
                cm::on(&this, move |me: &mut Self, _, cx| {
                    me.pin_chat(&id, !pinned, cx)
                })
            }),
        )));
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

    /// Pin the chat, taking it out of the archive, or let it go.
    fn pin_chat(&mut self, id: &str, on: bool, cx: &mut Context<Self>) {
        let dir = sai_chat::log::chats_dir();
        if on {
            archive::revive(&dir, id);
        }
        if let Err(e) = standing::pin(&dir, id, on) {
            self.set_notice(format!("Couldn't change the chat's pin: {e}"), cx);
        }
        self.chats_changed(cx);
    }

    fn archive_chat(&mut self, id: &str, archived: bool, cx: &mut Context<Self>) {
        let dir = sai_chat::log::chats_dir();
        let mut done = archive::set(&dir, id, archived);
        if archived && done.is_ok() {
            done = standing::pin(&dir, id, false);
        }
        if let Err(e) = done {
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

    fn chat(modified: SystemTime) -> ChatSummary {
        ChatSummary {
            path: "/c/a.jsonl".into(),
            header: sai_chat::log::Header {
                chat_id: "a".into(),
                provider: "claude".into(),
                project: "/p".into(),
                created: 1,
                origin: None,
                approvals: None,
                model: None,
            },
            title: "a".into(),
            modified,
            mark: None,
            pinned: false,
        }
    }

    #[test]
    fn chats_go_where_they_stand() {
        let now = SystemTime::now();
        let old = now - Duration::from_secs(3600);
        let info = |wrote| ChatInfo {
            standing: Standing {
                wrote,
                last_wrote: Some(old),
                ..Default::default()
            },
            unmerged: false,
        };
        let c = chat(old);
        let at = |i: &ChatInfo, s| group(&c, i, s, now);
        assert_eq!(at(&info(1), None), Group::Earlier);
        assert_eq!(at(&info(5), None), Group::YourMove);
        // Finished out of view: there until it's been seen.
        assert_eq!(at(&info(1), Some(ChatStatus::Complete)), Group::YourMove);
        for s in [
            ChatStatus::Running,
            ChatStatus::Background,
            ChatStatus::NeedsYou,
        ] {
            assert_eq!(at(&info(1), Some(s)), Group::Working);
        }
        let merge = ChatInfo {
            unmerged: true,
            ..info(1)
        };
        assert_eq!(at(&merge, None), Group::YourMove);
        let pinned = ChatSummary {
            pinned: true,
            ..chat(old)
        };
        assert_eq!(group(&pinned, &info(1), None, now), Group::Pinned);
        // Its agent working on doesn't move a chat within its group.
        assert_eq!(place(&chat(now), &info(1)), old);
        assert!(Group::Pinned < Group::Working && Group::YourMove < Group::Earlier);
    }

    #[test]
    fn ages_are_short() {
        let now = SystemTime::now();
        let ago = |s| age(now - Duration::from_secs(s), now);
        assert_eq!(
            [ago(5), ago(300), ago(7300), ago(200_000)],
            ["now", "5m", "2h", "2d"]
        );
        assert_eq!(age(now + Duration::from_secs(9), now), "now");
    }
}
