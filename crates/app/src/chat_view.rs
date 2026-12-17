//! The chat pane: transcript, composer, provider picker, usage meter.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FollowMode, FontWeight,
    ListAlignment, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, SharedString, Subscription, Task, Window, anchored, canvas, deferred, div, list,
    prelude::*, px,
};
use sai_chat::{
    ApprovalMode, ApprovalState, ChatEvent, Item, ProviderKind, Question, Session, StartOptions,
    ToolStatus, Transcript,
    auth::AuthStatus,
    log::{self, ChatLog, Header},
    providers,
};
use sai_git::{MergeOutcome, WorkSummary};
use sai_github::runs::{self, Run, State as RunState};
use sai_theme::{FONT_MONO, FONT_SANS, Theme};
use sai_ui::{
    InputEvent, TextInput,
    card::{self, Tone},
    keycap, label, markdown, panel_header, selection,
    text_input::{Backspace, Copy, Paste, SelectAll},
};

use crate::{
    actions::FocusChat,
    app_settings::AppSettings,
    chat_worktree::{self, Plan},
    notifications,
};

gpui::actions!(chat, [StopTurn, CycleProvider, AllowPending, DenyPending]);

struct Comment {
    /// Transcript item and block (see `markdown::blocks`) it's about.
    item: usize,
    block: usize,
    quote: String,
    text: String,
    /// Index of the user message that carried it, once sent.
    sent_in: Option<usize>,
}

struct Draft {
    item: usize,
    block: usize,
    quote: String,
    input: Entity<TextInput>,
    _sub: Subscription,
}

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

/// A canvas task the user ticked since the last message:
/// (canvas, task, state before, state now).
type CanvasUpdate = (String, String, bool, bool);

/// The approval id of a sai-rs tool call, which is allowed without asking:
/// those tools only draw tabs and write canvases.
fn auto_allowed(ev: &ChatEvent) -> Option<&str> {
    match ev {
        ChatEvent::Approval { id, tool, .. } if tool.starts_with("mcp__sai-rs__") => Some(id),
        _ => None,
    }
}

/// Everything that belongs to one chat rather than to the pane. The shown
/// chat's lives in `ChatView::chat`. A chat switched away from keeps its
/// state in `ChatView::parked` while its agent is still working (it keeps
/// running and logging until the turn and any background work end) or
/// while it holds unsent work (composer text, comments, canvas ticks).
/// Otherwise it's dropped: the log on disk has everything, and reopening
/// resumes the provider session.
struct ChatState {
    chat_id: String,
    provider: ProviderKind,
    /// The user chose this chat's provider (don't switch it for them).
    provider_pinned: bool,
    transcript: Transcript,
    session: Option<Box<dyn Session>>,
    /// Forwards the session's events to the view.
    events: Option<Task<()>>,
    log: Option<ChatLog>,
    log_path: Option<PathBuf>,
    /// The first failure to write the chat log, shown until the chat closes.
    log_error: Option<String>,
    /// The main project root (what the chat log records as its project).
    project: PathBuf,
    /// Where the agent runs: the chat's worktree, or `project`.
    cwd: PathBuf,
    /// Approval mode the running session uses.
    session_mode: ApprovalMode,
    turn_started: Option<Instant>,
    /// How long the last finished turn took ("✻ Worked for 12s").
    last_turn: Option<Duration>,
    /// Messages typed while a turn was running; sent in order afterwards.
    queued: Vec<String>,
    /// Comments on the agent's output, pending or already sent.
    comments: Vec<Comment>,
    /// Files and images to send with the next message.
    attachments: Vec<sai_chat::attachments::Attachment>,
    /// Canvas tasks the user ticked since the last message.
    canvas_updates: Vec<CanvasUpdate>,
    /// The comment being written, if any.
    draft: Option<Draft>,
    /// The composer's text while the chat is out of view.
    composer: String,
    expanded: HashSet<usize>,
    /// Open activity runs, by their first item (apart from `expanded`,
    /// which is that same item's own output).
    open_runs: HashSet<usize>,
    /// Options picked on pending questions: question id → per question.
    picks: HashMap<String, Vec<Vec<usize>>>,
    /// Background work just ended between turns; Claude reports on it in a
    /// turn of its own, so a parked agent must live until that turn is done.
    report_due: bool,
}

impl ChatState {
    fn new(provider: ProviderKind, project: PathBuf) -> Self {
        Self {
            chat_id: uuid::Uuid::new_v4().to_string(),
            provider,
            provider_pinned: false,
            transcript: Transcript::default(),
            session: None,
            events: None,
            log: None,
            log_path: None,
            log_error: None,
            cwd: project.clone(),
            project,
            session_mode: ApprovalMode::Ask,
            turn_started: None,
            last_turn: None,
            queued: Vec::new(),
            comments: Vec::new(),
            attachments: Vec::new(),
            canvas_updates: Vec::new(),
            draft: None,
            composer: String::new(),
            expanded: HashSet::new(),
            open_runs: HashSet::new(),
            picks: HashMap::new(),
            report_due: false,
        }
    }

    /// Still has something to do or show (worth keeping the agent alive).
    fn live(&self) -> bool {
        self.session.is_some()
            && (self.transcript.working() || self.report_due || !self.queued.is_empty())
    }

    /// Holds work the user hasn't sent yet (worth keeping out of view).
    fn has_unsent(&self) -> bool {
        !self.composer.trim().is_empty()
            || self.comments.iter().any(|c| c.sent_in.is_none())
            || !self.canvas_updates.is_empty()
            || self.draft.is_some()
    }

    /// End the agent process (the transcript and unsent work stay; queued
    /// messages go back to the composer).
    fn stop_session(&mut self) {
        let queued = std::mem::take(&mut self.queued);
        self.restore_unsent(queued);
        self.session = None;
        self.events = None;
        self.turn_started = None;
        self.last_turn = None;
        self.report_due = false;
    }

    /// Put messages that couldn't be sent back ahead of the composer text.
    fn restore_unsent(&mut self, texts: Vec<String>) {
        // Attachment lines go back to being chips.
        let texts: Vec<String> = texts
            .into_iter()
            .map(|t| {
                let (text, atts) = sai_chat::attachments::split(&t);
                for a in atts {
                    if !self.attachments.iter().any(|b| b.path == a.path) {
                        self.attachments.push(a);
                    }
                }
                text
            })
            .filter(|t| !t.trim().is_empty())
            .collect();
        if texts.is_empty() {
            return;
        }
        let mut all = texts.join("\n\n");
        if !self.composer.trim().is_empty() {
            all.push_str("\n\n");
            all.push_str(&self.composer);
        }
        self.composer = all;
    }

    /// Apply events while out of view: log them, auto-allow sai-rs tools,
    /// and send queued messages once a turn ends. Messages that can't go
    /// out any more go back to the chat's composer.
    fn on_events(&mut self, events: Vec<ChatEvent>) {
        for ev in &events {
            if let Some(id) = auto_allowed(ev) {
                if let Some(s) = self.session.as_mut()
                    && s.respond(id, true).is_ok()
                {
                    self.record(&ChatEvent::ApprovalAnswered {
                        id: id.to_string(),
                        allow: true,
                    });
                }
                continue;
            }
            match ev {
                ChatEvent::Exited { .. } => {
                    self.session = None;
                    self.events = None;
                    self.report_due = false;
                }
                ChatEvent::BackgroundTasks { tasks }
                    if tasks.is_empty()
                        && !self.transcript.background.is_empty()
                        && !self.transcript.busy =>
                {
                    self.report_due = true;
                }
                ChatEvent::TurnDone { .. } => self.report_due = false,
                _ => {}
            }
            self.record(ev);
        }
        if self.transcript.busy && self.turn_started.is_none() {
            // A turn the agent started by itself.
            self.turn_started = Some(Instant::now());
        }
        if !self.transcript.busy {
            self.turn_started = None;
            if !self.queued.is_empty() {
                let next = self.queued.remove(0);
                let sent = self.session.as_mut().is_some_and(|s| s.send(&next).is_ok());
                if sent {
                    self.record(&ChatEvent::User { text: next });
                    self.turn_started = Some(Instant::now());
                } else {
                    let mut unsent = vec![next];
                    unsent.append(&mut self.queued);
                    self.unsent_notice(unsent);
                }
            }
        }
    }

    /// Queued messages the agent will never get: back to the composer, with
    /// a line in the chat saying so.
    fn unsent_notice(&mut self, unsent: Vec<String>) {
        let n = unsent.iter().filter(|t| !t.trim().is_empty()).count();
        if n == 0 {
            return;
        }
        let what = if n == 1 {
            "A queued message wasn't sent".to_string()
        } else {
            format!("{n} queued messages weren't sent")
        };
        let back = if n == 1 { "it's" } else { "they're" };
        self.record(&ChatEvent::Notice {
            text: format!("{what}; {back} back in the message box."),
        });
        self.restore_unsent(unsent);
    }

    fn record(&mut self, ev: &ChatEvent) {
        self.log_event(ev);
        self.transcript.apply(ev);
    }

    /// Write `ev` to the chat log, remembering the first failure.
    fn log_event(&mut self, ev: &ChatEvent) {
        if let Some(log) = self.log.as_mut()
            && let Err(e) = log.record(ev)
            && self.log_error.is_none()
        {
            self.log_error = Some(e.to_string());
        }
    }
}

/// The desktop notification a batch of events calls for, if any: a chat
/// needs the user, or its turn ended (not when the user stopped it, nor
/// when a queued message goes out next).
fn notification_for(
    events: &[ChatEvent],
    t: &Transcript,
    more_queued: bool,
) -> Option<(notifications::Kind, String)> {
    use notifications::Kind;
    let needs = events.iter().rev().find_map(|ev| match ev {
        ChatEvent::Approval { title, .. } if auto_allowed(ev).is_none() => Some(title.clone()),
        ChatEvent::Question { questions, .. } => Some(
            questions
                .first()
                .map(|q| q.question.clone())
                .unwrap_or_default(),
        ),
        _ => None,
    });
    if let Some(m) = needs {
        return Some((Kind::NeedsYou, m));
    }
    let exited = events.iter().any(|e| matches!(e, ChatEvent::Exited { .. }));
    let ended = exited
        || events
            .iter()
            .any(|e| matches!(e, ChatEvent::TurnDone { .. }));
    if !ended || t.busy || t.turn_stopped || more_queued {
        return None;
    }
    let first_line = |m: &str| m.lines().next().unwrap_or("").chars().take(120).collect();
    let error = events.iter().find_map(|e| match e {
        ChatEvent::Error { message } => Some(first_line(message)),
        _ => None,
    });
    let crashed = || match t.items.last() {
        Some(Item::Error(m)) if exited => Some(first_line(m)),
        _ => None,
    };
    Some(match error.or_else(crashed) {
        Some(m) => (Kind::Failed, m),
        None => (Kind::Done, String::new()),
    })
}

/// A chat's title: its summarized one, else its first message.
fn title_of(chat_id: &str, transcript: &Transcript) -> String {
    sai_chat::title::read(&log::chats_dir(), chat_id)
        .or_else(|| transcript.title())
        .unwrap_or_default()
}

/// Messages held per chat while its worktree is being created. A chat in
/// `pending` has a prepare in flight; there is never more than one. A
/// prepare that finished while the user was on another chat leaves its
/// messages in `ready`, sent when that chat is opened again.
#[derive(Default)]
struct Held {
    pending: HashMap<String, Vec<String>>,
    ready: HashMap<String, Ready>,
}

/// Held messages whose worktree prepare is over.
#[derive(Debug, Default, PartialEq)]
struct Ready {
    texts: Vec<String>,
    /// The worktree couldn't be made: send in the project folder without
    /// trying again.
    failed: bool,
}

impl Held {
    fn preparing(&self, chat_id: &str) -> bool {
        self.pending.contains_key(chat_id)
    }

    /// Hold `text` for `chat_id`. True when no prepare is in flight for it
    /// yet (the caller starts one). An empty text (send comments) after
    /// another adds nothing: the comments ride along with the first send.
    fn hold(&mut self, chat_id: &str, text: String) -> bool {
        match self.pending.get_mut(chat_id) {
            Some(held) => {
                if !text.is_empty() || held.is_empty() {
                    held.push(text);
                }
                false
            }
            None => {
                self.pending.insert(chat_id.to_string(), vec![text]);
                true
            }
        }
    }

    /// The prepare for `chat_id` finished: its held messages, in order.
    fn finish(&mut self, chat_id: &str) -> Vec<String> {
        self.pending.remove(chat_id).unwrap_or_default()
    }

    /// The prepare finished while the user was elsewhere: keep its
    /// messages for when the chat is opened again. False if there were none.
    fn finish_away(&mut self, chat_id: &str, failed: bool) -> bool {
        let texts = self.finish(chat_id);
        if texts.is_empty() {
            return false;
        }
        let r = self.ready.entry(chat_id.to_string()).or_default();
        r.texts.extend(texts);
        r.failed |= failed;
        true
    }

    /// Messages waiting for `chat_id` to be opened (each handed out once).
    fn take_ready(&mut self, chat_id: &str) -> Option<Ready> {
        self.ready.remove(chat_id)
    }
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
    bg_rows: Entity<BackgroundRows>,
    /// Parsed markdown blocks per assistant item of the shown chat.
    md_blocks: HashMap<usize, BlockCache>,
}

/// An assistant message's parsed blocks (see `ChatView::blocks_for`).
struct BlockCache {
    /// Length and hash of the text they were parsed from.
    len: usize,
    hash: u64,
    /// Hash of the text before the last block.
    stem: u64,
    blocks: std::rc::Rc<Vec<markdown::Block>>,
}

/// A live CI card's state; polling stops when the task drops.
struct Watch {
    owner: String,
    repo: String,
    run: Option<Run>,
    error: Option<String>,
    _task: Task<()>,
}

/// Whether a tool call is drawn as a live CI card.
fn is_watch(name: &str) -> bool {
    name.ends_with("watch_github_run")
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `42s`, `3m12s`, `1h04m`.
fn fmt_dur(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m{:02}s", secs / 60, secs % 60),
        _ => format!("{}h{:02}m", secs / 3600, secs % 3600 / 60),
    }
}

fn run_tone(s: RunState) -> Tone {
    match s {
        RunState::Running => Tone::Running,
        RunState::Passed => Tone::Ok,
        RunState::Failed => Tone::Bad,
        RunState::Queued | RunState::Cancelled | RunState::Skipped => Tone::Neutral,
    }
}

fn approval_mode(s: &str) -> ApprovalMode {
    match s {
        "auto-edits" | "auto_edits" | "acceptEdits" => ApprovalMode::AutoEdits,
        "bypass" | "yolo" => ApprovalMode::Bypass,
        _ => ApprovalMode::Ask,
    }
}

/// Args that give a provider the sai-rs MCP tools (canvases, previews…).
fn bridge_args(provider: ProviderKind, window: u64, cx: &App) -> Vec<String> {
    let Some(crate::Bridge(info)) = cx.try_global::<crate::Bridge>() else {
        return Vec::new();
    };
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let (exe, exe_args) = sai_host::bridge_command(&exe);
    match provider {
        ProviderKind::Claude => {
            let path = sai_settings::data_dir()
                .join(format!("mcp-bridge-{}-{window}.json", std::process::id()));
            let json = sai_bridge::claude_mcp_config(&exe, &exe_args, info, window).to_string();
            if sai_settings::write_atomic(&path, json.as_bytes()).is_err() {
                return Vec::new();
            }
            vec!["--mcp-config".into(), path.to_string_lossy().into_owned()]
        }
        ProviderKind::Codex => sai_bridge::codex_overrides(&exe, &exe_args, info, window),
        // agy only supports persistent `agy mcp add`; don't touch the user's config.
        ProviderKind::Antigravity => Vec::new(),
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

/// Width of the speaker column left of each message.
// Fits the longest speaker label, ANTIGRAVITY, on one line.
const GUTTER: f32 = 84.;

fn is_activity(item: &Item) -> bool {
    match item {
        // CI cards stand on their own instead of folding into a run.
        Item::Tool { name, .. } => !is_watch(name),
        Item::Thinking(_) => true,
        _ => false,
    }
}

/// First item of the activity run containing `ix`.
fn run_start(items: &[Item], ix: usize) -> usize {
    let mut i = ix;
    while i > 0 && is_activity(&items[i - 1]) {
        i -= 1;
    }
    i
}

/// One past the last item of the activity run starting at `head`.
fn run_end(items: &[Item], head: usize) -> usize {
    let mut i = head;
    while i < items.len() && is_activity(&items[i]) {
        i += 1;
    }
    i
}

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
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

/// What a merge/discard job did: notices, and whether the worktree went.
struct Closed {
    notices: Vec<String>,
    /// Some(main checkout) after a merge, None after a discard.
    removed: Option<Option<PathBuf>>,
}

/// What the worktree card's buttons ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeAction {
    Diff,
    Merge,
    Discard,
}

/// Remove a chat's worktree (dependency links unlinked first, so the main
/// checkout's copies survive) and its branch.
fn remove_chat_worktree(repo: &Path, dir: &Path, branch: &str) -> std::io::Result<()> {
    chat_worktree::remove_worktree(repo, dir)?;
    sai_git::branch_delete(repo, branch)
}

/// The card's summary: `SAI/3F2A  4 files  +120 −18`.
fn card_line(label: &str, w: &WorkSummary) -> String {
    let n = w.files.len();
    let files = if n == 1 { "file" } else { "files" };
    format!("{label}  {n} {files}  +{} \u{2212}{}", w.added, w.removed)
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
            cx.observe_global::<crate::provider_auth::ProviderAuth>(|this, cx| {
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
            }),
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
        let live = cx.new(|_| LiveLine {
            chat: me.downgrade(),
        });
        let bg_rows = cx.new(|_| BackgroundRows {
            chat: me.downgrade(),
            widths: Default::default(),
            painted: Default::default(),
            started: Instant::now(),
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
            bg_rows,
            md_blocks: HashMap::new(),
        }
    }

    pub fn composer_focus(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }

    /// Focus the composer and type `text` into it (typing while focus is
    /// somewhere that doesn't take text).
    pub fn type_into_composer(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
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

    /// Recount the worktree's changes off the UI thread.
    fn refresh_work(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.worktree_dir().map(Path::to_path_buf) else {
            if self.work.take().is_some() {
                cx.notify();
            }
            return;
        };
        let (chat_id, project) = (self.chat.chat_id.clone(), self.chat.project.clone());
        cx.spawn(async move |this, cx| {
            let wt = dir.clone();
            let work = cx
                .background_executor()
                .spawn(async move {
                    let repo = sai_git::repo_root(&project)?;
                    let head = sai_git::head(&repo).ok()?;
                    sai_git::work_since(&wt, &head).ok()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // The user may have moved to another chat meanwhile.
                if this.chat.chat_id == chat_id && this.worktree_dir() == Some(dir.as_path()) {
                    this.work = work;
                    cx.notify();
                }
            });
        })
        .detach();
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

    /// The worktree card's MERGE/DISCARD can run now.
    fn can_close_worktree(&self) -> bool {
        !self.chat.transcript.busy
            && !self.held.preparing(&self.chat.chat_id)
            && !self.closing.contains(&self.chat.chat_id)
    }

    /// Commit leftover edits, merge the chat's branch into the main
    /// checkout's branch, then remove the worktree and branch.
    pub fn merge(&mut self, cx: &mut Context<Self>) {
        let (Some(dir), Some(branch)) = (
            self.worktree_dir().map(Path::to_path_buf),
            self.worktree_branch().map(str::to_string),
        ) else {
            return;
        };
        if !self.can_close_worktree() {
            return;
        }
        let label = self.branch_label();
        let title = self
            .chat_title()
            .unwrap_or_else(|| format!("sai-rs chat {label}"));
        let project = self.chat.project.clone();
        self.close_worktree(dir.clone(), cx, move || {
            let fail = |text: String| Closed {
                notices: vec![text],
                removed: None,
            };
            let Some(repo) = sai_git::repo_root(&project) else {
                return fail(format!("Couldn't merge {label}: not a git repository"));
            };
            let main = sai_git::status(&repo)
                .ok()
                .and_then(|s| s.branch)
                .unwrap_or_else(|| "the current branch".into());
            // Never merge a branch the agent switched away from.
            if sai_git::current_branch(&dir).as_deref() != Some(branch.as_str()) {
                return fail(format!(
                    "Couldn't merge {label}: its worktree isn't on {branch}"
                ));
            }
            if let Err(e) = sai_git::commit_all(&dir, &title) {
                return fail(format!("Couldn't merge {label}: {e}"));
            }
            match sai_git::merge_into(&repo, &branch, &format!("Merge chat: {title}")) {
                Ok(MergeOutcome::Merged) => {
                    let mut notices = vec![format!("Merged {label} into {main}.")];
                    if let Err(e) = remove_chat_worktree(&repo, &dir, &branch) {
                        notices.push(format!("Couldn't remove {label}'s worktree: {e}"));
                    }
                    let removed = (!dir.exists()).then_some(Some(repo));
                    Closed { notices, removed }
                }
                Ok(MergeOutcome::Conflict(_)) => fail(format!(
                    "{label} conflicts with {main}; nothing changed. Ask the agent to rebase \
                     onto {main}, then merge again."
                )),
                Ok(MergeOutcome::Refused(e)) => fail(format!("Couldn't merge {label}: {e}")),
                Err(e) => fail(format!("Couldn't merge {label}: {e}")),
            }
        });
    }

    /// Delete the chat's worktree and branch, work and all.
    pub fn discard(&mut self, cx: &mut Context<Self>) {
        let (Some(dir), Some(branch)) = (
            self.worktree_dir().map(Path::to_path_buf),
            self.worktree_branch().map(str::to_string),
        ) else {
            return;
        };
        if !self.can_close_worktree() {
            return;
        }
        let label = self.branch_label();
        let project = self.chat.project.clone();
        self.close_worktree(dir.clone(), cx, move || {
            let r = sai_git::repo_root(&project)
                .ok_or_else(|| std::io::Error::other("not a git repository"))
                .and_then(|repo| remove_chat_worktree(&repo, &dir, &branch));
            let notices = match r {
                Ok(()) => vec![format!("Discarded {label}.")],
                Err(e) => vec![format!("Couldn't discard {label}: {e}")],
            };
            Closed {
                notices,
                removed: (!dir.exists()).then_some(None),
            }
        });
    }

    /// Stop the agent, run `job` (merge or discard) off the UI thread, then
    /// show its notices and move the chat back to the project folder.
    fn close_worktree(
        &mut self,
        dir: PathBuf,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> Closed + Send + 'static,
    ) {
        // No agent may keep running in a folder about to be deleted.
        self.stop_session();
        let chat_id = self.chat.chat_id.clone();
        let log_path = self.chat.log_path.clone();
        self.closing.insert(chat_id.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let Closed { notices, removed } =
                cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update(cx, |this, cx| {
                this.closing.remove(&chat_id);
                // Tabs into the deleted folder close whichever chat is shown.
                if let Some(main) = removed {
                    cx.emit(ChatViewEvent::WorktreeClosed { dir, main });
                }
                if this.chat.chat_id != chat_id {
                    // Shown again when the chat is reopened (it then runs
                    // in the project folder if the worktree is gone).
                    if let Some(mut log) = log_path.and_then(|p| ChatLog::append_to(&p).ok()) {
                        for text in notices {
                            let _ = log.record(&ChatEvent::Notice { text });
                        }
                    }
                    cx.notify();
                    return;
                }
                for text in notices {
                    this.notice(text, cx);
                }
                if this.worktree_dir().is_none() {
                    this.stop_session();
                    let project = this.chat.project.clone();
                    this.set_cwd(project, cx);
                }
                this.work = None;
                this.refresh_work(cx);
                cx.notify();
            });
        })
        .detach();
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

    /// Stop the shown chat's agent. Queued messages stay queued (shown
    /// above the composer) and go out after the next turn.
    fn stop_session(&mut self) {
        let queued = std::mem::take(&mut self.chat.queued);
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
        extra_args.extend(bridge_args(self.chat.provider, self.window_id, cx));
        let opts = StartOptions {
            cwd: self.chat.cwd.clone(),
            resume: self.chat.transcript.session_id.clone(),
            model: (!model.is_empty()).then(|| model.clone()),
            approvals: self.chat.session_mode,
            extra_args,
            extra_dirs: self.extra_dirs.clone(),
            env: if self.chat.cwd != self.chat.project {
                chat_worktree::build_env(&self.chat.project)
            } else {
                Vec::new()
            },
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

    /// Send the composer's text. While the agent is working it queues or
    /// interrupts, per `chat.send_while_busy`; `alt` (ctrl/cmd-enter) does
    /// the other.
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
            let interrupt = (AppSettings::get(cx).chat.send_while_busy == "interrupt") != alt;
            match self.chat.session.as_mut().filter(|_| interrupt) {
                // Stop the turn; the message goes first once it ends.
                Some(s) => {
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
                None => self.chat.queued.push(text),
            }
            cx.notify();
            return;
        }
        self.send_text(text, cx);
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

    /// Create the chat's worktree off the UI thread, holding `text` (and
    /// anything typed meanwhile) until it's ready.
    fn prepare_worktree(&mut self, text: String, at: Option<PathBuf>, cx: &mut Context<Self>) {
        cx.notify();
        if !self.held.hold(&self.chat.chat_id, text) {
            return; // One prepare per chat; this one waits on it.
        }
        let chat_id = self.chat.chat_id.clone();
        let project = self.chat.project.clone();
        let provider = self.chat.provider;
        cx.spawn(async move |this, cx| {
            let (id, root) = (chat_id.clone(), project.clone());
            let result = cx
                .background_executor()
                .spawn(async move { chat_worktree::prepare(&root, &id, at.as_deref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.worktree_ready(&chat_id, provider, result, cx)
            });
        })
        .detach();
    }

    fn worktree_ready(
        &mut self,
        chat_id: &str,
        provider: ProviderKind,
        result: std::io::Result<chat_worktree::Prepared>,
        cx: &mut Context<Self>,
    ) {
        if self.chat.chat_id != chat_id {
            // The user is on another chat (coming back before now counts as
            // staying: same id). Keep the held messages for when the chat is
            // opened again, and record the worktree in its log so it runs
            // there. A brand-new chat has no log yet: create it so the chat
            // shows in the list and can be reopened.
            if !self.held.finish_away(chat_id, result.is_err()) && result.is_err() {
                return;
            }
            let dir = log::chats_dir();
            let path = dir.join(format!("{chat_id}.jsonl"));
            let log = if path.exists() {
                ChatLog::append_to(&path)
            } else {
                ChatLog::create(
                    &dir,
                    &Header {
                        chat_id: chat_id.to_string(),
                        provider: provider.id().into(),
                        project: self.chat.project.clone(),
                        created: log::now_secs(),
                    },
                )
            };
            if let (Ok(p), Ok(mut log)) = (result, log) {
                let _ = log.record(&ChatEvent::Worktree {
                    path: p.path,
                    branch: p.branch,
                });
            }
            cx.notify();
            return;
        }
        let held = self.held.finish(chat_id);
        match result {
            Ok(p) => {
                self.set_cwd(p.cwd, cx);
                self.ensure_log();
                self.push_local(
                    ChatEvent::Worktree {
                        path: p.path,
                        branch: p.branch,
                    },
                    cx,
                );
            }
            Err(e) => self.push_local(
                ChatEvent::Notice {
                    text: format!("Running in the project folder: {e}"),
                },
                cx,
            ),
        }
        let mut held = held;
        if !self.has_pending_comments() {
            // A held "send comments" whose comments are gone (reopening the
            // chat clears them) would send nothing and stall the queue.
            held.retain(|t| !t.is_empty());
        }
        // Straight to the agent: planning again would retry a failed
        // worktree for a chat that has no messages yet.
        self.send_held(held, false, cx);
        cx.notify();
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
        self.chat.composer = self.composer.read(cx).text().to_string();
        self.chat.restore_unsent(vec![text]);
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
            self.chat.log_event(ev);
            match ev {
                ChatEvent::ToolStart { id, name, input } => cx.emit(ChatViewEvent::Tool(
                    crate::follow_view::ToolActivity::Start {
                        id: id.clone(),
                        name: name.clone(),
                        input: input.clone(),
                        cwd: self.chat.cwd.clone(),
                    },
                )),
                ChatEvent::ToolEnd { id, is_error, .. } => {
                    cx.emit(ChatViewEvent::Tool(crate::follow_view::ToolActivity::End {
                        id: id.clone(),
                        is_error: *is_error,
                    }))
                }
                _ => {}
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
        if send_next {
            let next = self.chat.queued.remove(0);
            self.send_text(next, cx);
        }
    }

    // ---- comments ------------------------------------------------------

    fn has_pending_comments(&self) -> bool {
        self.chat.comments.iter().any(|c| c.sent_in.is_none())
            || !self.chat.canvas_updates.is_empty()
    }

    /// Remember a canvas task the user ticked; it goes out with the next
    /// message. Ticking it back cancels it.
    pub fn note_canvas_task(
        &mut self,
        canvas: String,
        task: String,
        done: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(i) = self
            .chat
            .canvas_updates
            .iter()
            .position(|u| u.0 == canvas && u.1 == task)
        {
            self.chat.canvas_updates[i].3 = done;
            if self.chat.canvas_updates[i].2 == done {
                self.chat.canvas_updates.remove(i);
            }
        } else {
            self.chat.canvas_updates.push((canvas, task, !done, done));
        }
        cx.notify();
    }

    /// Put pending comments ahead of `text` and mark them sent with the
    /// user message about to be added.
    fn attach_comments(&mut self, text: String, cx: &mut Context<Self>) -> String {
        let at = self.chat.transcript.items.len();
        let mut sent = Vec::new();
        let mut touched = Vec::new();
        for c in self
            .chat
            .comments
            .iter_mut()
            .filter(|c| c.sent_in.is_none())
        {
            sent.push(sai_chat::comments::Sent {
                quote: c.quote.clone(),
                text: c.text.clone(),
            });
            c.sent_in = Some(at);
            touched.push(c.item);
        }
        for ix in touched {
            self.list.splice(ix..ix + 1, 1);
        }
        let updates: Vec<String> = std::mem::take(&mut self.chat.canvas_updates)
            .into_iter()
            .map(|(canvas, task, _, done)| {
                format!(
                    "[Canvas update] {canvas}: {} \"{task}\"",
                    if done { "checked" } else { "unchecked" }
                )
            })
            .collect();
        cx.notify();
        let body = sai_chat::comments::compose(&sent, &text);
        if updates.is_empty() {
            body
        } else if body.trim().is_empty() {
            updates.join("\n")
        } else {
            // After the comments, which must lead for `comments::split`.
            format!("{body}\n\n{}", updates.join("\n"))
        }
    }

    fn start_comment(
        &mut self,
        item: usize,
        block: usize,
        quote: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input =
            cx.new(|cx| {
            TextInput::new("Comment…  (Enter to add, Esc to cancel)", cx)
                .multiline()
                .max_lines(10)
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev, window, cx| {
            if let InputEvent::Submit | InputEvent::SubmitAlt = ev {
                this.save_draft(window, cx);
            }
        });
        let old = self.chat.draft.take().map(|d| d.item);
        self.chat.draft = Some(Draft {
            item,
            block,
            quote,
            input: input.clone(),
            _sub: sub,
        });
        for ix in old.into_iter().chain([item]) {
            self.list.splice(ix..ix + 1, 1);
        }
        let handle = input.focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn save_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.chat.draft.take() else {
            return;
        };
        let text = d.input.read(cx).text().trim().to_string();
        if !text.is_empty() {
            self.chat.comments.push(Comment {
                item: d.item,
                block: d.block,
                quote: d.quote,
                text,
                sent_in: None,
            });
        }
        self.list.splice(d.item..d.item + 1, 1);
        let handle = self.composer.focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn cancel_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = self.chat.draft.take() {
            self.list.splice(d.item..d.item + 1, 1);
        }
        let handle = self.composer.focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn delete_comment(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.chat.comments.len() && self.chat.comments[i].sent_in.is_none() {
            let c = self.chat.comments.remove(i);
            self.list.splice(c.item..c.item + 1, 1);
            cx.notify();
        }
    }

    /// Send pending comments now, without a message.
    fn send_comments(&mut self, cx: &mut Context<Self>) {
        if !self.has_pending_comments() || self.closing.contains(&self.chat.chat_id) {
            return;
        }
        if self.chat.transcript.busy {
            self.chat.queued.push(String::new());
            cx.notify();
            return;
        }
        self.send_text(String::new(), cx);
    }

    /// The agent reply to the user message at `user_ix`.
    fn reply_to(&self, user_ix: usize) -> Option<usize> {
        self.chat
            .transcript
            .items
            .iter()
            .enumerate()
            .skip(user_ix + 1)
            .find_map(|(i, it)| match it {
                Item::Assistant(_) => Some(i),
                Item::User(_) => Some(usize::MAX),
                _ => None,
            })
            .filter(|i| *i != usize::MAX)
    }

    fn user_body(
        &self,
        ix: usize,
        text: &str,
        t: &Theme,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (sent, rest) = sai_chat::comments::split(text);
        let (rest, attached) = sai_chat::attachments::split(rest);
        div()
            .pl(px(10.))
            .border_l_2()
            .border_color(t.line_strong)
            .flex()
            .flex_col()
            .gap(px(6.))
            .font_family(FONT_SANS)
            .text_size(px(font_size))
            .text_color(t.fg)
            .when(!sent.is_empty(), |d| {
                d.child(label(
                    if sent.len() == 1 {
                        "1 comment".to_string()
                    } else {
                        format!("{} comments", sent.len())
                    },
                    t.accent,
                ))
                .children(sent.into_iter().map(|c| {
                    let first = c.quote.lines().next().unwrap_or("").trim_start();
                    // Drop list and heading markers: "- x", "2. x", "## x".
                    let first = first
                        .strip_prefix("- ")
                        .or_else(|| first.strip_prefix("* "))
                        .or_else(|| {
                            first
                                .split_once(". ")
                                .filter(|(n, _)| n.parse::<u32>().is_ok())
                                .map(|(_, r)| r)
                        })
                        .unwrap_or_else(|| first.trim_start_matches('#').trim_start());
                    let first = first.chars().take(90).collect::<String>();
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(11.))
                                .text_color(t.faint)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(format!("› {first}")),
                        )
                        .child(c.text)
                }))
            })
            .when(!rest.trim().is_empty(), |d| {
                let text: SharedString = rest.to_string().into();
                let key = (ix, 0, 0);
                let range = self.sel.borrow().range_for(key, text.len());
                let styled = gpui::StyledText::new(text.clone()).with_highlights(range.map(|r| {
                    (
                        r,
                        gpui::HighlightStyle {
                            background_color: Some(markdown::selection_color(t)),
                            ..Default::default()
                        },
                    )
                }));
                let layout = styled.layout().clone();
                self.sel
                    .borrow_mut()
                    .register(key, text, Some(layout), "\n\n");
                d.child(selection::track(&self.sel, key, styled))
            })
            .when(!attached.is_empty(), |d| {
                d.child(self.sent_attachments(ix, attached, t, cx))
            })
            .into_any_element()
    }

    /// The commentable blocks of assistant item `ix`, parsed once per text:
    /// while a reply streams, only its last block is parsed again.
    fn blocks_for(&mut self, ix: usize, text: &str) -> std::rc::Rc<Vec<markdown::Block>> {
        use std::hash::{Hash, Hasher};
        let prefix_hash = |end: usize| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            text.get(..end).hash(&mut h);
            h.finish()
        };
        if let Some(c) = self.md_blocks.get(&ix)
            && c.len == text.len()
            && c.hash == prefix_hash(c.len)
        {
            return c.blocks.clone();
        }
        let blocks = match self.md_blocks.get(&ix) {
            // Grew without changing what came before its last block.
            Some(c)
                if c.len < text.len()
                    && c.blocks
                        .last()
                        .is_some_and(|b| c.stem == prefix_hash(b.range.start)) =>
            {
                markdown::blocks_extend(text, &c.blocks)
            }
            _ => markdown::blocks(text),
        };
        let stem = prefix_hash(blocks.last().map_or(0, |b| b.range.start));
        let blocks = std::rc::Rc::new(blocks);
        self.md_blocks.insert(
            ix,
            BlockCache {
                len: text.len(),
                hash: prefix_hash(text.len()),
                stem,
                blocks: blocks.clone(),
            },
        );
        blocks
    }

    fn assistant_body(
        &mut self,
        ix: usize,
        text: &str,
        t: &Theme,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blocks = self.blocks_for(ix, text);
        let me = cx.entity().downgrade();
        let on_link: markdown::LinkHandler = {
            let me = me.clone();
            std::rc::Rc::new(move |target, _, cx| {
                let _ = me.update(cx, |this, cx| this.open_link(target, cx));
            })
        };
        let on_preview: markdown::PreviewHandler = {
            let me = me.clone();
            std::rc::Rc::new(move |lang, code, _, cx| {
                let _ = me.update(cx, |_, cx| {
                    cx.emit(ChatViewEvent::Preview {
                        lang: lang.to_string(),
                        code: code.to_string(),
                    })
                });
            })
        };
        let on_run: markdown::RunHandler = std::rc::Rc::new(move |command, _, cx| {
            let _ = me.update(cx, |_, cx| {
                cx.emit(ChatViewEvent::RunInTerminal {
                    command: command.to_string(),
                })
            });
        });
        let hooks = markdown::Hooks {
            on_link: Some(on_link),
            on_preview: Some(on_preview),
            base_dir: Some(self.chat.cwd.clone()),
            on_run: Some(on_run),
            select: None,
        };
        let mut col = div().w_full().flex().flex_col();
        for (bi, b) in blocks.iter().enumerate() {
            let src = text[b.range.clone()].to_string();
            let gap = match bi {
                0 => 0.,
                _ if b.list_item && blocks[bi - 1].list_item => 3.,
                _ => 10.,
            };
            let group: SharedString = format!("blk-{ix}-{bi}").into();
            let quote = src.clone();
            let has_comments = self
                .chat
                .comments
                .iter()
                .any(|c| c.item == ix && c.block == bi);
            col = col.child(
                div()
                    .group(group.clone())
                    .relative()
                    // Reach into the gutter so the + stays hovered.
                    .ml(px(-30.))
                    .pl(px(30.))
                    .mt(px(gap))
                    .child(markdown::render_linked(
                        &src,
                        format!("m{ix}-{bi}"),
                        font_size,
                        t,
                        markdown::Hooks {
                            select: Some(markdown::Select {
                                reg: self.sel.clone(),
                                item: ix,
                                block: bi,
                            }),
                            ..hooks.clone()
                        },
                    ))
                    .child(
                        div()
                            .id(SharedString::from(format!("add-cmt-{ix}-{bi}")))
                            .absolute()
                            .left(px(4.))
                            .top(px(1.))
                            .size(px(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_1()
                            .border_color(t.line_strong)
                            .bg(t.surface)
                            .font_family(FONT_MONO)
                            .text_size(px(12.))
                            .text_color(t.accent)
                            .cursor_pointer()
                            .opacity(if has_comments { 0.6 } else { 0. })
                            .group_hover(group, |s| s.opacity(1.))
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_comment(ix, bi, quote.clone(), window, cx)
                            }))
                            .child("+"),
                    ),
            );
            for (ci, c) in self
                .chat
                .comments
                .iter()
                .enumerate()
                .filter(|(_, c)| c.item == ix && c.block == bi)
            {
                col = col.child(self.comment_card(ci, c, t, font_size, cx));
            }
            if let Some(d) = self
                .chat
                .draft
                .as_ref()
                .filter(|d| d.item == ix && d.block == bi)
            {
                col = col.child(
                    div()
                        .mt(px(6.))
                        .px(px(10.))
                        .py(px(6.))
                        .border_l_2()
                        .border_color(t.accent)
                        .bg(t.surface)
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(label("Comment", t.accent))
                        .child(
                            div()
                                .font_family(FONT_SANS)
                                .text_size(px(font_size * 0.95))
                                .text_color(t.fg)
                                .child(d.input.clone()),
                        ),
                );
            }
        }
        col.into_any_element()
    }

    fn comment_card(
        &self,
        ci: usize,
        c: &Comment,
        t: &Theme,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let reply = c.sent_in.and_then(|u| self.reply_to(u));
        div()
            .mt(px(6.))
            .px(px(10.))
            .py(px(6.))
            .border_l_2()
            .border_color(if c.sent_in.is_some() {
                t.line_strong
            } else {
                t.accent
            })
            .bg(t.surface)
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .font_family(FONT_MONO)
                    .text_size(px(10.5))
                    .child(label(
                        "Comment",
                        if c.sent_in.is_some() {
                            t.muted
                        } else {
                            t.accent
                        },
                    ))
                    .child(div().text_color(t.faint).child(match (c.sent_in, reply) {
                        (None, _) => "pending · goes with your next message",
                        (Some(_), None) => "sent",
                        (Some(_), Some(_)) => "sent ·",
                    }))
                    .when_some(reply, |d, r| {
                        d.child(
                            div()
                                .id(("cmt-reply", ci))
                                .text_color(t.accent)
                                .cursor_pointer()
                                .hover(|d| d.underline())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.list.scroll_to_reveal_item(r);
                                    cx.notify();
                                }))
                                .child("reply ↓"),
                        )
                    })
                    .child(div().flex_1())
                    .when(c.sent_in.is_none(), |d| {
                        d.child(
                            div()
                                .id(("cmt-del", ci))
                                .px(px(4.))
                                .text_color(t.faint)
                                .cursor_pointer()
                                .hover(|d| d.text_color(t.red))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.delete_comment(ci, cx)),
                                )
                                .child("✕"),
                        )
                    }),
            )
            .child(
                div()
                    .font_family(FONT_SANS)
                    .text_size(px(font_size * 0.95))
                    .text_color(t.fg)
                    .child(c.text.clone()),
            )
            .into_any_element()
    }

    /// `SAI/3F2A  4 files  +120 −18   [DIFF] [MERGE] [DISCARD]` above the
    /// composer while the chat's worktree holds work.
    fn worktree_card(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.worktree_dir()?;
        let work = self.work()?;
        let enabled = self.can_close_worktree();
        let button = |id: &'static str, text: &'static str, action, on: bool| {
            div()
                .id(id)
                .h(px(20.))
                .px(px(8.))
                .flex()
                .items_center()
                .border_1()
                .border_color(t.line)
                .when(on, |d| {
                    d.cursor_pointer().hover(|d| d.bg(t.highlight)).on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(ChatViewEvent::Worktree(action))),
                    )
                })
                .child(label(text, if on { t.muted } else { t.faint }))
        };
        Some(
            div()
                .px(px(12.))
                .h(px(28.))
                .flex()
                .items_center()
                .gap(px(8.))
                .border_b_1()
                .border_color(t.line)
                .font_family(FONT_MONO)
                .text_size(px(11.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(t.muted)
                        .child(card_line(&self.branch_label(), work)),
                )
                .child(button("wt-diff", "Diff", WorktreeAction::Diff, true))
                .child(button("wt-merge", "Merge", WorktreeAction::Merge, enabled))
                .child(button(
                    "wt-discard",
                    "Discard",
                    WorktreeAction::Discard,
                    enabled,
                ))
                .into_any_element(),
        )
    }

    /// "2 comments pending · Send now" above the composer.
    fn comments_bar(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let n = self
            .chat
            .comments
            .iter()
            .filter(|c| c.sent_in.is_none())
            .count();
        let u = self.chat.canvas_updates.len();
        let mut parts = Vec::new();
        match n {
            0 => {}
            1 => parts.push("1 comment".to_string()),
            n => parts.push(format!("{n} comments")),
        }
        match u {
            0 => {}
            1 => parts.push("1 canvas update".to_string()),
            u => parts.push(format!("{u} canvas updates")),
        }
        let what = parts.join(" · ");
        (n + u > 0).then(|| {
            div()
                .px(px(12.))
                .h(px(28.))
                .flex()
                .items_center()
                .gap(px(8.))
                .border_b_1()
                .border_color(t.line)
                .font_family(FONT_MONO)
                .text_size(px(11.))
                .child(div().text_color(t.accent).child("●"))
                .child(
                    div()
                        .flex_1()
                        .text_color(t.muted)
                        .child(format!("{what} pending · sent with your next message")),
                )
                .child(
                    div()
                        .id("send-comments")
                        .h(px(20.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .border_1()
                        .border_color(t.line)
                        .cursor_pointer()
                        .hover(|d| d.bg(t.highlight))
                        .on_click(cx.listener(|this, _, _, cx| this.send_comments(cx)))
                        .child(label("Send now", t.muted)),
                )
                .into_any_element()
        })
    }

    // ---- rendering -----------------------------------------------------

    fn toggle_run(&mut self, head: usize, cx: &mut Context<Self>) {
        if !self.chat.open_runs.remove(&head) {
            self.chat.open_runs.insert(head);
        }
        self.list.splice(head..head + 1, 1);
        cx.notify();
    }

    /// Follow the CI runs of a chat just shown: the newest few cards (each
    /// polls GitHub); older ones load when clicked.
    fn start_watches(&mut self, cx: &mut Context<Self>) {
        let calls: Vec<(String, serde_json::Value)> = self
            .chat
            .transcript
            .items
            .iter()
            .rev()
            .filter_map(|i| match i {
                Item::Tool {
                    id, name, input, ..
                } if is_watch(name) => Some((id.clone(), input.clone())),
                _ => None,
            })
            .take(3)
            .collect();
        for (id, input) in calls {
            self.ensure_watch(&id, &input, cx);
        }
    }

    /// Start following the run a `watch_github_run` call names, once.
    fn ensure_watch(&mut self, id: &str, input: &serde_json::Value, cx: &mut Context<Self>) {
        if self.watches.contains_key(id) {
            return;
        }
        let s = |k: &str| input.get(k).and_then(|v| v.as_str()).map(str::to_string);
        let (owner, repo, run_id) = match s("url").as_deref().and_then(runs::parse_run_url) {
            Some((o, r, i)) => (o, r, Some(i)),
            None => (
                s("owner").unwrap_or_default(),
                s("repo").unwrap_or_default(),
                input
                    .get("run_id")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok())),
            ),
        };
        let (branch, workflow) = (s("branch"), s("workflow"));
        // During a live turn the run was just started: skip older ones for
        // a while. In a reopened chat, show the newest.
        let after = if self.chat.transcript.busy {
            unix_now().saturating_sub(120)
        } else {
            0
        };
        let key = id.to_string();
        let (o, r) = (owner.clone(), repo.clone());
        let task = cx.spawn(async move |this, cx| {
            let token = cx
                .background_executor()
                .spawn(async { runs::token() })
                .await;
            let begun = Instant::now();
            let mut run_id = run_id;
            let mut failures = 0;
            loop {
                let (o, r, b, w, tok) = (
                    o.clone(),
                    r.clone(),
                    branch.clone(),
                    workflow.clone(),
                    token.clone(),
                );
                // Until a run that started after the call turns up, show
                // the newest one; settle for it after 3 minutes.
                let settle = begun.elapsed() > Duration::from_secs(180);
                let res: Result<(Option<Run>, bool), String> = cx
                    .background_executor()
                    .spawn(async move {
                        let tok = tok.as_deref();
                        let find = |after| {
                            runs::find_run(&o, &r, b.as_deref(), w.as_deref(), after, tok)
                                .map_err(|e| e.to_string())
                        };
                        let (id, locked) = match run_id {
                            Some(i) => (Some(i), true),
                            None => match find(after)? {
                                Some(i) => (Some(i), true),
                                None if after == 0 => (None, false),
                                None => (find(0)?, settle),
                            },
                        };
                        match id {
                            Some(i) => runs::run(&o, &r, i, tok)
                                .map(|run| (Some(run), locked))
                                .map_err(|e| e.to_string()),
                            None => Ok((None, locked)),
                        }
                    })
                    .await;
                let mut done = false;
                let res = match res {
                    Ok((run, locked)) => {
                        failures = 0;
                        if let (Some(r), true) = (&run, locked) {
                            run_id = Some(r.id);
                            done = r.state.done();
                        }
                        Ok(run)
                    }
                    Err(e) => {
                        failures += 1;
                        Err(e)
                    }
                };
                let key = key.clone();
                if this
                    .update(cx, |this, cx| this.watch_updated(&key, res, cx))
                    .is_err()
                    || done
                    || failures >= 10
                {
                    return;
                }
                // Signed out, GitHub allows 60 calls an hour.
                let secs = match (&token, failures) {
                    (_, 1..) => 30,
                    (Some(_), _) => 6,
                    (None, _) => 120,
                };
                cx.background_executor()
                    .timer(Duration::from_secs(secs))
                    .await;
            }
        });
        self.watches.insert(
            id.to_string(),
            Watch {
                owner,
                repo,
                run: None,
                error: None,
                _task: task,
            },
        );
    }

    fn watch_updated(
        &mut self,
        id: &str,
        res: Result<Option<Run>, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(w) = self.watches.get_mut(id) else {
            return;
        };
        match res {
            Ok(run) => {
                if run.is_some() {
                    w.run = run;
                }
                w.error = None;
            }
            Err(e) => w.error = Some(e),
        }
        if let Some(ix) = self
            .chat
            .transcript
            .items
            .iter()
            .rposition(|i| matches!(i, Item::Tool { id: t, .. } if t == id))
        {
            self.list.splice(ix..ix + 1, 1);
        }
        cx.notify();
    }

    /// The live CI card for a `watch_github_run` call.
    fn watch_card(
        &mut self,
        ix: usize,
        id: &str,
        input: &serde_json::Value,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(w) = self.watches.get(id) else {
            // An older card in a reopened chat: loads when clicked (each
            // card polls GitHub).
            let what = input
                .get("url")
                .or_else(|| input.get("workflow"))
                .or_else(|| input.get("repo"))
                .and_then(|v| v.as_str())
                .unwrap_or("CI run")
                .to_string();
            let (id, input) = (id.to_string(), input.clone());
            return card::frame(t)
                .child(
                    div()
                        .id(("watch-load", ix))
                        .cursor_pointer()
                        .hover(|d| d.bg(t.highlight))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ensure_watch(&id, &input, cx);
                            cx.notify();
                        }))
                        .child(card::header(
                            t,
                            card::tag(t, "run", Tone::Neutral),
                            what,
                            Some("show ↻".into()),
                        )),
                )
                .into_any_element();
        };
        let repo = format!("{}/{}", w.owner, w.repo);
        let Some(run) = w.run.clone() else {
            let what = input
                .get("workflow")
                .or_else(|| input.get("branch"))
                .and_then(|v| v.as_str())
                .map(|s| format!(" · {s}"))
                .unwrap_or_default();
            let line = match &w.error {
                Some(e) => card::row(t, Tone::Bad, e.clone(), "", Tone::Neutral),
                None => card::row(t, Tone::Neutral, "looking for the run…", "", Tone::Neutral),
            };
            return card::frame(t)
                .child(card::header(
                    t,
                    card::tag(t, "waiting", Tone::Neutral),
                    format!("{repo}{what}"),
                    None,
                ))
                .child(card::body().child(line))
                .into_any_element();
        };
        let tone = run_tone(run.state);
        let now = unix_now();
        let end = if run.state.done() {
            run.updated.unwrap_or(now)
        } else {
            now
        };
        let took = run.started.map(|s| fmt_dur(end.saturating_sub(s)));
        let open = !run.state.done() || self.chat.expanded.contains(&ix);
        let url = run.url.clone();
        let open_link = card::action(t, "open ↗")
            .id(("watch-open", ix))
            .on_click(move |_, _, cx| sai_webview::open_url(&url, cx));
        let title = div().flex().gap(px(6.)).child(run.workflow.clone()).child(
            div().text_color(t.muted).child(format!(
                "· {}",
                if run.branch.is_empty() {
                    &run.title
                } else {
                    &run.branch
                }
            )),
        );
        if !open {
            // Settled: one line; click to see the jobs again.
            let jobs = run.jobs.len();
            let summary = match took {
                Some(d) => format!("{jobs} jobs · {d}"),
                None => format!("{jobs} jobs"),
            };
            return card::frame(t)
                .child(
                    div()
                        .id(("watch", ix))
                        .font_family(FONT_MONO)
                        .text_size(px(11.5))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .px(px(10.))
                        .py(px(5.))
                        .cursor_pointer()
                        .hover(|d| d.bg(t.highlight))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
                        .child(card::tag(t, run.state.label(), tone))
                        .child(
                            div()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(title),
                        )
                        .child(div().flex_none().text_color(t.faint).child(summary))
                        .child(open_link),
                )
                .into_any_element();
        }
        let note = match took {
            Some(d) => format!("#{} · {d}", run.number),
            None => format!("#{}", run.number),
        };
        let mut body = card::body();
        if run.jobs.is_empty() {
            body = body.child(card::row(t, tone, "waiting for jobs…", "", Tone::Neutral));
        }
        let (mut done, mut running) = (0usize, 0usize);
        for job in &run.jobs {
            let jt = run_tone(job.state);
            let elapsed = job
                .started
                .map(|s| fmt_dur(job.finished.unwrap_or(now).saturating_sub(s)));
            let (note, note_tone) = match job.state {
                RunState::Running => {
                    running += 1;
                    let at = job.step.clone().unwrap_or_else(|| "running".into());
                    let note = match &elapsed {
                        Some(e) => format!("{at} · {e}"),
                        None => at,
                    };
                    (note, Tone::Running)
                }
                RunState::Failed => {
                    done += 1;
                    let note = job
                        .step
                        .clone()
                        .map_or_else(|| "failed".into(), |s| format!("failed: {s}"));
                    (note, Tone::Bad)
                }
                RunState::Queued => ("queued".into(), Tone::Neutral),
                other => {
                    done += 1;
                    let note = if other == RunState::Passed {
                        elapsed.unwrap_or_default()
                    } else {
                        other.label().to_string()
                    };
                    (note, Tone::Neutral)
                }
            };
            body = body.child(card::row(t, jt, job.name.clone(), note, note_tone));
        }
        if !run.jobs.is_empty() && !run.state.done() {
            let n = run.jobs.len() as f32;
            body = body.child(card::progress(t, done as f32 / n, running as f32 / n));
        }
        if let Some(e) = &w.error {
            body = body.child(card::excerpt(t, e.clone()));
        }
        let head = card::header(
            t,
            card::tag(t, run.state.label(), tone),
            title,
            Some(note.into()),
        );
        let head = if run.state.done() {
            div()
                .id(("watch", ix))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
                .child(head)
                .into_any_element()
        } else {
            head.into_any_element()
        };
        let sha = if run.sha.is_empty() {
            run.branch.clone()
        } else {
            format!("{} · {}", run.branch, run.sha)
        };
        card::frame(t)
            .child(head)
            .child(body)
            .child(card::footer(t).child(repo).child(sha).child(open_link))
            .into_any_element()
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.chat.expanded.remove(&ix) {
            self.chat.expanded.insert(ix);
        }
        // Items inside a run draw from the run's first item.
        let head = if self.chat.transcript.items.get(ix).is_some_and(is_activity) {
            run_start(&self.chat.transcript.items, ix)
        } else {
            ix
        };
        self.list.splice(head..head + 1, 1);
        cx.notify();
    }

    /// The delta-style status line above the composer: what the agent is
    /// doing right now, or how long the last turn took.
    fn live_line(&self, t: &Theme) -> Option<AnyElement> {
        let row = |glyph: SharedString, glyph_color, text: String, rest: String| {
            div()
                .flex_none()
                .px(px(22.))
                .h(px(26.))
                .flex()
                .items_center()
                .gap(px(8.))
                .font_family(FONT_MONO)
                .text_size(px(11.5))
                // The frames differ in width and some come from a fallback
                // font; a fixed box centred both ways keeps them from
                // drifting to its top-left corner.
                .child(
                    div()
                        .flex_none()
                        .size(px(14.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .line_height(px(14.))
                        .text_size(px(13.))
                        .text_color(glyph_color)
                        .child(glyph),
                )
                .child(div().text_color(t.fg).child(text))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(t.faint)
                        .child(rest),
                )
                .into_any_element()
        };
        if self.held.preparing(&self.chat.chat_id) {
            return Some(row(
                "·".into(),
                t.faint,
                "Preparing worktree…".into(),
                String::new(),
            ));
        }
        if self.closing.contains(&self.chat.chat_id) {
            return Some(row(
                "·".into(),
                t.faint,
                format!("Closing {}…", self.branch_label()),
                String::new(),
            ));
        }
        let Some(started) = self.chat.turn_started.filter(|_| self.chat.transcript.busy) else {
            return self.chat.last_turn.map(|d| {
                row(
                    "✻".into(),
                    t.faint,
                    String::new(),
                    format!("Worked for {}", fmt_duration(d)),
                )
            });
        };
        let elapsed = started.elapsed();
        // This turn: everything since the last thing you sent.
        let items = &self.chat.transcript.items;
        let turn_start = items
            .iter()
            .rposition(|i| matches!(i, Item::User(_)))
            .map_or(0, |i| i + 1);
        let turn = &items[turn_start..];
        let tools = turn
            .iter()
            .filter(|i| matches!(i, Item::Tool { .. }))
            .count();
        let verb = match turn.last() {
            Some(Item::Tool {
                name,
                input,
                status: ToolStatus::Running,
                ..
            }) => tool_verb(name, &providers::summarize_input(name, input)),
            Some(Item::Thinking(_)) => "Thinking…".to_string(),
            Some(Item::Assistant(_)) => "Writing…".to_string(),
            Some(Item::Approval {
                state: ApprovalState::Pending,
                ..
            }) => "Waiting for your approval…".to_string(),
            Some(Item::Question { answers: None, .. }) => "Waiting for your answer…".to_string(),
            _ => {
                const IDLE: [&str; 6] = [
                    "Pondering",
                    "Tinkering",
                    "Percolating",
                    "Noodling",
                    "Brewing",
                    "Mulling",
                ];
                let pick = (self.chat.chat_id.bytes().map(usize::from).sum::<usize>() + turn_start)
                    % IDLE.len();
                format!("{}…", IDLE[pick])
            }
        };
        const FRAMES: [&str; 6] = ["·", "✢", "✳", "✶", "✻", "✽"];
        let n = FRAMES.len() * 2 - 2;
        let step = (elapsed.as_millis() / 120) as usize % n;
        let frame = FRAMES[if step < FRAMES.len() { step } else { n - step }];
        let mut rest = format!("({}", fmt_duration(elapsed));
        if tools > 0 {
            rest.push_str(&format!(
                " · {}",
                if tools == 1 {
                    "1 tool".into()
                } else {
                    format!("{tools} tools")
                }
            ));
        }
        rest.push_str(" · esc to stop)");
        Some(row(frame.into(), t.accent, verb, rest))
    }

    fn render_item(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = *cx.global::<Theme>();
        let Some(item) = self.chat.transcript.items.get(ix) else {
            return div().into_any_element();
        };
        let (speaker, body): (Option<(SharedString, gpui::Rgba)>, AnyElement) = if is_activity(item)
        {
            // A run of thinking and tool calls draws once, from its first item.
            if run_start(&self.chat.transcript.items, ix) != ix {
                return div().into_any_element();
            }
            (None, self.activity(ix, &t, cx))
        } else {
            match item {
                Item::Tool {
                    id, name, input, ..
                } if is_watch(name) => {
                    let (id, input) = (id.clone(), input.clone());
                    (None, self.watch_card(ix, &id, &input, &t, cx))
                }
                Item::User(_) => (Some(("You".into(), t.fg)), self.item_body(ix, cx)),
                Item::Assistant(_) => {
                    // Name the speaker once per turn: not again after another
                    // reply with only tool activity in between.
                    let again = self.chat.transcript.items[..ix]
                        .iter()
                        .rev()
                        .find(|i| !is_activity(i))
                        .is_some_and(|i| matches!(i, Item::Assistant(_)));
                    let speaker = (!again)
                        .then(|| (SharedString::from(self.chat.provider.label()), t.accent));
                    (speaker, self.item_body(ix, cx))
                }
                _ => (None, self.item_body(ix, cx)),
            }
        };
        div()
            .w_full()
            .px(px(22.))
            .pt(px(if ix == 0 { 18. } else { 12. }))
            .flex()
            .child(
                div()
                    .flex_none()
                    .w(px(GUTTER))
                    .pt(px(2.))
                    .whitespace_nowrap()
                    .children(speaker.map(|(name, color)| label(name, color))),
            )
            .child(div().flex_1().min_w(px(0.)).child(body))
            .into_any_element()
    }

    /// The collapsed line for a run of thinking and tool calls, plus the
    /// items themselves when it's open.
    fn activity(&mut self, head: usize, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let items = &self.chat.transcript.items;
        let end = run_end(items, head);
        let open = self.chat.open_runs.contains(&head);
        let run = &items[head..end];
        let summary = capitalize(&sai_chat::comments::activity_summary(run));
        let failed = run
            .iter()
            .filter(|i| {
                matches!(
                    i,
                    Item::Tool {
                        status: ToolStatus::Failed,
                        ..
                    }
                )
            })
            .count();
        let background = run
            .iter()
            .filter(|i| {
                matches!(i, Item::Tool { id, .. } if self.chat.transcript.background_task(id).is_some())
            })
            .count();
        let line = div()
            .id(("activity", head))
            .min_h(px(22.))
            .flex()
            .items_center()
            .gap(px(8.))
            .cursor_pointer()
            .font_family(FONT_MONO)
            .text_size(px(11.))
            .text_color(t.muted)
            .hover(|d| d.text_color(t.fg))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_run(head, cx)))
            .child(
                div()
                    .text_color(t.faint)
                    .child(if open { "▾" } else { "▸" }),
            )
            .child(if summary.is_empty() {
                "Working".to_string()
            } else {
                summary
            })
            .when(failed > 0, |d| {
                d.child(div().text_color(t.red).child(format!("· {failed} failed")))
            })
            .when(background > 0, |d| {
                d.child(
                    div()
                        .text_color(t.accent)
                        .child(format!("· {background} in background")),
                )
            });
        let mut col = div().flex().flex_col().gap(px(6.)).child(line);
        if open {
            for j in head..end {
                let body = self.item_body(j, cx);
                col = col.child(body);
            }
        }
        col.into_any_element()
    }

    /// An agent's multiple-choice question: options to click, or a reply
    /// typed in the composer.
    #[allow(clippy::too_many_arguments)]
    fn question_card(
        &self,
        ix: usize,
        id: &str,
        questions: &[Question],
        answers: Option<&[String]>,
        reply: Option<&str>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pending = answers.is_none();
        let picks = self.chat.picks.get(id);
        let mut card = div()
            .border_1()
            .border_color(if pending { t.accent } else { t.line })
            .bg(t.surface)
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(10.));
        for (qi, q) in questions.iter().enumerate() {
            let mut block = div().flex().flex_col().gap(px(4.)).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(!q.header.is_empty(), |d| {
                        d.child(label(
                            q.header.clone(),
                            if pending { t.accent } else { t.muted },
                        ))
                    })
                    .child(
                        div()
                            .text_color(if pending { t.fg } else { t.muted })
                            .child(q.question.clone()),
                    ),
            );
            if pending {
                let chosen = picks.and_then(|p| p.get(qi));
                for (oi, o) in q.options.iter().enumerate() {
                    let on = chosen.is_some_and(|c| c.contains(&oi));
                    let mark = match (q.multi_select, on) {
                        (true, true) => "■",
                        (true, false) => "□",
                        (false, true) => "●",
                        (false, false) => "○",
                    };
                    let qid = id.to_string();
                    block = block.child(
                        div()
                            .id(SharedString::from(format!("q-{ix}-{qi}-{oi}")))
                            .flex()
                            .items_start()
                            .gap(px(8.))
                            .px(px(6.))
                            .py(px(3.))
                            .cursor_pointer()
                            .when(on, |d| d.bg(t.highlight))
                            .hover(|d| d.bg(t.highlight))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.pick(&qid, qi, oi, cx)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(12.))
                                    .font_family(FONT_MONO)
                                    .text_color(if on { t.accent } else { t.faint })
                                    .child(mark),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(if on { t.fg } else { t.muted })
                                    .child(o.label.clone()),
                            )
                            .when(!o.description.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_color(t.faint)
                                        .child(o.description.clone()),
                                )
                            }),
                    );
                }
            } else if let Some(a) = answers.and_then(|a| a.get(qi)).filter(|a| !a.is_empty()) {
                block = block.child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(11.5))
                        .text_color(t.fg)
                        .child(format!("→ {a}")),
                );
            }
            card = card.child(block);
        }
        if pending {
            let lone = questions.len() == 1 && !questions[0].multi_select;
            let ready = questions
                .iter()
                .enumerate()
                .all(|(qi, _)| picks.and_then(|p| p.get(qi)).is_some_and(|c| !c.is_empty()));
            let (sid, kid) = (id.to_string(), id.to_string());
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(!lone, |d| {
                        d.child(
                            div()
                                .id(("q-submit", ix))
                                .px(px(10.))
                                .h(px(22.))
                                .flex()
                                .items_center()
                                .when(ready, |d| {
                                    d.bg(t.accent).cursor_pointer().on_click(cx.listener(
                                        move |this, _, _, cx| this.submit_picks(sid.clone(), cx),
                                    ))
                                })
                                .when(!ready, |d| d.border_1().border_color(t.line))
                                .child(label("Submit", if ready { t.accent_ink } else { t.faint })),
                        )
                    })
                    .child(
                        div()
                            .id(("q-skip", ix))
                            .px(px(10.))
                            .h(px(22.))
                            .flex()
                            .items_center()
                            .border_1()
                            .border_color(t.line_strong)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.answer_question(kid.clone(), Vec::new(), None, cx)
                            }))
                            .child(label("Skip", t.muted)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.faint)
                            .child("or type a reply below"),
                    ),
            );
        } else if let Some(r) = reply {
            card = card.child(
                div()
                    .font_family(FONT_MONO)
                    .text_size(px(11.5))
                    .text_color(t.fg)
                    .child(format!("→ {r}")),
            );
        } else if answers.is_some_and(|a| a.iter().all(String::is_empty)) {
            card = card.child(label("Skipped", t.faint));
        }
        card.into_any_element()
    }

    fn item_body(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = *cx.global::<Theme>();
        let font_size = AppSettings::get(cx).ui.font_size;
        let Some(item) = self.chat.transcript.items.get(ix) else {
            return div().into_any_element();
        };
        let expanded = self.chat.expanded.contains(&ix);
        let body = match item {
            Item::User(text) => {
                let text = text.clone();
                self.user_body(ix, &text, &t, font_size, cx)
            }
            Item::Assistant(text) => {
                let text = text.clone();
                self.assistant_body(ix, &text, &t, font_size, cx)
            }
            Item::Thinking(text) if text.trim().is_empty() => return div().into_any_element(),
            Item::Thinking(text) => {
                let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
                let shown: String = if expanded {
                    text.trim().to_string()
                } else {
                    lines.iter().take(2).copied().collect::<Vec<_>>().join("\n")
                };
                let more = (!expanded && lines.len() > 2).then(|| lines.len() - 2);
                div()
                    .id(("think", ix))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
                    .font_family(FONT_MONO)
                    .text_size(px(11.5))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .text_color(t.faint)
                            .child("✻")
                            .child(div().text_color(t.muted).child("Thought")),
                    )
                    .child(connector(
                        &t,
                        div()
                            .font_family(FONT_SANS)
                            .text_size(px(font_size * 0.92))
                            .text_color(t.muted)
                            .italic()
                            .child(shown),
                        more,
                    ))
                    .into_any_element()
            }
            Item::Tool {
                id,
                name,
                input,
                output,
                status,
            } => {
                let in_background = self.chat.transcript.background_task(id).is_some();
                let color = match status {
                    _ if in_background => t.accent,
                    ToolStatus::Running => t.accent,
                    ToolStatus::Done => t.green,
                    ToolStatus::Failed => t.red,
                };
                let summary = providers::summarize_input(name, input);
                // Output is capped (see `TOOL_OUTPUT_CAP`); take the last
                // lines from the end instead of splitting all of it.
                let out = output.trim_end();
                let line_count = if out.is_empty() {
                    0
                } else {
                    out.bytes().filter(|&b| b == b'\n').count() + 1
                };
                let show_output = !output.trim().is_empty()
                    && (expanded
                        || *status == ToolStatus::Running
                        || *status == ToolStatus::Failed);
                let tail: String = if expanded {
                    out.to_string()
                } else {
                    let start = out.rmatch_indices('\n').nth(5).map_or(0, |(i, _)| i + 1);
                    out[start..].to_string()
                };
                let more = (!expanded && line_count > 6).then(|| line_count - 6);
                div()
                    .font_family(FONT_MONO)
                    .text_size(px(11.5))
                    .child(
                        div()
                            .id(("tool", ix))
                            .min_h(px(20.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
                            .child(div().flex_none().text_color(color).child("●"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(t.muted)
                                    .child(
                                        div()
                                            .flex()
                                            .child(
                                                div()
                                                    .text_color(t.fg)
                                                    .font_weight(FontWeight::BOLD)
                                                    .child(name.clone()),
                                            )
                                            .child(format!("({summary})")),
                                    ),
                            )
                            .when(in_background, |d| {
                                d.child(div().flex_none().text_color(t.accent).child("background"))
                            })
                            .when(!in_background && !show_output && line_count > 1, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_color(t.faint)
                                        .child(format!("{line_count} lines")),
                                )
                            }),
                    )
                    .when(show_output, |d| {
                        d.child(connector(
                            &t,
                            div()
                                .text_color(if *status == ToolStatus::Failed {
                                    t.red
                                } else {
                                    t.muted
                                })
                                .child(tail),
                            more,
                        ))
                    })
                    .into_any_element()
            }
            Item::Approval {
                id,
                title,
                detail,
                state,
            } => {
                let pending = *state == ApprovalState::Pending;
                // The newest open card answers to the keyboard.
                let keys = (pending && self.newest_pending_approval() == Some(ix))
                    .then(|| self.approval_keys.clone());
                let id_allow = id.clone();
                let id_deny = id.clone();
                div()
                    .border_1()
                    .border_color(if pending { t.accent } else { t.line })
                    .bg(t.surface)
                    .p(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(label(
                        title.clone(),
                        if pending { t.accent } else { t.muted },
                    ))
                    .when(!detail.is_empty(), |d| {
                        d.child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(11.5))
                                .text_color(t.fg)
                                .child(detail.clone()),
                        )
                    })
                    .child(if pending {
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id(("allow", ix))
                                    .px(px(10.))
                                    .h(px(22.))
                                    .flex()
                                    .items_center()
                                    .bg(t.accent)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.answer(id_allow.clone(), true, cx)
                                    }))
                                    .gap(px(6.))
                                    .child(label("Allow", t.accent_ink))
                                    .children(keys.as_ref().map(|k| {
                                        keycap(&t, k.0.clone())
                                            .text_color(t.accent_ink)
                                            .border_color(t.accent_ink)
                                    })),
                            )
                            .child(
                                div()
                                    .id(("deny", ix))
                                    .px(px(10.))
                                    .h(px(22.))
                                    .flex()
                                    .items_center()
                                    .border_1()
                                    .border_color(t.line_strong)
                                    .cursor_pointer()
                                    .hover(|d| d.bg(t.highlight))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.answer(id_deny.clone(), false, cx)
                                    }))
                                    .gap(px(6.))
                                    .child(label("Deny", t.muted))
                                    .children(keys.as_ref().map(|k| keycap(&t, k.1.clone()))),
                            )
                    } else {
                        div().child(label(
                            match state {
                                ApprovalState::Allowed => "Allowed",
                                ApprovalState::Denied => "Denied",
                                _ => "Expired",
                            },
                            t.faint,
                        ))
                    })
                    .into_any_element()
            }
            Item::Question {
                id,
                questions,
                answers,
                reply,
            } => self.question_card(
                ix,
                id,
                questions,
                answers.as_deref(),
                reply.as_deref(),
                &t,
                cx,
            ),
            Item::Notice(text) => div()
                .font_family(FONT_MONO)
                .text_size(px(11.))
                .text_color(t.faint)
                .child(format!("— {text}"))
                .into_any_element(),
            Item::Error(text) => {
                // Retry resends the last message, for an error in the
                // latest turn.
                let last_user = self
                    .chat
                    .transcript
                    .items
                    .iter()
                    .rposition(|i| matches!(i, Item::User(_)));
                let retry = !self.chat.transcript.busy && last_user.is_some_and(|u| u < ix);
                let copy = text.clone();
                let button = |id: &'static str, text: &'static str| {
                    div()
                        .id((id, ix))
                        .h(px(20.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .border_1()
                        .border_color(t.line_strong)
                        .cursor_pointer()
                        .hover(|d| d.bg(t.highlight))
                        .child(label(text, t.muted))
                };
                div()
                    .p(px(10.))
                    .border_1()
                    .border_color(t.red)
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_color(t.red)
                            .font_family(FONT_MONO)
                            .text_size(px(11.5))
                            .child(text.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .when(retry, |d| {
                                d.child(
                                    button("err-retry", "Retry")
                                        .on_click(cx.listener(|this, _, _, cx| this.retry(cx))),
                                )
                            })
                            .child(button("err-copy", "Copy").on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                            })),
                    )
                    .into_any_element()
            }
        };
        body
    }

    /// Shown while the current provider isn't signed in, or is signing in.
    fn auth_bar(&self, t: &Theme, cx: &App) -> Option<AnyElement> {
        use crate::provider_auth::{
            CancelSignIn, OpenSignInPage, PasteSignInCode, ProviderAuth, sign_in_action,
        };
        let auth = cx.try_global::<ProviderAuth>()?;
        let kind = self.chat.provider;
        let pending = auth.pending_for(kind);
        let status = auth.status(kind);
        if pending.is_none() && !matches!(status, Some(AuthStatus::SignedOut)) {
            return None;
        }
        let message = auth.message.get(&kind).cloned();
        let button =
            |id: &'static str, text: &'static str, primary: bool, action: Box<dyn gpui::Action>| {
                div()
                    .id(id)
                    .h(px(20.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .when(primary, |d| d.bg(t.accent))
                    .when(!primary, |d| {
                        d.border_1()
                            .border_color(t.line)
                            .hover(|d| d.bg(t.highlight))
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
                    .child(label(text, if primary { t.accent_ink } else { t.muted }))
            };
        let mut bar = div()
            .px(px(12.))
            .min_h(px(30.))
            .flex()
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(t.line)
            .font_family(FONT_MONO)
            .text_size(px(11.));
        if let Some(p) = pending {
            bar =
                bar.child(div().text_color(t.accent).child("●"))
                    .child(div().flex_1().text_color(t.muted).child(
                        message.unwrap_or_else(|| "Finish signing in in your browser".into()),
                    ))
                    .when(p.url.is_some(), |d| {
                        d.child(button(
                            "auth-open",
                            "Open page",
                            false,
                            Box::new(OpenSignInPage),
                        ))
                    })
                    .when(
                        matches!(kind, ProviderKind::Claude | ProviderKind::Antigravity),
                        |d| {
                            d.child(button(
                                "auth-paste",
                                "Paste code",
                                false,
                                Box::new(PasteSignInCode),
                            ))
                        },
                    )
                    .child(button(
                        "auth-cancel",
                        "Cancel",
                        false,
                        Box::new(CancelSignIn),
                    ));
        } else {
            let text = message
                .filter(|m| m.starts_with("Sign"))
                .unwrap_or_else(|| format!("Not signed in to {}", kind.label()).into());
            bar = bar
                .child(div().text_color(t.red).child("●"))
                .child(div().flex_1().text_color(t.muted).child(text))
                .child(button(
                    "auth-sign-in",
                    "Sign in",
                    true,
                    sign_in_action(kind),
                ));
        }
        Some(bar.into_any_element())
    }

    fn footer(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let comments_bar = self.comments_bar(t, cx);
        let worktree_card = self.worktree_card(t, cx);
        let attachment_chips = self.attachment_chips(t, cx);
        let s = AppSettings::get(cx);
        let ui = &s.ui;
        let approvals = approval_mode(&s.chat.approvals);
        let composer_focused = self.composer.focus_handle(cx).is_focused(window);
        let busy = self.chat.transcript.busy;
        let can_switch = self.chat.transcript.items.is_empty();
        let usage = self.chat.transcript.last_usage.clone();
        let meter = usage.and_then(|u| {
            let used = u
                .context_tokens
                .unwrap_or(u.input_tokens + u.cache_read_tokens + u.cache_write_tokens);
            u.context_window.map(|w| (used, w))
        });
        let auth_color = match cx
            .try_global::<crate::provider_auth::ProviderAuth>()
            .and_then(|a| a.status(self.chat.provider))
        {
            Some(AuthStatus::SignedIn { .. }) => t.green,
            Some(AuthStatus::SignedOut) => t.red,
            _ => t.faint,
        };
        div()
            .flex_none()
            .border_t_1()
            .border_color(if composer_focused { t.accent } else { t.line })
            .bg(t.surface)
            .flex()
            .flex_col()
            .children(self.auth_bar(t, cx))
            .children(comments_bar)
            .when(!self.chat.transcript.background.is_empty(), |d| {
                d.child(self.bg_rows.clone())
            })
            .children(self.chat.queued.iter().enumerate().map(|(i, q)| {
                div()
                    .px(px(12.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(t.line)
                    .font_family(FONT_MONO)
                    .text_size(px(11.))
                    .child(label("Queued", t.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(t.muted)
                            .child(q.lines().next().unwrap_or("").to_string()),
                    )
                    .child(
                        div()
                            .id(("unqueue", i))
                            .px(px(4.))
                            .text_color(t.faint)
                            .cursor_pointer()
                            .hover(|d| d.text_color(t.red))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if i < this.chat.queued.len() {
                                    this.chat.queued.remove(i);
                                }
                                cx.notify();
                            }))
                            .child("✕"),
                    )
            }))
            .children(worktree_card)
            .children(attachment_chips)
            .child(
                div()
                    .px(px(12.))
                    .py(px(10.))
                    .font_family(FONT_SANS)
                    .text_size(px(ui.font_size))
                    .line_height(px(ui.font_size + 7.))
                    .text_color(t.fg)
                    // Ahead of the field: images and files paste as
                    // attachments, and Backspace when empty drops the last.
                    .capture_action(cx.listener(|this, _: &Paste, _, cx| {
                        if this.paste_attachments(cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &Backspace, _, cx| {
                        if this.pop_attachment(cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .child(self.composer.clone()),
            )
            .child(
                div()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(t.line)
                    .font_family(FONT_MONO)
                    .text_size(px(10.5))
                    .child(
                        div()
                            .id("provider")
                            .h_full()
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .border_r_1()
                            .border_color(t.line)
                            .when(can_switch, |d| {
                                d.cursor_pointer().hover(|d| d.bg(t.highlight)).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.cycle_provider(&CycleProvider, window, cx)
                                    }),
                                )
                            })
                            .child(div().text_color(auth_color).child("●"))
                            .child(label(self.chat.provider.label(), t.fg))
                            .when(can_switch, |d| {
                                d.child(div().text_color(t.faint).child("⇄"))
                            }),
                    )
                    .child(
                        div()
                            .id("approvals")
                            .h_full()
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .border_r_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_approvals(cx)))
                            .child(label(
                                match approvals {
                                    ApprovalMode::Ask => "Ask",
                                    ApprovalMode::AutoEdits => "Auto edits",
                                    ApprovalMode::Bypass => "Bypass",
                                },
                                if approvals == ApprovalMode::Bypass {
                                    t.red
                                } else {
                                    t.muted
                                },
                            )),
                    )
                    .child(
                        div()
                            .id("attach")
                            .h_full()
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .border_r_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(|this, _, _, cx| this.pick_attachments(cx)))
                            .child(div().text_color(t.faint).child("+"))
                            .child(label("Attach", t.muted)),
                    )
                    .children(meter.map(|(used, window)| {
                        let pct = (used as f64 / window as f64 * 100.).min(100.);
                        div()
                            .h_full()
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_color(t.muted)
                            .child(
                                div().w(px(40.)).h(px(4.)).bg(t.highlight).child(
                                    div()
                                        .h_full()
                                        .w(px((pct as f32 / 100.) * 40.))
                                        .bg(if pct > 85. { t.red } else { t.accent }),
                                ),
                            )
                            .child(format!("{} / {}", fmt_tokens(used), fmt_tokens(window)))
                    }))
                    .when(self.chat.transcript.total_cost_usd > 0., |d| {
                        d.child(
                            div()
                                .px(px(6.))
                                .text_color(t.faint)
                                .child(format!("${:.3}", self.chat.transcript.total_cost_usd)),
                        )
                    })
                    .child(div().flex_1())
                    .child(if busy {
                        div()
                            .id("stop")
                            .h_full()
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .bg(t.highlight)
                            .border_l_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.stop_turn(&StopTurn, window, cx)
                            }))
                            .child(label("Stop", t.fg))
                            .child(keycap(t, "esc"))
                    } else {
                        div()
                            .id("send")
                            .h_full()
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .bg(t.accent)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.submit(false, cx)))
                            .child(label("Send", t.accent_ink))
                    }),
            )
    }
}

impl ChatView {
    /// The empty chat's line of keys: send, queue or interrupt, switch
    /// provider, stop.
    fn key_hints(&self, t: &Theme, window: &Window, cx: &App) -> impl IntoElement {
        // Written the way `keys_for` writes keys.
        let alt = if cfg!(target_os = "macos") {
            "cmd-ENTER"
        } else {
            "ctrl-ENTER"
        };
        let interrupt = AppSettings::get(cx).chat.send_while_busy == "interrupt";
        let (enter_busy, alt_busy) = if interrupt {
            ("interrupts", "queues")
        } else {
            ("queues", "interrupts")
        };
        let hint = |keys: String, what: String| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(keycap(t, keys))
                .child(div().text_color(t.faint).child(what))
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(14.))
            .gap_y(px(6.))
            .font_family(FONT_MONO)
            .text_size(px(11.))
            .child(
                div()
                    .text_color(t.muted)
                    .child(self.chat.provider.label().to_uppercase()),
            )
            .child(hint(
                "ENTER".into(),
                format!("send ({enter_busy} while working)"),
            ))
            .child(hint(alt.into(), alt_busy.into()))
            .child(hint(
                crate::actions::keys_for(window, &CycleProvider, cx),
                "switch provider".into(),
            ))
            .child(hint(
                crate::actions::keys_for(window, &StopTurn, cx),
                "stop".into(),
            ))
    }
}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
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
            .on_action(cx.listener(Self::allow_pending))
            .on_action(cx.listener(Self::deny_pending))
            .on_action(cx.listener(Self::copy_selection))
            .on_action(cx.listener(Self::select_all_text))
            .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, window, cx| {
                this.on_drop_paths(paths, window, cx)
            }))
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
                    .child(self.key_hints(&t, window, cx))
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
                    .child(
                        gpui::AnyView::from(self.pane.clone())
                            .cached(gpui::StyleRefinement::default().flex_1().min_h_0()),
                    )
                    .into_any_element()
            })
            .child(self.live.clone())
            .child(self.footer(&t, window, cx))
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
    }
}

/// The status line above the composer (spinner, elapsed time).
struct LiveLine {
    chat: gpui::WeakEntity<ChatView>,
}

impl Render for LiveLine {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let line = self.chat.upgrade().and_then(|c| c.read(cx).live_line(&t));
        div().flex_none().children(line)
    }
}

/// Marquee speed (px per second) and the pause at each end.
const MARQUEE_SPEED: f32 = 25.;
const MARQUEE_PAUSE: f32 = 1.5;
/// One marquee step: 1 px at `MARQUEE_SPEED`.
const MARQUEE_TICK: Duration = Duration::from_millis(40);

/// How far (px) a line `overflow` px too wide is scrolled `t` seconds in:
/// a pause, a steady scroll to the end, a pause, and back.
fn marquee_offset(overflow: f32, t: f32) -> f32 {
    if overflow <= 0. {
        return 0.;
    }
    let travel = overflow / MARQUEE_SPEED;
    let m = t % (2. * (MARQUEE_PAUSE + travel));
    let x = if m < MARQUEE_PAUSE {
        0.
    } else if m < MARQUEE_PAUSE + travel {
        (m - MARQUEE_PAUSE) * MARQUEE_SPEED
    } else if m < 2. * MARQUEE_PAUSE + travel {
        overflow
    } else {
        overflow - (m - 2. * MARQUEE_PAUSE - travel) * MARQUEE_SPEED
    };
    x.clamp(0., overflow).round()
}

/// Widths measured at the last paint, per row: (box, text).
type Widths = std::rc::Rc<std::cell::RefCell<Vec<(f32, f32)>>>;

/// The background task rows above the composer. With
/// `chat.marquee_background_tasks` on, a label too long for its row
/// scrolls, driven by a timer that runs only while such a row is drawn.
struct BackgroundRows {
    chat: gpui::WeakEntity<ChatView>,
    widths: Widths,
    /// Last paint, so the timer stops when the rows aren't drawn.
    painted: std::rc::Rc<std::cell::Cell<Option<Instant>>>,
    started: Instant,
    timer: Option<Task<()>>,
}

impl BackgroundRows {
    fn overflowing(&self) -> bool {
        self.widths.borrow().iter().any(|(b, t)| t - b > 1.)
    }

    fn ensure_timer(&mut self, cx: &mut Context<Self>) {
        if self.timer.is_some() {
            return;
        }
        self.started = Instant::now();
        self.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(MARQUEE_TICK).await;
                let go = this.update(cx, |this, cx| {
                    let drawn = this
                        .painted
                        .get()
                        .is_some_and(|p| p.elapsed() < Duration::from_millis(500));
                    let on = AppSettings::get(cx).chat.marquee_background_tasks;
                    if on && drawn && this.overflowing() {
                        cx.notify();
                        true
                    } else {
                        this.timer = None;
                        false
                    }
                });
                if !matches!(go, Ok(true)) {
                    break;
                }
            }
        }));
    }
}

impl Render for BackgroundRows {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let tasks = self
            .chat
            .upgrade()
            .map(|c| c.read(cx).chat.transcript.background.clone())
            .unwrap_or_default();
        let marquee = AppSettings::get(cx).chat.marquee_background_tasks;
        {
            let mut w = self.widths.borrow_mut();
            w.resize(tasks.len(), (0., 0.));
        }
        if marquee && !tasks.is_empty() {
            // Stops by itself after one tick when nothing overflows.
            self.ensure_timer(cx);
        }
        let elapsed = self.started.elapsed().as_secs_f32();
        let painted = self.painted.clone();
        div()
            .flex()
            .flex_col()
            .children(tasks.iter().enumerate().map(|(i, task)| {
                let text = if task.description.is_empty() {
                    task.id.clone()
                } else {
                    task.description.clone()
                };
                let (box_w, text_w) = self.widths.borrow().get(i).copied().unwrap_or_default();
                let offset = if marquee {
                    marquee_offset(text_w - box_w, elapsed)
                } else {
                    0.
                };
                let widths = self.widths.clone();
                let measure_box = canvas(
                    {
                        let widths = widths.clone();
                        move |b, _, _| {
                            if let Some(w) = widths.borrow_mut().get_mut(i) {
                                w.0 = f32::from(b.size.width);
                            }
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full();
                let painted = painted.clone();
                let measure_text = canvas(
                    move |b, _, _| {
                        if let Some(w) = widths.borrow_mut().get_mut(i) {
                            w.1 = f32::from(b.size.width);
                        }
                        painted.set(Some(Instant::now()));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full();
                div()
                    .px(px(12.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(t.line)
                    .font_family(FONT_MONO)
                    .text_size(px(11.))
                    .child(label("Background", t.accent))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .overflow_hidden()
                            .child(measure_box)
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(px(-offset))
                                    .flex()
                                    .items_center()
                                    .whitespace_nowrap()
                                    .text_color(t.muted)
                                    .child(text)
                                    .child(measure_text),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.faint)
                            .child(task.kind_label()),
                    )
            }))
    }
}

/// "Thought 3 times, read 2 files" from "thought 3 times, read 2 files".
fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// 12s, 1m 2s.
fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m {}s", s / 60, s % 60)
    }
}

/// What a running tool is doing, as a status-line verb.
fn tool_verb(name: &str, summary: &str) -> String {
    let short: String = summary.chars().take(60).collect();
    let verb = match name {
        "Read" | "read_file" | "view" => "Reading",
        "Edit" | "MultiEdit" | "Write" | "edit_file" | "write_file" | "apply_patch" => "Editing",
        "Bash" | "shell" | "exec_command" | "run_command" => "Running",
        "Grep" | "Glob" | "search" | "grep" | "find" => "Searching",
        "WebFetch" | "WebSearch" | "web_search" | "fetch" => "Browsing",
        "Task" | "Agent" => "Delegating",
        _ => return format!("{name}…"),
    };
    if short.is_empty() {
        format!("{verb}…")
    } else {
        format!("{verb} {short}…")
    }
}

/// Output hanging off its item by delta's ⎿ connector, with a "+N lines"
/// note when it's cut short.
fn connector(t: &Theme, body: gpui::Div, more: Option<usize>) -> gpui::Div {
    div()
        .flex()
        .gap(px(8.))
        .pl(px(4.))
        .child(div().flex_none().text_color(t.faint).child("⎿"))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(body)
                .when_some(more, |d, n| {
                    d.child(
                        div()
                            .text_color(t.faint)
                            .child(format!("… +{n} lines (click to expand)")),
                    )
                }),
        )
}

mod attach;

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{Arc, Mutex},
    };

    use super::*;

    /// Records what the chat asked the agent to do.
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Vec<String>>>);

    impl Session for Fake {
        fn send(&mut self, text: &str) -> io::Result<()> {
            self.0.lock().unwrap().push(format!("send {text}"));
            Ok(())
        }
        fn interrupt(&mut self) {}
        fn respond(&mut self, id: &str, allow: bool) -> io::Result<()> {
            self.0.lock().unwrap().push(format!("respond {id} {allow}"));
            Ok(())
        }
    }

    fn parked(fake: &Fake) -> ChatState {
        let mut p = ChatState::new(ProviderKind::Claude, PathBuf::new());
        p.transcript.apply(&ChatEvent::User { text: "go".into() });
        p.session = Some(Box::new(fake.clone()));
        p.turn_started = Some(Instant::now());
        p
    }

    fn done() -> ChatEvent {
        ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        }
    }

    #[test]
    fn background_chat_keeps_running_until_turn_ends() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        assert!(p.live());
        p.on_events(vec![ChatEvent::TextDelta { text: "hi".into() }]);
        assert!(p.live());
        p.on_events(vec![done()]);
        assert!(!p.live());
    }

    /// Background work keeps a parked agent alive past its turn, and
    /// until Claude's own report on it is done.
    #[test]
    fn background_chat_waits_for_background_work_and_its_report() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        let task = sai_chat::BackgroundTask {
            id: "b1".into(),
            kind: "local_bash".into(),
            description: "sleep".into(),
            tool_id: None,
        };
        p.on_events(vec![
            ChatEvent::BackgroundTasks { tasks: vec![task] },
            done(),
        ]);
        assert!(p.live(), "the background shell still runs");
        p.on_events(vec![ChatEvent::BackgroundTasks { tasks: vec![] }]);
        assert!(p.live(), "Claude reports on it next");
        p.on_events(vec![ChatEvent::TurnStarted]);
        assert!(p.turn_started.is_some());
        p.on_events(vec![
            ChatEvent::Text {
                text: "done".into(),
            },
            done(),
        ]);
        assert!(!p.live());
    }

    #[test]
    fn background_chat_sends_queued_messages() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["next".into()];
        p.on_events(vec![done()]);
        assert_eq!(*fake.0.lock().unwrap(), ["send next"]);
        assert!(p.live(), "the queued message started a new turn");
        p.on_events(vec![done()]);
        assert!(!p.live());
    }

    #[test]
    fn held_messages_start_one_prepare_and_keep_order() {
        let mut h = Held::default();
        assert!(!h.preparing("a"));
        assert!(
            h.hold("a", "one".into()),
            "first message starts the prepare"
        );
        assert!(h.preparing("a"));
        // Away and back (or a second send path): no second prepare.
        assert!(!h.hold("a", "two".into()));
        assert!(h.hold("b", "other".into()), "other chats are independent");
        assert!(!h.hold("a", "three".into()));
        assert_eq!(h.finish("a"), ["one", "two", "three"]);
        assert!(!h.preparing("a"));
        assert!(h.preparing("b"));
        assert!(h.finish("a").is_empty());
    }

    #[test]
    fn held_send_comments_never_replaces_messages() {
        let mut h = Held::default();
        h.hold("a", "msg".into());
        assert!(!h.hold("a", String::new()));
        assert_eq!(h.finish("a"), ["msg"], "comments ride along with msg");
        h.hold("a", String::new());
        h.hold("a", "later".into());
        assert_eq!(h.finish("a"), ["", "later"]);
    }

    #[test]
    fn held_messages_wait_for_reopen_when_user_switched_away() {
        let mut h = Held::default();
        h.hold("a", "one".into());
        h.hold("a", "two".into());
        assert!(h.finish_away("a", false), "kept, not dropped");
        assert!(!h.preparing("a"));
        assert!(h.take_ready("b").is_none());
        assert_eq!(
            h.take_ready("a"),
            Some(Ready {
                texts: vec!["one".into(), "two".into()],
                failed: false,
            })
        );
        assert!(h.take_ready("a").is_none(), "sent exactly once");
    }

    #[test]
    fn held_messages_after_failure_are_ready_and_marked() {
        let mut h = Held::default();
        assert!(!h.finish_away("a", true), "nothing held, nothing kept");
        h.hold("a", "one".into());
        assert!(h.finish_away("a", true));
        let r = h.take_ready("a").unwrap();
        assert_eq!(r.texts, ["one"]);
        assert!(r.failed);
    }

    #[test]
    fn card_line_format() {
        let w = WorkSummary {
            base: "b".into(),
            files: vec!["a".into(); 4],
            added: 120,
            removed: 18,
        };
        assert_eq!(card_line("SAI/3F2A", &w), "SAI/3F2A  4 files  +120 −18");
        let one = WorkSummary {
            files: vec!["a".into()],
            added: 1,
            removed: 0,
            ..w
        };
        assert_eq!(card_line("SAI/3F2A", &one), "SAI/3F2A  1 file  +1 −0");
    }

    #[test]
    fn background_chat_allows_sai_rs_tools() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.on_events(vec![ChatEvent::Approval {
            id: "a1".into(),
            title: String::new(),
            detail: String::new(),
            tool: "mcp__sai-rs__canvas_write".into(),
        }]);
        assert_eq!(*fake.0.lock().unwrap(), ["respond a1 true"]);
    }

    #[test]
    fn background_chat_keeps_queued_messages_when_the_agent_exits() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["one".into(), "two".into()];
        p.composer = "typed".into();
        p.on_events(vec![ChatEvent::Exited {
            code: Some(1),
            stderr_tail: String::new(),
        }]);
        assert!(fake.0.lock().unwrap().is_empty(), "nothing sent");
        assert!(!p.live());
        assert!(p.queued.is_empty());
        assert_eq!(p.composer, "one\n\ntwo\n\ntyped");
        assert!(p.has_unsent(), "kept until reopened");
        assert!(matches!(
            p.transcript.items.last(),
            Some(Item::Notice(n)) if n.starts_with("2 queued messages")
        ));
    }

    #[test]
    fn unsent_work_is_per_chat() {
        let mut c = ChatState::new(ProviderKind::Claude, PathBuf::new());
        assert!(!c.has_unsent());
        c.composer = "  ".into();
        assert!(!c.has_unsent(), "whitespace isn't work");
        c.canvas_updates.push(("c".into(), "t".into(), false, true));
        assert!(c.has_unsent());
        c.canvas_updates.clear();
        c.restore_unsent(vec![String::new(), "msg".into()]);
        assert_eq!(c.composer, "msg");
        assert!(c.has_unsent());
    }

    #[test]
    fn auto_allow_is_only_for_sai_rs_tools() {
        let ev = |tool: &str| ChatEvent::Approval {
            id: "a".into(),
            title: String::new(),
            detail: String::new(),
            tool: tool.into(),
        };
        assert_eq!(auto_allowed(&ev("mcp__sai-rs__notify")), Some("a"));
        assert_eq!(auto_allowed(&ev("Bash")), None);
        assert_eq!(auto_allowed(&ev("mcp__other__sai-rs")), None);
    }

    #[test]
    fn notifications_for_turn_ends_and_requests() {
        use notifications::Kind;
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        let ask = ChatEvent::Approval {
            id: "a".into(),
            title: "Allow Bash?".into(),
            detail: String::new(),
            tool: "Bash".into(),
        };
        assert_eq!(
            notification_for(std::slice::from_ref(&ask), &t, false),
            Some((Kind::NeedsYou, "Allow Bash?".into()))
        );
        let sai = ChatEvent::Approval {
            id: "b".into(),
            title: String::new(),
            detail: String::new(),
            tool: "mcp__sai-rs__notify".into(),
        };
        assert_eq!(notification_for(&[sai], &t, false), None, "auto-allowed");
        assert_eq!(notification_for(&[], &t, false), None);
        t.apply(&done());
        assert_eq!(
            notification_for(&[done()], &t, false),
            Some((Kind::Done, String::new()))
        );
        assert_eq!(notification_for(&[done()], &t, true), None, "queued next");
        let err = ChatEvent::Error {
            message: "Rate limited\nmore".into(),
        };
        assert_eq!(
            notification_for(&[err, done()], &t, false),
            Some((Kind::Failed, "Rate limited".into()))
        );
        // A turn the user stopped stays quiet.
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.stop_requested = true;
        t.apply(&done());
        assert_eq!(notification_for(&[done()], &t, false), None);
        // A crash reads as a failure.
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        let killed = ChatEvent::Exited {
            code: None,
            stderr_tail: String::new(),
        };
        t.apply(&killed);
        assert!(matches!(
            notification_for(&[killed], &t, false),
            Some((Kind::Failed, m)) if m.contains("signal")
        ));
    }

    #[test]
    fn marquee_pauses_scrolls_and_comes_back() {
        assert_eq!(marquee_offset(0., 3.), 0., "fits: never moves");
        let o = 50.; // 2 s of travel at 25 px/s
        assert_eq!(marquee_offset(o, 0.), 0.);
        assert_eq!(marquee_offset(o, 1.4), 0., "pause at the start");
        assert_eq!(marquee_offset(o, 2.5), 25.);
        assert_eq!(marquee_offset(o, 3.6), o, "pause at the end");
        assert_eq!(marquee_offset(o, 4.9), o);
        assert_eq!(marquee_offset(o, 6.0), 25., "on the way back");
        assert_eq!(marquee_offset(o, 7.0), 0., "one cycle later");
    }

    #[test]
    fn stopping_a_chat_out_of_view_keeps_its_queue() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["later".into()];
        p.stop_session();
        assert!(p.session.is_none());
        assert_eq!(p.composer, "later");
        assert!(p.has_unsent());
    }
}
