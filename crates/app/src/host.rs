//! A window's open workspaces. Each project is a [`Shell`]; the window shows
//! one at a time and the rest keep running (chats, terminals, unsaved
//! files) until closed, like sai's workspace switcher.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{
    AnyWindowHandle, App, AppContext, AsyncApp, Context, Entity, EntityId, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ParentElement, PromptLevel, Render, SharedString, Styled,
    Subscription, Window, WindowHandle, div,
};

use crate::editor_view::Editor;
use crate::project_model::{ChatLoss, Holding, Projects, chats_lost, unsaved_device_files};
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
    window: AnyWindowHandle,
    /// The user already agreed to close; don't ask again.
    closing: bool,
}

/// What closing some workspaces would throw away.
#[derive(Default)]
struct Loss {
    /// Titles of tabs with unsaved changes.
    files: Vec<SharedString>,
    /// Live chats that would stop.
    chats: ChatLoss,
    /// Quitting, and they resume when sai-rs starts again.
    resumes: bool,
}

impl Loss {
    /// Closing `shells` while the app keeps running: their unsaved files,
    /// and the live chats nothing else (another window, a paired device)
    /// holds.
    fn of<'a>(shells: impl IntoIterator<Item = &'a Entity<Shell>>, cx: &App) -> Self {
        let mut loss = Loss::default();
        let mut held = Holding::new();
        for s in shells {
            let s = s.read(cx);
            loss.files.extend(s.unsaved(cx));
            let (model, ids) = s.chat_view().read(cx).held_chats();
            for id in ids {
                *held.entry((model.entity_id(), id)).or_default() += 1;
            }
        }
        loss.chats = chats_lost(Some(&held), cx);
        loss
    }

    /// Quitting: `shells`' unsaved files, the unsaved edits paired devices
    /// left that no tab shows (kept by the projects), and every live chat
    /// in the app, those only a paired device holds too (link stops with
    /// the app).
    fn quitting<'a>(shells: impl IntoIterator<Item = &'a Entity<Shell>>, cx: &App) -> Self {
        let mut loss = Loss::default();
        for s in shells {
            loss.files.extend(s.read(cx).unsaved(cx));
        }
        loss.files
            .extend(unsaved_device_files(cx).into_iter().map(SharedString::from));
        loss.chats = chats_lost(None, cx);
        loss.resumes = crate::resume::will_resume(cx);
        loss
    }

    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.chats.chats == 0
    }

    fn detail(&self) -> String {
        let mut parts = Vec::new();
        if !self.files.is_empty() {
            let mut names: Vec<&str> = self.files.iter().take(5).map(|f| f.as_ref()).collect();
            if self.files.len() > 5 {
                names.push("…");
            }
            parts.push(format!("Unsaved changes: {}.", names.join(", ")));
        }
        if let Some(line) = chats_line(self.chats, self.resumes) {
            parts.push(line);
        }
        parts.join("\n")
    }
}

/// "2 running chats will be stopped, including 1 a paired device
/// started. Their history is kept."
fn chats_line(c: ChatLoss, resumes: bool) -> Option<String> {
    let remote = match c.remote {
        0 => String::new(),
        1 if c.chats == 1 => " a paired device started".into(),
        n if n == c.chats => " paired devices started".into(),
        1 => ", including 1 a paired device started,".into(),
        n => format!(", including {n} paired devices started,"),
    };
    Some(match (c.chats, resumes) {
        (0, _) => return None,
        (1, false) => format!("A running chat{remote} will be stopped. Its history is kept."),
        (n, false) => format!("{n} running chats{remote} will be stopped. Their history is kept."),
        (1, true) => format!(
            "A running chat{remote} will pause and pick up where it left off when sai-rs starts again."
        ),
        (n, true) => format!(
            "{n} running chats{remote} will pause and pick up where they left off when sai-rs starts again."
        ),
    })
}

#[derive(PartialEq, Eq)]
enum Answer {
    /// Save the files, then go ahead.
    Save,
    /// Go ahead without saving.
    Discard,
    Cancel,
}

/// Ask whether to go ahead with closing (`go` names the button: "Close",
/// "Quit"…). With unsaved files the choices are Save, Don't Save, Cancel.
fn ask(
    loss: &Loss,
    title: &str,
    go: &str,
    window: &mut Window,
    cx: &mut App,
) -> impl std::future::Future<Output = Answer> + use<> {
    let with_files = !loss.files.is_empty();
    let save = format!("Save and {go}");
    let buttons: Vec<&str> = if with_files {
        vec![&save, "Don't Save", "Cancel"]
    } else {
        vec![go, "Cancel"]
    };
    let answer = window.prompt(
        PromptLevel::Warning,
        title,
        Some(&loss.detail()),
        &buttons,
        cx,
    );
    async move {
        match (answer.await, with_files) {
            (Ok(0), true) => Answer::Save,
            (Ok(1), true) | (Ok(0), false) => Answer::Discard,
            _ => Answer::Cancel,
        }
    }
}

/// Every window's workspaces.
fn hosts(cx: &App) -> Vec<WindowHandle<Host>> {
    cx.windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Host>())
        .collect()
}

/// Quit the app, first asking about unsaved files and running chats in
/// every window, then saving each workspace's session. `then` does the
/// quitting (or restarts into an update).
pub fn quit(cx: &mut App, then: impl FnOnce(&mut App) + 'static) {
    quit_as("Quit", cx, then);
}

/// [`quit`], called `verb` ("Restart") in its questions.
pub fn quit_as(verb: &'static str, cx: &mut App, then: impl FnOnce(&mut App) + 'static) {
    // Actions arrive mid window update, when that window's workspaces
    // can't be read; look once it's done.
    cx.defer(move |cx| quit_now(verb, cx, then));
}

fn quit_now(verb: &'static str, cx: &mut App, then: impl FnOnce(&mut App) + 'static) {
    if crate::pause::active(cx) {
        crate::pause::ask(cx);
        return;
    }
    let all = hosts(cx);
    let shells: Vec<Entity<Shell>> = all
        .iter()
        .filter_map(|h| h.read(cx).ok().map(|h| h.shells.clone()))
        .flatten()
        .collect();
    let mut loss = Loss::quitting(&shells, cx);
    if loss.is_empty() {
        finish_quit(&all, cx);
        then(cx);
        return;
    }
    let target = cx
        .active_window()
        .and_then(|w| w.downcast::<Host>())
        .or_else(|| all.first().copied());
    let Some(target) = target else {
        then(cx);
        return;
    };
    let title = format!("{verb} sai-rs?");
    // Chats that resume can pause first; files are asked about before that.
    let chats = loss.resumes && loss.chats.chats > 0;
    let chats = chats.then(|| std::mem::take(&mut loss.chats));
    cx.spawn(async move |cx| {
        let mut discard = false;
        if !loss.is_empty() {
            let Some(d) = ask_files(&loss, &title, verb, &shells, target, cx).await else {
                return;
            };
            discard = d;
        }
        if let Some(chats) = chats {
            let Ok(answer) = target.update(cx, |_, window, cx| {
                window.activate_window();
                ask_chats(chats, &title, verb, window, cx)
            }) else {
                return;
            };
            match answer.await {
                Some(0) => {
                    let ready = cx.update(|cx| crate::pause::wait(verb, cx));
                    if !ready.await {
                        return;
                    }
                    // Edited while the chats paused.
                    let mut loss = cx.update(|cx| quitting_now(cx));
                    loss.chats = ChatLoss::default();
                    if !discard
                        && !loss.is_empty()
                        && ask_files(&loss, &title, verb, &shells, target, cx)
                            .await
                            .is_none()
                    {
                        cx.update(crate::pause::call_off);
                        return;
                    }
                }
                Some(1) => {}
                _ => return,
            }
        }
        cx.update(|cx| {
            finish_quit(&hosts(cx), cx);
            then(cx);
        });
    })
    .detach();
}

/// Ask about `loss`, and save or not. `None` to stay; else whether files
/// were left unsaved on purpose.
async fn ask_files(
    loss: &Loss,
    title: &str,
    verb: &'static str,
    shells: &[Entity<Shell>],
    target: WindowHandle<Host>,
    cx: &mut AsyncApp,
) -> Option<bool> {
    let answer = target
        .update(cx, |_, window, cx| {
            window.activate_window();
            ask(loss, title, verb, window, cx)
        })
        .ok()?
        .await;
    let discard = answer == Answer::Discard;
    settle(answer, shells, verb, target.into(), cx)
        .await
        .then_some(discard)
}

/// Whether working chats pause first (0), are cut off (1) or it's off.
fn ask_chats(
    chats: ChatLoss,
    title: &str,
    verb: &str,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = Option<usize>> + use<> {
    let n = chats.chats;
    let detail = format!(
        "{} working. {} can first be asked to stop at a safe point, which may take a few minutes. Either way {} when sai-rs starts again.",
        if n == 1 {
            "A chat is".into()
        } else {
            format!("{n} chats are")
        },
        if n == 1 { "It" } else { "They" },
        if n == 1 {
            "it carries on"
        } else {
            "they carry on"
        },
    );
    let (pause, now) = (format!("Pause, Then {verb}"), format!("{verb} Now"));
    let answer = window.prompt(
        PromptLevel::Warning,
        title,
        Some(&detail),
        &[&pause, &now, "Cancel"],
        cx,
    );
    async move { answer.await.ok() }
}

fn quitting_now(cx: &App) -> Loss {
    let shells: Vec<Entity<Shell>> = hosts(cx)
        .iter()
        .filter_map(|h| h.read(cx).ok().map(|h| h.shells.clone()))
        .flatten()
        .collect();
    Loss::quitting(&shells, cx)
}

/// What quitting now would lose or interrupt, in a few words.
pub fn would_lose(cx: &App) -> Option<String> {
    if crate::pause::active(cx) {
        return Some("chats are pausing for a restart".into());
    }
    let loss = quitting_now(cx);
    match (loss.chats.chats, loss.files.is_empty()) {
        (0, true) => None,
        (0, false) => Some("it has unsaved files".into()),
        (1, _) => Some("a chat is working".into()),
        (n, _) => Some(format!("{n} chats are working")),
    }
}

/// [`quit`] with nobody there to ask: only when nothing would be lost.
/// Not from inside a window's update.
pub fn quit_unasked(
    cx: &mut App,
    then: impl FnOnce(&mut App) -> Result<(), String>,
) -> Result<(), String> {
    if let Some(why) = would_lose(cx) {
        return Err(why);
    }
    finish_quit(&hosts(cx), cx);
    then(cx)
}

/// The files a save couldn't write.
#[derive(Default)]
struct Unsaved {
    /// "notes.md: its folder is gone", one per file.
    lines: Vec<String>,
    /// The first one open in a tab.
    tab: Option<(Entity<Shell>, Entity<Editor>)>,
}

/// Save every unsaved file in `shells`, and the unsaved edits paired
/// devices left.
fn save_all(shells: &[Entity<Shell>], cx: &mut App) -> Unsaved {
    let mut out = Unsaved::default();
    for s in shells {
        for (editor, line) in s.update(cx, |s, cx| s.save_all(cx)) {
            out.lines.push(line);
            out.tab.get_or_insert_with(|| (s.clone(), editor));
        }
    }
    for name in Projects::list(cx)
        .into_iter()
        .flat_map(|m| m.update(cx, |m, _| m.save_buffers()))
        .collect::<Vec<_>>()
    {
        out.lines.push(format!(
            "{name}: edits from a paired device couldn't be saved"
        ));
    }
    out
}

/// Carry out the user's `answer`: whether to go ahead. When Save can't
/// write every file, says which and why in `window`, and asks again.
async fn settle(
    answer: Answer,
    shells: &[Entity<Shell>],
    go: &str,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> bool {
    match answer {
        Answer::Cancel => return false,
        Answer::Discard => return true,
        Answer::Save => {}
    }
    let left = cx.update(|cx| save_all(shells, cx));
    if left.lines.is_empty() {
        return true;
    }
    let mut detail = left.lines.iter().take(5).cloned().collect::<Vec<_>>();
    if left.lines.len() > 5 {
        detail.push(format!("and {} more", left.lines.len() - 5));
    }
    let title = match left.lines.len() {
        1 => "Couldn't save a file".to_string(),
        n => format!("Couldn't save {n} files"),
    };
    let anyway = format!("{go} Without Saving");
    // The first button is Enter's: never the one that loses edits.
    let buttons: Vec<&str> = match left.tab {
        Some(_) => vec!["Show File", &anyway, "Cancel"],
        None => vec!["Cancel", &anyway],
    };
    let Ok(answer) = window.update(cx, |_, window, cx| {
        window.prompt(
            PromptLevel::Warning,
            &title,
            Some(&detail.join("\n")),
            &buttons,
            cx,
        )
    }) else {
        return false;
    };
    match answer.await {
        Ok(1) => true,
        Ok(0) => {
            if let Some((shell, editor)) = left.tab {
                cx.update(|cx| show_file(&shell, &editor, cx));
            }
            false
        }
        _ => false,
    }
}

/// Bring a file's window, workspace and tab to the front.
fn show_file(shell: &Entity<Shell>, editor: &Entity<Editor>, cx: &mut App) {
    for h in hosts(cx) {
        let _ = h.update(cx, |h, window, cx| {
            let Some(ix) = h.shells.iter().position(|s| s == shell) else {
                return;
            };
            window.activate_window();
            h.activate(ix, window, cx);
            shell.update(cx, |s, cx| s.show_editor(editor, window, cx));
        });
    }
}

fn finish_quit(all: &[WindowHandle<Host>], cx: &mut App) {
    // Before anything stops: the chats working now resume next start.
    crate::resume::freeze(cx);
    // A new version starting now must not hand itself to this one.
    crate::tray::shutdown(cx);
    for h in all {
        let _ = h.update(cx, |h, _, cx| {
            for s in h.shells.clone() {
                s.update(cx, |s, cx| s.save_session_now(cx));
            }
        });
    }
    // With no window open (in the tray), the last one saved the list.
    if !all.is_empty() {
        save_open(None, None, cx);
    }
}

/// Write the workspaces open in every window for the next launch: `first`,
/// then those of every other window but `skip` (the active one first). Each
/// window is kept separate so it comes back as a window. A window in the
/// middle of an update can't be read; it passes its own workspaces as `first`.
fn save_open(first: Option<SavedWindow>, skip: Option<AnyWindowHandle>, cx: &App) {
    let mut windows: Vec<SavedWindow> = first.into_iter().collect();
    let mut all = hosts(cx);
    if let Some(active) = cx.active_window() {
        all.sort_by_key(|h| AnyWindowHandle::from(*h) != active);
    }
    for h in all {
        if Some(AnyWindowHandle::from(h)) == skip {
            continue;
        }
        let Ok(host) = h.read(cx) else { continue };
        windows.push(host.snapshot(cx));
    }
    windows.retain(|w| !w.workspaces.is_empty());
    let saved = Saved {
        windows,
        workspaces: Vec::new(),
    };
    if let Ok(json) = serde_json::to_vec_pretty(&saved) {
        let _ = sai_settings::write_atomic(&saved_path(), &json);
    }
}

/// Close `window` the way its ✕ does, asking first if needed.
pub fn close_window(window: &mut Window, cx: &mut App) {
    let Some(Some(host)) = window.root::<Host>() else {
        window.remove_window();
        return;
    };
    if host.update(cx, |h, cx| h.request_close(window, cx)) {
        window.remove_window();
    }
}

/// One window's workspaces, saved for the next launch.
#[derive(serde::Serialize, serde::Deserialize, Default, Clone)]
pub struct SavedWindow {
    pub workspaces: Vec<PathBuf>,
    #[serde(default)]
    pub active: usize,
}

/// Every window's open workspaces, saved for the next launch.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Saved {
    #[serde(default)]
    windows: Vec<SavedWindow>,
    /// The flat, one-window-per-launch format written by builds up to 0.3.1.
    /// Still read so state from an older build carries over.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    workspaces: Vec<PathBuf>,
}

fn saved_path() -> PathBuf {
    crate::session::state_dir().join("open-workspaces.json")
}

/// Last launch's windows. Read once before the first window opens, because
/// opening one saves over the file.
pub struct SavedAtLaunch(pub Vec<SavedWindow>);
impl gpui::Global for SavedAtLaunch {}

/// Read the saved windows, dropping workspaces that no longer name a project.
pub fn saved_windows() -> Vec<SavedWindow> {
    let Some(saved) = std::fs::read(saved_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Saved>(&b).ok())
    else {
        return Vec::new();
    };
    let mut windows = saved.windows;
    if windows.is_empty() && !saved.workspaces.is_empty() {
        windows.push(SavedWindow {
            workspaces: saved.workspaces,
            active: 0,
        });
    }
    for w in &mut windows {
        w.workspaces.retain(|p| crate::workspace::usable_root(p));
        w.active = w.active.min(w.workspaces.len().saturating_sub(1));
    }
    windows.retain(|w| !w.workspaces.is_empty());
    windows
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
            window: window.window_handle(),
            closing: false,
        };
        this.add(root, window, cx);
        // The OS close button and window-manager close come through here.
        let host = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            host.update(cx, |h, cx| h.request_close(window, cx))
                .unwrap_or(true)
        });
        this
    }

    /// Whether the window can close now. If closing would lose unsaved
    /// files or stop a chat this asks first, returns false, and closes the
    /// window itself once the user agrees.
    pub fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.closing {
            return true;
        }
        let loss = self.loss_closing(&self.shells, cx);
        if loss.is_empty() {
            self.before_close(cx);
            return true;
        }
        let answer = ask(&loss, "Close this window?", "Close", window, cx);
        let (shells, handle) = (self.shells.clone(), self.window);
        cx.spawn_in(window, async move |this, cx| {
            if !settle(answer.await, &shells, "Close", handle, cx).await {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.before_close(cx);
                window.remove_window();
            });
        })
        .detach();
        false
    }

    /// What closing `shells` of this window loses. When that closes the
    /// last window, the app quits, so it's a quit's loss.
    fn loss_closing(&self, shells: &[Entity<Shell>], cx: &App) -> Loss {
        // Closing to the tray: chats keep running, sai-rs keeps going.
        if crate::tray::active(cx) {
            let mut loss = Loss::of(shells, cx);
            loss.chats = ChatLoss::default();
            return loss;
        }
        let me = self.window;
        let last_window = !hosts(cx)
            .into_iter()
            .any(|h| AnyWindowHandle::from(h) != me);
        if last_window && shells.len() >= self.shells.len() {
            Loss::quitting(shells, cx)
        } else {
            Loss::of(shells, cx)
        }
    }

    /// Save sessions and the open-workspace list before the window goes.
    fn before_close(&mut self, cx: &mut Context<Self>) {
        self.closing = true;
        let tray = crate::tray::active(cx);
        if tray {
            // Its chats keep working with no window showing them.
            crate::resume::hold_live(cx);
        }
        for s in self.shells.clone() {
            s.update(cx, |s, cx| s.save_session_now(cx));
        }
        // The last window closing quits the app: keep its workspaces for
        // next time. Otherwise they're closed, so leave them out.
        let me = self.window;
        let others = hosts(cx)
            .into_iter()
            .any(|h| AnyWindowHandle::from(h) != me);
        if !others && !tray {
            crate::resume::freeze(cx);
        }
        self.save_with(others.then_some(me), cx);
    }

    fn add(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let host = cx.weak_entity();
        let shell = cx.new(|cx| Shell::new(root, host, window, cx));
        let id = shell.entity_id();
        let chat = shell.read(cx).chat_view().clone();
        let sub = cx.observe(&chat, move |this, chat, cx| {
            let busy = chat.read(cx).busy(cx);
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
        if chat.needs_approval(cx) {
            WsState::Approval
        } else if chat.busy(cx) {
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
        let loss = self.loss_closing(std::slice::from_ref(&shell), cx);
        if loss.is_empty() {
            self.remove(ix, window, cx);
            return;
        }
        let root = shell.read(cx).root.clone();
        let answer = ask(
            &loss,
            &format!("Close {}?", name(&root)),
            "Close",
            window,
            cx,
        );
        let (id, handle) = (shell.entity_id(), self.window);
        cx.spawn_in(window, async move |this, cx| {
            if !settle(answer.await, &[shell], "Close", handle, cx).await {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(ix) = this.shells.iter().position(|s| s.entity_id() == id) {
                    if this.shells.len() <= 1 {
                        // The window goes with it; that's agreed to already.
                        this.before_close(cx);
                    }
                    this.remove(ix, window, cx);
                }
            });
        })
        .detach();
    }

    fn remove(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.shells.len() <= 1 {
            if !self.closing {
                self.before_close(cx);
            }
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

    /// Save the workspaces open in every window (this one's first).
    fn save(&self, cx: &App) {
        self.save_with(None, cx);
    }

    fn snapshot(&self, cx: &App) -> SavedWindow {
        SavedWindow {
            workspaces: self
                .shells
                .iter()
                .map(|s| s.read(cx).root.clone())
                .collect(),
            active: self.active,
        }
    }

    /// [`save_open`] from inside this host's update. `skip` set to this
    /// window leaves its workspaces out.
    fn save_with(&self, skip: Option<AnyWindowHandle>, cx: &App) {
        let own = (skip != Some(self.window)).then(|| self.snapshot(cx));
        save_open(own, Some(self.window), cx);
    }

    /// Open `dirs` as this window's workspaces, skipping any already here, and
    /// show the one at `active`.
    pub fn fill(
        &mut self,
        dirs: &[PathBuf],
        active: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let show = dirs.get(active).cloned();
        for dir in dirs {
            if self.position(dir, cx).is_none() {
                let ix = self.add(dir.clone(), window, cx);
                self.shells[ix].update(cx, |s, cx| s.set_shown(false, window, cx));
            }
        }
        let ix = show
            .and_then(|d| self.position(&d, cx))
            .unwrap_or(self.active);
        self.activate(ix, window, cx);
    }

    /// Reopen the rest of the window this project was last open in, behind it.
    /// The other saved windows come back via [`crate::workspace::restore_windows`].
    pub fn restore_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.active_shell().read(cx).root.clone();
        let Some(mine) = cx
            .try_global::<SavedAtLaunch>()
            .and_then(|s| s.0.iter().find(|w| w.workspaces.contains(&current)))
            .cloned()
        else {
            return;
        };
        // The window opened on the last active project; keep it in front.
        let ix = mine
            .workspaces
            .iter()
            .position(|p| p == &current)
            .unwrap_or(mine.active);
        self.fill(&mine.workspaces, ix, window, cx);
    }
}

impl Focusable for Host {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.active_shell().read(cx).focus_handle(cx)
    }
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // Someone is here (see `unattended`).
        div()
            .size_full()
            .on_mouse_move(|_, _, _| crate::unattended::touch())
            .on_scroll(|_, _, _| crate::unattended::touch())
            .capture_any_mouse_down(|_, _, _| crate::unattended::touch())
            .capture_key_down(|_, _, _| crate::unattended::touch())
            .child(self.active_shell().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unsaved edits a paired device left in a kept buffer count as an
    /// unsaved file when quitting (not when one window closes: the app
    /// keeps them).
    #[gpui::test]
    fn quit_prompt_counts_dirty_held_buffers(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let file = root.join("notes.txt");
        std::fs::write(&file, "one\n").unwrap();
        let model = cx.new(|_| crate::project_model::ProjectModel::new(root.clone()));
        cx.update(|cx| {
            cx.set_global(Projects::default());
            Projects::insert(model.clone(), cx);
        });
        let quit = |cx: &mut gpui::TestAppContext| {
            cx.update(|cx| {
                let l = Loss::quitting(&[], cx);
                (l.is_empty(), l.detail())
            })
        };
        assert_eq!(quit(cx), (true, String::new()));
        model.update(cx, |m, _| {
            let b = sai_buffer::Buffer::open(&file).unwrap();
            m.add_buffer(file.clone(), b, crate::editor_view::disk_stamp(&file));
            assert!(m.unsaved_buffers().is_empty(), "clean: nothing to lose");
            let h = m.held_buffer_mut(&file).unwrap();
            h.buffer.insert(3, " two");
            h.origin = Some("Pixel 9".into());
        });
        assert_eq!(
            quit(cx),
            (
                false,
                "Unsaved changes: notes.txt (from Pixel 9).".to_string()
            )
        );
        // Save and Quit saves them.
        cx.update(|cx| assert!(save_all(&[], cx).lines.is_empty()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one two\n");
        assert_eq!(quit(cx), (true, String::new()));
    }

    /// Save and Quit with a file that can't be saved says so, and quits
    /// only when told to go without it.
    #[gpui::test]
    fn quitting_with_a_file_that_cant_be_saved_asks(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        for d in ["gone", "kept"] {
            std::fs::create_dir(root.join(d)).unwrap();
        }
        let (gone, kept) = (root.join("gone/plan.md"), root.join("kept/notes.md"));
        std::fs::write(&gone, "one\n").unwrap();
        std::fs::write(&kept, "one\n").unwrap();
        cx.update(|cx| {
            cx.set_global(sai_theme::Theme::dark());
            cx.set_global(crate::app_settings::AppSettings {
                file: sai_settings::SettingsFile::load(root.join("settings.toml")),
                keymap_errors: Vec::new(),
            });
            cx.set_global(Projects::default());
        });
        let window = {
            let root = root.clone();
            cx.add_window(move |window, cx| Host::new(root, window, cx))
        };
        let editors: Vec<Entity<Editor>> = [&gone, &kept]
            .into_iter()
            .map(|f| {
                let e = window
                    .update(cx, |h, window, cx| {
                        let e = cx.new(|cx| Editor::open(f.clone(), cx));
                        h.active_shell()
                            .clone()
                            .update(cx, |s, cx| s.add_editor(e.clone(), window, cx));
                        e
                    })
                    .unwrap();
                cx.run_until_parked();
                e.update(cx, |e, cx| e.edit_for_test(0..0, "two ", cx));
                e
            })
            .collect();
        std::fs::remove_dir_all(root.join("gone")).unwrap();

        let ask = |cx: &mut gpui::TestAppContext| {
            let quit = std::rc::Rc::new(std::cell::Cell::new(false));
            let q = quit.clone();
            let shells = window.read_with(cx, |h, _| h.shells.clone()).unwrap();
            cx.update(|cx| {
                cx.spawn(async move |cx| {
                    q.set(settle(Answer::Save, &shells, "Quit", window.into(), cx).await)
                })
                .detach()
            });
            cx.run_until_parked();
            assert_eq!(
                cx.pending_prompt(),
                Some((
                    "Couldn't save a file".into(),
                    "plan.md: its folder is gone".into()
                ))
            );
            quit
        };
        let quit = ask(cx);
        // The other file was saved.
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "two one\n");
        cx.simulate_prompt_answer("Show File");
        cx.run_until_parked();
        assert!(!quit.get());
        let front = window
            .update(cx, |_, window, cx| {
                editors[0].read(cx).focus_handle(cx).is_focused(window)
            })
            .unwrap();
        assert!(front, "the unsaved file is in front");

        let quit = ask(cx);
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(!quit.get());
        let quit = ask(cx);
        cx.simulate_prompt_answer("Quit Without Saving");
        cx.run_until_parked();
        assert!(quit.get());
    }

    #[test]
    fn chats_line_names_device_started_chats() {
        let l = |chats, remote| chats_line(ChatLoss { chats, remote }, false);
        assert_eq!(l(0, 0), None);
        assert_eq!(
            l(1, 0).unwrap(),
            "A running chat will be stopped. Its history is kept."
        );
        assert_eq!(
            l(1, 1).unwrap(),
            "A running chat a paired device started will be stopped. Its history is kept."
        );
        assert_eq!(
            l(2, 2).unwrap(),
            "2 running chats paired devices started will be stopped. Their history is kept."
        );
        assert_eq!(
            l(3, 1).unwrap(),
            "3 running chats, including 1 a paired device started, will be stopped. \
             Their history is kept."
        );
        assert_eq!(
            l(3, 2).unwrap(),
            "3 running chats, including 2 paired devices started, will be stopped. \
             Their history is kept."
        );
        let r = |chats| chats_line(ChatLoss { chats, remote: 0 }, true);
        assert_eq!(
            r(1).unwrap(),
            "A running chat will pause and pick up where it left off when sai-rs starts again."
        );
        assert_eq!(
            r(2).unwrap(),
            "2 running chats will pause and pick up where they left off when sai-rs starts again."
        );
    }
}
