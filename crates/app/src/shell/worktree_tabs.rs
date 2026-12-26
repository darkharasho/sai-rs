//! Tabs and actions for a chat's worktree: its diffs, and closing its tabs
//! when it's merged or discarded.

use std::path::{Path, PathBuf};

use gpui::{App, Context, Entity, PromptLevel, Window, prelude::*};

use crate::{
    actions::*,
    chat_view::{ChatView, WorktreeAction},
    diff_view::DiffView,
    editor_view::Editor,
    palette::Command,
};

use super::{Shell, Tab, pickers::PickerKind};

impl Shell {
    /// A chat worktree's file against the commit the chat branched from.
    pub(super) fn open_diff_against(
        &mut self,
        root: PathBuf,
        path: PathBuf,
        base: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (ix, tab) in self.tabs.iter().enumerate() {
            if let Tab::Diff(d) = tab
                && d.read(cx).path == path
                && d.read(cx).base().is_some()
            {
                d.update(cx, |d, cx| d.set_base(base, cx));
                self.activate(ix, window, cx);
                return;
            }
        }
        let view = cx.new(|cx| DiffView::against(root, path, base, cx));
        self.tabs.push(Tab::Diff(view));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
    }

    /// An editor tab inside `dir` has unsaved edits (symlinked spellings
    /// of the same folder count).
    pub(super) fn dirty_under(&self, dir: &Path, cx: &App) -> bool {
        let under = crate::chat_worktree::under(dir);
        self.tabs.iter().any(|t| {
            matches!(t, Tab::Editor(e)
                if e.read(cx).is_dirty() && e.read(cx).path().is_some_and(&under))
        })
    }

    /// A chat worktree was merged or discarded: close its clean editor tabs,
    /// image tabs and diff tabs. After a merge, a file's tab is swapped for the
    /// same file in the main checkout (`main`) when that exists.
    pub(super) fn close_worktree_tabs(
        &mut self,
        dir: &Path,
        main: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let under = crate::chat_worktree::under(dir);
        let active = self.active;
        // Every file already open (before any swap), plus the ones swapped
        // in below, so a main-checkout file is never opened twice.
        let mut open_paths: Vec<PathBuf> = self.tabs.iter().filter_map(|t| t.path(cx)).collect();
        let mut kept: Vec<Tab> = Vec::with_capacity(self.tabs.len());
        let mut new_active = None;
        let mut changed = false;
        for (ix, tab) in std::mem::take(&mut self.tabs).into_iter().enumerate() {
            let replace = match &tab {
                Tab::Editor(e) if !e.read(cx).is_dirty() => {
                    e.read(cx).path().filter(|p| under(p)).map(|p| {
                        main.and_then(|m| crate::chat_worktree::relocate(p, dir, m))
                            .filter(|m| m.is_file())
                    })
                }
                Tab::Image(i) => i.read(cx).path().filter(|p| under(p)).map(|p| {
                    main.and_then(|m| crate::chat_worktree::relocate(p, dir, m))
                        .filter(|m| m.is_file())
                }),
                Tab::Diff(d) if under(d.read(cx).root()) => Some(None),
                _ => None,
            };
            let tab = match replace {
                None => Some(tab),
                Some(to) => {
                    changed = true;
                    let open = to.filter(|to| {
                        !open_paths
                            .iter()
                            .any(|p| crate::editor_view::same_file(p, to))
                    });
                    if let Some(to) = &open {
                        open_paths.push(to.clone());
                    }
                    match open {
                        Some(to) if matches!(tab, Tab::Image(_)) => Some(self.image_tab(to, cx)),
                        open => {
                            open.and_then(|to| sai_buffer::Buffer::open(&to).ok())
                                .map(|buffer| {
                                    let editor = cx.new(|cx| Editor::new(buffer, false, cx));
                                    cx.observe(&editor, |_, _, cx| cx.notify()).detach();
                                    Tab::Editor(editor)
                                })
                        }
                    }
                }
            };
            if let Some(tab) = tab {
                if ix <= active {
                    new_active = Some(kept.len());
                }
                kept.push(tab);
            }
        }
        self.tabs = kept;
        if !changed {
            return;
        }
        if self.tabs.is_empty() {
            self.active = 0;
            window.focus(&self.focus, cx);
        } else {
            let a = new_active.unwrap_or(0).min(self.tabs.len() - 1);
            self.activate(a, window, cx);
        }
        cx.notify();
    }

    /// DIFF / MERGE / DISCARD from the chat's worktree card.
    pub(super) fn worktree_action(
        &mut self,
        chat: Entity<ChatView>,
        action: WorktreeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let c = chat.read(cx);
        let Some(dir) = c.worktree_dir(cx).map(Path::to_path_buf) else {
            return;
        };
        let label = c.branch_label();
        let branch = c.worktree_branch(cx).unwrap_or_default().to_string();
        let chat_id = c.chat_id().to_string();
        if action == WorktreeAction::Diff {
            let Some(work) = c.work().cloned() else {
                return;
            };
            let items = work
                .files
                .iter()
                .map(|f| Command {
                    action: Box::new(QuickOpen),
                    title: f.clone().into(),
                    id: "".into(),
                    keys: None,
                })
                .collect();
            self.open_picker(
                items,
                "Show changes in…",
                PickerKind::WorktreeFiles(dir, work.base, work.files),
                window,
                cx,
            );
            return;
        }
        let unsaved = format!("Save or revert your edits in {label} first.");
        if self.dirty_under(&dir, cx) {
            chat.update(cx, |c, cx| c.notice(unsaved, cx));
            return;
        }
        if action == WorktreeAction::Merge {
            chat.update(cx, |c, cx| c.merge(cx));
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Discard this chat's changes?",
            Some(&format!(
                "Deletes branch {branch} and its worktree. This can't be undone."
            )),
            &["Discard", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let Ok(0) = answer.await else { return };
            let _ = this.update(cx, |this, cx| {
                // The user may have switched chats or edited while asked.
                if chat.read(cx).chat_id() != chat_id {
                    return;
                }
                if this.dirty_under(&dir, cx) {
                    chat.update(cx, |c, cx| c.notice(unsaved, cx));
                    return;
                }
                chat.update(cx, |c, cx| c.discard(cx));
            });
        })
        .detach();
    }
}
