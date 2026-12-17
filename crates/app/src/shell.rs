//! The workspace window: title bar, rail, sidebar, chat, right pane, status
//! bar, plus the command palette overlay and pane resizing.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    time::SystemTime,
};

use gpui::{
    AnyView, App, BorrowAppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    KeyDownEvent, MouseButton, MouseMoveEvent, PromptLevel, SharedString, Subscription, WeakEntity,
    Window, div, prelude::*, px, relative, svg, uniform_list,
};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::{crosshair, keycap, label, panel_header};
use sai_webview::{WebContent, WebPane, WebPaneEvent};

use crate::{
    actions::*,
    app_settings::AppSettings,
    canvas_view::{self, CanvasView},
    chat_view::{ChatStatus, ChatView, ChatViewEvent, WorktreeAction},
    diff_view::DiffView,
    editor_view::Editor,
    file_tree::{self, FileTree},
    follow_view::FollowView,
    git_panel::{GitEvent, GitPanel},
    host::{Host, WsState},
    image_view::ImageView,
    palette::{Command, CommandPalette, PaletteEvent},
    search_panel::{SearchEvent, SearchPanel},
    terminal_view::TerminalView,
    titlebar,
};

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
            Tab::Image(i) => i.read(cx).title().to_string().into(),
            Tab::Follow(_) => "Follow".into(),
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
            Tab::Unloaded(_) => return None,
        })
    }

    fn path(&self, cx: &App) -> Option<PathBuf> {
        match self {
            Tab::Editor(e) => e.read(cx).path().map(Path::to_path_buf),
            Tab::Canvas(c) => Some(c.read(cx).path().to_path_buf()),
            Tab::Unloaded(p) => Some(p.clone()),
            Tab::Web { .. } | Tab::Terminal(_) | Tab::Diff(_) | Tab::Image(_) | Tab::Follow(_) => {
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

enum PickerKind {
    Commands,
    Files(Vec<PathBuf>),
    Projects(Vec<PathBuf>),
    /// Added workspace folders, to remove one.
    Folders(Vec<PathBuf>),
    Branches(PathBuf, Vec<String>),
    /// A chat's changed files: (worktree, merge base, paths in it).
    WorktreeFiles(PathBuf, String, Vec<String>),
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
    _chats_task: Option<gpui::Task<()>>,
    /// The last quick-open walk: (folders walked, (path, label) per file).
    file_index: Option<(Vec<PathBuf>, Vec<(PathBuf, String)>)>,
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
    _subs: Vec<Subscription>,
}

impl Shell {
    pub fn new(
        root: PathBuf,
        host: WeakEntity<Host>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let chat = cx.new(|cx| ChatView::new(root.clone(), window, cx));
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
                    this.open_file(path, window, cx);
                    if let (Some(line), Some(Tab::Editor(e))) = (*line, this.tabs.get(this.active))
                    {
                        e.update(cx, |e, cx| e.goto_line(line, cx));
                    }
                }
                ChatViewEvent::OpenImage { src } => this.open_image(src, window, cx),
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
                    let root = chat.read(cx).active_root().to_path_buf();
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
            chat: chat.has_history().then(|| chat.chat_id().to_string()),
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
                    && f
                        .parent()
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

    fn open_picker(
        &mut self,
        items: Vec<Command>,
        placeholder: &str,
        kind: PickerKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.is_some() {
            return;
        }
        self.prev_focus = window.focused(cx);
        let palette = cx.new(|cx| CommandPalette::with_placeholder(items, placeholder, window, cx));
        let sub = cx.subscribe_in(&palette, window, |this, picker, ev, window, cx| {
            let ix = match ev {
                PaletteEvent::Confirm(ix) => Some(*ix),
                PaletteEvent::Dismiss => None,
            };
            let action = ix.and_then(|ix| picker.read(cx).action(ix));
            let kind = this.palette.take().map(|(_, _, k)| k);
            this.close_palette(window, cx);
            match (kind, ix) {
                (Some(PickerKind::Commands), Some(_)) => {
                    if let Some(action) = action {
                        window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
                    }
                }
                (Some(PickerKind::Projects(dirs)), Some(ix)) => {
                    if let Some(dir) = dirs.get(ix).cloned() {
                        this.switch_project(dir, window, cx);
                    } else {
                        crate::workspace::prompt_open_folder(
                            window.window_handle().downcast::<Host>(),
                            cx,
                        );
                    }
                }
                (Some(PickerKind::Branches(root, names)), Some(ix)) => {
                    if let Some(name) = names.get(ix).cloned() {
                        this.switch_branch(root, name, cx);
                    }
                }
                (Some(PickerKind::Files(files)), Some(ix)) => {
                    if let Some(path) = files.get(ix).cloned() {
                        this.open_file(&path, window, cx);
                    }
                }
                (Some(PickerKind::Folders(dirs)), Some(ix)) => {
                    if let Some(dir) = dirs.get(ix).cloned() {
                        this.remove_folder(&dir, cx);
                    }
                }
                (Some(PickerKind::WorktreeFiles(dir, base, files)), Some(ix)) => {
                    if let Some(file) = files.get(ix) {
                        let path = dir.join(file);
                        this.open_diff_against(dir, path, base, window, cx);
                    }
                }
                _ => {}
            }
        });
        window.focus(&palette.focus_handle(cx), cx);
        self.palette = Some((palette, sub, kind));
        self.sync_webviews(cx);
        cx.notify();
    }

    fn command_palette(
        &mut self,
        _: &CommandPalette_,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let commands = CommandPalette::collect(window, cx);
        self.open_picker(
            commands,
            "Type a command…",
            PickerKind::Commands,
            window,
            cx,
        );
    }

    /// Open the file picker at once with the last list of files, then fill
    /// it from a fresh walk of the workspace in the background.
    fn quick_open(&mut self, _: &QuickOpen, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            return;
        }
        let folders = self.tree.all_folders();
        let cached = self
            .file_index
            .as_ref()
            .filter(|(f, _)| *f == folders)
            .map(|(_, files)| files.clone())
            .unwrap_or_default();
        let fresh = cached.is_empty();
        let (paths, items) = file_items(&cached);
        self.open_picker(
            items,
            if fresh { "Open file… (listing files)" } else { "Open file…" },
            PickerKind::Files(paths),
            window,
            cx,
        );
        let walk = folders.clone();
        let task = cx
            .background_executor()
            .spawn(async move { file_tree::workspace_files(&walk) });
        cx.spawn(async move |this, cx| {
            let files = task.await;
            let _ = this.update(cx, |this, cx| {
                let (paths, items) = file_items(&files);
                this.file_index = Some((folders, files));
                if let Some((picker, _, PickerKind::Files(old))) = &mut this.palette {
                    *old = paths;
                    picker.update(cx, |p, cx| {
                        p.set_placeholder("Open file…", cx);
                        p.set_items(items, cx);
                    });
                }
            });
        })
        .detach();
    }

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
        self.chat.update(cx, |c, _| c.set_extra_dirs(folders));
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

    fn remove_folder_picker(
        &mut self,
        _: &RemoveFolderFromWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dirs = self.tree.folders.clone();
        if dirs.is_empty() {
            self.set_notice(
                "Only the project folder is open; add folders with \"Add folder to workspace\"",
                cx,
            );
            return;
        }
        let items = dirs
            .iter()
            .map(|d| Command {
                action: Box::new(RemoveFolderFromWorkspace),
                title: file_tree::folder_name(d).into(),
                id: crate::workspace::display_path(d).into(),
                keys: None,
            })
            .collect();
        self.open_picker(
            items,
            "Remove folder from workspace…",
            PickerKind::Folders(dirs),
            window,
            cx,
        );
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

    fn switch_branch_picker(
        &mut self,
        _: &SwitchBranch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.git.read(cx).root().map(Path::to_path_buf) else {
            self.set_notice("Not a git repository", cx);
            return;
        };
        let current = self.git.read(cx).branch().map(str::to_string);
        let dir = root.clone();
        let listing = cx
            .background_executor()
            .spawn(async move { sai_git::branches(&dir) });
        cx.spawn_in(window, async move |this, cx| {
            let listed = listing.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let names: Vec<String> = match listed {
                    Ok(b) => b
                        .into_iter()
                        .filter(|b| Some(b) != current.as_ref())
                        .collect(),
                    Err(e) => {
                        this.set_notice(format!("Can't list branches: {e}"), cx);
                        return;
                    }
                };
                if names.is_empty() {
                    this.set_notice("No other local branches", cx);
                    return;
                }
                this.branch_picker(root, names, window, cx);
            });
        })
        .detach();
    }

    fn branch_picker(
        &mut self,
        root: PathBuf,
        names: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = names
            .iter()
            .map(|n| Command {
                action: Box::new(SwitchBranch),
                title: n.clone().into(),
                id: "".into(),
                keys: None,
            })
            .collect();
        self.open_picker(
            items,
            "Switch branch…",
            PickerKind::Branches(root, names),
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

    /// Save every editor with changes. Returns the titles still unsaved
    /// (a failed write, or a file with no path).
    pub fn save_all(&mut self, cx: &mut Context<Self>) -> Vec<SharedString> {
        for tab in &self.tabs {
            if let Tab::Editor(e) = tab
                && e.read(cx).is_dirty()
            {
                e.update(cx, |e, cx| e.save_now(cx));
            }
        }
        self.unsaved(cx)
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
            let target = self
                .tabs
                .get(self.active)
                .filter(|_| self.right_visible)
                .map(|_| None)
                .unwrap_or(Some(self.chat.read(cx).composer_focus(cx)));
            match target {
                Some(f) => window.focus(&f, cx),
                None => {
                    if let Some(t) = self.tabs.get(self.active) {
                        t.focus(window, cx);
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

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        self.sync_webviews(cx);
        let target = self.prev_focus.take().unwrap_or_else(|| self.focus.clone());
        window.focus(&target, cx);
        cx.notify();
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
            Ok(()) => {
                let path = path.to_path_buf();
                let editor = cx.new(|cx| Editor::open(path, cx));
                self.add_editor(editor, window, cx);
            }
            Err(e) => self.set_notice(format!("Can't open {}: {e}", path.display()), cx),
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

    /// A chat worktree's file against the commit the chat branched from.
    fn open_diff_against(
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
    fn dirty_under(&self, dir: &Path, cx: &App) -> bool {
        let under = crate::chat_worktree::under(dir);
        self.tabs.iter().any(|t| {
            matches!(t, Tab::Editor(e)
                if e.read(cx).is_dirty() && e.read(cx).path().is_some_and(&under))
        })
    }

    /// A chat worktree was merged or discarded: close its clean editor tabs
    /// and its diff tabs. After a merge, an editor tab is swapped for the
    /// same file in the main checkout (`main`) when that exists.
    fn close_worktree_tabs(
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
                    open.and_then(|to| sai_buffer::Buffer::open(&to).ok())
                        .map(|buffer| {
                            let editor = cx.new(|cx| Editor::new(buffer, false, cx));
                            cx.observe(&editor, |_, _, cx| cx.notify()).detach();
                            Tab::Editor(editor)
                        })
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
    fn worktree_action(
        &mut self,
        chat: Entity<ChatView>,
        action: WorktreeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let c = chat.read(cx);
        let Some(dir) = c.worktree_dir().map(Path::to_path_buf) else {
            return;
        };
        let label = c.branch_label();
        let branch = c.worktree_branch().unwrap_or_default().to_string();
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

    fn new_terminal(&mut self, _: &NewTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let env = if self.active_root != self.root {
            crate::chat_worktree::build_env(&self.root)
        } else {
            Vec::new()
        };
        let cwd = self.active_root.clone();
        let view = cx.new(|cx| TerminalView::new(cwd, env, cx));
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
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

    /// Run a tool call from an agent (via the MCP bridge).
    pub fn handle_tool(
        &mut self,
        call: &sai_bridge::ToolCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> sai_bridge::ToolResult {
        use sai_bridge::ToolResult;
        let arg = |k: &str| {
            call.args
                .get(k)
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        let embeds = sai_webview::can_embed();
        let shown = |what: &str| {
            if embeds {
                format!("{what} is showing in a sai-rs tab.")
            } else {
                format!(
                    "{what} is in a sai-rs tab; this session can't embed web content, so the tab offers to open it in the browser."
                )
            }
        };
        match call.name.as_str() {
            "render_html" => {
                let Some(html) = arg("html") else {
                    return ToolResult::err("missing `html`");
                };
                let title = arg("title").unwrap_or_else(|| "Preview".into());
                self.open_web(WebContent::Html(html), &title, window, cx);
                ToolResult::ok(shown(&format!("\"{title}\"")))
            }
            "render_mermaid" => {
                let Some(code) = arg("code") else {
                    return ToolResult::err("missing `code`");
                };
                let title = arg("title").unwrap_or_else(|| "Diagram".into());
                self.open_web(WebContent::Html(mermaid_page(&code, cx.global::<Theme>())), &title, window, cx);
                ToolResult::ok(shown(&format!("The diagram \"{title}\"")))
            }
            "open_url" => {
                let Some(url) = arg("url") else {
                    return ToolResult::err("missing `url`");
                };
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return ToolResult::err("only http(s) URLs are allowed");
                }
                let title = url_label(&url);
                self.open_web(WebContent::Url(url.clone()), &title, window, cx);
                ToolResult::ok(shown(&url))
            }
            "canvas_write" => {
                let (Some(name), Some(content)) = (arg("name"), arg("content")) else {
                    return ToolResult::err("need `name` and `content`");
                };
                let dir = canvas_view::canvas_dir(&self.root);
                let path = dir.join(format!("{}.md", canvas_view::sanitize(&name)));
                if let Err(e) = sai_settings::write_atomic(&path, content.as_bytes()) {
                    return ToolResult::err(format!("couldn't write canvas: {e}"));
                }
                self.open_canvas(path.clone(), window, cx);
                ToolResult::ok(format!(
                    "Canvas saved to {} and open in a tab.",
                    path.display()
                ))
            }
            "canvas_read" => {
                let Some(name) = arg("name") else {
                    return ToolResult::err("missing `name`");
                };
                let path = canvas_view::canvas_dir(&self.root)
                    .join(format!("{}.md", canvas_view::sanitize(&name)));
                match std::fs::read_to_string(&path) {
                    Ok(text) => ToolResult::ok(text),
                    Err(e) => ToolResult::err(format!("no canvas `{name}`: {e}")),
                }
            }
            "canvas_list" => {
                let dir = canvas_view::canvas_dir(&self.root);
                let mut names: Vec<String> = std::fs::read_dir(&dir)
                    .map(|rd| {
                        rd.filter_map(Result::ok)
                            .filter_map(|e| {
                                let p = e.path();
                                (p.extension().is_some_and(|x| x == "md"))
                                    .then(|| {
                                        p.file_stem().map(|s| s.to_string_lossy().into_owned())
                                    })
                                    .flatten()
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                names.sort();
                ToolResult::ok(if names.is_empty() {
                    "No canvases yet.".into()
                } else {
                    names.join("\n")
                })
            }
            "watch_github_run" => {
                // The chat draws this call as a live card (see chat_view's
                // run watcher); just check there's enough to find the run.
                let by_url = arg("url")
                    .as_deref()
                    .and_then(sai_github::runs::parse_run_url)
                    .is_some();
                if !by_url && (arg("owner").is_none() || arg("repo").is_none()) {
                    return ToolResult::err(
                        "give `owner` and `repo` (with `run_id` or `branch`), or a run `url`",
                    );
                }
                ToolResult::ok(
                    "A live card for the run is showing in the chat and updates by itself until the run finishes. Don't poll the run yourself.",
                )
            }
            "notify" => {
                let msg = arg("message").unwrap_or_default();
                self.chat.read(cx).agent_notify(&msg, cx);
                self.set_notice(msg, cx);
                ToolResult::ok("Shown.")
            }
            other => ToolResult::err(format!("unknown tool `{other}`")),
        }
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
        self.git.read(cx).focus_handle(cx).contains_focused(window, cx)
            || self.search.read(cx).focus_handle(cx).contains_focused(window, cx)
            || self.plugins.read(cx).focus_handle(cx).contains_focused(window, cx)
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

    // ---- regions -------------------------------------------------------

    fn title_bar(&self, t: &Theme, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let palette_keys = crate::actions::keys_for(window, &CommandPalette_, cx);
        let project = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "~".into());
        let others = self.others(cx);
        let chat = self.chat.read(cx);
        let branch_chip = chat.worktree_dir().map(|_| {
            div()
                .px(px(5.))
                .h(px(16.))
                .flex()
                .items_center()
                .border_1()
                .border_color(t.line)
                .rounded(px(1.))
                .font_family(FONT_MONO)
                .text_size(px(10.))
                .text_color(t.muted)
                .child(crate::chat_worktree::branch_label(chat.chat_id()).to_uppercase())
        });
        let inset = titlebar::leading_inset();
        let bar = div()
            .id("titlebar")
            .flex_none()
            .h(px(titlebar::HEIGHT))
            .flex()
            .items_center()
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .pl(inset)
            .child(
                div()
                    .w(px(RAIL_W))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_color(t.line)
                    .child(titlebar::logo(t, 20.)),
            )
            .child(
                div()
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .font_family(FONT_MONO)
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .child(
                        div()
                            .text_color(t.fg)
                            .font_weight(FontWeight::BOLD)
                            .child("sai-rs"),
                    )
                    .child(div().text_color(t.faint).child("/"))
                    .child(
                        div()
                            .id("project-switcher")
                            .px(px(4.))
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight).text_color(t.fg))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(OpenRecent), cx)
                            })
                            .child(project)
                            .child(div().text_color(t.faint).text_size(px(9.)).child("▾")),
                    )
                    // One square per other open workspace, coloured by state.
                    .when(!others.is_empty(), |d| {
                        d.child(
                            div()
                                .id("workspace-dots")
                                .h(px(20.))
                                .px(px(4.))
                                .flex()
                                .items_center()
                                .gap(px(3.))
                                .cursor_pointer()
                                .hover(|d| d.bg(t.highlight))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(OpenRecent), cx)
                                })
                                .children(others.iter().take(8).map(|(_, state)| {
                                    let (fill, border) = match state {
                                        WsState::Approval => (t.red, t.red),
                                        WsState::Busy => (t.accent, t.accent),
                                        WsState::Done => (t.green, t.green),
                                        WsState::Idle => (t.surface, t.faint),
                                    };
                                    div().size(px(7.)).bg(fill).border_1().border_color(border)
                                })),
                        )
                    })
                    .when(!self.tree.folders.is_empty(), |d| {
                        d.child(
                            div()
                                .text_color(t.faint)
                                .child(format!("+{}", self.tree.folders.len())),
                        )
                    })
                    .children(branch_chip)
                    .when(self.tabs.get(self.active).is_some(), |d| {
                        d.child(div().text_color(t.faint).child("/"))
                    })
                    // A file from another workspace folder names that folder.
                    .children(
                        self.tabs
                            .get(self.active)
                            .and_then(|tab| tab.path(cx))
                            .and_then(|p| self.tree.folder_of(&p))
                            .filter(|f| *f != self.tree.root)
                            .map(|f| {
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .child(file_tree::folder_name(&f))
                                    .child(div().text_color(t.faint).child("/"))
                            }),
                    )
                    .children(self.tabs.get(self.active).map(|tab| tab.title(cx))),
            )
            .child(div().flex_1())
            .child({
                let gh = cx.try_global::<crate::account::GithubState>();
                let login = gh.and_then(|g| g.account.as_ref().map(|a| a.login.clone()));
                let pending = gh.is_some_and(|g| g.pending.is_some());
                let syncing = gh.is_some_and(|g| g.syncing);
                let text = match (&login, pending) {
                    (Some(l), _) => format!("@{l}{}", if syncing { " ⟳" } else { "" }),
                    (None, true) => "Waiting for GitHub…".into(),
                    (None, false) => "Sign in".into(),
                };
                let signed_in = login.is_some();
                div()
                    .id("account-button")
                    .mr(px(8.))
                    .px(px(8.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(|d| d.bg(t.highlight))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        let action: Box<dyn gpui::Action> = if signed_in {
                            Box::new(crate::account::SyncSettings)
                        } else {
                            Box::new(crate::account::SignIn)
                        };
                        window.dispatch_action(action, cx)
                    })
                    .child(label(text, if signed_in { t.muted } else { t.faint }))
            })
            .child(
                div()
                    .id("palette-button")
                    .mr(px(10.))
                    .px(px(8.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_1()
                    .border_color(t.line)
                    .hover(|d| d.bg(t.highlight))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(CommandPalette_), cx))
                    .child(label("Commands", t.muted))
                    .child(keycap(t, palette_keys)),
            )
            .children(titlebar::window_buttons(t, window));
        titlebar::draggable(bar)
    }

    fn rail(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .pt(px(8.))
            .gap(px(2.))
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
                    .h(px(34.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .bg(bg)
                    .text_color(fg)
                    .when(!on, |d| d.hover(|d| d.bg(t.highlight).text_color(t.muted)))
                    .cursor_pointer()
                    .font_family(FONT_MONO)
                    .text_size(px(10.))
                    .line_height(px(11.))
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
                    .mb(px(8.))
                    .w(px(36.))
                    .h(px(34.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .bg(bg)
                    .text_color(fg)
                    .when(!on, |d| d.hover(|d| d.bg(t.highlight).text_color(t.muted)))
                    .cursor_pointer()
                    .font_family(FONT_MONO)
                    .text_size(px(10.))
                    .line_height(px(11.))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettings), cx))
                    .child("⚙")
                    .child("SET")
            })
    }

    fn sidebar(&mut self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let keys = crate::actions::keys_for(window, self.sidebar.action().as_ref(), cx);
        let mono = AppSettings::get(cx).ui.mono_size;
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
            .font_family(FONT_MONO)
            .text_size(px(mono))
            .line_height(px(mono + 8.))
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
                                .px(px(4.))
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
                            .w_full()
                            .pl(px(10. + r.depth as f32 * 12.))
                            .pr(px(8.))
                            .flex()
                            .gap(px(6.))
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
        .py(px(4.))
        .flex_1()
    }

    fn open_path(&mut self, a: &OpenPath, window: &mut Window, cx: &mut Context<Self>) {
        let path = PathBuf::from(&a.path);
        if a.is_dir {
            self.tree.toggle(&path);
            cx.notify();
        } else {
            self.open_file(&path, window, cx);
        }
    }

    fn chat(&self) -> impl IntoElement {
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
    fn refresh_chats(&mut self, cx: &mut Context<Self>) {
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
                    chat.chat_status(&c.header.chat_id),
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
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_1()
                    .border_color(t.line)
                    .cursor_pointer()
                    .hover(|d| d.bg(t.highlight))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.new_chat(&NewChat, window, cx)),
                    )
                    .child(label("+ New chat", t.fg)),
            )
            .when(chats.is_empty(), |d| {
                d.child(
                    div()
                        .px(px(12.))
                        .text_color(t.faint)
                        .child("No chats in this project yet."),
                )
            })
            .children(chats.into_iter().enumerate().map(|(i, c)| {
                let on = c.header.chat_id == current;
                let status = self.chat.read(cx).chat_status(&c.header.chat_id);
                let path = c.path.clone();
                let title = c.title.clone();
                div()
                    .id(("chat-row", i))
                    .px(px(12.))
                    .py(px(3.))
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
                            .gap(px(6.))
                            .text_size(px(10.))
                            .text_color(t.faint)
                            .child(c.header.provider.to_uppercase())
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

    fn tab_strip(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("tabs")
            .flex_none()
            .h(px(30.))
            .flex()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(t.line)
            .bg(t.surface)
            .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                let on = ix == self.active;
                let dirty = tab.dirty(cx);
                div()
                    .id(("tab", ix))
                    .h_full()
                    .px(px(12.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .border_r_1()
                    .border_color(t.line)
                    .font_family(FONT_MONO)
                    .text_size(px(11.5))
                    .cursor_pointer()
                    .when(on, |d| d.bg(t.bg).border_t_2().border_color(t.accent))
                    .when(!on, |d| d.hover(|d| d.bg(t.raised)))
                    .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
                    .child(
                        div()
                            .text_color(if on { t.fg } else { t.muted })
                            .child(tab.title(cx)),
                    )
                    .child(
                        div()
                            .id(("tab-close", ix))
                            .w(px(14.))
                            .flex()
                            .justify_center()
                            .text_color(if dirty { t.accent } else { t.faint })
                            .hover(|d| d.text_color(t.fg))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab_at(ix, window, cx);
                            }))
                            .child(if dirty { "●" } else { "✕" }),
                    )
            }))
    }

    /// The thin strip left when the right pane is collapsed. Its "EDIT" label
    /// runs sideways (top to bottom); GPUI can only rotate SVGs, so it is SVG text.
    fn collapsed_right(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.tabs.len();
        div()
            .id("expand-right")
            .flex_none()
            .w(px(30.))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .border_l_1()
            .border_color(t.line)
            .bg(t.surface)
            .cursor_pointer()
            .hover(|d| d.bg(t.highlight))
            .font_family(FONT_MONO)
            .text_size(px(10.))
            .text_color(t.muted)
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_right_pane(&ToggleRightPane, window, cx)
            }))
            .child(
                div()
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .child("«"),
            )
            .child(div().text_color(t.accent).child("07"))
            .child(
                svg()
                    .data(EDIT_LABEL)
                    .flex_none()
                    .w(px(11.))
                    .h(px(30.))
                    .text_color(t.muted),
            )
            .when(count > 0, |d| {
                d.child(div().mt(px(6.)).text_color(t.fg).child(count.to_string()))
            })
    }

    fn right_pane(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quick = crate::actions::keys_for(window, &QuickOpen, cx);
        let active = self.tabs.get(self.active).and_then(Tab::view);
        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .when(self.tabs.is_empty(), |d| {
                        d.child(div().flex_1().child(panel_header(
                            t,
                            "07",
                            "Editor",
                            None::<gpui::Div>,
                        )))
                    })
                    .when(!self.tabs.is_empty(), |d| {
                        d.child(div().flex_1().min_w(px(0.)).child(self.tab_strip(t, cx)))
                    })
                    .child(
                        div()
                            .id("collapse-right")
                            .flex_none()
                            .w(px(30.))
                            .h(px(30.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_b_1()
                            .border_l_1()
                            .border_color(t.line)
                            .bg(t.surface)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .font_family(FONT_MONO)
                            .text_size(px(12.))
                            .text_color(t.muted)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(ToggleRightPane), cx)
                            })
                            .child("»"),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .children(active)
                    .when(self.tabs.is_empty(), |d| {
                        d.p(px(22.))
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .font_family(FONT_MONO)
                            .text_size(px(12.))
                            .text_color(t.faint)
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .child("Open a file")
                                    .child(keycap(t, quick)),
                            )
                            .child("or pick one in the Files sidebar.")
                    }),
            )
    }

    fn status_bar(&self, t: &Theme, cx: &App) -> impl IntoElement {
        let editor = match self.tabs.get(self.active) {
            Some(Tab::Editor(e)) => Some(e.read(cx)),
            _ => None,
        };
        let pos = editor.map(|e| SharedString::from(e.position_label()));
        let lang = editor.map(|e| SharedString::from(e.language()));
        let note = editor.and_then(|e| e.status.clone());
        let branch = self
            .git
            .read(cx)
            .branch()
            .map(|b| SharedString::from(format!("⎇ {b}")));
        let seg = |s: SharedString| {
            div()
                .h_full()
                .px(px(10.))
                .flex()
                .items_center()
                .border_r_1()
                .border_color(t.line)
                .child(s)
        };
        let problem = AppSettings::problem(cx);
        div()
            .flex_none()
            .h(px(22.))
            .flex()
            .items_center()
            .bg(t.surface)
            .border_t_1()
            .border_color(t.line)
            .font_family(FONT_MONO)
            .text_size(px(10.5))
            .text_color(t.muted)
            .children(problem.map(|p| {
                div()
                    .id("settings-problem")
                    .h_full()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .text_color(t.red)
                    .cursor_pointer()
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettings), cx))
                    .child(p)
            }))
            .children(branch.map(seg))
            .children(
                // The newest message wins: a notice lasts a few seconds, the
                // editor's status until the next keystroke.
                self.notice
                    .clone()
                    .or(note)
                    .or_else(|| {
                        cx.try_global::<crate::account::GithubState>()
                            .and_then(|g| g.status.clone())
                    })
                    .or_else(|| {
                        cx.try_global::<crate::updater::UpdateState>()
                            .and_then(|u| u.status.clone())
                    })
                    .map(|n| div().px(px(10.)).text_color(t.accent).child(n)),
            )
            .child(div().flex_1())
            .children(
                cx.try_global::<crate::updater::UpdateState>()
                    .and_then(|u| {
                        let restart = u.installed.is_some();
                        u.chip().map(|chip| {
                            div()
                                .id("update-chip")
                                .h_full()
                                .px(px(10.))
                                .flex()
                                .items_center()
                                .border_l_1()
                                .border_color(t.line)
                                .text_color(t.accent)
                                .cursor_pointer()
                                .hover(|s| s.bg(t.raised))
                                .on_click(move |_, window, cx| {
                                    if restart {
                                        window.dispatch_action(
                                            Box::new(crate::updater::RestartToUpdate),
                                            cx,
                                        )
                                    } else {
                                        window.dispatch_action(
                                            Box::new(crate::updater::InstallUpdate),
                                            cx,
                                        )
                                    }
                                })
                                .child(chip)
                        })
                    }),
            )
            .children(pos.map(seg))
            .children(lang.map(seg))
            .child(seg(self.backend.clone()))
            .child({
                let version = seg(SharedString::from(env!("CARGO_PKG_VERSION")));
                // A Flatpak is updated by `flatpak update`, so there's nothing to check.
                if sai_host::flatpak() {
                    version.into_any_element()
                } else {
                    version
                        .id("version")
                        .cursor_pointer()
                        .hover(|s| s.bg(t.raised))
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(crate::updater::CheckForUpdates), cx)
                        })
                        .into_any_element()
                }
            })
    }
}

/// Picker items for quick open, and the paths they stand for.
fn file_items(files: &[(PathBuf, String)]) -> (Vec<PathBuf>, Vec<Command>) {
    files
        .iter()
        .map(|(path, label)| {
            (
                path.clone(),
                Command {
                    action: Box::new(QuickOpen),
                    title: label.clone().into(),
                    id: "".into(),
                    keys: None,
                },
            )
        })
        .unzip()
}

/// `CommandPalette` is both an action and a view type; alias the action.
use crate::actions::CommandPalette as CommandPalette_;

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
            .on_action(cx.listener(Self::switch_branch_picker))
            .on_action(cx.listener(Self::open_path))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::prev_tab))
            .on_action(cx.listener(Self::focus_pane))
            .on_action(cx.listener(Self::open_settings))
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
                d.on_key_down(|ev, window, cx| crate::onboarding::on_key(ev, window, cx))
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
                crate::onboarding::Gate::Checking => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(label("checking sign-ins…", t.faint))
                    .into_any_element(),
            })
            .child(self.status_bar(&t, cx))
            // Grid crosshairs where the title bar meets the vertical hairlines.
            .child(
                crosshair(&t)
                    .left(titlebar::leading_inset() + px(RAIL_W - 4.5))
                    .top(px(titlebar::HEIGHT - 4.5)),
            )
            .when(
                self.sidebar_visible
                    && !self.settings_open
                    && gate == crate::onboarding::Gate::Open,
                |d| {
                    d.child(
                        crosshair(&t)
                            .left(px(sidebar_x + HANDLE_W / 2. - 4.5))
                            .top(px(titlebar::HEIGHT - 4.5)),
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

/// A tab title for a URL: its host (and port), without any `user:pass@`.
fn url_title(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host: String = host
        .chars()
        .take(40)
        .collect();
    if host.is_empty() { "Web".into() } else { host }
}

/// A tab title for a URL an agent opened: host and path, without the scheme
/// or any `user:pass@`, cut to 40 chars.
fn url_label(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    format!("{host}{path}").chars().take(40).collect()
}

/// A page that renders Mermaid in the theme's colours. Mermaid itself
/// comes from a CDN (bundling it would add megabytes to the binary); with
/// no network the page says so and shows the diagram's source.
fn mermaid_page(code: &str, t: &Theme) -> String {
    use sai_theme::css;
    let escaped = code
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let (bg, fg, muted, accent, red) = (css(t.bg), css(t.fg), css(t.muted), css(t.accent), css(t.red));
    let (raised, highlight, surface, line) = (css(t.raised), css(t.highlight), css(t.surface), css(t.line));
    format!(
        r##"<!doctype html><html><head><meta charset="utf-8">
<style>html,body{{margin:0;background:{bg};color:{fg};font-family:"IBM Plex Sans",sans-serif}}
main{{padding:24px;display:flex;flex-direction:column;align-items:center;gap:12px}}
.note{{color:{muted};font:12px "Lilex",monospace}} .err{{color:{red};font:12px "Lilex",monospace;white-space:pre-wrap}}
pre.src{{align-self:stretch;margin:0;padding:12px;border:1px solid {line};background:{surface};color:{fg};font:12px "Lilex",monospace;white-space:pre-wrap}}</style>
<script type="module">
const main = document.querySelector("main");
const pre = document.querySelector("pre.mermaid");
function fallback(note, cls) {{
  pre.className = "src";
  const div = document.createElement("div");
  div.className = cls;
  div.textContent = note;
  main.insertBefore(div, pre);
}}
let mermaid;
try {{
  mermaid = (await import("https://cdn.jsdelivr.net/npm/mermaid@11/dist/mermaid.esm.min.mjs")).default;
}} catch (e) {{
  fallback("Mermaid couldn't load (it comes from cdn.jsdelivr.net; are you offline?). The diagram's source:", "note");
}}
if (mermaid) {{
  mermaid.initialize({{startOnLoad:false,theme:"base",themeVariables:{{
    background:"{bg}",primaryColor:"{raised}",primaryTextColor:"{fg}",primaryBorderColor:"{accent}",
    lineColor:"{muted}",secondaryColor:"{highlight}",tertiaryColor:"{surface}",fontFamily:"IBM Plex Sans, sans-serif"}}}});
  try {{ await mermaid.run({{nodes:[pre]}}); }}
  catch (e) {{ fallback(String(e), "err"); }}
}}
</script></head><body><main><pre class="mermaid">{escaped}</pre></main></body></html>"##
    )
}

#[cfg(test)]
mod tests {
    use super::{url_label, url_title};

    #[test]
    fn mermaid_page_takes_theme_colours() {
        let t = sai_theme::Theme::dark();
        let page = super::mermaid_page("graph TD; a-->b", &t);
        assert!(page.contains(&sai_theme::css(t.accent)));
        assert!(page.contains("a--&gt;b"));
    }

    #[test]
    fn url_title_is_the_host() {
        assert_eq!(url_title("https://example.com/a?b#c"), "example.com");
        assert_eq!(url_title("http://localhost:3000/"), "localhost:3000");
        assert_eq!(url_title("https://"), "Web");
    }

    #[test]
    fn url_label_keeps_path_drops_userinfo() {
        assert_eq!(url_label("https://example.com/a/b?c"), "example.com/a/b?c");
        assert_eq!(url_label("https://user:pass@host/p@x"), "host/p@x");
        assert_eq!(url_label("http://h"), "h");
    }

    #[test]
    fn url_title_drops_userinfo() {
        assert_eq!(url_title("https://user:pass@host/"), "host");
        assert_eq!(url_title("https://a@b:c@host.dev:8080/x"), "host.dev:8080");
        // An @ after the authority isn't userinfo.
        assert_eq!(url_title("https://host/path@x"), "host");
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

/// "EDIT" turned 90° clockwise, for the collapsed right pane. Drawn as a mask
/// in the element's text colour; Lilex comes from the app's asset source.
const EDIT_LABEL: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="11" height="30" viewBox="0 0 11 30"><text transform="translate(2.5 1.5) rotate(90)" font-family="Lilex" font-size="10" letter-spacing="1">EDIT</text></svg>"#;
