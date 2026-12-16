//! A window's open workspaces. Each project is a [`Shell`]; the window shows
//! one at a time and the rest keep running (chats, terminals, unsaved
//! files) until closed, like sai's workspace switcher.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{
    App, AppContext, Context, Entity, EntityId, FocusHandle, Focusable, IntoElement, ParentElement,
    PromptLevel, Render, Styled, Subscription, Window, div,
};

use crate::shell::Shell;

/// What an open workspace is doing, for the switcher and title bar.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum WsState {
    Idle,
    /// A reply finished while you were in another workspace.
    Done,
    Busy,
    /// The agent is waiting on an approval.
    Approval,
}

pub struct Host {
    shells: Vec<Entity<Shell>>,
    active: usize,
    was_busy: HashMap<EntityId, bool>,
    done: HashSet<EntityId>,
    subs: HashMap<EntityId, Subscription>,
}

/// Open workspaces saved for the next launch.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Saved {
    workspaces: Vec<PathBuf>,
}

fn saved_path() -> PathBuf {
    sai_settings::data_dir().join("open-workspaces.json")
}

pub fn name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

impl Host {
    pub fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            shells: Vec::new(),
            active: 0,
            was_busy: HashMap::new(),
            done: HashSet::new(),
            subs: HashMap::new(),
        };
        this.add(root, window, cx);
        this
    }

    fn add(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let host = cx.weak_entity();
        let shell = cx.new(|cx| Shell::new(root, host, window, cx));
        let id = shell.entity_id();
        let chat = shell.read(cx).chat_view().clone();
        let sub = cx.observe(&chat, move |this, chat, cx| {
            let busy = chat.read(cx).busy();
            let was = this.was_busy.insert(id, busy).unwrap_or(false);
            if busy {
                this.done.remove(&id);
            } else if was && this.active_id() != Some(id) {
                this.done.insert(id);
            }
            cx.notify();
        });
        self.subs.insert(id, sub);
        self.shells.push(shell);
        self.shells.len() - 1
    }

    fn active_id(&self) -> Option<EntityId> {
        self.shells.get(self.active).map(|s| s.entity_id())
    }

    pub fn active_shell(&self) -> &Entity<Shell> {
        &self.shells[self.active]
    }

    pub fn shells(&self) -> &[Entity<Shell>] {
        &self.shells
    }

    pub fn state(&self, shell: &Entity<Shell>, cx: &App) -> WsState {
        let chat = shell.read(cx).chat_view().read(cx);
        if chat.needs_approval() {
            WsState::Approval
        } else if chat.busy() {
            WsState::Busy
        } else if self.done.contains(&shell.entity_id()) {
            WsState::Done
        } else {
            WsState::Idle
        }
    }

    pub fn position(&self, dir: &Path, cx: &App) -> Option<usize> {
        self.shells.iter().position(|s| s.read(cx).root == dir)
    }

    /// Show `dir`: its workspace if open here or in another window, else a
    /// new workspace in this window.
    pub fn open(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
        if let Some(ix) = self.position(&dir, cx) {
            self.activate(ix, window, cx);
            return;
        }
        let me = window.window_handle().window_id();
        if let Some((w, ix)) =
            crate::workspace::find_open(&dir, cx).filter(|(w, _)| w.window_id() != me)
        {
            let _ = w.update(cx, |host, window, cx| {
                host.activate(ix, window, cx);
                window.activate_window();
            });
            return;
        }
        let ix = self.add(dir, window, cx);
        self.activate(ix, window, cx);
    }

    pub fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shell) = self.shells.get(ix).cloned() else {
            return;
        };
        for (i, s) in self.shells.iter().enumerate() {
            if i != ix {
                s.update(cx, |s, cx| s.set_shown(false, window, cx));
            }
        }
        self.active = ix;
        self.done.remove(&shell.entity_id());
        shell.update(cx, |s, cx| s.set_shown(true, window, cx));
        let root = shell.read(cx).root.clone();
        window.set_window_title(&format!("{} — sai-rs", name(&root)));
        crate::workspace::remember(&root);
        self.save(cx);
        cx.notify();
    }

    pub fn cycle(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.shells.len() as isize;
        if n > 1 {
            let ix = (self.active as isize + delta).rem_euclid(n) as usize;
            self.activate(ix, window, cx);
        }
    }

    /// Close a workspace, asking first if that drops unsaved files or a
    /// running chat. Closing the last one closes the window.
    pub fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shell) = self.shells.get(ix).cloned() else {
            return;
        };
        let (dirty, busy, root) = {
            let s = shell.read(cx);
            (
                s.is_dirty(cx),
                s.chat_view().read(cx).busy(),
                s.root.clone(),
            )
        };
        if !(dirty || busy) {
            self.remove(ix, window, cx);
            return;
        }
        let detail = match (dirty, busy) {
            (true, true) => "Unsaved changes will be lost and the running chat stopped.",
            (true, false) => "Unsaved changes will be lost.",
            _ => "The running chat will be stopped. Its history is kept.",
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Close {}?", name(&root)),
            Some(detail),
            &["Close", "Cancel"],
            cx,
        );
        let id = shell.entity_id();
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(ix) = this.shells.iter().position(|s| s.entity_id() == id) {
                        this.remove(ix, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn remove(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.shells.len() <= 1 {
            window.remove_window();
            return;
        }
        let shell = self.shells.remove(ix);
        shell.update(cx, |s, cx| s.set_shown(false, window, cx));
        let id = shell.entity_id();
        self.subs.remove(&id);
        self.was_busy.remove(&id);
        self.done.remove(&id);
        let next = if ix < self.active || self.active >= self.shells.len() {
            self.active.saturating_sub(1)
        } else {
            self.active
        };
        self.active = next.min(self.shells.len() - 1);
        self.activate(self.active, window, cx);
    }

    fn save(&self, cx: &App) {
        let saved = Saved {
            workspaces: self
                .shells
                .iter()
                .map(|s| s.read(cx).root.clone())
                .collect(),
        };
        if let Ok(json) = serde_json::to_vec_pretty(&saved) {
            let _ = sai_settings::write_atomic(&saved_path(), &json);
        }
    }

    /// Reopen the workspaces that were open last time, behind this one.
    pub fn restore_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = std::fs::read(saved_path())
            .ok()
            .and_then(|b| serde_json::from_slice::<Saved>(&b).ok())
        else {
            return;
        };
        // The window opened on the last active project; keep it in front.
        let current = self.active_shell().read(cx).root.clone();
        for dir in saved.workspaces {
            if dir.is_dir() && self.position(&dir, cx).is_none() {
                let ix = self.add(dir, window, cx);
                self.shells[ix].update(cx, |s, cx| s.set_shown(false, window, cx));
            }
        }
        let ix = self.position(&current, cx).unwrap_or(0);
        self.activate(ix, window, cx);
    }
}

impl Focusable for Host {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.active_shell().read(cx).focus_handle(cx)
    }
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.active_shell().clone())
    }
}
