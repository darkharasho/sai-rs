//! The chat pane: transcript, composer, provider picker, usage meter. The
//! chats themselves (agent, transcript, log) live in the project's
//! [`ProjectModel`]; the pane is a view on them.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FollowMode, ListAlignment, ListState,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString,
    Subscription, Task, Window, canvas, div, list, prelude::*, px,
};
use sai_chat::{
    ApprovalMode, ApprovalState, ChatEvent, Injected, Item, ProviderKind, ToolStatus, Transcript,
    auth::AuthStatus, log,
};
use sai_git::WorkSummary;
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{
    InputEvent, TextInput, keycap, markdown, panel_header, selection,
    text_input::{Copy, SelectAll},
};

use crate::{
    actions::FocusChat,
    app_settings::AppSettings,
    chat_core::{ChatCore, Handoff, approval_mode, auto_allowed},
    chat_worktree::{self, Plan},
    file_refs, notifications,
    project_model::{Answered, ProjectEvent, ProjectModel},
    swarm::jobs,
};

use cards::{is_activity, run_start};
pub(crate) use footer::activity;
use footer::{BackgroundRows, LiveLine, PeerRows};
use messages::BlockCache;
use state::{BusySend, ChatState, Held, WITH_INJECTED};
use watch::{Watch, is_watch};
pub use worktree::{
    WorktreeAction, WorktreeFate, has_unmerged_work, remove_clean_worktree, worktree_fate,
};

gpui::actions!(
    chat,
    [
        StopTurn,
        CycleProvider,
        AllowPending,
        DenyPending,
        PrevQuestion,
        NextQuestion
    ]
);

/// A chat's state, as shown in the chat list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatStatus {
    Running,
    /// Between turns, with work still going in the background.
    Background,
    /// Waiting on an approval or an answer.
    NeedsYou,
    /// Finished a turn out of view; cleared when the chat is opened.
    Complete,
}

/// Stands in for a chat the model no longer has (it never drops one a
/// view holds, so this is only a guard).
fn empty_core() -> &'static ChatCore {
    thread_local! {
        static EMPTY: &'static ChatCore = Box::leak(Box::new(ChatCore::new(
            String::new(),
            ProviderKind::Claude,
            PathBuf::new(),
        )));
    }
    EMPTY.with(|c| *c)
}

pub struct ChatView {
    focus: FocusHandle,
    /// The project whose chats this pane shows.
    project: Entity<ProjectModel>,
    /// The project's root as this window opened it (new chats record it:
    /// the chat list matches it exactly).
    root: PathBuf,
    /// The chat on screen.
    chat: ChatState,
    /// Messages held while a chat's worktree is being created; the first
    /// is sent once it's ready, the rest queue behind it.
    held: Held,
    composer: Entity<TextInput>,
    /// The sign-in panel was showing in place of the composer.
    showed_no_provider: bool,
    list: ListState,
    /// This window's id, so agent tool calls open tabs here.
    window_id: u64,
    _ticker: Option<Task<()>>,
    /// The status line's ticker is running.
    ticking: bool,
    /// Chats switched away from that are still running or hold unsent
    /// work, by chat id (their agents run in the project model).
    parked: HashMap<String, ChatState>,
    /// A chat left before anything was sent in it (so it has no log and
    /// isn't in the chat list), kept for the next "new chat" when it holds
    /// unsent text.
    fresh: Option<ChatState>,
    /// Chats whose turn ended while out of view, not opened since.
    completed: HashSet<String>,
    /// Every chat's status as last announced to the chat list.
    statuses: Vec<(String, ChatStatus)>,
    /// (chat id, its summarized title if it has one), for the header.
    title: Option<(String, Option<String>)>,
    /// Mouse-selected transcript text.
    sel: selection::Shared,
    /// Right-click menu: where, and the transcript item under it.
    menu: Option<(Point<Pixels>, Option<usize>)>,
    _subs: Vec<Subscription>,
    /// Live CI cards, by the `watch_github_run` tool call's id.
    watches: HashMap<String, Watch>,
    /// What the shown chat's worktree has done since it branched.
    work: Option<WorkSummary>,
    /// Chats whose worktree is being merged or discarded right now.
    closing: HashSet<String>,
    /// The saved chat whose log is being read, to open when it's loaded.
    opening: Option<PathBuf>,
    /// Keys for Allow and Deny on the newest approval card.
    approval_keys: (String, String),
    /// The window is focused (for the notification setting).
    window_active: bool,
    /// Items of the shown chat whose card can still change at a turn's
    /// end or with its background work: running tools, open approvals and
    /// questions, tools with a background task (redrawn when that comes).
    open_cards: Vec<usize>,
    /// The transcript list, a cached view (see `TranscriptPane`).
    pane: Entity<TranscriptPane>,
    live: Entity<LiveLine>,
    /// Dashes down the transcript's edge, one per question.
    rail: Entity<rail::QuestionRail>,
    bg_rows: Entity<BackgroundRows>,
    peer_rows: Entity<PeerRows>,
    /// The project's chats waiting on other computers, as last announced.
    peer_chats: Vec<String>,
    /// Parsed markdown blocks per assistant item of the shown chat.
    md_blocks: HashMap<usize, BlockCache>,
}

/// The configured provider, unless it's signed out and another one isn't.
fn default_provider(cx: &App) -> ProviderKind {
    let configured =
        ProviderKind::from_id(&AppSettings::get(cx).chat.provider).unwrap_or(ProviderKind::Claude);
    let Some(auth) = cx.try_global::<crate::provider_auth::ProviderAuth>() else {
        return configured;
    };
    if !matches!(
        auth.status(configured),
        Some(AuthStatus::SignedOut | AuthStatus::Missing)
    ) {
        return configured;
    }
    ProviderKind::ALL
        .into_iter()
        .find(|k| auth.status(*k).is_some_and(AuthStatus::signed_in))
        .unwrap_or(configured)
}

/// Asks the workspace to show a file.
pub enum ChatViewEvent {
    /// The shown chat's agent started or finished a tool call.
    Tool(crate::follow_view::ToolActivity),
    OpenFile {
        path: PathBuf,
        line: Option<u64>,
    },
    /// Let the user choose between the files a reference may mean.
    PickFile {
        files: Vec<(PathBuf, String)>,
        line: Option<u64>,
    },
    /// Say something in the status bar.
    Notice(String),
    /// Show an image full size: a web URL or a local file.
    OpenImage {
        src: String,
    },
    /// Render a code block (HTML, SVG, mermaid) in a web tab.
    Preview {
        lang: String,
        code: String,
    },
    /// Type a command into a terminal and run it.
    RunInTerminal {
        command: String,
    },
    /// Show the transcript of a job on another computer.
    OpenPeer {
        machine: String,
        chat_id: String,
        task: String,
    },
    /// A chat got its summarized title (the chat list should redraw).
    TitleChanged,
    /// A chat started or stopped running, needing you, or working in the
    /// background (the chat list should redraw).
    StatusChanged,
    /// The folder the chat works in changed (its worktree or the project).
    RootChanged,
    /// A button on the worktree card was clicked.
    Worktree(WorktreeAction),
    /// The chat's worktree `dir` was merged or discarded and is gone.
    /// `main` is the checkout it merged into (None when discarded).
    WorktreeClosed {
        dir: PathBuf,
        main: Option<PathBuf>,
    },
}

impl gpui::EventEmitter<ChatViewEvent> for ChatView {}

impl ChatView {
    /// A clicked link: web addresses open in the browser, file paths (with
    /// an optional line) in the editor.
    fn open_link(&mut self, target: &str, cx: &mut Context<Self>) {
        let target = target.trim();
        let local = target
            .strip_prefix("file://")
            .map(markdown::percent_decode)
            .or_else(|| {
                (!target.contains("://") && !target.starts_with("mailto:"))
                    .then(|| markdown::percent_decode(target))
            });
        let Some(local) = local else {
            if (target.starts_with("https://") || target.starts_with("http://"))
                && crate::image_view::is_image_path(target)
            {
                cx.emit(ChatViewEvent::OpenImage {
                    src: target.to_string(),
                });
            } else {
                sai_webview::open_url(target, cx);
            }
            return;
        };
        let (path, line) = markdown::split_line_suffix(&local);
        let core = self.core(cx);
        let found = file_refs::direct(path, &[&core.cwd, &core.project])
            .or_else(|| file_refs::touched(path, &core.transcript));
        if let Some(path) = found {
            self.show_file(path, line, cx);
            return;
        }
        if local.starts_with("www.") {
            sai_webview::open_url(&format!("https://{local}"), cx);
            return;
        }
        // Not where it says: look for it through the chat's folders.
        let mut folders = vec![core.cwd.clone(), core.project.clone()];
        folders.extend(self.project.read(cx).extra_dirs().iter().cloned());
        folders.dedup();
        let path = path.to_string();
        cx.spawn(async move |this, cx| {
            let want = path.clone();
            let mut files = cx
                .background_executor()
                .spawn(async move { file_refs::search(&want, &folders) })
                .await;
            let _ = this.update(cx, |this, cx| match files.len() {
                0 => cx.emit(ChatViewEvent::Notice(format!("Can't find {path}"))),
                1 => this.show_file(files.remove(0).0, line, cx),
                _ => cx.emit(ChatViewEvent::PickFile { files, line }),
            });
        })
        .detach();
    }

    fn show_file(&mut self, path: PathBuf, line: Option<u64>, cx: &mut Context<Self>) {
        cx.emit(ChatViewEvent::OpenFile { path, line });
    }

    pub fn new(
        project: Entity<ProjectModel>,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| {
            TextInput::new(
                "Ask anything…  (Enter to send, Shift+Enter for a new line)",
                cx,
            )
            .multiline()
            .max_lines(12)
        });
        let window_id = cx.entity_id().as_u64();
        let subs = vec![
            cx.subscribe_in(&composer, window, |this, _, ev, _, cx| match ev {
                InputEvent::Submit => this.submit(false, cx),
                InputEvent::SubmitAlt => this.submit(true, cx),
                InputEvent::Changed => {}
            }),
            // Sign-in state arrives after start-up; move a fresh chat off a
            // signed-out provider unless the user picked it.
            cx.observe_global_in::<crate::provider_auth::ProviderAuth>(
                window,
                |this, window, cx| {
                    let core = this.core(cx);
                    if core.transcript.items.is_empty()
                        && core.session.is_none()
                        && !core.provider_pinned
                    {
                        let p = default_provider(cx);
                        if p != core.provider {
                            this.core_mut(cx, |c| c.provider = p);
                            cx.notify();
                        }
                    }
                    // Signed in from the chat pane: the composer is back, so
                    // hand it the focus the panel was holding.
                    if this.showed_no_provider && !this.chat_off(cx) {
                        this.showed_no_provider = false;
                        if this.focus.is_focused(window) {
                            let h = this.composer.focus_handle(cx);
                            window.focus(&h, cx);
                        }
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(&project, |this, _, ev: &ProjectEvent, cx| {
                this.on_project_event(ev, cx)
            }),
            cx.observe_global::<jobs::PeerJobs>(|this, cx| this.on_peer_jobs(cx)),
            // The window closed: its chats go, their agents stopped, unless
            // another holder (another window, a remote client) has them.
            cx.on_release(move |this, cx| {
                let ids: Vec<String> = std::iter::once(this.chat.chat_id.clone())
                    .chain(this.parked.keys().cloned())
                    .chain(this.fresh.as_ref().map(|f| f.chat_id.clone()))
                    .collect();
                let project = this.project.clone();
                // Once this view (and its leases) are gone.
                cx.defer(move |cx| {
                    project.update(cx, |m, cx| {
                        m.remove_window(window_id);
                        for id in &ids {
                            m.release(id, cx);
                        }
                    })
                });
            }),
        ];
        let mut subs = subs;
        subs.push(cx.observe_window_activation(window, |this, window, _| {
            this.window_active = window.is_window_active();
        }));
        notifications::register(window_id, window.window_handle(), cx.entity().downgrade());
        project.update(cx, |m, _| m.add_window(window_id));
        let provider = default_provider(cx);
        let chat = Self::new_state(&project, &root, provider, cx);
        chat.lease.set_shown(true);
        let list = ListState::new(0, ListAlignment::Top, px(600.));
        list.set_follow_mode(FollowMode::Tail);
        let sel = selection::Registry::shared();
        let me = cx.entity();
        let pane = cx.new(|cx| TranscriptPane {
            chat: me.downgrade(),
            list: list.clone(),
            sel: sel.clone(),
            // Every change to the chat view redraws the transcript.
            _observe: cx.observe(&me, |_, _, cx| cx.notify()),
        });
        let rail = {
            let (me, pane, list) = (me.downgrade(), pane.downgrade(), list.clone());
            cx.new(|_| rail::QuestionRail::new(me, pane, list))
        };
        rail::follow_scroll(&list, &rail);
        let live = cx.new(|_| LiveLine {
            chat: me.downgrade(),
        });
        let bg_rows = cx.new(|_| BackgroundRows {
            chat: me.downgrade(),
            shown: None,
            painted: Default::default(),
            timer: None,
        });
        let peer_rows = cx.new(|_| PeerRows::new(me.downgrade()));
        Self {
            focus: cx.focus_handle(),
            project,
            root,
            chat,
            held: Held::default(),
            composer,
            list,
            // Routes this chat's tool calls back to its workspace.
            window_id,
            _ticker: None,
            ticking: false,
            watches: HashMap::new(),
            parked: HashMap::new(),
            fresh: None,
            completed: HashSet::new(),
            statuses: Vec::new(),
            title: None,
            sel,
            menu: None,
            _subs: subs,
            work: None,
            closing: HashSet::new(),
            opening: None,
            approval_keys: Default::default(),
            window_active: window.is_window_active(),
            open_cards: Vec::new(),
            pane,
            live,
            rail,
            bg_rows,
            peer_rows,
            peer_chats: Vec::new(),
            md_blocks: HashMap::new(),
            showed_no_provider: false,
        }
    }

    /// A new chat in the model, held by a fresh view state.
    fn new_state(
        project: &Entity<ProjectModel>,
        root: &Path,
        provider: ProviderKind,
        cx: &mut App,
    ) -> ChatState {
        project.update(cx, |m, cx| {
            let id = m.new_chat(provider, None, cx);
            if let Some(c) = m.core_mut(&id) {
                c.project = root.to_path_buf();
                c.cwd = root.to_path_buf();
            }
            let lease = m.lease(&id).expect("just made");
            ChatState::new(id, lease)
        })
    }

    /// The shown chat's agent side.
    pub(super) fn core<'a>(&self, cx: &'a App) -> &'a ChatCore {
        self.core_of(&self.chat.chat_id, cx)
    }

    fn core_of<'a>(&self, chat_id: &str, cx: &'a App) -> &'a ChatCore {
        self.project
            .read(cx)
            .core(chat_id)
            .unwrap_or_else(|| empty_core())
    }

    /// Change the shown chat's core directly (no event for other views).
    pub(super) fn core_mut<R>(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut ChatCore) -> R,
    ) -> Option<R> {
        let id = self.chat.chat_id.clone();
        self.project.update(cx, |m, _| m.core_mut(&id).map(f))
    }

    /// Run `f` on the project model for the shown chat, then take in what
    /// its core handed back (comments, messages for the composer).
    pub(super) fn with_model<R>(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut ProjectModel, &str, &mut Context<ProjectModel>) -> R,
    ) -> R {
        let id = self.chat.chat_id.clone();
        let r = self.project.update(cx, |m, cx| f(m, &id, cx));
        self.absorb(&id, cx);
        r
    }

    /// Take in what chat `id`'s core handed back, if this view holds it.
    /// The handoff is the chat's, not per view: with the chat open in two
    /// windows, the first to handle it gets the messages back in its
    /// composer (two copies would send them twice).
    fn absorb(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.holds_chat(id) == 0 {
            return;
        }
        let h = self.project.update(cx, |m, _| m.take_handoff(id));
        if h == Handoff::default() {
            return;
        }
        if id == self.chat.chat_id {
            let unsent = self.chat.absorb(h);
            if !unsent.is_empty() {
                self.restore_all_to_composer(unsent, cx);
            }
            return;
        }
        let st = match self.parked.get_mut(id) {
            Some(p) => p,
            None => match self.fresh.as_mut() {
                Some(f) if f.chat_id == id => f,
                _ => return,
            },
        };
        let unsent = st.absorb(h);
        st.restore_unsent(unsent);
        cx.notify();
    }

    /// 2 when this view shows chat `id`, 1 when it holds it out of view.
    pub(crate) fn holds_chat(&self, id: &str) -> u8 {
        if self.chat.chat_id == id {
            2
        } else if self.parked.contains_key(id)
            || self.fresh.as_ref().is_some_and(|f| f.chat_id == id)
        {
            1
        } else {
            0
        }
    }

    pub(crate) fn project_model(&self) -> &Entity<ProjectModel> {
        &self.project
    }

    pub(crate) fn window_active(&self) -> bool {
        self.window_active
    }

    /// Drop a view state the pane is done with; its chat goes from the
    /// model unless its agent still works.
    fn drop_state(&mut self, st: ChatState, cx: &mut Context<Self>) {
        let id = st.chat_id.clone();
        drop(st);
        self.project.update(cx, |m, cx| m.release(&id, cx));
    }

    /// The composer's focus, or the pane's while chat is off (the
    /// composer isn't drawn then).
    pub fn composer_focus(&self, cx: &App) -> FocusHandle {
        if self.chat_off(cx) {
            self.focus.clone()
        } else {
            self.composer.focus_handle(cx)
        }
    }

    /// Focus the composer and type `text` into it (typing while focus is
    /// somewhere that doesn't take text).
    pub fn type_into_composer(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_off(cx) {
            return;
        }
        let handle = self.composer.focus_handle(cx);
        window.focus(&handle, cx);
        self.composer.update(cx, |c, cx| c.insert(text, cx));
    }

    /// The chat pane itself (not the composer) holds focus.
    pub fn pane_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    #[cfg(test)]
    pub fn pane_focus(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// The chat has messages saved in the log (worth reopening).
    pub fn has_history(&self, cx: &App) -> bool {
        let core = self.core(cx);
        !core.transcript.items.is_empty() && core.log_path.is_some()
    }

    pub fn chat_id(&self) -> &str {
        &self.chat.chat_id
    }

    /// The folder the agent works in (the chat's worktree, or the project).
    pub fn active_root<'a>(&self, cx: &'a App) -> &'a Path {
        &self.core(cx).cwd
    }

    /// The chat's worktree, if it has one on disk.
    pub fn worktree_dir<'a>(&self, cx: &'a App) -> Option<&'a Path> {
        self.core(cx)
            .transcript
            .worktree
            .as_ref()
            .filter(|w| w.path.exists())
            .map(|w| w.path.as_path())
    }

    /// The chat's worktree branch, if the worktree is on disk.
    pub fn worktree_branch<'a>(&self, cx: &'a App) -> Option<&'a str> {
        self.core(cx)
            .transcript
            .worktree
            .as_ref()
            .filter(|w| w.path.exists())
            .map(|w| w.branch.as_str())
    }

    /// Move the agent to another folder. An idle session restarts there
    /// on the next message.
    fn set_cwd(&mut self, cwd: PathBuf, cx: &mut Context<Self>) {
        if !self.with_model(cx, |m, id, cx| m.set_cwd(id, cwd, cx)) {
            return;
        }
        cx.emit(ChatViewEvent::RootChanged);
        self.refresh_work(cx);
    }

    /// What the chat's worktree has done since it branched, if anything.
    pub fn work(&self) -> Option<&WorkSummary> {
        self.work.as_ref().filter(|w| !w.is_empty())
    }

    /// Short label of the chat's branch, e.g. `SAI/3F2A`.
    pub fn branch_label(&self) -> String {
        chat_worktree::branch_label(&self.chat.chat_id)
    }

    /// Show a line in the chat (and its log).
    pub fn notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.push_local(ChatEvent::Notice { text }, cx);
    }

    /// The chat's title: its summarized one, else its first message.
    fn chat_title(&self, cx: &App) -> Option<String> {
        sai_chat::title::read(&log::chats_dir(), &self.chat.chat_id)
            .or_else(|| self.core(cx).transcript.title())
            .filter(|t| !t.trim().is_empty())
    }

    /// Start over with an empty chat (the old one stays in history). A new
    /// chat left with unsent text comes back.
    pub fn new_chat(&mut self, cx: &mut Context<Self>) {
        let core = self.core(cx);
        if core.log_path.is_none() && core.transcript.items.is_empty() {
            self.opening = None;
            return; // Already a new chat.
        }
        let next = match self.fresh.take() {
            Some(f) => f,
            None => Self::new_state(&self.project, &self.root, default_provider(cx), cx),
        };
        self.switch_to(next, cx);
    }

    /// The chat's worktree is being made, merged or discarded.
    pub fn settling(&self, chat_id: &str) -> bool {
        self.held.preparing(chat_id) || self.closing.contains(chat_id)
    }

    /// The chat is being deleted: drop it, unsent text and all, showing a
    /// new chat if it was on screen.
    fn let_go(&mut self, id: &str, cx: &mut Context<Self>) {
        if self
            .opening
            .as_ref()
            .is_some_and(|p| p.file_stem().is_some_and(|s| s == id))
        {
            self.opening = None;
        }
        if self.chat.chat_id == id {
            self.project.update(cx, |m, _| m.take_handoff(id));
            self.composer.update(cx, |c, cx| c.set_text("", cx));
            self.chat.comments.clear();
            self.chat.draft = None;
            self.new_chat(cx);
        }
        if let Some(p) = self.parked.remove(id) {
            self.drop_state(p, cx);
        }
        self.completed.remove(id);
        self.announce_statuses(cx);
        cx.notify();
    }

    /// Load a saved chat. The provider session resumes on the next message.
    pub fn open_saved(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.core(cx).log_path.as_deref() == Some(path) {
            return; // Already showing it.
        }
        let parked = self
            .parked
            .keys()
            .find(|id| self.core_of(id, cx).log_path.as_deref() == Some(path))
            .cloned();
        if let Some(id) = parked {
            let p = self.parked.remove(&id).expect("found above");
            self.switch_to(p, cx);
            return;
        }
        // Read the log off the UI thread (unless the model has the chat
        // already); the last chat clicked wins.
        let path = path.to_path_buf();
        self.opening = Some(path.clone());
        let opened = self.project.update(cx, |m, cx| m.open_chat(&path, cx));
        let project = self.project.clone();
        cx.spawn(async move |this, cx| {
            let opened = opened.await;
            let loaded = opened.as_ref().ok().cloned();
            let shown = this.update(cx, |this, cx| {
                if this.opening.as_ref() != Some(&path) {
                    // Another chat was opened meanwhile.
                    if let Ok(id) = opened {
                        this.project.update(cx, |m, cx| m.release(&id, cx));
                    }
                    return;
                }
                this.opening = None;
                match opened {
                    Ok(id) => {
                        if id == this.chat.chat_id {
                            return;
                        }
                        let st = match this.parked.remove(&id) {
                            Some(p) => p,
                            None => {
                                let Some(lease) = this.project.read(cx).lease(&id) else {
                                    return;
                                };
                                ChatState::new(id, lease)
                            }
                        };
                        this.switch_to(st, cx);
                    }
                    Err(e) => this.push_local(
                        ChatEvent::Error {
                            message: format!("Can't open chat: {e}"),
                        },
                        cx,
                    ),
                }
            });
            // The pane is gone: nothing will hold what was loaded for it.
            if shown.is_err()
                && let Some(id) = loaded
            {
                project.update(cx, |m, cx| m.release(&id, cx));
            }
        })
        .detach();
    }

    /// Show `next` in place of the current chat. The current one keeps
    /// running out of view while its agent works, and is kept while it
    /// holds unsent work; otherwise its agent stops (the log has it all).
    fn switch_to(&mut self, next: ChatState, cx: &mut Context<Self>) {
        self.opening = None;
        self.chat.composer = self.composer.read(cx).text().to_string();
        next.lease.set_shown(true);
        let mut old = std::mem::replace(&mut self.chat, next);
        old.lease.set_shown(false);
        self._ticker = None;
        self.ticking = false;
        let old_id = old.chat_id.clone();
        let core = self.core_of(&old_id, cx);
        // Another window may still show it.
        if !core.live() && !core.holds.shown() {
            self.project
                .update(cx, |m, cx| m.stop_session(&old_id, false, cx));
        }
        let unsent = old.absorb(self.project.update(cx, |m, _| m.take_handoff(&old_id)));
        old.restore_unsent(unsent);
        let core = self.core_of(&old_id, cx);
        if core.session.is_some() || (old.has_unsent() && core.log_path.is_some()) {
            self.parked.insert(old_id, old);
        } else if old.has_unsent() {
            if let Some(f) = self.fresh.replace(old) {
                self.drop_state(f, cx);
            }
        } else {
            self.drop_state(old, cx);
        }
        // What the chat's agent left for the composer while out of view.
        let id = self.chat.chat_id.clone();
        let unsent = self
            .chat
            .absorb(self.project.update(cx, |m, _| m.take_handoff(&id)));
        self.chat.restore_unsent(unsent);
        let text = std::mem::take(&mut self.chat.composer);
        self.composer.update(cx, |c, cx| c.set_text(&text, cx));
        self.completed.remove(&self.chat.chat_id);
        let len = self.core(cx).transcript.items.len();
        self.list.reset(len);
        self.list.scroll_to_end();
        self.sel.borrow_mut().reset();
        self.md_blocks.clear();
        self.menu = None;
        self.watches.clear();
        self.refresh_open_cards(cx);
        self.start_watches(cx);
        if self.core(cx).transcript.busy {
            self.start_ticker(cx);
        }
        cx.emit(ChatViewEvent::RootChanged);
        self.work = None;
        self.refresh_work(cx);
        self.send_ready(cx);
        self.announce_statuses(cx);
        cx.notify();
    }

    /// An approval is waiting on the user in any of the project's chats,
    /// whether or not this pane holds it (see [`Self::busy`]).
    pub fn needs_approval(&self, cx: &App) -> bool {
        let m = self.project.read(cx);
        m.chat_ids()
            .filter_map(|id| m.core(id))
            .any(|c| c.transcript.waiting_on_user())
    }

    /// The question waiting on an answer, if any.
    fn pending_question(&self, cx: &App) -> Option<String> {
        self.core(cx)
            .transcript
            .items
            .iter()
            .rev()
            .find_map(|i| match i {
                Item::Question {
                    id, answers: None, ..
                } => Some(id.clone()),
                _ => None,
            })
    }

    /// Any of the project's chats is running a turn or has background work
    /// going, here or on another computer: this pane's, or one that works
    /// without it (resumed after a restart, or started from a paired device).
    pub fn busy(&self, cx: &App) -> bool {
        let m = self.project.read(cx);
        m.chat_ids()
            .filter_map(|id| m.core(id))
            .any(|c| c.transcript.working())
            || jobs::of_project(&self.root, cx).next().is_some()
    }

    /// Jobs on other computers started, moved on or ended.
    fn on_peer_jobs(&mut self, cx: &mut Context<Self>) {
        let mut chats: Vec<String> = jobs::of_project(&self.root, cx)
            .map(|j| j.watch.asking_chat.clone())
            .collect();
        chats.sort();
        chats.dedup();
        let any = !chats.is_empty() || !self.peer_chats.is_empty();
        if chats != self.peer_chats {
            self.peer_chats = chats;
            cx.emit(ChatViewEvent::StatusChanged);
        }
        if any {
            cx.notify();
        }
    }

    /// The project, and the chats this pane holds a lease on (one each):
    /// closing the pane lets go of them.
    pub fn held_chats(&self) -> (Entity<ProjectModel>, Vec<String>) {
        let ids = std::iter::once(self.chat.chat_id.clone())
            .chain(self.parked.keys().cloned())
            .chain(self.fresh.as_ref().map(|f| f.chat_id.clone()))
            .collect();
        (self.project.clone(), ids)
    }

    /// What the chat with this id is doing, if it's open or running out
    /// of view (for the chat list).
    pub fn chat_status(&self, chat_id: &str, cx: &App) -> Option<ChatStatus> {
        // Without a core it's not open, or finished out of view: its agent
        // is gone, only the marks are left.
        self.project
            .read(cx)
            .core(chat_id)
            .and_then(ChatCore::status)
            .or_else(|| {
                let waiting = jobs::of_chat(chat_id, cx).next().is_some();
                waiting.then_some(ChatStatus::Background)
            })
            .or_else(|| {
                self.completed
                    .contains(chat_id)
                    .then_some(ChatStatus::Complete)
            })
    }

    /// The workspace's folders changed. An idle session restarts on the
    /// next message (resuming the same conversation) to pick them up.
    pub fn set_extra_dirs(&mut self, dirs: Vec<PathBuf>, cx: &mut Context<Self>) {
        if !self.project.update(cx, |m, _| m.set_extra_dirs(dirs)) {
            return;
        }
        let core = self.core(cx);
        if !core.transcript.working() && core.session.is_some() {
            self.stop_session(cx);
        }
    }

    /// Something happened in the project's chats.
    fn on_project_event(&mut self, ev: &ProjectEvent, cx: &mut Context<Self>) {
        match ev {
            ProjectEvent::Chat { chat_id, events } => {
                if *chat_id == self.chat.chat_id {
                    self.on_events(events, cx);
                } else if self.parked.contains_key(chat_id) {
                    self.on_parked_events(chat_id, events, cx);
                }
                self.announce_statuses(cx);
            }
            ProjectEvent::Status { chat_id } => {
                if self.holds_chat(chat_id) == 0 {
                    // Running without this view (another window, or a
                    // remote client): its row in the list changed.
                    cx.emit(ChatViewEvent::StatusChanged);
                    // The workspace squares observe this view.
                    cx.notify();
                }
                self.announce_statuses(cx);
            }
            ProjectEvent::ChatsChanged => {
                // A title may have landed: read it again.
                self.title = None;
                cx.emit(ChatViewEvent::TitleChanged);
                cx.notify();
            }
            ProjectEvent::Deleting { chat_id } => self.let_go(chat_id, cx),
            // The chat changed in place (from another client): redraw.
            ProjectEvent::ChatReset { .. } | ProjectEvent::Queued { .. } => cx.notify(),
            // Posted by the desktop's notification code.
            ProjectEvent::Notify { .. } => {}
        }
    }

    /// Events of a chat out of view (the model applied them).
    fn on_parked_events(&mut self, chat_id: &str, events: &[ChatEvent], cx: &mut Context<Self>) {
        self.absorb(chat_id, cx);
        let ended = events
            .iter()
            .any(|e| matches!(e, ChatEvent::TurnDone { .. } | ChatEvent::Exited { .. }));
        let live = self
            .project
            .read(cx)
            .core(chat_id)
            .is_some_and(ChatCore::live);
        if ended && !live {
            // Turn over (the model stopped the agent).
            if self.parked.get(chat_id).is_some_and(|p| !p.has_unsent())
                && let Some(p) = self.parked.remove(chat_id)
            {
                self.drop_state(p, cx);
            }
            self.completed.insert(chat_id.to_string());
        }
        cx.notify();
    }

    /// The agent called the `notify` tool: a notification titled with its
    /// chat (the one running that call, else the shown one).
    pub fn agent_notify(&self, message: &str, cx: &mut App) {
        let calling = |t: &Transcript| {
            t.items.iter().rev().take(20).any(|i| {
                matches!(
                    i,
                    Item::Tool {
                        name,
                        status: ToolStatus::Running,
                        ..
                    } if name.ends_with("__notify")
                )
            })
        };
        let chat_id = std::iter::once(&self.chat.chat_id)
            .chain(self.parked.keys())
            .find(|id| calling(&self.core_of(id, cx).transcript))
            .unwrap_or(&self.chat.chat_id)
            .clone();
        let message = message.to_string();
        self.project.update(cx, |m, cx| {
            m.notify(notifications::Kind::Agent, &chat_id, &message, cx)
        });
    }

    /// Show the chat with this id (a notification was clicked).
    pub fn show_chat(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        if self.chat.chat_id == chat_id {
            return;
        }
        if let Some(p) = self.parked.remove(chat_id) {
            self.switch_to(p, cx);
            return;
        }
        // Running with no view (its window closed, or a remote client).
        if let Some(lease) = self.project.read(cx).lease(chat_id) {
            self.switch_to(ChatState::new(chat_id.to_string(), lease), cx);
            return;
        }
        let path = log::chats_dir().join(format!("{chat_id}.jsonl"));
        if path.is_file() {
            self.open_saved(&path, cx);
        }
    }

    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        self.ticking = true;
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                // Only the status line moves: redraw it, not the chat.
                let busy = this.update(cx, |this, cx| {
                    this.live.update(cx, |_, cx| cx.notify());
                    let busy = this.core(cx).transcript.busy;
                    this.ticking = busy;
                    busy
                });
                if !matches!(busy, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Stop the shown chat's agent. Queued messages, and injected ones it
    /// hadn't taken in, stay queued (shown above the composer) and go out
    /// after the next turn.
    fn stop_session(&mut self, cx: &mut Context<Self>) {
        self.with_model(cx, |m, id, cx| m.stop_session(id, true, cx));
        self._ticker = None;
        self.ticking = false;
    }

    /// Footer chip: Ask → Auto edits → Bypass, saved to settings.toml.
    fn cycle_approvals(&mut self, cx: &mut Context<Self>) {
        let next = match approval_mode(&AppSettings::get(cx).chat.approvals) {
            ApprovalMode::Ask => "auto-edits",
            ApprovalMode::AutoEdits => "bypass",
            ApprovalMode::Bypass => "ask",
        };
        let res =
            cx.update_global::<AppSettings, _>(|s, _| s.file.set_string("chat", "approvals", next));
        if let Err(e) = res {
            self.push_local(
                ChatEvent::Error {
                    message: format!("Couldn't save the approval mode: {e}"),
                },
                cx,
            );
            return;
        }
        crate::app_settings::reapply(cx);
        self.apply_approvals(cx);
        cx.refresh_windows();
    }

    /// Bring the running session in line with the approval setting: live
    /// where the provider allows it, else by restarting (resumed) when idle.
    fn apply_approvals(&mut self, cx: &mut Context<Self>) {
        let mode = approval_mode(&AppSettings::get(cx).chat.approvals);
        if mode == ApprovalMode::Bypass {
            // Don't leave cards waiting for what bypass would allow.
            let pending: Vec<String> = self
                .core(cx)
                .transcript
                .items
                .iter()
                .filter_map(|i| match i {
                    Item::Approval {
                        id,
                        state: ApprovalState::Pending,
                        ..
                    } => Some(id.clone()),
                    _ => None,
                })
                .collect();
            for id in pending {
                self.answer(id, true, cx);
            }
        }
        // The owner's choice here wins over a mode a device set.
        self.core_mut(cx, |c| c.approvals = None);
        self.with_model(cx, |m, id, cx| m.set_approvals(id, mode, cx));
    }

    fn cycle_provider(&mut self, _: &CycleProvider, _: &mut Window, cx: &mut Context<Self>) {
        let core = self.core(cx);
        if !core.transcript.items.is_empty() {
            return; // A chat stays with its provider.
        }
        let all = ProviderKind::ALL;
        let i = all.iter().position(|p| *p == core.provider).unwrap_or(0);
        let next = all[(i + 1) % all.len()];
        self.core_mut(cx, |c| {
            c.provider = next;
            c.provider_pinned = true;
        });
        self.stop_session(cx);
        cx.notify();
    }

    /// Start the shown chat's agent if it isn't running. False when it
    /// couldn't start (the error is in the chat).
    fn ensure_session(&mut self, cx: &mut Context<Self>) -> bool {
        let window = Some(self.window_id);
        self.with_model(cx, |m, id, cx| m.ensure_session(id, window, cx))
            .is_ok()
    }

    fn ensure_log(&mut self, cx: &mut Context<Self>) {
        self.with_model(cx, |m, id, cx| m.ensure_log(id, cx));
    }

    /// Send the composer's text. While the agent is working it queues,
    /// injects or interrupts, per `chat.send_while_busy`; `alt`
    /// (ctrl/cmd-enter) interrupts, or injects when Enter interrupts.
    fn submit(&mut self, alt: bool, cx: &mut Context<Self>) {
        if self.closing.contains(&self.chat.chat_id) {
            return; // The text stays in the composer until it's done.
        }
        let text = self.composer.read(cx).text().trim().to_string();
        if text.is_empty() && self.chat.attachments.is_empty() && !self.has_pending_comments(cx) {
            return;
        }
        self.composer.update(cx, |c, cx| c.set_text("", cx));
        let text = self.take_attachments(text, cx);
        // A typed reply answers the question the agent is waiting on.
        if let Some(id) = self.pending_question(cx)
            && !text.is_empty()
        {
            self.answer_question(id, Vec::new(), Some(text), cx);
            return;
        }
        let core = self.core(cx);
        if core.transcript.busy {
            let how = BusySend::for_setting(&AppSettings::get(cx).chat.send_while_busy, alt);
            let running = core.session.is_some();
            match (how, running) {
                // Stop the turn; the message goes first once it ends.
                (BusySend::Interrupt, true) => {
                    self.with_model(cx, |m, id, cx| m.interrupt(id, Some(text), cx));
                    self.push_local(
                        ChatEvent::Notice {
                            text: "Interrupted".into(),
                        },
                        cx,
                    );
                }
                (BusySend::Inject, true) => self.inject(text, cx),
                _ => self.with_model(cx, |m, id, cx| m.queue(id, text, cx)),
            }
            cx.notify();
            return;
        }
        self.send_text(text, cx);
    }

    /// Add a message to the running turn: the agent reads it at its next
    /// step without stopping. It waits under the transcript until then.
    /// Where the provider can't take it, it's queued.
    fn inject(&mut self, text: String, cx: &mut Context<Self>) {
        let provider = self.core(cx).provider;
        if !provider.can_inject() {
            let noticed = self
                .core_mut(cx, |c| std::mem::replace(&mut c.inject_noticed, true))
                .unwrap_or(true);
            if !noticed {
                self.push_local(
                    ChatEvent::Notice {
                        text: format!(
                            "{} can't read messages mid-turn: queued for after this one",
                            provider.label()
                        ),
                    },
                    cx,
                );
            }
            self.with_model(cx, |m, id, cx| m.queue(id, text, cx));
            return;
        }
        // Comments travel with it, as with any message.
        let text = self.attach_comments_at(text, WITH_INJECTED, cx);
        if text.trim().is_empty() {
            return;
        }
        match self.with_model(cx, |m, id, cx| m.inject(id, &text, cx)) {
            None => self.restore_to_composer(text, cx),
            Some(Ok(Injected::Sent)) => {}
            // No turn to steer just now (Codex): after this one, as typed.
            Some(Ok(Injected::Queue)) => {
                let text = self.chat.uninject(&text);
                self.with_model(cx, |m, id, cx| m.queue(id, text, cx));
            }
            // The error is in the chat.
            Some(Err(_)) => self.restore_to_composer(text, cx),
        }
    }

    fn send_text(&mut self, text: String, cx: &mut Context<Self>) {
        // Every path (typed, queued, send comments) waits on a worktree
        // that is still being made.
        if self.held.preparing(&self.chat.chat_id) {
            self.held.hold(&self.chat.chat_id, text);
            cx.notify();
            return;
        }
        let enabled = AppSettings::get(cx).chat.worktrees;
        let core = self.core(cx);
        match chat_worktree::plan(
            enabled,
            core.transcript.worktree.as_ref(),
            core.has_user_messages(),
        ) {
            Plan::Use(path) => {
                // Keep a background prune (here or in another sai-rs) off it.
                // Claiming runs git: keep it off the UI thread.
                let claim = path.clone();
                cx.background_executor()
                    .spawn(async move {
                        let _ = chat_worktree::claim_once(&claim);
                    })
                    .detach();
                let cwd = chat_worktree::cwd_in(&core.project, &path);
                self.set_cwd(cwd, cx);
            }
            Plan::Create(at) => return self.prepare_worktree(text, at, cx),
            Plan::MainRoot => {}
        }
        self.send_now(text, cx);
    }

    /// Send held messages: the first now, the rest after it. `plan` runs
    /// the first through `send_text` (picks the chat's worktree).
    fn send_held(&mut self, held: Vec<String>, plan: bool, cx: &mut Context<Self>) {
        let mut held = held.into_iter();
        let Some(first) = held.next() else { return };
        if plan {
            self.send_text(first, cx);
        } else {
            self.send_now(first, cx);
        }
        for text in held {
            if self.held.preparing(&self.chat.chat_id) {
                self.held.hold(&self.chat.chat_id, text);
            } else {
                self.with_model(cx, |m, id, cx| m.queue(id, text, cx));
            }
        }
    }

    /// Messages held for this chat while it was out of view: send them now
    /// that it's open again.
    fn send_ready(&mut self, cx: &mut Context<Self>) {
        let Some(mut ready) = self.held.take_ready(&self.chat.chat_id) else {
            return;
        };
        if !self.has_pending_comments(cx) {
            ready.texts.retain(|t| !t.is_empty());
        }
        if ready.texts.is_empty() {
            return;
        }
        if self.core(cx).transcript.busy {
            for text in ready.texts {
                self.with_model(cx, |m, id, cx| m.queue(id, text, cx));
            }
        } else {
            self.send_held(ready.texts, !ready.failed, cx);
        }
        cx.notify();
    }

    fn send_now(&mut self, text: String, cx: &mut Context<Self>) {
        self.apply_approvals(cx);
        if !self.ensure_session(cx) {
            // Nothing was sent: keep the message for another try.
            self.restore_to_composer(text, cx);
            return;
        }
        self.ensure_log(cx);
        let text = self.attach_comments(text, cx);
        if text.trim().is_empty() {
            return;
        }
        let window = Some(self.window_id);
        // On failure the error is in the chat (the message is too).
        if self
            .with_model(cx, |m, id, cx| m.send(id, text, window, cx))
            .is_ok()
        {
            self.start_ticker(cx);
        }
    }

    /// Put a message that couldn't be sent back in the composer, ahead of
    /// anything typed since.
    fn restore_to_composer(&mut self, text: String, cx: &mut Context<Self>) {
        self.restore_all_to_composer(vec![text], cx);
    }

    fn restore_all_to_composer(&mut self, texts: Vec<String>, cx: &mut Context<Self>) {
        self.chat.composer = self.composer.read(cx).text().to_string();
        self.chat.restore_unsent(texts);
        let text = std::mem::take(&mut self.chat.composer);
        self.composer.update(cx, |c, cx| c.set_text(&text, cx));
    }

    fn sel_mouse_down(&mut self, ev: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let mut reg = self.sel.borrow_mut();
        match reg.hit(ev.position) {
            Some(at) if ev.click_count == 2 => reg.select_word(at),
            Some(at) if ev.click_count >= 3 => reg.select_paragraph(at),
            Some(at) => reg.start(at),
            None => reg.clear(),
        }
        drop(reg);
        cx.notify();
    }

    fn open_menu(&mut self, ev: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let item = self.sel.borrow().hit(ev.position).map(|(k, _)| k.0);
        self.menu = Some((ev.position, item));
        cx.stop_propagation();
        cx.notify();
    }

    fn copy_selection(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.sel.borrow().selected_text() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
        self.menu = None;
        cx.notify();
    }

    fn select_all_text(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.sel.borrow_mut().select_all(None);
        self.menu = None;
        cx.notify();
    }

    /// The raw text of a user or assistant message.
    fn message_text(&self, ix: usize, cx: &App) -> Option<String> {
        match self.core(cx).transcript.items.get(ix)? {
            Item::User(s) => Some(sai_chat::peer::body(s).to_string()),
            Item::Assistant(s) => Some(s.clone()),
            _ => None,
        }
    }

    /// While a selection drag is on, follow the mouse anywhere in the
    /// window, not only over the transcript.
    fn drag_tracker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let reg = self.sel.clone();
        let me = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if !reg.borrow().dragging {
                    return;
                }
                let (r, m) = (reg.clone(), me.clone());
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Bubble {
                        return;
                    }
                    let mut reg = r.borrow_mut();
                    if !reg.dragging {
                        return;
                    }
                    if ev.pressed_button != Some(MouseButton::Left) {
                        reg.dragging = false;
                        return;
                    }
                    if let Some(at) = reg.hit(ev.position) {
                        reg.extend(at);
                    }
                    drop(reg);
                    let _ = m.update(cx, |_, cx| cx.notify());
                });
                let r = reg.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, _| {
                    if phase == gpui::DispatchPhase::Bubble {
                        r.borrow_mut().dragging = false;
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// The right-click menu over the transcript.
    fn context_menu(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        use sai_ui::context_menu::{self as cm, Entry, Item, on, primary};
        let (pos, item) = self.menu?;
        let selected = self.sel.borrow().selected_text();
        let message = item.and_then(|ix| self.message_text(ix, cx).map(|m| (ix, m)));
        let this = cx.entity().downgrade();
        let copy = selected.is_some().then(|| {
            on(&this, |me: &mut Self, w, cx| {
                me.copy_selection(&Copy, w, cx)
            })
        });
        let run = selected.map(|text| {
            on(&this, move |_: &mut Self, _, cx| {
                cx.emit(ChatViewEvent::RunInTerminal {
                    command: text.trim_end().to_string(),
                });
            })
        });
        let mut entries = vec![
            Entry::Item(Item::new("Copy", copy).keys(primary("C"))),
            Entry::Item(Item::new("Run in terminal", run)),
            Entry::Separator,
        ];
        if let Some((ix, text)) = message {
            let copy_msg = on(&this, move |_: &mut Self, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
            });
            let select_msg = on(&this, move |me: &mut Self, _, cx| {
                me.sel.borrow_mut().select_all(Some(ix));
                cx.notify();
            });
            entries.push(Entry::Item(Item::new("Copy message", Some(copy_msg))));
            entries.push(Entry::Item(Item::new("Select message", Some(select_msg))));
        }
        let select_all = on(&this, |me: &mut Self, w, cx| {
            me.select_all_text(&SelectAll, w, cx)
        });
        entries.push(Entry::Item(
            Item::new("Select all", Some(select_all)).keys(primary("A")),
        ));
        let dismiss = on(&this, |me: &mut Self, _, cx| {
            me.menu = None;
            cx.notify();
        });
        Some(cm::render(t, pos, entries, dismiss))
    }

    fn stop_turn(&mut self, _: &StopTurn, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat.draft.is_some() {
            self.cancel_draft(window, cx);
            return;
        }
        if self.core(cx).transcript.busy
            && self.with_model(cx, |m, id, cx| m.interrupt(id, None, cx))
        {
            self.push_local(
                ChatEvent::Notice {
                    text: "Stopped".into(),
                },
                cx,
            );
        }
    }

    /// The newest approval card still waiting, by item index.
    fn newest_pending_approval(&self, cx: &App) -> Option<usize> {
        let t = &self.core(cx).transcript;
        if !t.waiting_on_user() {
            return None;
        }
        t.items.iter().rposition(|i| {
            matches!(
                i,
                Item::Approval {
                    state: ApprovalState::Pending,
                    ..
                }
            )
        })
    }

    fn answer_newest(&mut self, allow: bool, cx: &mut Context<Self>) {
        let Some(ix) = self.newest_pending_approval(cx) else {
            return;
        };
        if let Some(Item::Approval { id, .. }) = self.core(cx).transcript.items.get(ix) {
            let id = id.clone();
            self.answer(id, allow, cx);
        }
    }

    fn allow_pending(&mut self, _: &AllowPending, _: &mut Window, cx: &mut Context<Self>) {
        self.answer_newest(true, cx);
    }

    fn deny_pending(&mut self, _: &DenyPending, _: &mut Window, cx: &mut Context<Self>) {
        self.answer_newest(false, cx);
    }

    /// The model expired open cards (no agent to answer them): redraw.
    fn answered(&mut self, a: Answered, cx: &mut Context<Self>) {
        if a == Answered::NoAgent {
            let len = self.core(cx).transcript.items.len();
            self.list.reset(len);
        }
    }

    fn answer(&mut self, id: String, allow: bool, cx: &mut Context<Self>) {
        let a = self.with_model(cx, |m, chat, cx| m.respond(chat, id, allow, cx));
        self.answered(a, cx);
    }

    /// Send the last message again (after an error ended its turn).
    fn retry(&mut self, cx: &mut Context<Self>) {
        let core = self.core(cx);
        if core.transcript.busy || self.closing.contains(&self.chat.chat_id) {
            return;
        }
        let Some(text) = core.retry_text() else {
            return;
        };
        if !text.is_empty() {
            self.send_text(text, cx);
        }
    }

    /// Pick a model the account can use after its own was refused: save it
    /// for every chat with this provider and send the last message again.
    fn use_model(&mut self, model: String, cx: &mut Context<Self>) {
        let core = self.core(cx);
        if core.transcript.busy || self.closing.contains(&self.chat.chat_id) {
            return;
        }
        let key = match core.provider {
            ProviderKind::Claude => "claude_model",
            ProviderKind::Codex => "codex_model",
            ProviderKind::Antigravity => "antigravity_model",
        };
        let saved =
            cx.update_global::<AppSettings, _>(|s, _| s.file.set_string("chat", key, &model));
        match saved {
            Ok(()) => crate::app_settings::reapply(cx),
            Err(e) => {
                let text = format!("Using {model} in this chat only: couldn't save settings ({e})");
                self.with_model(cx, |m, id, cx| m.push(id, ChatEvent::Notice { text }, cx));
            }
        }
        self.with_model(cx, |m, id, cx| m.set_model(id, model, cx));
        self.retry(cx);
    }

    /// Send answers (one per question, empty = skipped) or a typed reply.
    fn answer_question(
        &mut self,
        id: String,
        answers: Vec<String>,
        reply: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.chat.picks.remove(&id);
        let a = self.with_model(cx, |m, chat, cx| m.answer(chat, id, answers, reply, cx));
        self.answered(a, cx);
    }

    /// Click on an option. A lone single-choice question sends at once.
    fn pick(&mut self, id: &str, q: usize, opt: usize, cx: &mut Context<Self>) {
        let Some(Item::Question { questions, .. }) = self
            .core(cx)
            .transcript
            .items
            .iter()
            .rev()
            .find(|i| matches!(i, Item::Question { id: i, .. } if i == id))
        else {
            return;
        };
        let questions = questions.clone();
        let picks = self
            .chat
            .picks
            .entry(id.to_string())
            .or_insert_with(|| vec![Vec::new(); questions.len()]);
        let Some(chosen) = picks.get_mut(q) else {
            return;
        };
        if questions[q].multi_select {
            if let Some(p) = chosen.iter().position(|&o| o == opt) {
                chosen.remove(p);
            } else {
                chosen.push(opt);
                chosen.sort_unstable();
            }
        } else {
            *chosen = vec![opt];
        }
        if questions.len() == 1 && !questions[0].multi_select {
            self.submit_picks(id.to_string(), cx);
        } else {
            cx.notify();
        }
    }

    fn submit_picks(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(Item::Question { questions, .. }) = self
            .core(cx)
            .transcript
            .items
            .iter()
            .rev()
            .find(|i| matches!(i, Item::Question { id: i, .. } if *i == id))
        else {
            return;
        };
        let picks = self.chat.picks.get(&id).cloned().unwrap_or_default();
        let answers = questions
            .iter()
            .enumerate()
            .map(|(qi, q)| {
                picks
                    .get(qi)
                    .map(|c| {
                        c.iter()
                            .filter_map(|&o| q.options.get(o).map(|o| o.label.clone()))
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default()
            })
            .collect();
        self.answer_question(id, answers, None, cx);
    }

    /// Apply an event that originates here (user message, local errors).
    /// The model tells every view of the chat, this one included.
    fn push_local(&mut self, ev: ChatEvent, cx: &mut Context<Self>) {
        self.with_model(cx, |m, id, cx| m.push(id, ev, cx));
    }

    /// Tell the chat list when any chat's status changed. Checked per event
    /// batch rather than per frame: the list reads the chats folder.
    fn announce_statuses(&mut self, cx: &mut Context<Self>) {
        let mut now: Vec<(String, ChatStatus)> = std::iter::once(&self.chat.chat_id)
            .chain(self.parked.keys())
            .chain(self.completed.iter())
            .filter_map(|id| Some((id.clone(), self.chat_status(id, cx)?)))
            .collect();
        now.sort_by(|a, b| a.0.cmp(&b.0));
        now.dedup();
        if now != self.statuses {
            self.statuses = now;
            cx.emit(ChatViewEvent::StatusChanged);
        }
    }

    /// Note the shown chat's cards that can still change by themselves.
    fn refresh_open_cards(&mut self, cx: &App) {
        let t = &self.core(cx).transcript;
        self.open_cards = t
            .items
            .iter()
            .enumerate()
            .filter_map(|(ix, i)| {
                let open = match i {
                    Item::Tool { id, status, .. } => {
                        *status == ToolStatus::Running || t.background_task(id).is_some()
                    }
                    Item::Approval { state, .. } => *state == ApprovalState::Pending,
                    Item::Question { answers, .. } => answers.is_none(),
                    _ => false,
                };
                open.then_some(ix)
            })
            .collect();
    }

    /// The shown chat's events, already applied to its core by the model:
    /// redraw what changed, follow its tools, and send the queue once a
    /// turn ends.
    fn on_events(&mut self, events: &[ChatEvent], cx: &mut Context<Self>) {
        let id = self.chat.chat_id.clone();
        self.absorb(&id, cx);
        let old_len = self.list.item_count();
        let first_changed = old_len.saturating_sub(1);
        // Earlier items redrawn in place (tool results, answered cards).
        let mut touched: Vec<usize> = Vec::new();
        let core = self.core(cx);
        if events.iter().any(|e| matches!(e, ChatEvent::Error { .. })) {
            // Errors are often an expired login; the sign-in bar shows if so.
            crate::provider_auth::refresh(core.provider, cx);
        }
        let core = self.core(cx);
        let cwd = core.cwd.clone();
        let items = &core.transcript.items;
        let find = |pred: &dyn Fn(&Item) -> bool| items.iter().rposition(pred);
        let mut activities = Vec::new();
        let mut watches = Vec::new();
        let mut settled = false;
        for ev in events {
            // Auto-allowed sai-rs tools don't need a card (answered by the model).
            if auto_allowed(ev).is_some() {
                continue;
            }
            activities.extend(crate::follow_view::ToolActivity::from_event(ev, &cwd));
            match ev {
                ChatEvent::ToolEnd { id, .. } | ChatEvent::ToolOutputDelta { id, .. } => {
                    touched.extend(find(&|i| matches!(i, Item::Tool { id: t, .. } if t == id)));
                }
                ChatEvent::ApprovalAnswered { id, .. } => {
                    touched.extend(find(
                        &|i| matches!(i, Item::Approval { id: t, .. } if t == id),
                    ));
                }
                ChatEvent::QuestionAnswered { id, .. } => {
                    touched.extend(find(
                        &|i| matches!(i, Item::Question { id: t, .. } if t == id),
                    ));
                }
                // The error card lists them.
                ChatEvent::ModelChoices { .. } => {
                    touched.extend(find(&|i| matches!(i, Item::Error(_))));
                }
                // Running tools settle and open cards expire.
                ChatEvent::TurnDone { .. } | ChatEvent::Exited { .. } => settled = true,
                // Tool cards show whether their task still runs: redraw the
                // ones whose background state changes.
                ChatEvent::BackgroundTasks { tasks } => {
                    settled = true;
                    let ids: HashSet<&str> =
                        tasks.iter().filter_map(|t| t.tool_id.as_deref()).collect();
                    touched.extend(items.iter().enumerate().filter_map(|(ix, i)| {
                        matches!(i, Item::Tool { id, .. } if ids.contains(id.as_str()))
                            .then_some(ix)
                    }));
                }
                _ => {}
            }
            // A CI card starts following its run once the call names it.
            if let ChatEvent::ToolStart { id, .. } | ChatEvent::ToolEnd { id, .. } = ev
                && let Some(Item::Tool { name, input, .. }) = items
                    .iter()
                    .rev()
                    .find(|i| matches!(i, Item::Tool { id: t, .. } if t == id))
                && is_watch(name)
                && input.as_object().is_some_and(|o| !o.is_empty())
            {
                watches.push((id.clone(), input.clone()));
            }
        }
        if settled {
            touched.extend(self.open_cards.iter().copied());
        }
        let busy = core.transcript.busy;
        let ended = events
            .iter()
            .any(|e| matches!(e, ChatEvent::TurnDone { .. } | ChatEvent::Exited { .. }));
        // A mode change made mid-turn that needs a restart lands now.
        let restart = ended
            && core.session.is_some()
            && core.session_mode
                != core
                    .approvals
                    .unwrap_or_else(|| approval_mode(&AppSettings::get(cx).chat.approvals));
        let send_next = !busy && !core.queued.is_empty();
        let new_len = core.transcript.items.len();
        // Items inside an activity run draw from the run's first item.
        let head = |ix: usize| {
            if items.get(ix).is_some_and(is_activity) {
                run_start(items, ix)
            } else {
                ix
            }
        };
        let mut from = first_changed.min(old_len);
        if from < new_len {
            from = head(from);
        }
        let mut heads: Vec<usize> = touched
            .into_iter()
            .filter(|&ix| ix < from && ix < new_len)
            .map(head)
            .collect();
        heads.sort_unstable();
        heads.dedup();
        for h in heads {
            self.list.splice(h..h + 1, 1);
        }
        self.list
            .splice(from..old_len, new_len.saturating_sub(from));
        for activity in activities {
            cx.emit(ChatViewEvent::Tool(activity));
        }
        for (id, input) in watches {
            self.ensure_watch(&id, &input, cx);
        }
        if busy && !self.ticking {
            // A turn the agent started by itself (a background task ended).
            self.start_ticker(cx);
        }
        if restart {
            let this = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = this.update(cx, |this, cx| this.apply_approvals(cx));
            });
        }
        if events
            .iter()
            .any(|e| matches!(e, ChatEvent::TurnDone { .. }))
        {
            self.refresh_work(cx);
        }
        if events.iter().any(|e| {
            !matches!(
                e,
                ChatEvent::TextDelta { .. } | ChatEvent::ToolOutputDelta { .. }
            )
        }) {
            self.refresh_open_cards(cx);
        }
        cx.notify();
        let lost = self
            .project
            .update(cx, |m, cx| m.take_lost_injected(&id, cx));
        if !lost.is_empty() {
            // The agent ended before it read them: nothing is lost.
            let n = lost.len();
            self.restore_all_to_composer(lost, cx);
            self.push_local(
                ChatEvent::Notice {
                    text: if n == 1 {
                        "The agent stopped before it read your injected message; it's back in the message box.".into()
                    } else {
                        format!("The agent stopped before it read {n} injected messages; they're back in the message box.")
                    },
                },
                cx,
            );
        }
        if send_next {
            // An empty queued text is a "Send now" for comments or canvas
            // ticks. If something else took the ticks meanwhile (they're
            // the project's), sending it would start no turn and leave the
            // rest of the queue waiting for one: skip it.
            let pending = self.has_pending_comments(cx);
            while let Some(next) = self.project.update(cx, |m, _| m.pop_queued(&id)) {
                if next.trim().is_empty() && !pending {
                    continue;
                }
                self.send_text(next, cx);
                break;
            }
        }
    }
}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer_focus(cx)
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let keys = crate::actions::keys_for(window, &FocusChat, cx);
        self.approval_keys = (
            crate::actions::keys_for(window, &AllowPending, cx),
            crate::actions::keys_for(window, &DenyPending, cx),
        );
        let empty = self.core(cx).transcript.items.is_empty();
        let off = self.chat_off(cx);
        self.showed_no_provider |= off;
        if self
            .title
            .as_ref()
            .is_none_or(|(id, _)| *id != self.chat.chat_id)
        {
            let saved = sai_chat::title::read(&log::chats_dir(), &self.chat.chat_id);
            self.title = Some((self.chat.chat_id.clone(), saved));
        }
        let title: SharedString = self
            .title
            .as_ref()
            .and_then(|(_, t)| t.clone())
            .or_else(|| self.core(cx).transcript.title())
            .unwrap_or_else(|| "Chat".into())
            .into();
        div()
            .key_context("Chat")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::stop_turn))
            .on_action(cx.listener(Self::cycle_provider))
            .on_action(cx.listener(|this, _: &PrevQuestion, _, cx| {
                this.rail.update(cx, |r, cx| r.step(true, cx))
            }))
            .on_action(cx.listener(|this, _: &NextQuestion, _, cx| {
                this.rail.update(cx, |r, cx| r.step(false, cx))
            }))
            .on_action(cx.listener(Self::allow_pending))
            .on_action(cx.listener(Self::deny_pending))
            .on_action(cx.listener(Self::copy_selection))
            .on_action(cx.listener(Self::select_all_text))
            .on_drop(
                cx.listener(|this, paths: &gpui::ExternalPaths, window, cx| {
                    this.on_drop_paths(paths, window, cx)
                }),
            )
            .drag_over::<gpui::ExternalPaths>(move |s, _, _, _| s.bg(t.highlight))
            .size_full()
            .flex()
            .flex_col()
            .child(panel_header(&t, "01", &title, Some(keycap(&t, keys))))
            .children(self.core(cx).log_error.clone().map(|e| {
                div()
                    .flex_none()
                    .px(px(space::M))
                    .min_h(px(26.))
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .border_b_1()
                    .border_color(t.red)
                    .caption(&t)
                    .child(div().text_color(t.red).child("●"))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(t.muted)
                            .child(format!("Chat isn't being saved: {e}")),
                    )
            }))
            .child(if empty {
                div()
                    .flex_1()
                    .p(px(space::XL))
                    .flex()
                    .flex_col()
                    .gap(px(space::S))
                    .map(|d| {
                        if off {
                            d.child(self.no_provider(&t, window, cx))
                        } else {
                            d.child(self.key_hints(&t, window, cx))
                        }
                    })
                    .child(
                        div().caption(&t).text_color(t.faint).child(
                            std::iter::once(&self.core(cx).cwd)
                                .chain(self.project.read(cx).extra_dirs())
                                .map(|d| d.display().to_string())
                                .collect::<Vec<_>>()
                                .join("  +  "),
                        ),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::sel_mouse_down))
                    .on_mouse_down(MouseButton::Right, cx.listener(Self::open_menu))
                    .relative()
                    .child(
                        gpui::AnyView::from(self.pane.clone())
                            .cached(gpui::StyleRefinement::default().flex_1().min_h_0()),
                    )
                    .child(self.rail.clone())
                    .into_any_element()
            })
            .children(self.injected_rows(&t, cx))
            .child(self.live.clone())
            .map(|d| match (off, empty) {
                (false, _) => d.child(self.footer(&t, window, cx)),
                // The panel is in the empty transcript's place already.
                (true, true) => d,
                (true, false) => d.child(
                    div()
                        .flex_none()
                        .p(px(space::M))
                        .border_t_1()
                        .border_color(t.line)
                        .child(self.no_provider(&t, window, cx)),
                ),
            })
            .child(self.drag_tracker(cx))
            .children(self.context_menu(&t, cx))
            .on_mouse_down(MouseButton::Left, |_, _, _| {})
    }
}

// ---- parts that redraw on their own ---------------------------------------
//
// GPUI redraws a notified view and its ancestors, but reuses a `cached`
// child view that wasn't notified. The transcript is such a child, notified
// whenever the chat view is; the live status line and the background task
// rows are views of their own that tick without notifying the chat view, so
// the transcript isn't rebuilt on every tick.

/// The transcript list, drawn from the chat view's items.
struct TranscriptPane {
    chat: gpui::WeakEntity<ChatView>,
    list: ListState,
    sel: selection::Shared,
    _observe: Subscription,
}

impl Render for TranscriptPane {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // Selectable text registers as it's drawn; a frame where the pane
        // is reused keeps the last frame's registrations.
        self.sel.borrow_mut().begin_frame();
        let chat = self.chat.clone();
        list(self.list.clone(), move |ix, window, cx| {
            chat.update(cx, |this, cx| this.render_item(ix, window, cx))
                .unwrap_or_else(|_| div().into_any_element())
        })
        .size_full()
        .pb(px(space::L))
        .pr(px(rail::RAIL_W))
    }
}

mod attach;
mod cards;
mod comments;
mod footer;
mod messages;
mod no_provider;
mod rail;
mod state;
mod watch;
mod worktree;

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui::{AppContext, TestAppContext};

    use super::*;
    use crate::project_model::test_support::ScriptedSession;

    /// A chat working in the project without this pane (resumed after a
    /// restart, or started from a device) counts as the workspace's, and
    /// the pane tells its observers (the workspace squares) when it starts
    /// and stops.
    #[gpui::test]
    fn a_chat_the_pane_doesnt_hold_shows_as_busy(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let (tx, rx) = async_channel::unbounded();
        let model = cx.new(|_| {
            let mut m = ProjectModel::new(root.clone());
            m.chats_dir = root.join("chats");
            m.start_override = Some(Box::new(move || {
                let session = Box::new(ScriptedSession::default());
                (session as Box<dyn sai_chat::Session>, rx.clone())
            }));
            m
        });
        let settings = root.join("settings.toml");
        std::fs::write(&settings, "[chat]\nworktrees = false\nauto_title = false\n").unwrap();
        cx.update(|cx| {
            cx.set_global(sai_theme::Theme::dark());
            cx.set_global(AppSettings {
                file: sai_settings::SettingsFile::load(settings),
                keymap_errors: Vec::new(),
            });
        });
        let window =
            cx.add_window(|window, cx| ChatView::new(model.clone(), root.clone(), window, cx));
        let view = window.root(cx).unwrap();
        // What the pane's observer last saw: (busy, needs approval).
        let seen = Rc::new(Cell::new((false, false)));
        let s = seen.clone();
        let _sub = cx.update(|cx| {
            cx.observe(&view, move |v, cx| {
                let v = v.read(cx);
                s.set((v.busy(cx), v.needs_approval(cx)));
            })
        });
        let _lease = model.update(cx, |m, cx| {
            let id = m.new_chat(ProviderKind::Claude, None, cx);
            let lease = m.lease(&id).unwrap();
            m.send(&id, "carry on".into(), None, cx).unwrap();
            lease
        });
        cx.run_until_parked();
        assert_eq!(seen.get(), (true, false), "working");
        tx.try_send(ChatEvent::Approval {
            id: "a1".into(),
            title: "Allow?".into(),
            detail: "touch x".into(),
            tool: "Bash".into(),
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(seen.get(), (true, true), "waiting on an approval");
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(seen.get(), (false, false), "done");
    }

    /// A chat waiting on another computer shows as working in the
    /// background, and its workspace as busy, until the job is over.
    #[gpui::test]
    fn a_job_on_another_computer_shows_as_background(cx: &mut TestAppContext) {
        use crate::swarm::watch::{Job, JobState, Watch as PeerWatch};
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let model = cx.new(|_| {
            let mut m = ProjectModel::new(root.clone());
            m.chats_dir = root.join("chats");
            m
        });
        let settings = root.join("settings.toml");
        std::fs::write(&settings, "").unwrap();
        cx.update(|cx| {
            cx.set_global(sai_theme::Theme::dark());
            cx.set_global(AppSettings {
                file: sai_settings::SettingsFile::load(settings),
                keymap_errors: Vec::new(),
            });
        });
        let window =
            cx.add_window(|window, cx| ChatView::new(model.clone(), root.clone(), window, cx));
        let view = window.root(cx).unwrap();
        let announced = Rc::new(Cell::new(0));
        let n = announced.clone();
        let _sub = cx.update(|cx| {
            cx.subscribe(&view, move |_, ev: &ChatViewEvent, _| {
                if matches!(ev, ChatViewEvent::StatusChanged) {
                    n.set(n.get() + 1);
                }
            })
        });
        let job = |root: &Path, state| Job {
            watch: PeerWatch {
                machine: "Venus".into(),
                chat_id: "there".into(),
                asking_chat: "here".into(),
                root: root.to_path_buf(),
                from: 0,
                task: "Run the tests".into(),
                started: 1,
            },
            state,
        };
        let set = |jobs: Vec<Job>, cx: &mut TestAppContext| {
            cx.update(|cx| cx.set_global(jobs::PeerJobs(jobs)));
            cx.run_until_parked();
            view.read_with(cx, |v, cx| (v.busy(cx), v.chat_status("here", cx)))
        };
        let other = set(vec![job(Path::new("/other"), JobState::Starting)], cx);
        assert!(!other.0, "another project's job");
        assert_eq!(announced.get(), 0);
        let on = (true, Some(ChatStatus::Background));
        assert_eq!(set(vec![job(&root, JobState::Starting)], cx), on);
        assert_eq!(announced.get(), 1);
        let needs = JobState::NeedsOwner("approval".into());
        assert_eq!(set(vec![job(&root, needs)], cx), on);
        assert_eq!(announced.get(), 1, "the chat list has nothing new");
        assert_eq!(set(vec![], cx), (false, None));
        assert_eq!(announced.get(), 2);
    }

    /// Deleting the chat on screen stops its agent, shows a new chat and
    /// closes its log; a message to an archived chat takes it out of the
    /// archive.
    #[gpui::test]
    fn deleting_the_shown_chat_lets_go_of_it(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let chats = root.join("chats");
        let (_tx, rx) = async_channel::unbounded();
        let model = cx.new(|_| {
            let mut m = ProjectModel::new(root.clone());
            m.chats_dir = chats.clone();
            m.start_override = Some(Box::new(move || {
                let session = Box::new(ScriptedSession::default());
                (session as Box<dyn sai_chat::Session>, rx.clone())
            }));
            m
        });
        let settings = root.join("settings.toml");
        std::fs::write(&settings, "[chat]\nworktrees = false\nauto_title = false\n").unwrap();
        cx.update(|cx| {
            cx.set_global(sai_theme::Theme::dark());
            cx.set_global(AppSettings {
                file: sai_settings::SettingsFile::load(settings),
                keymap_errors: Vec::new(),
            });
        });
        let window =
            cx.add_window(|window, cx| ChatView::new(model.clone(), root.clone(), window, cx));
        let view = window.root(cx).unwrap();
        let id = view.read_with(cx, |v, _| v.chat_id().to_string());
        sai_chat::archive::set(&chats, &id, true).unwrap();
        model.update(cx, |m, cx| m.send(&id, "go".into(), None, cx).unwrap());
        assert_eq!(sai_chat::archive::read(&chats, &id), None, "in use again");
        view.update(cx, |v, cx| {
            v.composer.update(cx, |c, cx| c.set_text("unsent", cx))
        });
        model.update(cx, |m, cx| m.begin_delete(&id, cx));
        cx.run_until_parked();
        view.read_with(cx, |v, cx| {
            assert_ne!(v.chat_id(), id);
            assert_eq!(v.holds_chat(&id), 0);
            assert_eq!(v.composer.read(cx).text(), "");
        });
        model.update(cx, |m, cx| m.finish_delete(&id, cx));
        cx.run_until_parked();
        assert!(model.read_with(cx, |m, _| m.core(&id).is_none()));
        sai_chat::archive::delete(&chats, &id).unwrap();
        assert!(sai_chat::log::list(&chats).is_empty());
    }

    /// Picking a model after the account's was refused saves it, switches
    /// the running agent and sends the message again.
    #[gpui::test]
    fn picking_a_model_saves_it_and_resends(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let (tx, rx) = async_channel::unbounded();
        let script = ScriptedSession::default();
        let session = script.clone();
        let model = cx.new(|_| {
            let mut m = ProjectModel::new(root.clone());
            m.chats_dir = root.join("chats");
            m.start_override = Some(Box::new(move || {
                let session = Box::new(session.clone());
                (session as Box<dyn sai_chat::Session>, rx.clone())
            }));
            m
        });
        let settings = root.join("settings.toml");
        std::fs::write(
            &settings,
            "[chat]\nprovider = \"codex\"\nworktrees = false\nauto_title = false\n",
        )
        .unwrap();
        cx.update(|cx| {
            cx.set_global(sai_theme::Theme::dark());
            cx.set_global(AppSettings {
                file: sai_settings::SettingsFile::load(settings),
                keymap_errors: Vec::new(),
            });
        });
        let window =
            cx.add_window(|window, cx| ChatView::new(model.clone(), root.clone(), window, cx));
        let view = window.root(cx).unwrap();
        let id = view.read_with(cx, |v, _| v.chat_id().to_string());
        model.update(cx, |m, cx| m.send(&id, "go".into(), None, cx).unwrap());
        for ev in [
            ChatEvent::TurnDone {
                usage: None,
                stop_reason: Some("failed".into()),
            },
            ChatEvent::ModelChoices {
                models: vec![sai_chat::ModelChoice {
                    id: "gpt-6-sol".into(),
                    name: "GPT-6-Sol".into(),
                    description: String::new(),
                }],
            },
        ] {
            tx.try_send(ev).unwrap();
        }
        cx.run_until_parked();
        let choices = |cx: &mut TestAppContext| {
            model.read_with(cx, |m, _| {
                m.core(&id).unwrap().transcript.model_choices.len()
            })
        };
        assert_eq!(choices(cx), 1);
        view.update(cx, |v, cx| v.use_model("gpt-6-sol".into(), cx));
        cx.run_until_parked();
        assert_eq!(
            script.calls(),
            ["send go", "set_model gpt-6-sol", "send go"]
        );
        assert_eq!(choices(cx), 0, "the list goes once the message is resent");
        cx.update(|cx| assert_eq!(AppSettings::get(cx).chat.codex_model, "gpt-6-sol"));
    }
}
