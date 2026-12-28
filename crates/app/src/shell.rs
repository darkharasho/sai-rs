//! The workspace window: title bar, rail, sidebar, chat, right pane, status
//! bar, plus the command palette overlay and pane resizing.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    time::SystemTime,
};

use gpui::{
    AnyView, App, BorrowAppContext, Context, Entity, FocusHandle, Focusable, KeyDownEvent,
    MouseButton, MouseMoveEvent, PromptLevel, SharedString, Subscription, WeakEntity, Window, div,
    prelude::*, px,
};
use sai_theme::Theme;
use sai_ui::{TypeExt, crosshair};
use sai_webview::{WebContent, WebPane, WebPaneEvent};

use crate::{
    actions::*,
    app_settings::AppSettings,
    canvas_view::{self, CanvasView},
    chat_view::{ChatView, ChatViewEvent},
    diff_view::DiffView,
    editor_view::Editor,
    file_tree::{self, FileTree},
    follow_view::FollowView,
    git_panel::{GitEvent, GitPanel},
    host::{Host, WsState},
    image_view::ImageView,
    palette::{Command, CommandPalette},
    search_panel::{SearchEvent, SearchPanel},
    swarm::jobs::PeerView,
    terminal_view::TerminalView,
    titlebar,
};

use pickers::PickerKind;
use web::{mermaid_page, url_title};

pub enum Tab {
    Editor(Entity<Editor>),
    Web {
        view: Entity<WebPane>,
        title: SharedString,
    },
    Canvas(Entity<CanvasView>),
    Terminal(Entity<TerminalView>),
    Diff(Entity<DiffView>),
    Image(Entity<ImageView>),
    Follow(Entity<FollowView>),
    /// A job on another computer, read-only.
    Peer(Entity<PeerView>),
    /// A file tab restored from the last session, read from disk the first
    /// time it's shown.
    Unloaded(PathBuf),
}

impl Tab {
    fn title(&self, cx: &App) -> SharedString {
        match self {
            Tab::Unloaded(p) => {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                match crate::chat_worktree::tab_tag(p) {
                    Some(tag) => format!("{tag} · {name}").into(),
                    None => name.into(),
                }
            }
            Tab::Editor(e) => {
                let e = e.read(cx);
                match e.path().and_then(crate::chat_worktree::tab_tag) {
                    Some(tag) => format!("{tag} · {}", e.title()).into(),
                    None => e.title().into(),
                }
            }
            Tab::Web { title, .. } => title.clone(),
            Tab::Canvas(c) => c.read(cx).title().into(),
            Tab::Terminal(t) => t.read(cx).title().into(),
            Tab::Diff(d) => d.read(cx).title().into(),
            Tab::Image(i) => {
                let i = i.read(cx);
                match i.path().and_then(crate::chat_worktree::tab_tag) {
                    Some(tag) => format!("{tag} · {}", i.title()).into(),
                    None => i.title().to_string().into(),
                }
            }
            Tab::Follow(_) => "Follow".into(),
            Tab::Peer(p) => p.read(cx).title().into(),
        }
    }

    fn dirty(&self, cx: &App) -> bool {
        matches!(self, Tab::Editor(e) if e.read(cx).is_dirty())
    }

    fn view(&self) -> Option<AnyView> {
        Some(match self {
            Tab::Editor(e) => e.clone().into(),
            Tab::Web { view, .. } => view.clone().into(),
            Tab::Canvas(c) => c.clone().into(),
            Tab::Terminal(t) => t.clone().into(),
            Tab::Diff(d) => d.clone().into(),
            Tab::Image(i) => i.clone().into(),
            Tab::Follow(f) => f.clone().into(),
            Tab::Peer(p) => p.clone().into(),
            Tab::Unloaded(_) => return None,
        })
    }

    fn path(&self, cx: &App) -> Option<PathBuf> {
        match self {
            Tab::Editor(e) => e.read(cx).path().map(Path::to_path_buf),
            Tab::Canvas(c) => Some(c.read(cx).path().to_path_buf()),
            Tab::Unloaded(p) => Some(p.clone()),
            Tab::Image(i) => i.read(cx).path().map(Path::to_path_buf),
            Tab::Web { .. } | Tab::Terminal(_) | Tab::Diff(_) | Tab::Follow(_) | Tab::Peer(_) => {
                None
            }
        }
    }

    /// Focus the tab's content. False when it takes no focus.
    fn focus(&self, window: &mut Window, cx: &mut App) -> bool {
        let h = match self {
            Tab::Editor(e) => e.read(cx).focus_handle(cx),
            Tab::Terminal(t) => t.read(cx).focus_handle(cx),
            // Offscreen (native Wayland) pages take keys through GPUI focus.
            Tab::Web { view, .. } => return view.update(cx, |v, cx| v.focus_page(window, cx)),
            _ => return false,
        };
        window.focus(&h, cx);
        true
    }

    /// Whether keyboard focus is in this tab: its editor, terminal or page.
    fn has_focus(&self, window: &Window, cx: &App) -> bool {
        match self {
            Tab::Editor(e) => e.read(cx).focus_handle(cx).contains_focused(window, cx),
            Tab::Terminal(t) => t.read(cx).focus_handle(cx).contains_focused(window, cx),
            Tab::Web { view, .. } => view.read(cx).page_focused(window),
            _ => false,
        }
    }
}

const RAIL_W: f32 = 48.;
const HANDLE_W: f32 = 5.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SidebarView {
    Chats,
    Files,
    Git,
    Search,
    Terminal,
    Plugins,
}

impl SidebarView {
    const ALL: [SidebarView; 6] = [
        Self::Chats,
        Self::Files,
        Self::Git,
        Self::Search,
        Self::Terminal,
        Self::Plugins,
    ];

    /// Stable name for the session file.
    fn id(self) -> &'static str {
        match self {
            Self::Chats => "chats",
            Self::Files => "files",
            Self::Git => "git",
            Self::Search => "search",
            Self::Terminal => "terminal",
            Self::Plugins => "plugins",
        }
    }

    /// The sidebar view saved as `id`. (Old sessions may say "terminal",
    /// which isn't a sidebar.)
    fn from_id(id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|v| v.id() == id && *v != Self::Terminal)
    }

    fn number(self) -> &'static str {
        match self {
            Self::Chats => "01",
            Self::Files => "02",
            Self::Git => "03",
            Self::Search => "04",
            Self::Terminal => "05",
            Self::Plugins => "06",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::Chats => "CHT",
            Self::Files => "FIL",
            Self::Git => "GIT",
            Self::Search => "SRC",
            Self::Terminal => "TRM",
            Self::Plugins => "PLG",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Chats => "Chats",
            Self::Files => "Files",
            Self::Git => "Git",
            Self::Search => "Search",
            Self::Terminal => "Terminal",
            Self::Plugins => "Plugins",
        }
    }

    fn action(self) -> Box<dyn gpui::Action> {
        match self {
            Self::Chats => Box::new(ShowChats),
            Self::Files => Box::new(ShowFiles),
            Self::Git => Box::new(ShowGit),
            Self::Search => Box::new(ShowSearch),
            Self::Terminal => Box::new(ShowTerminal),
            Self::Plugins => Box::new(ShowPlugins),
        }
    }
}

#[derive(Clone, Copy)]
enum Drag {
    Sidebar,
    Split,
}

/// The last quick-open walk: (folders walked, (path, label) per file).
type FileIndex = (Vec<PathBuf>, Vec<(PathBuf, String)>);

pub struct Shell {
    focus: FocusHandle,
    tabs: Vec<Tab>,
    active: usize,
    tree: FileTree,
    pub backend: SharedString,
    /// Short-lived notice from an agent (MCP `notify`) or the app.
    notice: Option<SharedString>,
    pub root: PathBuf,
    /// What the panels show: the active chat's worktree, else `root`.
    active_root: PathBuf,
    sidebar: SidebarView,
    sidebar_visible: bool,
    sidebar_width: f32,
    chat_share: f32,
    /// Each chat's place in the chat list: its log's modified time as of
    /// the last time it was idle, so a running chat moves only when its
    /// turn ends, not on every event it logs.
    chat_order: RefCell<HashMap<String, SystemTime>>,
    /// This project's saved chats, read in the background when a chat's
    /// title or status changes (not on every render).
    chats: Vec<sai_chat::log::ChatSummary>,
    /// The chat list's menu, rename field and archive.
    chat_ui: chats::ChatListUi,
    _chats_task: Option<gpui::Task<()>>,
    /// The last quick-open walk: (folders walked, (path, label) per file).
    file_index: Option<FileIndex>,
    right_visible: bool,
    drag: Option<Drag>,
    chat: Entity<ChatView>,
    git: Entity<GitPanel>,
    search: Entity<SearchPanel>,
    plugins: Entity<crate::plugins_panel::PluginsPanel>,
    settings: Entity<crate::settings_pane::SettingsPane>,
    /// The settings pane covers everything right of the rail.
    settings_open: bool,
    palette: Option<(Entity<CommandPalette>, Subscription, PickerKind)>,
    prev_focus: Option<FocusHandle>,
    /// Last session written to disk, to skip unchanged saves.
    saved_session: Option<crate::session::Session>,
    _session_task: Option<gpui::Task<()>>,
    /// The window's set of open workspaces this one belongs to.
    host: WeakEntity<Host>,
    /// This is the workspace the window shows (others run in the background).
    shown: bool,
    /// An agent opened a tab here while another workspace showed: coming
    /// back focuses the chat, not that tab.
    chat_on_show: bool,
    _subs: Vec<Subscription>,
}

impl Shell {
    pub fn new(
        root: PathBuf,
        host: WeakEntity<Host>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Chats live in the project's model, shared with the project's other
        // windows and remote clients; the pane is a view on them.
        let project = crate::project_model::Projects::get_or_create(&root, cx);
        let chat = cx.new(|cx| ChatView::new(project, root.clone(), window, cx));
        let git = cx.new(|cx| GitPanel::new(root.clone(), window, cx));
        let search = cx.new(|cx| SearchPanel::new(root.clone(), window, cx));
        let plugins =
            cx.new(|cx| crate::plugins_panel::PluginsPanel::new(root.clone(), window, cx));
        let settings = cx.new(|cx| crate::settings_pane::SettingsPane::new(window, cx));
        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &git,
            window,
            |this, git, ev: &GitEvent, window, cx| match ev {
                GitEvent::OpenDiff {
                    path,
                    staged,
                    untracked,
                } => {
                    let root = git
                        .read(cx)
                        .root()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| this.root.clone());
                    this.open_diff(root, path.clone(), *staged, *untracked, window, cx);
                }
                GitEvent::Notice(text) => this.set_notice(text.clone(), cx),
            },
        ));
        subs.push(cx.subscribe_in(
            &search,
            window,
            |this, _, ev: &SearchEvent, window, cx| match ev {
                SearchEvent::Open { path, line } => {
                    this.open_file(path, window, cx);
                    if let Some(Tab::Editor(e)) = this.tabs.get(this.active) {
                        let line = *line;
                        e.update(cx, |e, cx| e.goto_line(line, cx));
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &chat,
            window,
            |this, chat, ev: &ChatViewEvent, window, cx| match ev {
                ChatViewEvent::Tool(activity) => {
                    if let Some(f) = this.follow_tab() {
                        f.update(cx, |f, cx| f.on_tool(activity, cx));
                    }
                }
                ChatViewEvent::OpenFile { path, line } => {
                    this.open_file_at(path, *line, window, cx);
                }
                ChatViewEvent::PickFile { files, line } => this.pick_file(files, *line, window, cx),
                ChatViewEvent::Notice(text) => this.set_notice(text.clone(), cx),
                ChatViewEvent::OpenImage { src } => this.open_image(src, window, cx),
                ChatViewEvent::OpenPeer {
                    machine,
                    chat_id,
                    task,
                } => this.open_peer(machine, chat_id, task, window, cx),
                ChatViewEvent::Preview { lang, code } => {
                    let html = match lang.to_ascii_lowercase().as_str() {
                        "mermaid" => mermaid_page(code, cx.global::<Theme>()),
                        "svg" => format!(
                            "<!doctype html><html><body style=\"margin:0;display:grid;\
                             place-items:center;min-height:100vh\">{code}</body></html>"
                        ),
                        _ => code.clone(),
                    };
                    this.open_web(WebContent::Html(html), "Preview", window, cx);
                }
                ChatViewEvent::RunInTerminal { command } => {
                    this.run_in_terminal(command, window, cx)
                }
                ChatViewEvent::TitleChanged | ChatViewEvent::StatusChanged => {
                    this.refresh_chats(cx);
                    cx.notify();
                }
                ChatViewEvent::RootChanged => {
                    let root = chat.read(cx).active_root(cx).to_path_buf();
                    this.set_active_root(root, cx);
                    if let Some(f) = this.follow_tab() {
                        f.update(cx, |f, cx| f.reset(cx));
                    }
                }
                ChatViewEvent::Worktree(action) => {
                    this.worktree_action(chat.clone(), *action, window, cx)
                }
                ChatViewEvent::WorktreeClosed { dir, main } => {
                    this.close_worktree_tabs(dir, main.as_deref(), window, cx)
                }
            },
        ));
        subs.push(cx.observe(&git, |_, _, cx| cx.notify()));
        // The focused element left the tree (its tab closed, its workspace
        // was hidden): GPUI would then route keys and actions from the
        // window root, which none of the workspace's bindings or handlers
        // are on, so ctrl-shift-o and the title bar's buttons did nothing.
        // Take focus back.
        subs.push(cx.on_focus_lost(window, |this, window, cx| {
            if this.shown {
                window.focus(&this.focus, cx);
            }
        }));
        subs.push(cx.subscribe(
            &plugins,
            |this, _, ev: &crate::plugins_panel::PluginsNotice, cx| {
                this.set_notice(ev.0.clone(), cx)
            },
        ));
        // Layout settings are only defaults for a project without a saved
        // layout (applied below); re-applying them here would overwrite every
        // open project's layout, and the session save would make that stick.
        subs.push(cx.observe_global_in::<AppSettings>(window, |_, _, cx| cx.notify()));
        // The status bar's connected-devices chip, and canvas ticks from a
        // device (kept by the project model like ticks here).
        let link_ui = crate::link_host::LinkUi::global(cx);
        subs.push(cx.subscribe(
            &link_ui,
            |this, _, ev: &crate::link_host::LinkHostEvent, cx| match ev {
                crate::link_host::LinkHostEvent::PeersChanged => cx.notify(),
                crate::link_host::LinkHostEvent::CanvasTask { roots, name, .. }
                    if roots.contains(&this.root) =>
                {
                    let file = canvas_view::canvas_dir(&this.root).join(format!("{name}.md"));
                    for tab in &this.tabs {
                        if let Tab::Canvas(c) = tab
                            && c.read(cx).path() == file
                        {
                            c.update(cx, |c, cx| c.reload(cx));
                        }
                    }
                    // The tick is in the project model: show it pending.
                    this.chat.update(cx, |_, cx| cx.notify());
                }
                _ => {}
            },
        ));
        let mut this = Self {
            focus: cx.focus_handle(),
            tabs: Vec::new(),
            active: 0,
            tree: FileTree::new(root.clone()),
            backend: "".into(),
            notice: None,
            active_root: root.clone(),
            root,
            sidebar: SidebarView::Chats,
            sidebar_visible: true,
            sidebar_width: 220.,
            chat_share: 0.5,
            chat_order: RefCell::default(),
            chats: Vec::new(),
            chat_ui: Default::default(),
            _chats_task: None,
            file_index: None,
            right_visible: true,
            drag: None,
            chat,
            git,
            search,
            plugins,
            settings,
            settings_open: false,
            palette: None,
            prev_focus: None,
            saved_session: None,
            _session_task: None,
            host,
            shown: true,
            chat_on_show: false,
            _subs: subs,
        };
        this.load_layout(cx);
        this.restore_session(window, cx);
        this.refresh_chats(cx);
        window.focus(&this.focus, cx);
        this
    }

    // ---- session ---------------------------------------------------------

    fn session(&self, cx: &App) -> crate::session::Session {
        let files: Vec<PathBuf> = self.tabs.iter().filter_map(|t| t.path(cx)).collect();
        let active = self
            .tabs
            .get(self.active)
            .and_then(|t| t.path(cx))
            .and_then(|p| files.iter().position(|f| *f == p));
        let chat = self.chat.read(cx);
        crate::session::Session {
            files,
            active,
            chat: chat.has_history(cx).then(|| chat.chat_id().to_string()),
            sidebar_visible: Some(self.sidebar_visible),
            sidebar: Some(self.sidebar.id().into()),
            sidebar_width: Some(self.sidebar_width),
            chat_share: Some(self.chat_share),
            right_visible: Some(self.right_visible),
            folders: self.tree.folders.clone(),
        }
    }

    /// Reopen what was open last time, then keep the session file current.
    fn restore_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = crate::session::load(&self.root) {
            self.sidebar_visible = s.sidebar_visible.unwrap_or(self.sidebar_visible);
            if let Some(v) = s.sidebar.as_deref().and_then(SidebarView::from_id) {
                self.sidebar = v;
            }
            self.sync_panels(cx);
            if self.sidebar_visible && self.sidebar == SidebarView::Plugins {
                self.plugins.update(cx, |p, cx| p.shown(cx));
            }
            self.sidebar_width = s
                .sidebar_width
                .unwrap_or(self.sidebar_width)
                .clamp(120., 800.);
            self.chat_share = s.chat_share.unwrap_or(self.chat_share).clamp(0.2, 0.8);
            let right_visible = s.right_visible.unwrap_or(self.right_visible);
            let folders: Vec<PathBuf> = s.folders.iter().filter(|f| f.is_dir()).cloned().collect();
            if !folders.is_empty() {
                self.set_folders(folders, cx);
            }
            // Only the tab in front is read now; the rest load when shown.
            let front = s.active.and_then(|i| s.files.get(i));
            for f in s.files.iter().filter(|f| f.is_file()) {
                let canvas = f.extension().is_some_and(|e| e == "md")
                    && f.parent()
                        .is_some_and(|d| d.ends_with(Path::new(".sai").join("canvas")));
                if Some(f) == front || canvas {
                    self.open_file(f, window, cx);
                } else if !self.tabs.iter().any(|t| t.path(cx).as_deref() == Some(f)) {
                    self.tabs.push(Tab::Unloaded(f.clone()));
                }
            }
            if let Some(f) = front
                && let Some(ix) = self
                    .tabs
                    .iter()
                    .position(|t| t.path(cx).as_deref() == Some(f.as_path()))
            {
                self.activate(ix, window, cx);
            }
            // Opening tabs shows the pane; put it back the way it was.
            self.right_visible = right_visible;
            self.sync_webviews(cx);
            if let Some(id) = &s.chat {
                let path = sai_chat::log::chats_dir().join(format!("{id}.jsonl"));
                if path.is_file() {
                    self.chat.update(cx, |c, cx| c.open_saved(&path, cx));
                }
            }
            self.saved_session = Some(s);
        }
        // Chats whose worktrees hold no work don't need one on disk; the
        // reopened chat is kept to avoid a pointless remove/recreate.
        let keep: std::collections::HashSet<String> = self
            .saved_session
            .as_ref()
            .and_then(|s| s.chat.clone())
            .into_iter()
            .collect();
        let project = self.root.clone();
        cx.background_executor()
            .spawn(async move {
                crate::chat_worktree::prune_idle(&project, &keep);
            })
            .detach();
        self._session_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let alive = this.update(cx, |this, cx| {
                    let now = this.session(cx);
                    if this.saved_session.as_ref() != Some(&now) {
                        crate::session::save(&this.root, &now);
                        this.saved_session = Some(now);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    fn load_layout(&mut self, cx: &App) {
        let l = &AppSettings::get(cx).layout;
        self.sidebar_visible = l.sidebar_visible;
        self.sidebar_width = l.sidebar_width;
        self.chat_share = l.chat_share;
        self.right_visible = l.right_visible;
    }

    // ---- actions -------------------------------------------------------

    // ---- workspace folders -----------------------------------------------

    /// Point the panels at the active chat's folder (its worktree).
    fn set_active_root(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if root == self.active_root {
            return;
        }
        self.active_root = root.clone();
        if let Some(f) = self.follow_tab() {
            f.update(cx, |f, _| f.set_root(root.clone()));
        }
        self.tree.set_root(root.clone());
        self.git.update(cx, |g, cx| g.set_cwd(root, cx));
        let all = self.tree.all_folders();
        self.search.update(cx, |s, cx| s.set_roots(all, cx));
        cx.notify();
    }

    /// Set the workspace's extra folders and tell everything that spans them.
    fn set_folders(&mut self, folders: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.tree.folders = folders.clone();
        let all = self.tree.all_folders();
        self.git.update(cx, |g, cx| g.set_folders(&all, cx));
        self.search.update(cx, |s, cx| s.set_roots(all, cx));
        self.chat.update(cx, |c, cx| c.set_extra_dirs(folders, cx));
        cx.notify();
    }

    fn add_folder(&mut self, _: &AddFolderToWorkspace, _: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let mut folders = this.tree.folders.clone();
                let mut skipped = Vec::new();
                for p in paths {
                    let p = std::fs::canonicalize(&p).unwrap_or(p);
                    // Nested folders would show and search the same files twice.
                    let overlaps = std::iter::once(&this.root)
                        .chain(folders.iter())
                        .any(|f| p.starts_with(f) || f.starts_with(&p));
                    if overlaps {
                        skipped.push(file_tree::folder_name(&p));
                    } else {
                        folders.push(p);
                    }
                }
                if !skipped.is_empty() {
                    this.set_notice(
                        format!("Already in the workspace: {}", skipped.join(", ")),
                        cx,
                    );
                }
                this.set_folders(folders, cx);
                this.show(SidebarView::Files, cx);
            });
        })
        .detach();
    }

    fn remove_folder(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let folders: Vec<PathBuf> = self
            .tree
            .folders
            .iter()
            .filter(|f| f.as_path() != dir)
            .cloned()
            .collect();
        self.set_folders(folders, cx);
    }

    fn open_recent(&mut self, _: &OpenRecent, window: &mut Window, cx: &mut Context<Self>) {
        use crate::workspace::display_path;
        let open = self.others(cx);
        let mut dirs: Vec<PathBuf> = open.iter().map(|(p, _)| p.clone()).collect();
        let recent: Vec<PathBuf> = crate::workspace::recent()
            .into_iter()
            .filter(|d| *d != self.root && !dirs.contains(d))
            .collect();
        dirs.extend(recent);
        let mut items: Vec<Command> = dirs
            .iter()
            .map(|d| {
                let state = open.iter().find(|(p, _)| p == d).map(|(_, s)| *s);
                Command {
                    action: Box::new(OpenRecent),
                    title: crate::host::name(d).into(),
                    id: display_path(d).into(),
                    keys: state.map(|s| {
                        match s {
                            WsState::Approval => "● approval",
                            WsState::Busy => "● working",
                            WsState::Done => "✓ done",
                            WsState::Idle => "open",
                        }
                        .into()
                    }),
                }
            })
            .collect();
        items.push(Command {
            action: Box::new(OpenFolder),
            title: "Open folder…".into(),
            id: "".into(),
            keys: None,
        });
        self.open_picker(
            items,
            "Switch workspace…",
            PickerKind::Projects(dirs),
            window,
            cx,
        );
    }

    fn switch_branch(&mut self, root: PathBuf, name: String, cx: &mut Context<Self>) {
        let git = self.git.clone();
        cx.spawn(async move |this, cx| {
            let n = name.clone();
            let r = cx
                .background_executor()
                .spawn(async move { sai_git::switch(&root, &n) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => this.set_notice(format!("Switched to {name}"), cx),
                    // Git's own message says which files block it.
                    Err(e) => this.set_notice(
                        format!(
                            "Can't switch: {}",
                            e.to_string().lines().next().unwrap_or("")
                        ),
                        cx,
                    ),
                }
                git.update(cx, |g, cx| g.refresh(cx));
            });
        })
        .detach();
    }

    // ---- workspaces --------------------------------------------------------

    pub fn chat_view(&self) -> &Entity<ChatView> {
        &self.chat
    }

    /// Titles of the tabs with unsaved changes.
    pub fn unsaved(&self, cx: &App) -> Vec<SharedString> {
        self.tabs
            .iter()
            .filter(|t| t.dirty(cx))
            .map(|t| t.title(cx))
            .collect()
    }

    /// Save every editor with changes. Returns those still unsaved (a
    /// failed write, a file changed on disk or one with no path), with why.
    pub fn save_all(&mut self, cx: &mut Context<Self>) -> Vec<(Entity<Editor>, String)> {
        let mut left = Vec::new();
        for tab in &self.tabs {
            if let Tab::Editor(e) = tab
                && e.read(cx).is_dirty()
            {
                e.update(cx, |e, cx| e.save_now(cx));
                let now = e.read(cx);
                if now.is_dirty() {
                    left.push((
                        e.clone(),
                        format!("{}: {}", now.title(), now.save_problem()),
                    ));
                }
            }
        }
        left
    }

    /// Bring `editor`'s tab to the front.
    pub fn show_editor(
        &mut self,
        editor: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ix = self
            .tabs
            .iter()
            .position(|t| matches!(t, Tab::Editor(e) if e == editor));
        if let Some(ix) = ix {
            self.activate(ix, window, cx);
        }
    }

    /// Write the session file now, before a quit or close, instead of
    /// waiting for the next periodic save.
    pub fn save_session_now(&mut self, cx: &App) {
        let now = self.session(cx);
        if self.saved_session.as_ref() != Some(&now) {
            crate::session::save(&self.root, &now);
            self.saved_session = Some(now);
        }
    }

    /// Show or background this workspace. Native web panes are separate
    /// windows, so a backgrounded workspace must hide them.
    pub fn set_shown(&mut self, shown: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = shown;
        self.sync_webviews(cx);
        self.sync_panels(cx);
        if shown && self.settings_open {
            let h = self.settings.read(cx).focus_handle(cx);
            window.focus(&h, cx);
        } else if shown {
            let to_chat = std::mem::take(&mut self.chat_on_show);
            let target = self
                .tabs
                .get(self.active)
                .filter(|_| self.right_visible && !to_chat)
                .map(|_| None)
                .unwrap_or(Some(self.chat.read(cx).composer_focus(cx)));
            match target {
                Some(f) => window.focus(&f, cx),
                None => {
                    // A tab without a focus of its own (follow, diff,
                    // image): the workspace, not the hidden one's element.
                    let took = self
                        .tabs
                        .get(self.active)
                        .is_some_and(|t| t.focus(window, cx));
                    if !took {
                        window.focus(&self.focus, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Run `f` on the window's workspaces once this update is done (the
    /// host may need to update this shell too).
    fn with_host(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Host, &mut Window, &mut Context<Host>) + 'static,
    ) {
        let host = self.host.clone();
        window.defer(cx, move |window, cx| {
            let _ = host.update(cx, |h, cx| f(h, window, cx));
        });
    }

    /// Show `dir`'s workspace, opening one if needed. Nothing here closes.
    pub(crate) fn switch_project(
        &mut self,
        dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_host(window, cx, move |h, window, cx| h.open(dir, window, cx));
    }

    fn next_workspace(&mut self, _: &NextWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        self.with_host(window, cx, |h, window, cx| h.cycle(1, window, cx));
    }

    fn prev_workspace(&mut self, _: &PrevWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        self.with_host(window, cx, |h, window, cx| h.cycle(-1, window, cx));
    }

    fn close_workspace(&mut self, _: &CloseWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.with_host(window, cx, move |h, window, cx| {
            if let Some(ix) = h.position(&root, cx) {
                h.close(ix, window, cx);
            }
        });
    }

    /// Other open workspaces' states, for the title bar. (Never reads this
    /// shell, which is mid-update while it renders.)
    fn others(&self, cx: &Context<Self>) -> Vec<(PathBuf, WsState)> {
        let me = cx.entity_id();
        let Some(host) = self.host.upgrade() else {
            return Vec::new();
        };
        let host = host.read(cx);
        host.shells()
            .iter()
            .filter(|s| s.entity_id() != me)
            .map(|s| (s.read(cx).root.clone(), host.state(s, cx)))
            .collect()
    }

    // ---- tabs ----------------------------------------------------------

    pub fn open_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        // Canvases open as live Markdown pages, not as text.
        if path.extension().is_some_and(|e| e == "md")
            && path
                .parent()
                .is_some_and(|d| d.ends_with(Path::new(".sai").join("canvas")))
        {
            self.open_canvas(path.to_path_buf(), window, cx);
            return;
        }
        if let Some(ix) = self.tabs.iter().position(|t| {
            t.path(cx)
                .is_some_and(|p| crate::editor_view::same_file(&p, path))
        }) {
            self.activate(ix, window, cx);
            return;
        }
        // The text loads in the background; a quick stat catches missing
        // files and folders first.
        match std::fs::metadata(path).and_then(|m| {
            if m.is_dir() {
                Err(std::io::Error::other("is a folder"))
            } else {
                Ok(())
            }
        }) {
            Ok(()) if crate::image_view::is_image_file(path) => {
                self.tree.reveal(path);
                let tab = self.image_tab(path.to_path_buf(), cx);
                self.tabs.push(tab);
                self.activate(self.tabs.len() - 1, window, cx);
            }
            Ok(()) => {
                let path = path.to_path_buf();
                let editor = cx.new(|cx| Editor::open(path, cx));
                self.add_editor(editor, window, cx);
            }
            Err(e) => self.set_notice(format!("Can't open {}: {e}", path.display()), cx),
        }
    }

    /// A tab showing the image file at `path`.
    fn image_tab(&self, path: PathBuf, cx: &mut Context<Self>) -> Tab {
        let me = cx.entity().downgrade();
        let open_text: crate::image_view::OpenText = std::rc::Rc::new(move |path, window, cx| {
            let _ = me.update(cx, |this, cx| this.open_text(path, window, cx));
        });
        Tab::Image(cx.new(|cx| ImageView::open(path, open_text, cx)))
    }

    /// Open a file's text whatever kind of file it is (an SVG's source),
    /// beside its image tab.
    fn open_text(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.tabs.iter().position(|t| {
            matches!(t, Tab::Editor(e) if e.read(cx).path()
                .is_some_and(|p| crate::editor_view::same_file(p, path)))
        });
        if let Some(ix) = open {
            self.activate(ix, window, cx);
            return;
        }
        let path = path.to_path_buf();
        let editor = cx.new(|cx| Editor::open(path, cx));
        self.add_editor(editor, window, cx);
    }

    /// Open a file with the cursor on `line`.
    pub fn open_file_at(
        &mut self,
        path: &Path,
        line: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A line of an SVG is a line of its text.
        let svg = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
        if line.is_some() && svg && path.is_file() {
            self.open_text(path, window, cx);
        } else {
            self.open_file(path, window, cx);
        }
        if let (Some(line), Some(Tab::Editor(e))) = (line, self.tabs.get(self.active)) {
            e.update(cx, |e, cx| e.goto_line(line, cx));
        }
    }

    pub fn add_editor(
        &mut self,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        if let Some(p) = editor.read(cx).path() {
            self.tree.reveal(p);
        }
        self.tabs.push(Tab::Editor(editor));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
    }

    pub fn open_web(
        &mut self,
        content: WebContent,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.new(|_| WebPane::new(content));
        // Windows the page opens (target=_blank, window.open) become tabs.
        cx.subscribe_in(&view, window, |this, _, ev: &WebPaneEvent, window, cx| {
            let WebPaneEvent::OpenUrl(url) = ev;
            if url.starts_with("https://") || url.starts_with("http://") {
                let title = url_title(url);
                this.open_web(WebContent::Url(url.clone()), &title, window, cx);
            }
        })
        .detach();
        self.tabs.push(Tab::Web {
            view,
            title: title.to_string().into(),
        });
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
    }

    /// Open an image (a local path or an http(s) URL) in a new tab.
    pub fn open_image(&mut self, src: &str, window: &mut Window, cx: &mut Context<Self>) {
        let file = Path::new(src);
        if file.is_absolute() && file.is_file() && crate::image_view::is_image_file(file) {
            self.open_file(file, window, cx);
            return;
        }
        match ImageView::new(src, Some(&self.root)) {
            Some(view) => {
                let view = cx.new(|_| view);
                self.tabs.push(Tab::Image(view));
                let ix = self.tabs.len() - 1;
                self.activate(ix, window, cx);
            }
            None => self.set_notice(format!("Can't open {src}"), cx),
        }
    }

    /// The active tab's web pane, if the active tab is a web tab.
    #[cfg(all(debug_assertions, target_os = "linux"))]
    pub fn active_web(&self) -> Option<Entity<WebPane>> {
        match self.tabs.get(self.active) {
            Some(Tab::Web { view, .. }) => Some(view.clone()),
            _ => None,
        }
    }

    #[cfg(all(debug_assertions, target_os = "linux"))]
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    #[cfg(all(debug_assertions, target_os = "linux"))]
    pub fn sidebar_shown(&self) -> bool {
        self.sidebar_visible
    }

    fn follow_tab(&self) -> Option<Entity<FollowView>> {
        self.tabs.iter().find_map(|t| match t {
            Tab::Follow(f) => Some(f.clone()),
            _ => None,
        })
    }

    /// Open the follow tab, or close it if it's the tab in front.
    fn follow_agent(&mut self, _: &FollowAgent, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.iter().position(|t| matches!(t, Tab::Follow(_))) {
            Some(ix) if ix == self.active && self.right_visible => {
                self.close_tab_at(ix, window, cx)
            }
            Some(ix) => self.activate(ix, window, cx),
            None => {
                let root = self.active_root.clone();
                let view = cx.new(|_| FollowView::new(root.clone()));
                // Debug builds: `SAI_RS_FOLLOW_READ=file` plays a Read of it,
                // for checking the tab headless without an agent.
                #[cfg(debug_assertions)]
                if let Some(file) = std::env::var_os("SAI_RS_FOLLOW_READ") {
                    let ev = crate::follow_view::ToolActivity::Start {
                        id: "debug".into(),
                        name: "Read".into(),
                        input: serde_json::json!({ "file_path": file.to_string_lossy() }),
                        cwd: root.clone(),
                        agent: None,
                    };
                    view.update(cx, |v, cx| v.on_tool(&ev, cx));
                    // `SAI_RS_FOLLOW_AGENTS=a:b`: subagents reading those.
                    if let Some(files) = std::env::var_os("SAI_RS_FOLLOW_AGENTS") {
                        for (i, f) in std::env::split_paths(&files).enumerate() {
                            let agent = format!("debug-{i}");
                            let evs = [
                                crate::follow_view::ToolActivity::AgentStarted {
                                    agent: agent.clone(),
                                    kind: if i == 0 {
                                        "Explore".into()
                                    } else {
                                        String::new()
                                    },
                                    description: format!("Debug agent {i}"),
                                    background: i > 0,
                                },
                                crate::follow_view::ToolActivity::Start {
                                    id: format!("debug-{i}-read"),
                                    name: "Read".into(),
                                    input: serde_json::json!({ "file_path": f.to_string_lossy() }),
                                    cwd: root.clone(),
                                    agent: Some(agent),
                                },
                            ];
                            for ev in &evs {
                                view.update(cx, |v, cx| v.on_tool(ev, cx));
                            }
                        }
                    }
                }
                // `SAI_RS_FOLLOW_BASH=cmd` runs a shell command as an agent's
                // Bash call would: it plays in a terminal, then its edits.
                #[cfg(debug_assertions)]
                if let Some(cmd) = std::env::var_os("SAI_RS_FOLLOW_BASH") {
                    use crate::follow_view::ToolActivity;
                    let cmd = cmd.to_string_lossy().into_owned();
                    let start = ToolActivity::Start {
                        id: "debug-bash".into(),
                        name: "Bash".into(),
                        input: serde_json::json!({ "command": cmd }),
                        cwd: self.active_root.clone(),
                        agent: None,
                    };
                    view.update(cx, |v, cx| v.on_tool(&start, cx));
                    let (view, dir) = (view.clone(), self.active_root.clone());
                    cx.spawn(async move |_, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(1500))
                            .await;
                        let out = std::process::Command::new("sh")
                            .args(["-c", &cmd])
                            .current_dir(dir)
                            .output();
                        let (ok, output) = match out {
                            Ok(o) => (
                                o.status.success(),
                                format!(
                                    "{}{}",
                                    String::from_utf8_lossy(&o.stdout),
                                    String::from_utf8_lossy(&o.stderr)
                                ),
                            ),
                            Err(e) => (false, e.to_string()),
                        };
                        let end = ToolActivity::End {
                            id: "debug-bash".into(),
                            is_error: !ok,
                            output,
                        };
                        view.update(cx, |v, cx| v.on_tool(&end, cx));
                    })
                    .detach();
                }
                self.tabs.push(Tab::Follow(view));
                let ix = self.tabs.len() - 1;
                self.activate(ix, window, cx);
            }
        }
    }

    fn open_canvas(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        for (ix, tab) in self.tabs.iter().enumerate() {
            if let Tab::Canvas(c) = tab
                && c.read(cx).path() == path
            {
                c.update(cx, |c, cx| c.reload(cx));
                self.activate(ix, window, cx);
                return;
            }
        }
        let view = cx.new(|cx| CanvasView::new(path, cx));
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&view, |this, _, ev: &canvas_view::CanvasEvent, cx| {
            let canvas_view::CanvasEvent::TaskToggled { canvas, task, done } = ev;
            let (canvas, task, done) = (canvas.clone(), task.clone(), *done);
            this.chat
                .update(cx, |c, cx| c.note_canvas_task(canvas, task, done, cx));
        })
        .detach();
        self.tabs.push(Tab::Canvas(view));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
    }

    fn open_diff(
        &mut self,
        root: PathBuf,
        path: PathBuf,
        staged: bool,
        untracked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Reuse an open diff tab for the same file and side.
        for (ix, tab) in self.tabs.iter().enumerate() {
            if let Tab::Diff(d) = tab
                && d.read(cx).path == path
                && d.read(cx).base().is_none()
                && d.read(cx).title().ends_with("(staged)") == staged
            {
                d.update(cx, |d, cx| d.reload(cx));
                self.activate(ix, window, cx);
                return;
            }
        }
        let view = cx.new(|cx| DiffView::new(root, path, staged, untracked, cx));
        // Staging a hunk changes the git panel's lists.
        cx.subscribe(&view, |this, _, _: &crate::diff_view::DiffEvent, cx| {
            this.git.update(cx, |g, cx| g.refresh(cx));
        })
        .detach();
        self.tabs.push(Tab::Diff(view));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
    }

    /// Show a job on another computer (its tab, if it has one).
    fn open_peer(
        &mut self,
        machine: &str,
        chat_id: &str,
        task: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .tabs
            .iter()
            .position(|t| matches!(t, Tab::Peer(p) if p.read(cx).is(machine, chat_id)));
        let ix = open.unwrap_or_else(|| {
            let (m, id, task) = (machine.into(), chat_id.into(), task.into());
            self.tabs
                .push(Tab::Peer(cx.new(|cx| PeerView::new(m, id, task, cx))));
            self.tabs.len() - 1
        });
        self.activate(ix, window, cx);
    }

    fn new_terminal(&mut self, _: &NewTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let env = if self.active_root != self.root {
            crate::chat_worktree::build_env(&self.root)
        } else {
            Vec::new()
        };
        let cwd = self.active_root.clone();
        let view = cx.new(|cx| TerminalView::new(cwd, env, cx));
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        // Paired devices can attach to it (sai link `term/<id>`).
        let project = crate::project_model::Projects::get_or_create(&self.root, cx);
        project.update(cx, |m, _| m.add_desktop_terminal(view.downgrade()));
        self.tabs.push(Tab::Terminal(view));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
    }

    /// Type `command` into the newest live terminal (opening one if there
    /// is none) and press enter.
    fn run_in_terminal(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        let live = self.tabs.iter().rposition(|t| match t {
            Tab::Terminal(v) => !v.read(cx).exited(),
            _ => false,
        });
        match live {
            Some(ix) => self.activate(ix, window, cx),
            None => self.new_terminal(&NewTerminal, window, cx),
        }
        if let Some(Tab::Terminal(v)) = self.tabs.get(self.active) {
            v.update(cx, |v, _| v.run(command));
        }
    }

    fn show_terminal(&mut self, _: &ShowTerminal, window: &mut Window, cx: &mut Context<Self>) {
        match self
            .tabs
            .iter()
            .rposition(|t| matches!(t, Tab::Terminal(_)))
        {
            Some(ix) => self.activate(ix, window, cx),
            None => self.new_terminal(&NewTerminal, window, cx),
        }
    }

    /// Show a confirmation in the status bar for a few seconds. The rule:
    /// confirmations ("Pushed", "Enabled x") come here; errors stay inline
    /// in their panel until the next attempt or a successful refresh.
    pub(crate) fn set_notice(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text = text.into();
        self.notice = Some(text.clone());
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(6))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.notice.as_ref() == Some(&text) {
                    this.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Show only the active tab's webview, and none while an overlay is up.
    fn sync_webviews(&self, cx: &mut Context<Self>) {
        let overlay = self.palette.is_some();
        for (i, tab) in self.tabs.iter().enumerate() {
            if let Tab::Web { view, .. } = tab {
                let show = self.shown
                    && i == self.active
                    && !overlay
                    && self.right_visible
                    && !self.settings_open;
                view.update(cx, |v, _| v.set_visible(show));
            }
        }
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self
            .tabs
            .get(self.active)
            .is_some_and(|t| t.has_focus(window, cx));
        self.switch_to(ix, had_focus, window, cx);
    }

    /// Show tab `ix` and focus it. If it takes no focus (follow, image, diff,
    /// canvas) and a tab that's now hidden or gone had it (`had_focus`), focus
    /// the workspace: a hidden tab's focus is outside every key context, so
    /// app keys would stop working and typing would go nowhere instead of to
    /// the chat composer.
    fn switch_to(
        &mut self,
        ix: usize,
        had_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active = ix.min(self.tabs.len().saturating_sub(1));
        self.load_active(cx);
        self.right_visible = true; // Opening anything brings the pane back.
        self.settings_open = false;
        self.sync_webviews(cx);
        let took = self
            .tabs
            .get(self.active)
            .is_some_and(|t| t.focus(window, cx));
        if !took && had_focus {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// Read the active tab's file if it was restored unloaded. A file that
    /// can't be read any more closes its tab.
    fn load_active(&mut self, cx: &mut Context<Self>) {
        let Some(Tab::Unloaded(path)) = self.tabs.get(self.active) else {
            return;
        };
        let path = path.clone();
        if path.is_file() && crate::image_view::is_image_file(&path) {
            self.tabs[self.active] = self.image_tab(path, cx);
            return;
        }
        match sai_buffer::Buffer::open(&path) {
            Ok(buffer) => {
                let editor = cx.new(|cx| Editor::new(buffer, false, cx));
                cx.observe(&editor, |_, _, cx| cx.notify()).detach();
                self.tabs[self.active] = Tab::Editor(editor);
            }
            Err(e) => {
                self.tabs.remove(self.active);
                self.active = self.active.min(self.tabs.len().saturating_sub(1));
                self.set_notice(format!("Can't open {}: {e}", path.display()), cx);
                // The tab now in front may be unloaded too.
                if !self.tabs.is_empty() {
                    self.load_active(cx);
                }
            }
        }
    }

    fn close_tab_at(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else { return };
        if let Tab::Editor(editor) = tab
            && editor.read(cx).is_dirty()
        {
            let name = tab.title(cx);
            let answer = window.prompt(
                PromptLevel::Warning,
                &format!("Save changes to {name}?"),
                Some("Your changes will be lost if you don't save them."),
                &["Save", "Don't Save", "Cancel"],
                cx,
            );
            // Tabs can open or close while the prompt is up: find this one
            // again by its editor, not by `ix`.
            let editor = editor.downgrade();
            cx.spawn_in(window, async move |this, cx| {
                let Ok(choice) = answer.await else { return };
                let _ = this.update_in(cx, |this, window, cx| {
                    let Some(e) = editor.upgrade() else { return };
                    let Some(ix) = this
                        .tabs
                        .iter()
                        .position(|t| matches!(t, Tab::Editor(x) if *x == e))
                    else {
                        return;
                    };
                    match choice {
                        0 => {
                            e.update(cx, |e, cx| e.save_now(cx));
                            if !e.read(cx).is_dirty() {
                                this.remove_tab(ix, window, cx);
                            }
                        }
                        1 => this.remove_tab(ix, window, cx),
                        _ => {}
                    }
                });
            })
            .detach();
            return;
        }
        self.remove_tab(ix, window, cx);
    }

    fn remove_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.tabs.get(ix).is_some_and(|t| t.has_focus(window, cx));
        let page_dialog = matches!(
            self.tabs.get(ix),
            Some(Tab::Web { view, .. }) if view.read(cx).dialog_pending()
        );
        // The page's JS alert/confirm has no one to answer to now.
        if page_dialog && crate::prompt::dismiss(window, cx) {
            // Closing the prompt hands focus back to where it was, the closed
            // page; take it back for the active tab afterwards.
            cx.defer_in(window, |this, window, cx| {
                let a = this.active;
                this.switch_to(a, true, window, cx);
            });
        }
        if ix < self.tabs.len() {
            if let Tab::Web { view, .. } = &self.tabs[ix] {
                view.update(cx, |v, _| v.set_visible(false));
            }
            self.tabs.remove(ix);
        }
        if self.active >= ix && self.active > 0 {
            self.active -= 1;
        }
        if self.tabs.is_empty() {
            window.focus(&self.focus, cx);
        } else {
            let a = self.active;
            // A closed tab's focus goes with it.
            self.switch_to(a, had_focus, window, cx);
        }
        cx.notify();
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        let a = self.active;
        self.close_tab_at(a, window, cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            let n = (self.active + 1) % self.tabs.len();
            self.activate(n, window, cx);
        }
    }

    fn prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            let n = (self.active + self.tabs.len() - 1) % self.tabs.len();
            self.activate(n, window, cx);
        }
    }

    fn focus_pane(&mut self, _: &FocusEditor, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open && !self.tabs.is_empty() {
            self.settings_open = false;
            self.right_visible = true;
            self.sync_webviews(cx);
            cx.notify();
        }
        if let Some(t) = self.tabs.get(self.active) {
            t.focus(window, cx);
        }
    }

    fn toggle_right_pane(
        &mut self,
        _: &ToggleRightPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.right_visible = !self.right_visible;
        self.sync_webviews(cx);
        if !self.right_visible && !self.settings_open {
            // Keep focus out of the hidden pane.
            let handle = self.chat.read(cx).composer_focus(cx);
            window.focus(&handle, cx);
        }
        cx.notify();
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        self.sync_panels(cx);
        if !self.sidebar_visible && !self.settings_open && self.sidebar_has_focus(window, cx) {
            // Keep focus out of the hidden sidebar.
            let handle = self.chat.read(cx).composer_focus(cx);
            window.focus(&handle, cx);
        }
        cx.notify();
    }

    /// Whether keyboard focus is in one of the sidebar's panels.
    fn sidebar_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.git
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
            || self
                .search
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
            || self
                .plugins
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
    }

    /// Whether the git panel is on screen: it polls `git status` only then.
    fn sync_panels(&mut self, cx: &mut Context<Self>) {
        let git_on = self.shown
            && !self.settings_open
            && self.sidebar_visible
            && self.sidebar == SidebarView::Git;
        self.git.update(cx, |g, cx| {
            let was = g.visible;
            g.visible = git_on;
            if git_on && !was {
                g.refresh(cx);
            }
        });
    }

    fn show(&mut self, view: SidebarView, cx: &mut Context<Self>) {
        if self.settings_open {
            // Leaving settings shows the view rather than toggling it off.
            self.settings_open = false;
            self.sync_webviews(cx);
            self.sidebar = view;
            self.sidebar_visible = true;
        } else if self.sidebar_visible && self.sidebar == view {
            self.sidebar_visible = false;
        } else {
            self.sidebar = view;
            self.sidebar_visible = true;
        }
        self.sync_panels(cx);
        if self.sidebar_visible && self.sidebar == SidebarView::Plugins {
            self.plugins.update(cx, |p, cx| p.shown(cx));
        }
        // Another window may have added chats to this project.
        if self.sidebar_visible && self.sidebar == SidebarView::Chats {
            self.refresh_chats(cx);
        }
        cx.notify();
    }

    fn new_chat(&mut self, _: &NewChat, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| chat.new_chat(cx));
        self.sidebar_visible = self.sidebar_visible || self.sidebar == SidebarView::Chats;
        let handle = self.chat.read(cx).composer_focus(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    /// Typing while focus is somewhere that doesn't take text (nothing, the
    /// workspace, the chat transcript, the git panel) goes to the composer.
    fn type_to_chat(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform || k.modifiers.function {
            return;
        }
        let Some(text) = k.key_char.as_deref() else {
            return;
        };
        if text.is_empty() || text.chars().any(char::is_control) {
            return;
        }
        if self.settings_open || crate::onboarding::gate(cx) == crate::onboarding::Gate::Needed {
            return;
        }
        let idle = match window.focused(cx) {
            None => true,
            Some(f) => {
                f == self.focus
                    || f == self.git.read(cx).focus_handle(cx)
                    || self.chat.read(cx).pane_focused(window)
            }
        };
        if !idle {
            return;
        }
        let text = text.to_string();
        self.chat
            .update(cx, |c, cx| c.type_into_composer(&text, window, cx));
        cx.stop_propagation();
    }

    fn focus_chat(&mut self, _: &FocusChat, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.chat.read(cx).composer_focus(cx);
        window.focus(&handle, cx);
    }

    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.close_settings(&crate::settings_pane::CloseSettings, window, cx);
            return;
        }
        self.settings_open = true;
        self.sync_webviews(cx);
        self.sync_panels(cx);
        self.settings.update(cx, |p, cx| p.shown(window, cx));
        let h = self.settings.read(cx).focus_handle(cx);
        window.focus(&h, cx);
        cx.notify();
    }

    fn open_devices(&mut self, _: &OpenDevices, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_open {
            self.open_settings(&OpenSettings, window, cx);
        }
        self.settings.update(cx, |p, cx| p.show_devices(window, cx));
        cx.notify();
    }

    fn close_settings(
        &mut self,
        _: &crate::settings_pane::CloseSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_open = false;
        self.sync_webviews(cx);
        self.sync_panels(cx);
        let handle = self.chat.read(cx).composer_focus(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn open_settings_file(
        &mut self,
        _: &OpenSettingsFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file = &cx.global::<AppSettings>().file;
        let path = file.path.clone();
        match file.ensure_exists() {
            Ok(()) => self.open_file(&path, window, cx),
            Err(e) => self.set_notice(format!("Can't create settings.toml: {e}"), cx),
        }
        cx.notify();
    }

    fn reload_settings(&mut self, _: &ReloadSettings, _: &mut Window, cx: &mut Context<Self>) {
        cx.update_global::<AppSettings, _>(|s, _| s.file.reload());
        crate::app_settings::reapply(cx);
    }

    fn reveal_config(&mut self, _: &RevealConfigDir, _: &mut Window, cx: &mut Context<Self>) {
        let dir = sai_settings::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        cx.open_with_system(&dir);
    }

    fn open_web_demo(&mut self, _: &OpenWebDemo, window: &mut Window, cx: &mut Context<Self>) {
        self.open_web(
            WebContent::Html(crate::WEB_SPIKE_HTML.into()),
            "Web demo",
            window,
            cx,
        );
    }

    // ---- resizing ------------------------------------------------------

    fn on_drag_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let x = f32::from(ev.position.x);
        match drag {
            Drag::Sidebar => self.sidebar_width = (x - RAIL_W).clamp(120., 800.),
            Drag::Split => {
                let left = RAIL_W
                    + if self.sidebar_visible {
                        self.sidebar_width
                    } else {
                        0.
                    };
                let width = f32::from(window.viewport_size().width) - left;
                if width > 0. {
                    self.chat_share = ((x - left) / width).clamp(0.2, 0.8);
                }
            }
        }
        cx.notify();
    }

    fn handle(&self, t: &Theme, drag: Drag, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(match drag {
                Drag::Sidebar => "drag-sidebar",
                Drag::Split => "drag-split",
            })
            .flex_none()
            .w(px(HANDLE_W))
            .h_full()
            .flex()
            .justify_center()
            .cursor_col_resize()
            .child(div().w(px(1.)).h_full().bg(t.line))
            .hover(|d| d.bg(t.highlight))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.drag = Some(drag);
                    cx.stop_propagation();
                }),
            )
    }
}

/// `CommandPalette` is both an action and a view type; alias the action.
use crate::actions::CommandPalette as CommandPalette_;

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::editor_view::sync_settings(cx);
        let t = *cx.global::<Theme>();
        let sidebar_x = RAIL_W + self.sidebar_width;
        let gate = crate::onboarding::gate(cx);
        if gate == crate::onboarding::Gate::Needed && !self.focus.contains_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
        div()
            .id("workspace")
            // Everything inherits Lilex at body size unless it picks a role.
            .body(&t)
            .key_context("Workspace")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::command_palette))
            .on_action(cx.listener(Self::next_workspace))
            .on_action(cx.listener(Self::prev_workspace))
            .on_action(cx.listener(Self::close_workspace))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::toggle_right_pane))
            .on_action(cx.listener(Self::follow_agent))
            .on_action(cx.listener(|this, _: &ShowChats, _, cx| this.show(SidebarView::Chats, cx)))
            .on_action(cx.listener(|this, _: &ShowFiles, _, cx| this.show(SidebarView::Files, cx)))
            .on_action(cx.listener(|this, _: &ShowGit, _, cx| this.show(SidebarView::Git, cx)))
            .on_action(cx.listener(|this, _: &ShowSearch, window, cx| {
                this.show(SidebarView::Search, cx);
                if this.sidebar_visible {
                    let h = this.search.read(cx).focus_handle(cx);
                    window.focus(&h, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowPlugins, window, cx| {
                this.show(SidebarView::Plugins, cx);
                if this.sidebar_visible {
                    let h = this.plugins.read(cx).focus_handle(cx);
                    window.focus(&h, cx);
                }
            }))
            .on_key_down(cx.listener(Self::type_to_chat))
            .on_action(cx.listener(Self::show_terminal))
            .on_action(cx.listener(Self::new_terminal))
            .on_action(cx.listener(Self::focus_chat))
            .on_action(cx.listener(Self::new_chat))
            .on_action(cx.listener(Self::quick_open))
            .on_action(cx.listener(Self::open_recent))
            .on_action(cx.listener(Self::add_folder))
            .on_action(cx.listener(Self::remove_folder_picker))
            .on_action(cx.listener(Self::restore_deleted_chat))
            .on_action(cx.listener(Self::switch_branch_picker))
            .on_action(cx.listener(Self::open_path))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::prev_tab))
            .on_action(cx.listener(Self::focus_pane))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::open_devices))
            .on_action(cx.listener(Self::close_settings))
            .on_action(cx.listener(Self::open_settings_file))
            .on_action(cx.listener(Self::reload_settings))
            .on_action(cx.listener(Self::reveal_config))
            // A developer demo; release builds leave it out of the palette.
            .when(cfg!(debug_assertions), |d| {
                d.on_action(cx.listener(Self::open_web_demo))
            })
            .on_action(cx.listener(|this, _: &crate::git_panel::Commit, _, cx| {
                this.git.update(cx, |g, cx| g.commit(cx))
            }))
            .on_action(cx.listener(|this, _: &crate::git_panel::Push, _, cx| {
                this.git.update(cx, |g, cx| g.push(cx))
            }))
            .on_action(cx.listener(|this, _: &crate::git_panel::Pull, _, cx| {
                this.git.update(cx, |g, cx| g.pull(cx))
            }))
            .on_action(cx.listener(|this, _: &crate::git_panel::Refresh, _, cx| {
                this.git.update(cx, |g, cx| g.refresh(cx))
            }))
            .on_action(
                cx.listener(|this, _: &crate::git_panel::GenerateCommitMessage, _, cx| {
                    this.git.update(cx, |g, cx| g.generate_message(cx))
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::git_panel::CancelGitOperation, _, cx| {
                    this.git.update(cx, |g, cx| g.cancel(cx))
                }),
            )
            .on_mouse_move(cx.listener(Self::on_drag_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .when(self.drag.is_some(), |d| d.cursor_col_resize())
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.fg)
            .child(self.title_bar(&t, window, cx))
            .when(gate == crate::onboarding::Gate::Needed, |d| {
                d.on_key_down(crate::onboarding::on_key)
            })
            .child(match gate {
                crate::onboarding::Gate::Open => div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .overflow_hidden()
                    .child(self.rail(&t, window, cx))
                    .when(self.settings_open, |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .child(self.settings.clone()),
                        )
                    })
                    .when(!self.settings_open && self.sidebar_visible, |d| {
                        d.child(self.sidebar(&t, window, cx)).child(self.handle(
                            &t,
                            Drag::Sidebar,
                            cx,
                        ))
                    })
                    .when(!self.settings_open, |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .flex()
                                .child(self.chat())
                                .when(self.right_visible, |d| {
                                    d.child(self.handle(&t, Drag::Split, cx))
                                        .child(self.right_pane(&t, window, cx))
                                })
                                .when(!self.right_visible, |d| {
                                    d.child(self.collapsed_right(&t, cx))
                                }),
                        )
                    })
                    .into_any_element(),
                crate::onboarding::Gate::Needed => crate::onboarding::render(&t, window, cx),
            })
            .child(self.status_bar(&t, cx))
            // Grid crosshairs where the title bar meets the vertical hairlines.
            .child(
                crosshair(&t)
                    .left(titlebar::leading_inset() + px(RAIL_W - 4.5))
                    .top(px(titlebar::height(&t) - 4.5)),
            )
            .when(
                self.sidebar_visible
                    && !self.settings_open
                    && gate == crate::onboarding::Gate::Open,
                |d| {
                    d.child(
                        crosshair(&t)
                            .left(px(sidebar_x + HANDLE_W / 2. - 4.5))
                            .top(px(titlebar::height(&t) - 4.5)),
                    )
                },
            )
            .children(titlebar::resize_edges(window))
            .children(
                self.palette
                    .as_ref()
                    .filter(|_| gate == crate::onboarding::Gate::Open)
                    .map(|(p, _, _)| {
                        div()
                            .id("palette-scrim")
                            .absolute()
                            .inset_0()
                            .flex()
                            .justify_center()
                            // Else the box around the palette reaches the
                            // window's bottom and takes clicks below it.
                            .items_start()
                            .pt(px(72.))
                            .occlude()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
                            )
                            .child(
                                div()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .child(p.clone()),
                            )
                    }),
            )
    }
}

mod bridge_tools;
mod chats;
mod panes;
mod pickers;
mod sidebar;
mod status_bar;
mod title_bar;
mod web;
mod worktree_tabs;
