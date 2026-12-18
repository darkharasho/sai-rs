//! The chat pane: transcript, composer, provider picker, usage meter.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FollowMode, ListAlignment, ListState,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString,
    Subscription, Task, Window, anchored, canvas, deferred, div, list, prelude::*, px,
};
use sai_chat::{
    ApprovalMode, ApprovalState, ChatEvent, Injected, Item, ProviderKind, StartOptions, ToolStatus,
    Transcript,
    auth::AuthStatus,
    log::{self, ChatLog, Header},
    providers,
};
use sai_git::WorkSummary;
use sai_theme::{FONT_MONO, FONT_SANS, Theme};
use sai_ui::{
    InputEvent, TextInput, keycap, markdown, panel_header, selection,
    text_input::{Copy, SelectAll},
};

use crate::{
    actions::FocusChat,
    app_settings::AppSettings,
    chat_worktree::{self, Plan},
    notifications,
};

use cards::{is_activity, run_start};
use footer::{BackgroundRows, LiveLine};
use messages::BlockCache;
use state::{BusySend, ChatState, Held, WITH_INJECTED, auto_allowed, notification_for};
use watch::{Watch, is_watch};
pub use worktree::WorktreeAction;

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

/// A chat's title: its summarized one, else its first message.
fn title_of(chat_id: &str, transcript: &Transcript) -> String {
    sai_chat::title::read(&log::chats_dir(), chat_id)
        .or_else(|| transcript.title())
        .unwrap_or_default()
}

pub struct ChatView {
    focus: FocusHandle,
    /// The chat on screen.
    chat: ChatState,
    /// Messages held while a chat's worktree is being created; the first
    /// is sent once it's ready, the rest queue behind it.
    held: Held,
    /// The workspace's other folders, passed to the agent as extra dirs.
    extra_dirs: Vec<PathBuf>,
    composer: Entity<TextInput>,
    /// The sign-in panel was showing in place of the composer.
    showed_no_provider: bool,
    list: ListState,
    /// This window's id, so agent tool calls open tabs here.
    window_id: u64,
    _ticker: Option<Task<()>>,
    /// Chats switched away from that are still running or hold unsent
    /// work, by chat id.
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
    /// The transcript list, a cached view (see `TranscriptPane`).
    pane: Entity<TranscriptPane>,
    live: Entity<LiveLine>,
    /// Dashes down the transcript's edge, one per question.
    rail: Entity<rail::QuestionRail>,
    bg_rows: Entity<BackgroundRows>,
    /// Parsed markdown blocks per assistant item of the shown chat.
    md_blocks: HashMap<usize, BlockCache>,
}

fn approval_mode(s: &str) -> ApprovalMode {
    match s {
        "auto-edits" | "auto_edits" | "acceptEdits" => ApprovalMode::AutoEdits,
        "bypass" | "yolo" => ApprovalMode::Bypass,
        _ => ApprovalMode::Ask,
    }
}

/// Args and env that give a provider the sai-rs MCP tools (canvases,
/// previews…). They reach the app's MCP server over localhost HTTP, so no
/// helper process starts. Inside the Flatpak this works too: the sandbox
/// shares the host's network (`--share=network`), so host CLIs reach it.
fn bridge_args(
    provider: ProviderKind,
    window: u64,
    cx: &App,
) -> (Vec<String>, Vec<(String, String)>) {
    let Some(crate::Bridge(info)) = cx.try_global::<crate::Bridge>() else {
        return Default::default();
    };
    match provider {
        ProviderKind::Claude => {
            let path = sai_settings::data_dir()
                .join(format!("mcp-bridge-{}-{window}.json", std::process::id()));
            let json = sai_bridge::claude_mcp_config(info, window).to_string();
            if sai_settings::write_private(&path, json.as_bytes()).is_err() {
                return Default::default();
            }
            (
                vec!["--mcp-config".into(), path.to_string_lossy().into_owned()],
                Vec::new(),
            )
        }
        ProviderKind::Codex => (
            sai_bridge::codex_overrides(info, window),
            vec![(sai_bridge::TOKEN_ENV.into(), info.token.clone())],
        ),
        // agy only supports persistent `agy mcp add`; don't touch the user's config.
        ProviderKind::Antigravity => Default::default(),
    }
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

const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico", "avif",
];

fn is_image_path(p: &str) -> bool {
    let p = p.split(['?', '#']).next().unwrap_or(p);
    p.rsplit_once('.')
        .is_some_and(|(_, e)| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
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
                && is_image_path(target)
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
        let path = path.strip_prefix("./").unwrap_or(path);
        let path = match path.strip_prefix("~/") {
            Some(rest) => std::env::home_dir().unwrap_or_default().join(rest),
            None => self.chat.cwd.join(path),
        };
        if path.is_file() && is_image_path(&path.to_string_lossy()) {
            cx.emit(ChatViewEvent::OpenImage {
                src: path.to_string_lossy().into_owned(),
            });
        } else if path.is_file() {
            cx.emit(ChatViewEvent::OpenFile { path, line });
        } else if local.starts_with("www.") {
            sai_webview::open_url(&format!("https://{local}"), cx);
        }
    }

    pub fn new(cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| {
            TextInput::new(
                "Ask anything…  (Enter to send, Shift+Enter for a new line)",
                cx,
            )
            .multiline()
            .max_lines(12)
        });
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
                    if this.chat.transcript.items.is_empty()
                        && this.chat.session.is_none()
                        && !this.chat.provider_pinned
                    {
                        let p = default_provider(cx);
                        if p != this.chat.provider {
                            this.chat.provider = p;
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
        ];
        let mut subs = subs;
        subs.push(cx.observe_window_activation(window, |this, window, _| {
            this.window_active = window.is_window_active();
        }));
        notifications::register(
            cx.entity_id().as_u64(),
            window.window_handle(),
            cx.entity().downgrade(),
        );
        let provider = default_provider(cx);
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
        Self {
            focus: cx.focus_handle(),
            chat: ChatState::new(provider, cwd),
            held: Held::default(),
            extra_dirs: Vec::new(),
            composer,
            list,
            // Routes this chat's tool calls back to its workspace.
            window_id: cx.entity_id().as_u64(),
            _ticker: None,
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
            pane,
            live,
            rail,
            bg_rows,
            md_blocks: HashMap::new(),
            showed_no_provider: false,
        }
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

    /// The chat has messages saved in the log (worth reopening).
    pub fn has_history(&self) -> bool {
        !self.chat.transcript.items.is_empty() && self.chat.log_path.is_some()
    }

    pub fn chat_id(&self) -> &str {
        &self.chat.chat_id
    }

    /// The main project root.
    #[allow(dead_code)] // Reserved for panels that show the main project.
    pub fn project(&self) -> &Path {
        &self.chat.project
    }

    /// The folder the agent works in (the chat's worktree, or the project).
    pub fn active_root(&self) -> &Path {
        &self.chat.cwd
    }

    /// The chat's worktree, if it has one on disk.
    pub fn worktree_dir(&self) -> Option<&Path> {
        self.chat
            .transcript
            .worktree
            .as_ref()
            .filter(|w| w.path.exists())
            .map(|w| w.path.as_path())
    }

    /// The chat's worktree branch, if the worktree is on disk.
    pub fn worktree_branch(&self) -> Option<&str> {
        self.chat
            .transcript
            .worktree
            .as_ref()
            .filter(|w| w.path.exists())
            .map(|w| w.branch.as_str())
    }

    /// Move the agent to another folder. An idle session restarts there
    /// on the next message.
    fn set_cwd(&mut self, cwd: PathBuf, cx: &mut Context<Self>) {
        if cwd == self.chat.cwd {
            return;
        }
        self.chat.cwd = cwd;
        if !self.chat.transcript.busy {
            self.stop_session();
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
    fn chat_title(&self) -> Option<String> {
        sai_chat::title::read(&log::chats_dir(), &self.chat.chat_id)
            .or_else(|| self.chat.transcript.title())
            .filter(|t| !t.trim().is_empty())
    }

    /// Where a loaded chat runs: its worktree if that's still on disk.
    fn cwd_for(project: &Path, transcript: &Transcript) -> PathBuf {
        match &transcript.worktree {
            Some(w) if w.path.exists() => chat_worktree::cwd_in(project, &w.path),
            _ => project.to_path_buf(),
        }
    }

    fn has_user_messages(&self) -> bool {
        self.chat
            .transcript
            .items
            .iter()
            .any(|i| matches!(i, Item::User(_)))
    }

    /// Start over with an empty chat (the old one stays in history). A new
    /// chat left with unsent text comes back.
    pub fn new_chat(&mut self, cx: &mut Context<Self>) {
        if self.chat.log_path.is_none() && self.chat.transcript.items.is_empty() {
            self.opening = None;
            return; // Already a new chat.
        }
        let next = self
            .fresh
            .take()
            .unwrap_or_else(|| ChatState::new(default_provider(cx), self.chat.project.clone()));
        self.switch_to(next, cx);
    }

    /// Load a saved chat. The provider session resumes on the next message.
    pub fn open_saved(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.chat.log_path.as_deref() == Some(path) {
            return; // Already showing it.
        }
        if let Some(id) = self
            .parked
            .iter()
            .find(|(_, p)| p.log_path.as_deref() == Some(path))
            .map(|(id, _)| id.clone())
        {
            let p = self.parked.remove(&id).expect("found above");
            self.switch_to(p, cx);
            return;
        }
        // Read the log off the UI thread; the last chat clicked wins.
        let path = path.to_path_buf();
        self.opening = Some(path.clone());
        let fallback = self.chat.provider;
        cx.spawn(async move |this, cx| {
            let p = path.clone();
            let loaded = cx
                .background_executor()
                .spawn(async move { log::load(&p) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.opening.as_ref() != Some(&path) {
                    return; // Another chat was opened meanwhile.
                }
                this.opening = None;
                match loaded {
                    Ok((header, transcript)) => {
                        let mut st = ChatState::new(
                            ProviderKind::from_id(&header.provider).unwrap_or(fallback),
                            header.project.clone(),
                        );
                        st.chat_id = header.chat_id;
                        st.cwd = Self::cwd_for(&header.project, &transcript);
                        st.transcript = transcript;
                        match ChatLog::append_to(&path) {
                            Ok(l) => st.log = Some(l),
                            Err(e) => st.log_error = Some(e.to_string()),
                        }
                        st.log_path = Some(path);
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
        })
        .detach();
    }

    /// Show `next` in place of the current chat. The current one keeps
    /// running out of view while its agent works, and is kept while it
    /// holds unsent work; otherwise its agent stops (the log has it all).
    fn switch_to(&mut self, next: ChatState, cx: &mut Context<Self>) {
        self.opening = None;
        self.chat.composer = self.composer.read(cx).text().to_string();
        let mut old = std::mem::replace(&mut self.chat, next);
        self._ticker = None;
        if !old.live() {
            old.stop_session();
        }
        if old.session.is_some() || (old.has_unsent() && old.log_path.is_some()) {
            self.parked.insert(old.chat_id.clone(), old);
        } else if old.has_unsent() {
            self.fresh = Some(old);
        }
        let text = std::mem::take(&mut self.chat.composer);
        self.composer.update(cx, |c, cx| c.set_text(&text, cx));
        self.completed.remove(&self.chat.chat_id);
        self.list.reset(self.chat.transcript.items.len());
        self.list.scroll_to_end();
        self.sel.borrow_mut().reset();
        self.md_blocks.clear();
        self.menu = None;
        self.watches.clear();
        self.start_watches(cx);
        if self.chat.transcript.busy {
            self.start_ticker(cx);
        }
        cx.emit(ChatViewEvent::RootChanged);
        self.work = None;
        self.refresh_work(cx);
        self.send_ready(cx);
        self.announce_statuses(cx);
        cx.notify();
    }

    /// A turn is running.
    /// An approval is waiting on the user.
    pub fn needs_approval(&self) -> bool {
        Self::waiting_on_user(&self.chat.transcript)
            || self
                .parked
                .values()
                .any(|p| Self::waiting_on_user(&p.transcript))
    }

    fn waiting_on_user(transcript: &Transcript) -> bool {
        transcript.waiting_on_user()
    }

    /// The question waiting on an answer, if any.
    fn pending_question(&self) -> Option<String> {
        self.chat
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

    /// This chat, or one switched away from, is running a turn or has
    /// background work going.
    pub fn busy(&self) -> bool {
        self.chat.transcript.working() || self.parked.values().any(|p| p.transcript.working())
    }

    /// What the chat with this id is doing, if it's open or running out
    /// of view (for the chat list).
    pub fn chat_status(&self, chat_id: &str) -> Option<ChatStatus> {
        let transcript = if chat_id == self.chat.chat_id {
            &self.chat.transcript
        } else if let Some(p) = self.parked.get(chat_id) {
            &p.transcript
        } else {
            // Finished out of view: its agent is gone, only the mark is left.
            return self
                .completed
                .contains(chat_id)
                .then_some(ChatStatus::Complete);
        };
        if Self::waiting_on_user(transcript) {
            Some(ChatStatus::NeedsYou)
        } else if transcript.busy {
            Some(ChatStatus::Running)
        } else if !transcript.background.is_empty() {
            Some(ChatStatus::Background)
        } else if self.completed.contains(chat_id) {
            Some(ChatStatus::Complete)
        } else {
            None
        }
    }

    /// The workspace's folders changed. An idle session restarts on the
    /// next message (resuming the same conversation) to pick them up.
    pub fn set_extra_dirs(&mut self, dirs: Vec<PathBuf>) {
        if dirs == self.extra_dirs {
            return;
        }
        self.extra_dirs = dirs;
        if !self.chat.transcript.working() && self.chat.session.is_some() {
            self.stop_session();
        }
    }

    /// Events from an agent, routed to whichever chat it belongs to.
    fn route_events(&mut self, chat_id: &str, events: Vec<ChatEvent>, cx: &mut Context<Self>) {
        if chat_id == self.chat.chat_id && self.chat.session.is_some() {
            let more = !self.chat.queued.is_empty();
            self.on_events(events.clone(), cx);
            if let Some((kind, message)) = notification_for(&events, &self.chat.transcript, more) {
                let title = title_of(&self.chat.chat_id, &self.chat.transcript);
                self.post_notification(kind, chat_id, &title, &message, cx);
            }
            self.announce_statuses(cx);
            return;
        }
        let Some(p) = self.parked.get_mut(chat_id).filter(|p| p.session.is_some()) else {
            return;
        };
        p.on_events(events.clone());
        if let Some((kind, message)) =
            notification_for(&events, &p.transcript, !p.queued.is_empty())
        {
            let title = title_of(chat_id, &p.transcript);
            self.post_notification(kind, chat_id, &title, &message, cx);
        }
        let Some(p) = self.parked.get_mut(chat_id) else {
            return;
        };
        if !p.live() {
            // Turn over: the log has it all; stop the agent.
            p.stop_session();
            if !p.has_unsent() {
                self.parked.remove(chat_id);
            }
            self.completed.insert(chat_id.to_string());
        }
        self.announce_statuses(cx);
        cx.notify();
    }

    fn post_notification(
        &self,
        kind: notifications::Kind,
        chat_id: &str,
        title: &str,
        message: &str,
        cx: &App,
    ) {
        notifications::post(
            kind,
            self.window_id,
            chat_id,
            title,
            message,
            self.window_active,
            cx,
        );
    }

    /// The agent called the `notify` tool: a desktop notification titled
    /// with its chat (the one running that call, else the shown one).
    pub fn agent_notify(&self, message: &str, cx: &App) {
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
        let chat = std::iter::once(&self.chat)
            .chain(self.parked.values())
            .find(|c| calling(&c.transcript))
            .unwrap_or(&self.chat);
        let title = title_of(&chat.chat_id, &chat.transcript);
        self.post_notification(
            notifications::Kind::Agent,
            &chat.chat_id,
            &title,
            message,
            cx,
        );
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
        let path = log::chats_dir().join(format!("{chat_id}.jsonl"));
        if path.is_file() {
            self.open_saved(&path, cx);
        }
    }

    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                // Only the status line moves: redraw it, not the chat.
                let busy = this.update(cx, |this, cx| {
                    this.live.update(cx, |_, cx| cx.notify());
                    this.chat.transcript.busy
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
    fn stop_session(&mut self) {
        let injected = std::mem::take(&mut self.chat.transcript.injected);
        let mut queued: Vec<String> = injected.iter().map(|t| self.chat.uninject(t)).collect();
        queued.append(&mut self.chat.queued);
        self.chat.stop_session();
        self.chat.queued = queued;
        self._ticker = None;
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
                .chat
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
        if mode == self.chat.session_mode {
            return;
        }
        let Some(session) = self.chat.session.as_mut() else {
            self.chat.session_mode = mode;
            return;
        };
        if session.set_approvals(mode) {
            self.chat.session_mode = mode;
        } else if !self.chat.transcript.working() {
            self.stop_session();
        }
    }

    fn cycle_provider(&mut self, _: &CycleProvider, _: &mut Window, cx: &mut Context<Self>) {
        if !self.chat.transcript.items.is_empty() {
            return; // A chat stays with its provider.
        }
        let all = ProviderKind::ALL;
        let i = all
            .iter()
            .position(|p| *p == self.chat.provider)
            .unwrap_or(0);
        self.chat.provider = all[(i + 1) % all.len()];
        self.chat.provider_pinned = true;
        self.stop_session();
        cx.notify();
    }

    fn ensure_session(&mut self, cx: &mut Context<Self>) -> bool {
        if self.chat.session.is_some() {
            return true;
        }
        let settings = &AppSettings::get(cx).chat;
        self.chat.session_mode = approval_mode(&settings.approvals);
        let (model, extra) = match self.chat.provider {
            ProviderKind::Claude => (&settings.claude_model, &settings.claude_args),
            ProviderKind::Codex => (&settings.codex_model, &settings.codex_args),
            ProviderKind::Antigravity => (&settings.antigravity_model, &settings.antigravity_args),
        };
        let mut extra_args = extra.clone();
        if settings.style_hint {
            extra_args = sai_chat::style_hint::with_style_hint(self.chat.provider, extra_args);
        }
        let (bridge, mut env) = bridge_args(self.chat.provider, self.window_id, cx);
        extra_args.extend(bridge);
        if self.chat.cwd != self.chat.project {
            env.extend(chat_worktree::build_env(&self.chat.project));
        }
        let opts = StartOptions {
            cwd: self.chat.cwd.clone(),
            resume: self.chat.transcript.session_id.clone(),
            model: (!model.is_empty()).then(|| model.clone()),
            approvals: self.chat.session_mode,
            extra_args,
            extra_dirs: self.extra_dirs.clone(),
            env,
        };
        let (tx, rx) = async_channel::unbounded::<ChatEvent>();
        match providers::start(self.chat.provider, opts, tx) {
            Ok(session) => {
                self.chat.session = Some(session);
                let chat_id = self.chat.chat_id.clone();
                self.chat.events = Some(cx.spawn(async move |this, cx| {
                    while let Ok(ev) = rx.recv().await {
                        // Drain whatever else arrived so a burst of deltas is one update.
                        let mut batch = vec![ev];
                        while let Ok(more) = rx.try_recv() {
                            batch.push(more);
                        }
                        if this
                            .update(cx, |this, cx| this.route_events(&chat_id, batch, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
                true
            }
            Err(e) => {
                self.push_local(
                    ChatEvent::Error {
                        message: e.to_string(),
                    },
                    cx,
                );
                false
            }
        }
    }

    fn ensure_log(&mut self) {
        if self.chat.log.is_some() {
            return;
        }
        let header = Header {
            chat_id: self.chat.chat_id.clone(),
            provider: self.chat.provider.id().into(),
            project: self.chat.project.clone(),
            created: log::now_secs(),
        };
        let dir = log::chats_dir();
        match ChatLog::create(&dir, &header) {
            Ok(l) => {
                self.chat.log_path = Some(dir.join(format!("{}.jsonl", self.chat.chat_id)));
                self.chat.log = Some(l);
            }
            Err(e) => {
                self.chat.log_error.get_or_insert_with(|| e.to_string());
            }
        }
    }

    /// Send the composer's text. While the agent is working it queues,
    /// injects or interrupts, per `chat.send_while_busy`; `alt`
    /// (ctrl/cmd-enter) interrupts, or injects when Enter interrupts.
    fn submit(&mut self, alt: bool, cx: &mut Context<Self>) {
        if self.closing.contains(&self.chat.chat_id) {
            return; // The text stays in the composer until it's done.
        }
        let text = self.composer.read(cx).text().trim().to_string();
        if text.is_empty() && self.chat.attachments.is_empty() && !self.has_pending_comments() {
            return;
        }
        self.composer.update(cx, |c, cx| c.set_text("", cx));
        let text = self.take_attachments(text, cx);
        // A typed reply answers the question the agent is waiting on.
        if let Some(id) = self.pending_question()
            && !text.is_empty()
        {
            self.answer_question(id, Vec::new(), Some(text), cx);
            return;
        }
        if self.chat.transcript.busy {
            let how = BusySend::for_setting(&AppSettings::get(cx).chat.send_while_busy, alt);
            match (how, self.chat.session.as_mut()) {
                // Stop the turn; the message goes first once it ends.
                (BusySend::Interrupt, Some(s)) => {
                    s.interrupt();
                    self.chat.transcript.stop_requested = true;
                    self.chat.queued.insert(0, text);
                    self.push_local(
                        ChatEvent::Notice {
                            text: "Interrupted".into(),
                        },
                        cx,
                    );
                }
                (BusySend::Inject, Some(_)) => self.inject(text, cx),
                _ => self.chat.queued.push(text),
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
        let provider = self.chat.provider;
        if !provider.can_inject() {
            if !std::mem::replace(&mut self.chat.inject_noticed, true) {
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
            self.chat.queued.push(text);
            return;
        }
        // Comments travel with it, as with any message.
        let text = self.attach_comments_at(text, WITH_INJECTED, cx);
        if text.trim().is_empty() {
            return;
        }
        let Some(s) = self.chat.session.as_mut() else {
            return self.restore_to_composer(text, cx);
        };
        match s.inject(&text) {
            Ok(Injected::Sent) => self.push_local(ChatEvent::Injected { text }, cx),
            // No turn to steer just now (Codex): after this one, as typed.
            Ok(Injected::Queue) => {
                let text = self.chat.uninject(&text);
                self.chat.queued.push(text);
            }
            Err(e) => {
                self.push_local(
                    ChatEvent::Error {
                        message: format!("Couldn't send: {e}"),
                    },
                    cx,
                );
                self.restore_to_composer(text, cx);
            }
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
        match chat_worktree::plan(
            enabled,
            self.chat.transcript.worktree.as_ref(),
            self.has_user_messages(),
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
                let cwd = chat_worktree::cwd_in(&self.chat.project, &path);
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
                self.chat.queued.push(text);
            }
        }
    }

    /// Messages held for this chat while it was out of view: send them now
    /// that it's open again.
    fn send_ready(&mut self, cx: &mut Context<Self>) {
        let Some(mut ready) = self.held.take_ready(&self.chat.chat_id) else {
            return;
        };
        if !self.has_pending_comments() {
            ready.texts.retain(|t| !t.is_empty());
        }
        if ready.texts.is_empty() {
            return;
        }
        if self.chat.transcript.busy {
            self.chat.queued.extend(ready.texts);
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
        self.ensure_log();
        let text = self.attach_comments(text, cx);
        if text.trim().is_empty() {
            return;
        }
        let first = !self.has_user_messages();
        if first && AppSettings::get(cx).chat.auto_title {
            self.generate_title(&text, cx);
        }
        self.push_local(ChatEvent::User { text: text.clone() }, cx);
        if let Some(s) = self.chat.session.as_mut()
            && let Err(e) = s.send(&text)
        {
            self.chat.session = None;
            self.push_local(
                ChatEvent::Error {
                    message: format!("Couldn't send: {e}"),
                },
                cx,
            );
            self.chat.transcript.busy = false;
            return;
        }
        self.chat.turn_started = Some(Instant::now());
        self.chat.last_turn = None;
        self.start_ticker(cx);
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

    /// Name the chat from its first message, in the background. The title
    /// lands beside the log even if the user has moved to another chat.
    fn generate_title(&mut self, first_message: &str, cx: &mut Context<Self>) {
        let chat_id = self.chat.chat_id.clone();
        let dir = log::chats_dir();
        if sai_chat::title::read(&dir, &chat_id).is_some() {
            return;
        }
        let (message, cwd) = (first_message.to_string(), self.chat.cwd.clone());
        cx.spawn(async move |this, cx| {
            let title = cx
                .background_executor()
                .spawn(async move {
                    let title = sai_chat::title::generate(&message, &cwd)?;
                    sai_chat::title::write(&dir, &chat_id, &title).ok()?;
                    Some((chat_id, title))
                })
                .await;
            let Some((chat_id, title)) = title else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.chat.chat_id == chat_id {
                    this.title = Some((chat_id, Some(title)));
                }
                cx.emit(ChatViewEvent::TitleChanged);
                cx.notify();
            });
        })
        .detach();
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
    fn message_text(&self, ix: usize) -> Option<String> {
        match self.chat.transcript.items.get(ix)? {
            Item::User(s) | Item::Assistant(s) => Some(s.clone()),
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
        let (pos, item) = self.menu?;
        let selected = self.sel.borrow().selected_text();
        let message = item.and_then(|ix| self.message_text(ix).map(|m| (ix, m)));
        let primary = if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl+"
        };
        let row = |id: &'static str, text: &'static str, keys: Option<String>, on: bool| {
            div()
                .id(id)
                .h(px(24.))
                .px(px(10.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(24.))
                .text_color(if on { t.fg } else { t.faint })
                .when(on, |d| d.cursor_pointer().hover(|d| d.bg(t.highlight)))
                .child(text)
                .children(keys.map(|k| {
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(10.5))
                        .text_color(t.faint)
                        .child(k)
                }))
        };
        let sep = || div().my(px(3.)).h(px(1.)).bg(t.line);
        let has_sel = selected.is_some();
        let menu = div()
            .occlude()
            .min_w(px(200.))
            .py(px(4.))
            .bg(t.surface)
            .border_1()
            .border_color(t.line_strong)
            .font_family(FONT_SANS)
            .text_size(px(12.))
            .flex()
            .flex_col()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.notify();
            }))
            .child(
                row("cm-copy", "Copy", Some(format!("{primary}C")), has_sel).when(has_sel, |d| {
                    d.on_click(
                        cx.listener(|this, _, window, cx| this.copy_selection(&Copy, window, cx)),
                    )
                }),
            )
            .child(row("cm-run", "Run in terminal", None, has_sel).when_some(
                selected,
                |d, text| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.menu = None;
                        cx.emit(ChatViewEvent::RunInTerminal {
                            command: text.trim_end().to_string(),
                        });
                        cx.notify();
                    }))
                },
            ))
            .child(sep())
            .when_some(message, |d, (ix, text)| {
                d.child(
                    row("cm-copy-msg", "Copy message", None, true).on_click(cx.listener(
                        move |this, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
                            this.menu = None;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    row("cm-sel-msg", "Select message", None, true).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.sel.borrow_mut().select_all(Some(ix));
                            this.menu = None;
                            cx.notify();
                        },
                    )),
                )
            })
            .child(
                row("cm-all", "Select all", Some(format!("{primary}A")), true).on_click(
                    cx.listener(|this, _, window, cx| this.select_all_text(&SelectAll, window, cx)),
                ),
            );
        Some(
            deferred(anchored().position(pos).snap_to_window().child(menu))
                .with_priority(1)
                .into_any_element(),
        )
    }

    fn stop_turn(&mut self, _: &StopTurn, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat.draft.is_some() {
            self.cancel_draft(window, cx);
            return;
        }
        if self.chat.transcript.busy
            && let Some(s) = self.chat.session.as_mut()
        {
            s.interrupt();
            self.chat.transcript.stop_requested = true;
            self.push_local(
                ChatEvent::Notice {
                    text: "Stopped".into(),
                },
                cx,
            );
        }
    }

    /// An answer with no agent to take it: the card can't be answered.
    fn expire_cards(&mut self, cx: &mut Context<Self>) {
        self.chat.transcript.expire_pending();
        self.list.reset(self.chat.transcript.items.len());
        self.push_local(
            ChatEvent::Notice {
                text: "That request expired: the agent isn't running any more.".into(),
            },
            cx,
        );
    }

    /// The newest approval card still waiting, by item index.
    fn newest_pending_approval(&self) -> Option<usize> {
        if !self.chat.transcript.waiting_on_user() {
            return None;
        }
        self.chat.transcript.items.iter().rposition(|i| {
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
        let Some(ix) = self.newest_pending_approval() else {
            return;
        };
        if let Some(Item::Approval { id, .. }) = self.chat.transcript.items.get(ix) {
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

    fn answer(&mut self, id: String, allow: bool, cx: &mut Context<Self>) {
        let Some(s) = self.chat.session.as_mut() else {
            return self.expire_cards(cx);
        };
        if let Err(e) = s.respond(&id, allow) {
            self.push_local(
                ChatEvent::Error {
                    message: format!("Couldn't answer: {e}"),
                },
                cx,
            );
            return;
        }
        self.push_local(ChatEvent::ApprovalAnswered { id, allow }, cx);
    }

    /// Send the last message again (after an error ended its turn).
    fn retry(&mut self, cx: &mut Context<Self>) {
        if self.chat.transcript.busy || self.closing.contains(&self.chat.chat_id) {
            return;
        }
        let Some(text) = self
            .chat
            .transcript
            .items
            .iter()
            .rev()
            .find_map(|i| match i {
                Item::User(t) => Some(sai_chat::comments::split(t).1.trim().to_string()),
                _ => None,
            })
        else {
            return;
        };
        if !text.is_empty() {
            self.send_text(text, cx);
        }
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
        let Some(s) = self.chat.session.as_mut() else {
            return self.expire_cards(cx);
        };
        if let Err(e) = s.answer_questions(&id, &answers, reply.as_deref()) {
            self.push_local(
                ChatEvent::Error {
                    message: format!("Couldn't answer: {e}"),
                },
                cx,
            );
            return;
        }
        self.push_local(ChatEvent::QuestionAnswered { id, answers, reply }, cx);
    }

    /// Click on an option. A lone single-choice question sends at once.
    fn pick(&mut self, id: &str, q: usize, opt: usize, cx: &mut Context<Self>) {
        let Some(Item::Question { questions, .. }) = self
            .chat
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
            .chat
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
    fn push_local(&mut self, ev: ChatEvent, cx: &mut Context<Self>) {
        self.on_events(vec![ev], cx);
        self.announce_statuses(cx);
    }

    /// Tell the chat list when any chat's status changed. Checked per event
    /// batch rather than per frame: the list reads the chats folder.
    fn announce_statuses(&mut self, cx: &mut Context<Self>) {
        let mut now: Vec<(String, ChatStatus)> = std::iter::once(&self.chat.chat_id)
            .chain(self.parked.keys())
            .chain(self.completed.iter())
            .filter_map(|id| Some((id.clone(), self.chat_status(id)?)))
            .collect();
        now.sort_by(|a, b| a.0.cmp(&b.0));
        now.dedup();
        if now != self.statuses {
            self.statuses = now;
            cx.emit(ChatViewEvent::StatusChanged);
        }
    }

    fn on_events(&mut self, events: Vec<ChatEvent>, cx: &mut Context<Self>) {
        let old_len = self.chat.transcript.items.len();
        let first_changed = old_len.saturating_sub(1);
        // Earlier items redrawn in place (tool results, answered cards).
        let mut touched: Vec<usize> = Vec::new();
        if events.iter().any(|e| matches!(e, ChatEvent::Error { .. })) {
            // Errors are often an expired login; the sign-in bar shows if so.
            crate::provider_auth::refresh(self.chat.provider, cx);
        }
        for ev in &events {
            // Auto-allowed sai-rs tools don't need a card (answered below).
            if auto_allowed(ev).is_some() {
                continue;
            }
            self.chat.before_apply(ev);
            self.chat.log_event(ev);
            if let Some(activity) = crate::follow_view::ToolActivity::from_event(ev, &self.chat.cwd)
            {
                cx.emit(ChatViewEvent::Tool(activity));
            }
            let items = &self.chat.transcript.items;
            let find = |pred: &dyn Fn(&Item) -> bool| items.iter().rposition(pred);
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
                // Running tools settle and open cards expire.
                ChatEvent::TurnDone { .. } | ChatEvent::Exited { .. } => {
                    touched.extend(items.iter().enumerate().filter_map(|(ix, i)| {
                        matches!(
                            i,
                            Item::Tool {
                                status: ToolStatus::Running,
                                ..
                            } | Item::Approval {
                                state: ApprovalState::Pending,
                                ..
                            } | Item::Question { answers: None, .. }
                        )
                        .then_some(ix)
                    }));
                }
                _ => {}
            }
            // Tool cards show whether their task still runs: redraw the
            // ones whose background state changes.
            if let ChatEvent::BackgroundTasks { tasks } = ev {
                let ids: HashSet<&str> = tasks
                    .iter()
                    .chain(self.chat.transcript.background.iter())
                    .filter_map(|t| t.tool_id.as_deref())
                    .collect();
                touched.extend(items.iter().enumerate().filter_map(|(ix, i)| {
                    matches!(i, Item::Tool { id, .. } if ids.contains(id.as_str())).then_some(ix)
                }));
            }
            if let ChatEvent::Exited { .. } = ev {
                self.chat.session = None;
                self.chat.events = None;
            }
            self.chat.transcript.apply(ev);
            // A CI card starts following its run once the call names it.
            if let ChatEvent::ToolStart { id, .. } | ChatEvent::ToolEnd { id, .. } = ev
                && let Some(Item::Tool { name, input, .. }) = self
                    .chat
                    .transcript
                    .items
                    .iter()
                    .rev()
                    .find(|i| matches!(i, Item::Tool { id: t, .. } if t == id))
                && is_watch(name)
                && input.as_object().is_some_and(|o| !o.is_empty())
            {
                let (id, input) = (id.clone(), input.clone());
                self.ensure_watch(&id, &input, cx);
            }
        }
        if self.chat.transcript.busy && self.chat.turn_started.is_none() {
            // A turn the agent started by itself (a background task ended).
            self.chat.turn_started = Some(Instant::now());
            self.chat.last_turn = None;
            self.start_ticker(cx);
        }
        if !self.chat.transcript.busy
            && let Some(started) = self.chat.turn_started.take()
        {
            self.chat.last_turn = Some(started.elapsed());
            // A mode change made mid-turn that needs a restart lands now.
            if self.chat.session.is_some()
                && self.chat.session_mode != approval_mode(&AppSettings::get(cx).chat.approvals)
            {
                let this = cx.entity().downgrade();
                cx.defer(move |cx| {
                    let _ = this.update(cx, |this, cx| this.apply_approvals(cx));
                });
            }
        }
        if events
            .iter()
            .any(|e| matches!(e, ChatEvent::TurnDone { .. }))
        {
            self.refresh_work(cx);
        }
        // Refused by the turn (it ended first): next in line, as typed.
        self.chat.requeue_refused(&events);
        let lost = if self.chat.session.is_none() {
            std::mem::take(&mut self.chat.transcript.injected)
        } else {
            Vec::new()
        };
        let send_next = !self.chat.transcript.busy && !self.chat.queued.is_empty();
        for id in events.iter().filter_map(auto_allowed) {
            let id = id.to_string();
            let this = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = this.update(cx, |this, cx| this.answer(id, true, cx));
            });
        }
        let new_len = self.chat.transcript.items.len();
        let items = &self.chat.transcript.items;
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
            .filter(|&ix| ix < from)
            .map(head)
            .collect();
        heads.sort_unstable();
        heads.dedup();
        for h in heads {
            self.list.splice(h..h + 1, 1);
        }
        self.list.splice(from..old_len, new_len - from);
        cx.notify();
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
            let next = self.chat.queued.remove(0);
            self.send_text(next, cx);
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
        let empty = self.chat.transcript.items.is_empty();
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
            .or_else(|| self.chat.transcript.title())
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
            .children(self.chat.log_error.as_ref().map(|e| {
                div()
                    .flex_none()
                    .px(px(12.))
                    .min_h(px(26.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(t.red)
                    .font_family(FONT_MONO)
                    .text_size(px(11.))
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
                    .p(px(22.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .map(|d| {
                        if off {
                            d.child(self.no_provider(&t, window, cx))
                        } else {
                            d.child(self.key_hints(&t, window, cx))
                        }
                    })
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(11.))
                            .text_color(t.faint)
                            .child(
                                std::iter::once(&self.chat.cwd)
                                    .chain(&self.extra_dirs)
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
                        .p(px(12.))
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
        .pb(px(16.))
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
