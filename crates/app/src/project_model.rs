//! A project's chats, apart from any window. The desktop's chat panes and
//! remote (sai link) clients are views on the same [`ProjectModel`]: a
//! chat keeps running and logging with no window showing it, and nothing
//! one client opens pops up in another.
//!
//! A project also knows its terminals: the desktop's terminal tabs, and
//! terminals a paired device made, which live here (held by a
//! [`TermLease`]) with no tab showing them.
//!
//! Files are shared by path between desktop editors and devices: a file a
//! device edits while no desktop editor has it open lives here as a
//! [`HeldBuffer`] (held by a [`BufferLease`]), and a desktop editor opened
//! on it later takes that same buffer, unsaved device edits and undo
//! history included (`Projects::take_held_buffer`). While an editor has
//! the file open, device edits go to the editor's buffer instead. A kept
//! buffer with unsaved edits is never dropped, held or not: it waits for
//! a device or a desktop editor to take it up, and quitting asks about it
//! like an unsaved tab.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

use async_channel::Receiver;
use gpui::{App, AppContext, Context, Entity, EntityId, EventEmitter, Global, Task, WeakEntity};
use sai_buffer::Buffer;
use sai_chat::{
    ApprovalMode, ChatEvent, Injected, ProviderKind, StartOptions, Transcript,
    log::{self, ChatLog, Header},
    providers,
};
use sai_terminal::{TermEvent, Terminal};

use crate::{
    app_settings::AppSettings,
    chat_core::{
        ChatCore, ChatLease, Handoff, approval_id, approval_mode, capped_mode, from_agent,
        notification_for, title_of,
    },
    chat_view::ChatStatus,
    chat_worktree,
    editor_view::DiskStamp,
    notifications,
    terminal_view::TerminalView,
};

/// The id agent tool calls are routed by: a window's chat pane.
pub type WindowId = u64;

#[derive(Clone, Debug)]
pub enum ProjectEvent {
    /// The agent's events (or the user's, from any client), after they
    /// were applied to the chat's core.
    Chat {
        chat_id: String,
        events: Vec<ChatEvent>,
    },
    /// A chat appeared in the list or got its title.
    ChatsChanged,
    /// The user is deleting the chat: let go of it now.
    Deleting { chat_id: String },
    /// A chat started or stopped running, needing the user, or working in
    /// the background.
    Status { chat_id: String },
    /// Chat `chat_id` changed in a way its `Chat` events don't carry (open
    /// cards expired with no agent, a stop was asked for, a failed send,
    /// injected messages taken back): take a fresh copy of it. Comes after
    /// the `Chat` event of the same change.
    ChatReset { chat_id: String },
    /// Chat `chat_id`'s queue of messages changed.
    Queued { chat_id: String },
    /// Worth a notification: a chat needs the user, its turn ended, or its
    /// agent called the `notify` tool.
    Notify {
        kind: notifications::Kind,
        chat_id: String,
        title: String,
        message: String,
    },
}

/// What answering an approval or a question did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answered {
    Sent,
    /// No agent is running to take it: open cards expired.
    NoAgent,
    /// The agent couldn't take it (an error is in the chat).
    Failed,
}

#[cfg(test)]
type StartFn = Box<dyn Fn() -> (Box<dyn sai_chat::Session>, Receiver<ChatEvent>)>;

pub struct ProjectModel {
    root: PathBuf,
    chats: HashMap<String, ChatCore>,
    /// The workspace's other folders, passed to agents as extra dirs.
    extra_dirs: Vec<PathBuf>,
    /// Chat panes showing this project, most recently used last.
    windows: Vec<WindowId>,
    /// Where new chat logs go.
    pub(crate) chats_dir: PathBuf,
    /// Canvas tasks ticked (here or from a device) since the last message
    /// to any chat of this project: (canvas, task, state before, state
    /// now). They go out with that next message.
    canvas_ticks: Vec<(String, String, bool, bool)>,
    /// The project's terminals, oldest first.
    terminals: Vec<ProjectTerm>,
    /// Files devices edit that no desktop editor has open, by canonical
    /// path.
    buffers: HashMap<PathBuf, HeldBuffer>,
    /// Starts sessions in place of the provider CLIs.
    #[cfg(test)]
    pub(crate) start_override: Option<StartFn>,
}

impl EventEmitter<ProjectEvent> for ProjectModel {}

/// Canvas ticks saved by [`ProjectModel::saved_canvas_ticks`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedTicks(Vec<(String, String, bool, bool)>);

/// Where a loaded chat runs: its worktree if that's still on disk.
fn cwd_for(project: &Path, transcript: &Transcript) -> PathBuf {
    match &transcript.worktree {
        Some(w) if w.path.exists() => chat_worktree::cwd_in(project, &w.path),
        _ => project.to_path_buf(),
    }
}

/// Args and env that give a provider the sai-rs MCP tools (canvases,
/// previews…). They reach the app's MCP server over localhost HTTP, so no
/// helper process starts. Inside the Flatpak this works too: the sandbox
/// shares the host's network (`--share=network`), so host CLIs reach it.
/// Without a window there's nowhere to show them, so no tools.
/// Remove `mcp-bridge-<pid>-….json` files sai-rs runs that are gone left
/// behind (one per chat session). Another running copy's are kept: on Linux
/// its pid is alive; elsewhere only files older than two days go.
pub fn sweep_bridge_configs() {
    let dir = sai_settings::data_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let me = std::process::id();
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let Some(rest) = name.strip_prefix("mcp-bridge-") else {
            continue;
        };
        if !name.ends_with(".json") {
            continue;
        }
        let pid: Option<u32> = rest.split('-').next().and_then(|p| p.parse().ok());
        if pid == Some(me) {
            continue;
        }
        let gone = if cfg!(target_os = "linux") {
            pid.is_none_or(|p| !std::path::Path::new(&format!("/proc/{p}")).exists())
        } else {
            e.metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > std::time::Duration::from_secs(2 * 86_400))
        };
        if gone {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn bridge_args(
    provider: ProviderKind,
    window: Option<WindowId>,
    chat: &str,
    cx: &App,
) -> (Vec<String>, Vec<(String, String)>) {
    let (Some(window), Some(crate::Bridge(info))) = (window, cx.try_global::<crate::Bridge>())
    else {
        return Default::default();
    };
    match provider {
        ProviderKind::Claude => {
            let path = sai_settings::data_dir().join(format!(
                "mcp-bridge-{}-{window}-{chat}.json",
                std::process::id()
            ));
            let json = sai_bridge::claude_mcp_config(info, window, Some(chat)).to_string();
            if sai_settings::write_private(&path, json.as_bytes()).is_err() {
                return Default::default();
            }
            (
                vec!["--mcp-config".into(), path.to_string_lossy().into_owned()],
                Vec::new(),
            )
        }
        ProviderKind::Codex => (
            sai_bridge::codex_overrides(info, window, Some(chat)),
            vec![(sai_bridge::TOKEN_ENV.into(), info.token.clone())],
        ),
        // agy only supports persistent `agy mcp add`; don't touch the user's config.
        ProviderKind::Antigravity => Default::default(),
    }
}

impl ProjectModel {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            chats: HashMap::new(),
            extra_dirs: Vec::new(),
            windows: Vec::new(),
            #[cfg(not(test))]
            chats_dir: log::chats_dir(),
            // Never the user's own chats.
            #[cfg(test)]
            chats_dir: std::env::temp_dir().join(format!("sai-test-chats-{}", std::process::id())),
            canvas_ticks: Vec::new(),
            terminals: Vec::new(),
            buffers: HashMap::new(),
            #[cfg(test)]
            start_override: None,
        }
    }

    /// Remember a canvas task the user ticked (on the desktop or a
    /// device); it goes out with the next message to any chat here.
    /// Ticking it back cancels it.
    pub fn note_canvas_task(&mut self, canvas: String, task: String, done: bool) {
        let ticks = &mut self.canvas_ticks;
        if let Some(i) = ticks.iter().position(|u| u.0 == canvas && u.1 == task) {
            ticks[i].3 = done;
            if ticks[i].2 == done {
                ticks.remove(i);
            }
        } else {
            ticks.push((canvas, task, !done, done));
        }
    }

    /// Canvas ticks waiting for the next message.
    pub fn canvas_ticks(&self) -> usize {
        self.canvas_ticks.len()
    }

    /// The waiting canvas ticks, to put back with
    /// [`Self::restore_canvas_ticks`] if the message that took them
    /// (`with_canvas_ticks`) never went out.
    pub fn saved_canvas_ticks(&self) -> SavedTicks {
        SavedTicks(self.canvas_ticks.clone())
    }

    /// Put back ticks saved before a message that failed. Ticks noted
    /// since then apply on top, as if they came after.
    pub fn restore_canvas_ticks(&mut self, saved: SavedTicks) {
        let newer = std::mem::replace(&mut self.canvas_ticks, saved.0);
        for (canvas, task, _, done) in newer {
            self.note_canvas_task(canvas, task, done);
        }
    }

    /// `body` with the waiting canvas ticks after it, which are then sent.
    pub fn with_canvas_ticks(&mut self, body: String) -> String {
        let updates: Vec<String> = std::mem::take(&mut self.canvas_ticks)
            .into_iter()
            .map(|(canvas, task, _, done)| {
                format!(
                    "[Canvas update] {canvas}: {} \"{task}\"",
                    if done { "checked" } else { "unchecked" }
                )
            })
            .collect();
        if updates.is_empty() {
            body
        } else if body.trim().is_empty() {
            updates.join("\n")
        } else {
            // After any comments, which must lead for `comments::split`.
            format!("{body}\n\n{}", updates.join("\n"))
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn extra_dirs(&self) -> &[PathBuf] {
        &self.extra_dirs
    }

    /// The workspace's folders changed. True if they did.
    pub fn set_extra_dirs(&mut self, dirs: Vec<PathBuf>) -> bool {
        if dirs == self.extra_dirs {
            return false;
        }
        self.extra_dirs = dirs;
        true
    }

    /// A chat pane shows this project (it's the most recent one now).
    pub fn add_window(&mut self, window: WindowId) {
        self.windows.retain(|w| *w != window);
        self.windows.push(window);
    }

    pub fn remove_window(&mut self, window: WindowId) {
        self.windows.retain(|w| *w != window);
    }

    /// The most recently used chat pane of this project.
    pub fn recent_window(&self) -> Option<WindowId> {
        self.windows.last().copied()
    }

    /// List a desktop terminal tab as one of this project's terminals, so
    /// paired devices can attach to it. It stays listed while the tab
    /// lives. Returns its id.
    pub fn add_desktop_terminal(&mut self, view: WeakEntity<TerminalView>) -> String {
        self.prune_terminals();
        let id = next_term_id();
        self.terminals.push(ProjectTerm {
            id: id.clone(),
            kind: TermKind::Desktop(view),
        });
        id
    }

    /// Start a terminal a paired device asked for (`cols` × `rows`, in
    /// `cwd`), kept here until nothing holds it ([`Self::terminal_lease`],
    /// [`Self::release_terminal`]) or it is closed. Returns its id.
    pub fn create_terminal(
        &mut self,
        cwd: PathBuf,
        shell: Option<String>,
        env: &[(String, String)],
        cols: usize,
        rows: usize,
        cx: &mut Context<Self>,
    ) -> std::io::Result<String> {
        let term = Terminal::spawn(cwd, shell, cols, rows, env)?;
        let entity = cx.new(|cx| DeviceTerminal::new(term, cx));
        self.prune_terminals();
        let id = next_term_id();
        self.terminals.push(ProjectTerm {
            id: id.clone(),
            kind: TermKind::Device {
                entity,
                holds: Rc::default(),
            },
        });
        Ok(id)
    }

    /// Forget desktop tabs that were closed.
    pub fn prune_terminals(&mut self) {
        self.terminals.retain(|t| match &t.kind {
            TermKind::Desktop(v) => v.upgrade().is_some(),
            TermKind::Device { .. } => true,
        });
    }

    /// Terminals kept, closed tabs not yet pruned included.
    #[cfg(test)]
    pub fn terminal_slots(&self) -> usize {
        self.terminals.len()
    }

    /// The live terminals, oldest first.
    pub fn terminals(&self, cx: &App) -> Vec<(String, TermRef)> {
        self.terminals
            .iter()
            .filter_map(|t| Some((t.id.clone(), t.handle(cx)?)))
            .collect()
    }

    pub fn terminal(&self, id: &str, cx: &App) -> Option<TermRef> {
        self.terminals.iter().find(|t| t.id == id)?.handle(cx)
    }

    /// Hold a device's terminal: it stays while the lease lives. Drop it
    /// and call [`Self::release_terminal`] when done. `None` for an
    /// unknown id or a desktop tab (the tab holds that).
    pub fn terminal_lease(&self, id: &str) -> Option<TermLease> {
        match &self.terminals.iter().find(|t| t.id == id)?.kind {
            TermKind::Device { holds, .. } => {
                holds.set(holds.get() + 1);
                Some(Lease(holds.clone()))
            }
            TermKind::Desktop(_) => None,
        }
    }

    /// A holder let go of terminal `id`: once nothing holds it, it closes
    /// (its shell is ended).
    pub fn release_terminal(&mut self, id: &str) {
        self.terminals.retain(|t| {
            t.id != id || matches!(&t.kind, TermKind::Device { holds, .. } if holds.get() > 0)
        });
    }

    /// Close a device's terminal whoever holds it. False for an unknown
    /// id or a desktop tab.
    pub fn close_terminal(&mut self, id: &str) -> bool {
        let before = self.terminals.len();
        self.terminals
            .retain(|t| t.id != id || matches!(t.kind, TermKind::Desktop(_)));
        self.terminals.len() != before
    }

    /// Keep `buffer` (the file at canonical `path`, as last read or written
    /// when the disk looked like `disk`) for devices to edit, unless one
    /// is kept already. Hold it with [`Self::buffer_lease`].
    pub fn add_buffer(&mut self, path: PathBuf, buffer: Buffer, disk: Option<DiskStamp>) {
        self.buffers.entry(path).or_insert_with(|| HeldBuffer {
            buffer,
            disk,
            conflict: false,
            origin: None,
            editors: HashSet::new(),
            holds: Rc::default(),
        });
    }

    pub fn held_buffer(&self, path: &Path) -> Option<&HeldBuffer> {
        self.buffers.get(path)
    }

    pub fn held_buffer_mut(&mut self, path: &Path) -> Option<&mut HeldBuffer> {
        self.buffers.get_mut(path)
    }

    /// Hold a kept buffer: it stays while the lease lives. Drop it and
    /// call [`Self::release_buffer`] when done.
    pub fn buffer_lease(&self, path: &Path) -> Option<BufferLease> {
        let holds = &self.buffers.get(path)?.holds;
        holds.set(holds.get() + 1);
        Some(Lease(holds.clone()))
    }

    /// `lease` holds the buffer kept for `path` now (not one an editor
    /// took over since).
    pub fn holds(&self, path: &Path, lease: &BufferLease) -> bool {
        self.buffers
            .get(path)
            .is_some_and(|b| Rc::ptr_eq(&b.holds, &lease.0))
    }

    /// A holder let go of the buffer at `path`: once nothing holds it and
    /// it has no unsaved edits, it is dropped. One with unsaved edits stays
    /// (see the module docs). Returns whether it is still kept.
    pub fn release_buffer(&mut self, path: &Path) -> bool {
        if self
            .buffers
            .get(path)
            .is_some_and(|b| b.holds.get() == 0 && !b.buffer.is_dirty())
        {
            self.buffers.remove(path);
        }
        self.buffers.contains_key(path)
    }

    /// Kept buffers with unsaved edits: their paths and the device that
    /// last edited each.
    pub fn unsaved_buffers(&self) -> Vec<(PathBuf, Option<String>)> {
        let mut out: Vec<_> = self
            .buffers
            .iter()
            .filter(|(_, b)| b.buffer.is_dirty())
            .map(|(p, b)| (p.clone(), b.origin.clone()))
            .collect();
        out.sort();
        out
    }

    /// Save every kept buffer with unsaved edits, behind the desktop
    /// editor's guard (a file changed on disk since is left alone). Saved
    /// ones nobody holds are dropped. Returns the file names not saved.
    pub fn save_buffers(&mut self) -> Vec<String> {
        let mut failed = Vec::new();
        let paths: Vec<PathBuf> = self.unsaved_buffers().into_iter().map(|(p, _)| p).collect();
        for path in paths {
            let Some(b) = self.buffers.get_mut(&path) else {
                continue;
            };
            let on_disk = crate::editor_view::disk_stamp(&path);
            let ok = !(on_disk.is_some() && on_disk != b.disk) && b.buffer.save().is_ok();
            if ok {
                b.disk = crate::editor_view::disk_stamp(&path);
                b.conflict = false;
                self.release_buffer(&path);
            } else {
                if on_disk != b.disk {
                    b.conflict = true;
                }
                failed.push(file_name(&path));
            }
        }
        failed
    }

    /// The holds on the buffer kept for `path` (0 if none is).
    #[cfg(test)]
    pub fn buffer_holds(&self, path: &Path) -> usize {
        self.buffers.get(path).map_or(0, |b| b.holds.get())
    }

    /// Hand the buffer at `path` over to a desktop editor opening it.
    /// Leases on it hold nothing from then on.
    pub fn take_buffer(&mut self, path: &Path) -> Option<HeldBuffer> {
        self.buffers.remove(path)
    }

    /// Start a chat (nothing is written until its first message).
    pub fn new_chat(
        &mut self,
        provider: ProviderKind,
        origin: Option<String>,
        cx: &mut Context<Self>,
    ) -> String {
        self.new_chat_as(uuid::Uuid::new_v4().to_string(), provider, origin, cx)
    }

    /// [`Self::new_chat`] with an id chosen beforehand (an agent on another
    /// computer was told it before the chat could be made).
    pub fn new_chat_as(
        &mut self,
        id: String,
        provider: ProviderKind,
        origin: Option<String>,
        cx: &mut Context<Self>,
    ) -> String {
        let mut core = ChatCore::new(id.clone(), provider, self.root.clone());
        core.origin = origin;
        self.chats.insert(id.clone(), core);
        cx.emit(ProjectEvent::ChatsChanged);
        id
    }

    /// The chat saved at `path`, its log read off the UI thread unless the
    /// chat is held already. The provider session resumes on its next
    /// message.
    pub fn open_chat(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<String>> {
        if let Some(c) = self
            .chats
            .values()
            .find(|c| c.log_path.as_deref() == Some(path))
        {
            return Task::ready(Ok(c.chat_id.clone()));
        }
        let path = path.to_path_buf();
        cx.spawn(async move |this, cx| {
            let p = path.clone();
            let (header, transcript) = cx
                .background_executor()
                .spawn(async move { log::load(&p) })
                .await?;
            this.update(cx, |this, cx| {
                let default = cx
                    .try_global::<AppSettings>()
                    .map(|s| approval_mode(&s.file.settings.chat.approvals))
                    .unwrap_or(ApprovalMode::Ask);
                this.insert_loaded(header, transcript, path, default)
            })
        })
    }

    fn insert_loaded(
        &mut self,
        header: Header,
        transcript: Transcript,
        path: PathBuf,
        default: ApprovalMode,
    ) -> String {
        let id = header.chat_id.clone();
        if self.chats.contains_key(&id) {
            return id; // Opened meanwhile.
        }
        let provider = ProviderKind::from_id(&header.provider).unwrap_or(ProviderKind::Claude);
        // The project under a name it had before: it works in this one.
        let project = if crate::workspace::same_project(&self.root)(&header.project) {
            self.root.clone()
        } else {
            header.project
        };
        let mut core = ChatCore::new(id.clone(), provider, project);
        core.cwd = cwd_for(&core.project, &transcript);
        core.transcript = transcript;
        if from_agent(header.origin.as_deref()) {
            core.approvals = header
                .approvals
                .map(|m| capped_mode(Some(approval_mode(&m)), default));
            core.model = header.model;
        }
        core.origin = header.origin;
        core.created = header.created;
        match ChatLog::append_to(&path) {
            Ok(l) => core.log = Some(l),
            Err(e) => core.log_error = Some(e.to_string()),
        }
        core.log_path = Some(path);
        self.chats.insert(id.clone(), core);
        id
    }

    /// The ids of the chats in memory.
    pub fn chat_ids(&self) -> impl Iterator<Item = &str> {
        self.chats.keys().map(String::as_str)
    }

    pub fn core(&self, id: &str) -> Option<&ChatCore> {
        self.chats.get(id)
    }

    pub(crate) fn core_mut(&mut self, id: &str) -> Option<&mut ChatCore> {
        self.chats.get_mut(id)
    }

    /// Hold the chat: it stays here, its agent running, while the lease
    /// lives. Any holder can take one (a chat pane, or a remote client
    /// over sai link); drop it and call [`Self::release`] when done.
    pub fn lease(&self, id: &str) -> Option<ChatLease> {
        self.chats.get(id).map(|c| ChatLease::new(c.holds.clone()))
    }

    /// A holder let go of the chat (its lease is dropped). Once nothing
    /// holds it, its agent stops (a turn still running ends, as closing
    /// its window always did; the log has everything) and the chat goes.
    pub fn release(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.chats.get(id).is_some_and(|c| !c.holds.held()) {
            return;
        }
        let before = self.status(id);
        if let Some(mut core) = self.chats.remove(id) {
            core.stop_session();
        }
        if before.is_some() {
            cx.emit(ProjectEvent::Status {
                chat_id: id.to_string(),
            });
        }
    }

    /// The user is deleting the chat: its agent stops, and every pane
    /// lets go of it. [`Self::finish_delete`] must follow in a later update
    /// (the panes hear of this one after it).
    pub fn begin_delete(&mut self, id: &str, cx: &mut Context<Self>) {
        self.stop_session(id, false, cx);
        cx.emit(ProjectEvent::Deleting {
            chat_id: id.to_string(),
        });
    }

    /// Forget the chat whoever holds it, closing its log. Returns its
    /// worktree, if it was in memory and has one.
    pub fn finish_delete(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Option<sai_chat::WorktreeRef> {
        let core = self.chats.remove(id);
        cx.emit(ProjectEvent::Status {
            chat_id: id.to_string(),
        });
        core.and_then(|mut c| {
            c.stop_session();
            c.transcript.worktree.take()
        })
    }

    /// What the core did that a view holding the chat must apply.
    pub(crate) fn take_handoff(&mut self, id: &str) -> Handoff {
        self.chats
            .get_mut(id)
            .map(|c| std::mem::take(&mut c.handoff))
            .unwrap_or_default()
    }

    /// After a change to chat `id`: tell subscribers the events applied to
    /// it, and about a status that moved off `before`.
    fn changed(&mut self, id: &str, before: Option<ChatStatus>, cx: &mut Context<Self>) {
        let events = self
            .chats
            .get_mut(id)
            .map(|c| std::mem::take(&mut c.applied))
            .unwrap_or_default();
        if !events.is_empty() {
            cx.emit(ProjectEvent::Chat {
                chat_id: id.to_string(),
                events,
            });
        }
        let after = self.chats.get(id).and_then(ChatCore::status);
        if after != before {
            cx.emit(ProjectEvent::Status {
                chat_id: id.to_string(),
            });
        }
        if let Some(c) = self.chats.get_mut(id)
            && std::mem::take(&mut c.reset_due)
        {
            cx.emit(ProjectEvent::ChatReset {
                chat_id: id.to_string(),
            });
        }
    }

    fn status(&self, id: &str) -> Option<ChatStatus> {
        self.chats.get(id).and_then(ChatCore::status)
    }

    /// Apply an event that comes from a client (the user's message, local
    /// notices and errors).
    pub fn push(&mut self, id: &str, ev: ChatEvent, cx: &mut Context<Self>) {
        let before = self.status(id);
        let Some(core) = self.chats.get_mut(id) else {
            return;
        };
        core.record(&ev);
        self.changed(id, before, cx);
    }

    /// Start the chat's agent if it isn't running. Tool calls show in
    /// `window`, else in the project's most recent one. On failure the
    /// error is in the chat too.
    pub fn ensure_session(
        &mut self,
        id: &str,
        window: Option<WindowId>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(w) = window {
            self.add_window(w);
        }
        let window = window.or_else(|| self.recent_window());
        let Some(core) = self.chats.get_mut(id) else {
            return Err("That chat isn't open.".into());
        };
        if core.session.is_some() {
            return Ok(());
        }
        let global = cx
            .try_global::<AppSettings>()
            .map(|s| approval_mode(&s.file.settings.chat.approvals));
        core.session_mode = core.approvals.or(global).unwrap_or(ApprovalMode::Ask);
        #[cfg(test)]
        if let Some(start) = &self.start_override {
            let (session, rx) = start();
            core.session = Some(session);
            core.events = Some(Self::forward(id.to_string(), rx, cx));
            return Ok(());
        }
        let Some(settings) = cx.try_global::<AppSettings>() else {
            return Err("Settings aren't loaded.".into());
        };
        let settings = settings.file.settings.chat.clone();
        let (model, extra) = match core.provider {
            ProviderKind::Claude => (&settings.claude_model, &settings.claude_args),
            ProviderKind::Codex => (&settings.codex_model, &settings.codex_args),
            ProviderKind::Antigravity => (&settings.antigravity_model, &settings.antigravity_args),
        };
        let mut extra_args = extra.clone();
        // What sai-rs adds to the agent's instructions, in one piece.
        let mut texts: Vec<String> = vec![sai_chat::style_hint::EDITOR_HINT.to_string()];
        if settings.style_hint {
            texts.push(sai_chat::style_hint::STYLE_HINT.to_string());
        }
        if from_agent(core.origin.as_deref()) {
            texts.push(crate::swarm::presence::WORKER.to_string());
        } else if let Some(b) = crate::swarm::presence::block(&settings.swarm, &core.project) {
            texts.push(b);
        }
        extra_args =
            sai_chat::style_hint::with_system_text(core.provider, extra_args, &texts.join("\n\n"));
        let (bridge, mut env) = bridge_args(core.provider, window, &core.chat_id, cx);
        extra_args.extend(bridge);
        if core.cwd != core.project {
            env.extend(chat_worktree::build_env(&core.project));
        }
        let opts = StartOptions {
            cwd: core.cwd.clone(),
            resume: core.transcript.session_id.clone(),
            model: core
                .model
                .clone()
                .or_else(|| (!model.is_empty()).then(|| model.clone())),
            approvals: core.session_mode,
            extra_args,
            extra_dirs: self.extra_dirs.clone(),
            env,
        };
        let (tx, rx) = async_channel::unbounded::<ChatEvent>();
        match providers::start(core.provider, opts, tx) {
            Ok(session) => {
                core.session = Some(session);
                core.events = Some(Self::forward(id.to_string(), rx, cx));
                Ok(())
            }
            Err(e) => {
                let message = e.to_string();
                self.push(
                    id,
                    ChatEvent::Error {
                        message: message.clone(),
                    },
                    cx,
                );
                Err(message)
            }
        }
    }

    /// Forward a session's events to the chat, a burst at a time.
    fn forward(id: String, rx: Receiver<ChatEvent>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = rx.recv().await {
                // Drain whatever else arrived so a burst of deltas is one update.
                let mut batch = vec![ev];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                if this
                    .update(cx, |this, cx| this.on_agent_events(&id, batch, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    /// Run `session` as chat `id`'s agent, its events coming from `rx`.
    #[cfg(test)]
    pub fn start_with(
        &mut self,
        id: &str,
        session: Box<dyn sai_chat::Session>,
        rx: Receiver<ChatEvent>,
        cx: &mut Context<Self>,
    ) {
        if let Some(core) = self.chats.get_mut(id) {
            core.session = Some(session);
            core.events = Some(Self::forward(id.to_string(), rx, cx));
        }
    }

    /// Events from a chat's agent.
    fn on_agent_events(&mut self, id: &str, events: Vec<ChatEvent>, cx: &mut Context<Self>) {
        let before = self.status(id);
        let Some(core) = self.chats.get_mut(id).filter(|c| c.session.is_some()) else {
            return;
        };
        let shown = core.holds.shown();
        let more_before = !core.queued.is_empty();
        core.apply_agent(&events, shown);
        let more = if shown {
            more_before
        } else {
            !core.queued.is_empty()
        };
        // Pausing isn't finishing.
        let more = more || core.pausing;
        let notify = notification_for(&events, &core.transcript, more)
            .map(|(kind, message)| (kind, message, title_of(id, &core.transcript)));
        if !shown && !core.live() {
            // Turn over out of view: the log has it all; stop the agent.
            core.stop_to_composer();
        }
        self.changed(id, before, cx);
        if let Some((kind, message, title)) = notify {
            cx.emit(ProjectEvent::Notify {
                kind,
                chat_id: id.to_string(),
                title,
                message,
            });
        }
    }

    /// Write the chat's log from here on, if it isn't yet.
    pub fn ensure_log(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(core) = self.chats.get_mut(id) else {
            return;
        };
        if core.log.is_some() {
            return;
        }
        let agent = from_agent(core.origin.as_deref());
        let header = Header {
            chat_id: core.chat_id.clone(),
            provider: core.provider.id().into(),
            project: core.project.clone(),
            created: core.created,
            origin: core.origin.clone(),
            approvals: agent
                .then(|| core.approvals.map(|m| approval_id(m).to_string()))
                .flatten(),
            model: core.model.clone().filter(|_| agent),
        };
        match ChatLog::create(&self.chats_dir, &header) {
            Ok(l) => {
                core.log_path = Some(self.chats_dir.join(format!("{}.jsonl", core.chat_id)));
                core.log = Some(l);
                cx.emit(ProjectEvent::ChatsChanged);
            }
            Err(e) => {
                core.log_error.get_or_insert_with(|| e.to_string());
            }
        }
    }

    /// Send the user's message, starting the agent first if it isn't
    /// running. `Err` when it didn't go out (the error is in the chat).
    pub fn send(
        &mut self,
        id: &str,
        text: String,
        window: Option<WindowId>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.ensure_session(id, window, cx)?;
        self.ensure_log(id, cx);
        if sai_chat::archive::revive(&self.chats_dir, id) {
            cx.emit(ProjectEvent::ChatsChanged);
        }
        let before = self.status(id);
        let Some(core) = self.chats.get_mut(id) else {
            return Err("That chat isn't open.".into());
        };
        let first = !core.has_user_messages();
        let user = ChatEvent::User { text: text.clone() };
        core.record(&user);
        if let Some(s) = core.session.as_mut()
            && let Err(e) = s.send(&text)
        {
            core.session = None;
            let message = format!("Couldn't send: {e}");
            let error = ChatEvent::Error {
                message: message.clone(),
            };
            core.record(&error);
            core.transcript.busy = false;
            core.reset_due = true;
            self.changed(id, before, cx);
            return Err(message);
        }
        core.turn_started = Some(Instant::now());
        core.last_turn = None;
        let cwd = core.cwd.clone();
        self.changed(id, before, cx);
        let auto_title = cx
            .try_global::<AppSettings>()
            .is_some_and(|s| s.file.settings.chat.auto_title);
        if first && auto_title {
            self.generate_title(id, sai_chat::peer::body(&text), cwd, cx);
        }
        Ok(())
    }

    /// Name the chat from its first message, in the background. The title
    /// lands beside the log even if nothing shows the chat any more.
    fn generate_title(&self, id: &str, first_message: &str, cwd: PathBuf, cx: &mut Context<Self>) {
        let dir = self.chats_dir.clone();
        if sai_chat::title::read(&dir, id).is_some() {
            return;
        }
        let (chat_id, message) = (id.to_string(), first_message.to_string());
        cx.spawn(async move |this, cx| {
            let written = cx
                .background_executor()
                .spawn(async move {
                    let title = sai_chat::title::generate(&message, &cwd)?;
                    // Renamed or deleted meanwhile.
                    if sai_chat::title::read(&dir, &chat_id).is_some()
                        || !dir.join(format!("{chat_id}.jsonl")).exists()
                    {
                        return None;
                    }
                    sai_chat::title::write(&dir, &chat_id, &title).ok()
                })
                .await;
            if written.is_some() {
                let _ = this.update(cx, |_, cx| cx.emit(ProjectEvent::ChatsChanged));
            }
        })
        .detach();
    }

    /// Add a message to the running turn. `None` when no agent is running.
    /// Sent: it waits under the transcript until the agent reads it.
    /// Failed: the error is in the chat.
    pub fn inject(
        &mut self,
        id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Option<Result<Injected, String>> {
        let s = self.chats.get_mut(id)?.session.as_mut()?;
        let result = s.inject(text).map_err(|e| e.to_string());
        match &result {
            Ok(Injected::Sent) => self.push(
                id,
                ChatEvent::Injected {
                    text: text.to_string(),
                },
                cx,
            ),
            Ok(Injected::Queue) => {}
            Err(e) => self.push(
                id,
                ChatEvent::Error {
                    message: format!("Couldn't send: {e}"),
                },
                cx,
            ),
        }
        Some(result)
    }

    /// Send `text` after the running turn.
    pub fn queue(&mut self, id: &str, text: String, cx: &mut Context<Self>) {
        if let Some(c) = self.chats.get_mut(id) {
            c.queued.push(text);
            cx.emit(ProjectEvent::Queued {
                chat_id: id.to_string(),
            });
            cx.notify();
        }
    }

    /// Take queued message `i` back.
    pub fn unqueue(&mut self, id: &str, i: usize, cx: &mut Context<Self>) {
        if let Some(c) = self.chats.get_mut(id)
            && i < c.queued.len()
        {
            c.queued.remove(i);
            cx.emit(ProjectEvent::Queued {
                chat_id: id.to_string(),
            });
            cx.notify();
        }
    }

    /// The next queued message, to send now.
    pub fn pop_queued(&mut self, id: &str) -> Option<String> {
        let c = self.chats.get_mut(id)?;
        (!c.queued.is_empty() && !c.pausing).then(|| c.queued.remove(0))
    }

    /// Ask a working chat to pause for a restart; its queue waits from here
    /// on. Whether the agent was told: one that can't take messages mid-turn
    /// just isn't sent more once its turn ends.
    pub fn ask_to_pause(&mut self, id: &str, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(c) = self.chats.get_mut(id) else {
            return false;
        };
        c.pausing = true;
        if c.transcript.busy {
            matches!(self.inject(id, text, cx), Some(Ok(Injected::Sent)))
        } else if !c.transcript.background.is_empty() {
            // Between turns, with work in the background it may want to stop.
            self.send(id, text.into(), None, cx).is_ok()
        } else {
            false
        }
    }

    /// The restart was called off: queued messages go out again, after
    /// `note` (if the chat was asked to pause). Returns what to send now, if
    /// no turn is running.
    pub fn pause_over(
        &mut self,
        id: &str,
        note: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let c = self.chats.get_mut(id)?;
        c.pausing = false;
        if let Some(note) = note {
            c.queued.insert(0, note.into());
            cx.emit(ProjectEvent::Queued {
                chat_id: id.to_string(),
            });
        }
        if c.transcript.busy {
            None
        } else {
            self.pop_queued(id)
        }
    }

    /// Stop the running turn; `first` goes out ahead of the queue once it
    /// ends. False when no agent is running.
    pub fn interrupt(&mut self, id: &str, first: Option<String>, cx: &mut Context<Self>) -> bool {
        let before = self.status(id);
        let Some(c) = self.chats.get_mut(id) else {
            return false;
        };
        let Some(s) = c.session.as_mut() else {
            return false;
        };
        s.interrupt();
        c.transcript.stop_requested = true;
        if let Some(text) = first {
            c.queued.insert(0, text);
        }
        c.reset_due = true;
        self.changed(id, before, cx);
        true
    }

    /// Open cards can't be answered with no agent running.
    fn expire(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(c) = self.chats.get_mut(id) {
            c.reset_due |= c.transcript.waiting_on_user();
            c.transcript.expire_pending();
        }
        self.push(
            id,
            ChatEvent::Notice {
                text: "That request expired: the agent isn't running any more.".into(),
            },
            cx,
        );
    }

    /// Answer an approval.
    pub fn respond(
        &mut self,
        id: &str,
        approval: String,
        allow: bool,
        cx: &mut Context<Self>,
    ) -> Answered {
        let Some(s) = self.chats.get_mut(id).and_then(|c| c.session.as_mut()) else {
            self.expire(id, cx);
            return Answered::NoAgent;
        };
        if let Err(e) = s.respond(&approval, allow) {
            let message = format!("Couldn't answer: {e}");
            self.push(id, ChatEvent::Error { message }, cx);
            return Answered::Failed;
        }
        self.push(
            id,
            ChatEvent::ApprovalAnswered {
                id: approval,
                allow,
            },
            cx,
        );
        Answered::Sent
    }

    /// Answer a question: one answer per question (empty = skipped), or a
    /// typed reply.
    pub fn answer(
        &mut self,
        id: &str,
        question: String,
        answers: Vec<String>,
        reply: Option<String>,
        cx: &mut Context<Self>,
    ) -> Answered {
        let Some(s) = self.chats.get_mut(id).and_then(|c| c.session.as_mut()) else {
            self.expire(id, cx);
            return Answered::NoAgent;
        };
        if let Err(e) = s.answer_questions(&question, &answers, reply.as_deref()) {
            let message = format!("Couldn't answer: {e}");
            self.push(id, ChatEvent::Error { message }, cx);
            return Answered::Failed;
        }
        self.push(
            id,
            ChatEvent::QuestionAnswered {
                id: question,
                answers,
                reply,
            },
            cx,
        );
        Answered::Sent
    }

    /// Bring the chat's session in line with approval `mode`: live where
    /// the provider allows it, else by restarting (resumed) when idle.
    pub fn set_approvals(&mut self, id: &str, mode: ApprovalMode, cx: &mut Context<Self>) {
        let Some(c) = self.chats.get_mut(id) else {
            return;
        };
        if mode == c.session_mode {
            return;
        }
        let Some(session) = c.session.as_mut() else {
            c.session_mode = mode;
            return;
        };
        if session.set_approvals(mode) {
            c.session_mode = mode;
        } else if !c.transcript.working() {
            self.stop_session(id, true, cx);
        }
    }

    /// Use `model` from the chat's next message on: live where the provider
    /// allows it, else by restarting (resumed).
    pub fn set_model(&mut self, id: &str, model: String, cx: &mut Context<Self>) {
        let Some(c) = self.chats.get_mut(id) else {
            return;
        };
        let restart = c.session.as_mut().is_some_and(|s| !s.set_model(&model));
        c.model = Some(model);
        if restart {
            self.stop_session(id, true, cx);
        }
    }

    /// End the chat's agent. Injected messages it hadn't taken in and
    /// queued ones stay queued (`keep_queue`) or go back to the composer.
    pub fn stop_session(&mut self, id: &str, keep_queue: bool, cx: &mut Context<Self>) {
        let before = self.status(id);
        let Some(c) = self.chats.get_mut(id) else {
            return;
        };
        if keep_queue {
            c.stop_keeping_queue();
        } else {
            c.stop_to_composer();
        }
        self.changed(id, before, cx);
    }

    /// Run the chat's agent in `cwd` from its next message (an idle one
    /// restarts). False if it runs there already.
    pub fn set_cwd(&mut self, id: &str, cwd: PathBuf, cx: &mut Context<Self>) -> bool {
        let Some(c) = self.chats.get_mut(id) else {
            return false;
        };
        if c.cwd == cwd {
            return false;
        }
        c.cwd = cwd;
        if !c.transcript.busy {
            self.stop_session(id, true, cx);
        }
        true
    }

    /// Messages injected into the turn that the agent will never read now
    /// (it isn't running): out of the transcript, as sent.
    pub fn take_lost_injected(&mut self, id: &str, cx: &mut Context<Self>) -> Vec<String> {
        let before = self.status(id);
        let mut lost = match self.chats.get_mut(id) {
            Some(c) if c.session.is_none() => std::mem::take(&mut c.transcript.injected),
            _ => Vec::new(),
        };
        lost.retain(|t| !sai_chat::restart::is_pause(t));
        if !lost.is_empty() {
            if let Some(c) = self.chats.get_mut(id) {
                c.reset_due = true;
            }
            self.changed(id, before, cx);
        }
        lost
    }

    /// The agent called the `notify` tool in chat `id`.
    pub fn notify(
        &mut self,
        kind: notifications::Kind,
        id: &str,
        message: &str,
        cx: &mut Context<Self>,
    ) {
        let title = self
            .chats
            .get(id)
            .map(|c| title_of(id, &c.transcript))
            .unwrap_or_default();
        cx.emit(ProjectEvent::Notify {
            kind,
            chat_id: id.to_string(),
            title,
            message: message.to_string(),
        });
    }
}

/// Terminal ids are unique across projects (`term/<id>` names no project).
fn next_term_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("t{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

struct ProjectTerm {
    id: String,
    kind: TermKind,
}

enum TermKind {
    /// A desktop terminal tab: listed while it lives.
    Desktop(WeakEntity<TerminalView>),
    /// A terminal a device made: kept while leases hold it.
    Device {
        entity: Entity<DeviceTerminal>,
        holds: Rc<Cell<usize>>,
    },
}

impl ProjectTerm {
    fn handle(&self, cx: &App) -> Option<TermRef> {
        match &self.kind {
            TermKind::Desktop(v) => v
                .upgrade()
                .filter(|v| v.read(cx).terminal().is_some())
                .map(|_| TermRef::Desktop(v.clone())),
            TermKind::Device { entity, .. } => Some(TermRef::Device(entity.downgrade())),
        }
    }
}

/// One of a project's terminals, without holding it.
#[derive(Clone)]
pub enum TermRef {
    Desktop(WeakEntity<TerminalView>),
    Device(WeakEntity<DeviceTerminal>),
}

impl TermRef {
    /// Run `f` on the terminal, if it is still there.
    pub fn with<R>(&self, cx: &App, f: impl FnOnce(&Terminal) -> R) -> Option<R> {
        match self {
            TermRef::Desktop(v) => v.upgrade()?.read(cx).terminal().map(f),
            TermRef::Device(d) => Some(f(&d.upgrade()?.read(cx).term)),
        }
    }

    /// Its title as its tab shows it (`(exited)` after an exit).
    pub fn title(&self, cx: &App) -> Option<String> {
        match self {
            TermRef::Desktop(v) => Some(v.upgrade()?.read(cx).title()),
            TermRef::Device(d) => Some(d.upgrade()?.read(cx).title()),
        }
    }

    /// Its shell exited.
    pub fn exited(&self, cx: &App) -> bool {
        match self {
            TermRef::Desktop(v) => v.upgrade().is_none_or(|v| v.read(cx).exited()),
            TermRef::Device(d) => d.upgrade().is_none_or(|d| d.read(cx).exited),
        }
    }

    pub fn is_desktop(&self) -> bool {
        matches!(self, TermRef::Desktop(_))
    }
}

/// A file a device edits with no desktop editor open on it.
pub struct HeldBuffer {
    pub buffer: Buffer,
    /// The file on disk as last read or written (the editor's guard: a
    /// different stamp means someone else changed it).
    pub(crate) disk: Option<DiskStamp>,
    /// The file changed on disk under unsaved edits: saving waits for an
    /// explicit overwrite.
    pub conflict: bool,
    /// The paired device that last edited it, by name.
    pub origin: Option<String>,
    /// The paired devices (public keys) with edits in it since it was
    /// last saved or reloaded: a device may throw away only its own.
    pub editors: HashSet<[u8; 32]>,
    holds: Rc<Cell<usize>>,
}

/// A file's name for the loss prompt and notifications.
pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Every project's kept buffers with unsaved device edits, for the quit
/// prompt: "notes.txt (from Pixel 9)".
pub fn unsaved_device_files(cx: &App) -> Vec<String> {
    let mut out = Vec::new();
    for model in Projects::list(cx) {
        for (path, origin) in model.read(cx).unsaved_buffers() {
            out.push(match origin {
                Some(d) => format!("{} (from {d})", file_name(&path)),
                None => file_name(&path),
            });
        }
    }
    out.sort();
    out
}

/// A hold on something a device keeps in a project: a terminal it made
/// ([`ProjectModel::terminal_lease`]) or a file it edits
/// ([`ProjectModel::buffer_lease`]).
pub struct Lease(Rc<Cell<usize>>);

pub type TermLease = Lease;
pub type BufferLease = Lease;

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

/// A terminal a paired device made: no tab shows it. It notifies on new
/// output, a new title and its shell's exit.
pub struct DeviceTerminal {
    pub(crate) term: Terminal,
    title: String,
    exited: bool,
    _events: Task<()>,
}

impl DeviceTerminal {
    fn new(term: Terminal, cx: &mut Context<Self>) -> Self {
        let rx = term.events.clone();
        let events = cx.spawn(async move |this, cx| {
            while let Ok(ev) = rx.recv().await {
                let mut batch = vec![ev];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                let alive = this.update(cx, |this, cx| {
                    this.term.clear_wakeup();
                    for ev in batch {
                        match ev {
                            TermEvent::Title(t) => this.title = chat_worktree::short_title(&t),
                            TermEvent::Exit => this.exited = true,
                            TermEvent::Wakeup | TermEvent::Bell | TermEvent::Copy(_) => {}
                        }
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        Self {
            term,
            title: String::new(),
            exited: false,
            _events: events,
        }
    }

    /// Its title as a tab would show it.
    pub fn title(&self) -> String {
        let t = if self.title.is_empty() {
            "Terminal"
        } else {
            &self.title
        };
        if self.exited {
            format!("{t} (exited)")
        } else {
            t.to_string()
        }
    }

    pub fn resize(&mut self, cols: usize, rows: usize, cx: &mut Context<Self>) {
        self.term.resize(cols, rows, 8., 16.);
        cx.notify();
    }
}

/// Live chats (a turn running, messages queued, or a report due) that some
/// close would stop.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ChatLoss {
    pub chats: usize,
    /// Of those, the ones a paired device started.
    pub remote: usize,
}

/// Leases some closing views hold, by (project model, chat id).
pub type Holding = HashMap<(EntityId, String), usize>;

/// What letting go of the leases in `closing` would stop: the live chats
/// left with no holder (another window or a paired device keeps the rest
/// running). `None` means everything stops (quitting), so every live chat
/// counts, those only a paired device holds too.
pub fn chats_lost(closing: Option<&Holding>, cx: &App) -> ChatLoss {
    let mut loss = ChatLoss::default();
    for model in Projects::list(cx) {
        let mid = model.entity_id();
        let m = model.read(cx);
        for (id, core) in &m.chats {
            let stops = match closing {
                None => true,
                Some(h) => h
                    .get(&(mid, id.clone()))
                    .is_some_and(|n| *n >= core.holds.leases()),
            };
            if stops && core.live() {
                loss.chats += 1;
                loss.remote += usize::from(core.origin.is_some());
            }
        }
    }
    loss
}

/// Every open project's model, by canonical root.
#[derive(Default)]
pub struct Projects(HashMap<PathBuf, Entity<ProjectModel>>);

impl Global for Projects {}

impl Projects {
    /// The model of the project at `root`, made on first use.
    pub fn get_or_create(root: &Path, cx: &mut App) -> Entity<ProjectModel> {
        let key = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        if let Some(model) = cx.default_global::<Projects>().0.get(&key) {
            return model.clone();
        }
        let model = cx.new(|_| ProjectModel::new(root.to_path_buf()));
        notifications::watch(&model, cx);
        cx.default_global::<Projects>().0.insert(key, model.clone());
        model
    }

    /// The canonical root `model` is kept under.
    pub fn root_of(model: &Entity<ProjectModel>, cx: &App) -> Option<PathBuf> {
        let p = cx.try_global::<Projects>()?;
        p.0.iter()
            .find(|(_, m)| *m == model)
            .map(|(k, _)| k.clone())
    }

    pub fn list(cx: &App) -> Vec<Entity<ProjectModel>> {
        cx.try_global::<Projects>()
            .map(|p| p.0.values().cloned().collect())
            .unwrap_or_default()
    }

    /// The model keeping a buffer for the file at canonical `path`.
    pub fn held_buffer_model(path: &Path, cx: &App) -> Option<Entity<ProjectModel>> {
        Self::list(cx)
            .into_iter()
            .find(|m| m.read(cx).buffers.contains_key(path))
    }

    /// The model of the (deepest) open project `path` lies in.
    pub fn model_for(path: &Path, cx: &App) -> Option<Entity<ProjectModel>> {
        let p = cx.try_global::<Projects>()?;
        p.0.iter()
            .filter(|(root, _)| path.starts_with(root))
            .max_by_key(|(root, _)| root.components().count())
            .map(|(_, m)| m.clone())
    }

    /// Take the buffer a project keeps for canonical `path`, for a desktop
    /// editor opening the file.
    pub fn take_held_buffer(path: &Path, cx: &mut App) -> Option<HeldBuffer> {
        let model = Self::held_buffer_model(path, cx)?;
        model.update(cx, |m, cx| {
            let b = m.take_buffer(path);
            cx.notify();
            b
        })
    }

    /// Add a model made elsewhere (tests: one writing to a scratch dir).
    #[cfg(test)]
    pub fn insert(model: Entity<ProjectModel>, cx: &mut App) {
        let root = model.read(cx).root.clone();
        let key = dunce::canonicalize(&root).unwrap_or(root);
        cx.default_global::<Projects>().0.insert(key, model);
    }
}

/// A scripted agent for tests (here and in link's).
#[cfg(test)]
pub(crate) mod test_support {
    use std::{
        io,
        sync::{Arc, Mutex},
    };

    use sai_chat::{ApprovalMode, Injected, Session};

    /// A `Session` that records what it was asked to do.
    #[derive(Clone, Default)]
    pub(crate) struct ScriptedSession {
        pub(crate) calls: Arc<Mutex<Vec<String>>>,
        /// While true, `send` and `inject` fail (an agent that died).
        pub(crate) broken: Arc<std::sync::atomic::AtomicBool>,
    }

    impl ScriptedSession {
        pub(crate) fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn note(&self, call: String) {
            self.calls.lock().unwrap().push(call);
        }

        fn check(&self) -> io::Result<()> {
            if self.broken.load(std::sync::atomic::Ordering::SeqCst) {
                Err(io::Error::other("agent exited"))
            } else {
                Ok(())
            }
        }
    }

    impl Session for ScriptedSession {
        fn send(&mut self, text: &str) -> io::Result<()> {
            self.note(format!("send {text}"));
            self.check()
        }
        fn inject(&mut self, text: &str) -> io::Result<Injected> {
            self.note(format!("inject {text}"));
            self.check().map(|()| Injected::Sent)
        }
        fn interrupt(&mut self) {
            self.note("interrupt".into());
        }
        fn respond(&mut self, id: &str, allow: bool) -> io::Result<()> {
            self.note(format!("respond {id} {allow}"));
            Ok(())
        }
        fn set_approvals(&mut self, mode: ApprovalMode) -> bool {
            self.note(format!("set_approvals {mode:?}"));
            true
        }
        fn set_model(&mut self, model: &str) -> bool {
            self.note(format!("set_model {model}"));
            true
        }
        fn answer_questions(
            &mut self,
            id: &str,
            answers: &[String],
            reply: Option<&str>,
        ) -> io::Result<()> {
            self.note(format!("answer {id} {answers:?} {reply:?}"));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use async_channel::Sender;
    use gpui::TestAppContext;

    use super::{test_support::ScriptedSession, *};

    fn done() -> ChatEvent {
        ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        }
    }

    fn model(cx: &mut TestAppContext) -> Entity<ProjectModel> {
        let dir = std::env::temp_dir().join(format!("sai-project-model-{}", uuid::Uuid::new_v4()));
        cx.new(|_| {
            let mut m = ProjectModel::new(dir.clone());
            m.chats_dir = dir.join("chats");
            m
        })
    }

    /// Everything the model emits, in order.
    fn record(
        model: &Entity<ProjectModel>,
        cx: &mut TestAppContext,
    ) -> Rc<RefCell<Vec<ProjectEvent>>> {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let s = seen.clone();
        cx.update(|cx| {
            cx.subscribe(model, move |_, ev: &ProjectEvent, _| {
                s.borrow_mut().push(ev.clone())
            })
            .detach()
        });
        seen
    }

    /// A chat with a scripted agent mid-turn, and the agent's event channel.
    fn working_chat(
        model: &Entity<ProjectModel>,
        cx: &mut TestAppContext,
    ) -> (String, ScriptedSession, Sender<ChatEvent>) {
        let session = ScriptedSession::default();
        let (tx, rx) = async_channel::unbounded();
        let s = session.clone();
        let id = model.update(cx, |m, cx| {
            let id = m.new_chat(ProviderKind::Claude, None, cx);
            m.start_with(&id, Box::new(s), rx, cx);
            m.core_mut(&id)
                .unwrap()
                .transcript
                .apply(&ChatEvent::User { text: "go".into() });
            id
        });
        (id, session, tx)
    }

    fn chat_events(seen: &[ProjectEvent], id: &str) -> Vec<Vec<ChatEvent>> {
        seen.iter()
            .filter_map(|e| match e {
                ProjectEvent::Chat { chat_id, events } if chat_id == id => Some(events.clone()),
                _ => None,
            })
            .collect()
    }

    #[gpui::test]
    fn events_apply_and_emit_without_a_view(cx: &mut TestAppContext) {
        let model = model(cx);
        let seen = record(&model, cx);
        let (id, _, tx) = working_chat(&model, cx);
        let _lease = model.read_with(cx, |m, _| m.lease(&id).unwrap());
        tx.try_send(ChatEvent::TextDelta { text: "hi".into() })
            .unwrap();
        tx.try_send(done()).unwrap();
        cx.run_until_parked();
        model.read_with(cx, |m, _| {
            let t = &m.core(&id).unwrap().transcript;
            assert_eq!(
                t.items.last(),
                Some(&sai_chat::Item::Assistant("hi".into()))
            );
            assert!(!t.busy);
        });
        let got: Vec<ChatEvent> = chat_events(&seen.borrow(), &id).concat();
        assert_eq!(got, [ChatEvent::TextDelta { text: "hi".into() }, done()]);
    }

    /// The last holder letting go stops the agent mid-turn (as closing
    /// its window always did) and the chat goes.
    #[gpui::test]
    fn last_lease_release_stops_live_session(cx: &mut TestAppContext) {
        let model = model(cx);
        let seen = record(&model, cx);
        let (id, _, tx) = working_chat(&model, cx);
        let lease = model.read_with(cx, |m, _| m.lease(&id).unwrap());
        drop(lease);
        model.update(cx, |m, cx| m.release(&id, cx));
        cx.run_until_parked();
        assert!(model.read_with(cx, |m, _| m.core(&id).is_none()), "gone");
        assert!(tx.is_closed(), "nothing reads the agent's events any more");
        assert!(
            seen.borrow()
                .iter()
                .any(|e| matches!(e, ProjectEvent::Status { chat_id } if *chat_id == id)),
            "it isn't running any more"
        );
    }

    /// Close prompts count what would really stop: chats only the closing
    /// views hold (not ones another holder keeps), live in any way (turn,
    /// queue, report due); quitting counts every live chat, including
    /// those only a paired device holds.
    #[gpui::test]
    fn chats_lost_counts_what_would_stop(cx: &mut TestAppContext) {
        let model = model(cx);
        cx.update(|cx| Projects::insert(model.clone(), cx));
        let mid = model.entity_id();
        // Working, held by the closing view and another window.
        let (shared, _, _t1) = working_chat(&model, cx);
        // Idle but with a queued message, held by the closing view alone.
        let (queued, _, _t2) = working_chat(&model, cx);
        // A report due, held by the closing view alone.
        let (report, _, _t3) = working_chat(&model, cx);
        // Started by a paired device, which alone holds it.
        let (remote, _, _t4) = working_chat(&model, cx);
        // Idle with nothing to do, held by the closing view: not live.
        let (idle, _, t5) = working_chat(&model, cx);
        let leases: Vec<_> = model.read_with(cx, |m, _| {
            [&shared, &shared, &queued, &report, &remote, &idle]
                .iter()
                .map(|id| m.lease(id).unwrap())
                .collect()
        });
        t5.try_send(done()).unwrap();
        cx.run_until_parked();
        model.update(cx, |m, _| {
            // (A turn's end sends the queue; this is the moment between.)
            let q = m.core_mut(&queued).unwrap();
            q.transcript.busy = false;
            q.queued.push("later".into());
            let r = m.core_mut(&report).unwrap();
            r.transcript.busy = false;
            r.report_due = true;
            m.core_mut(&remote).unwrap().origin = Some("Pixel".into());
        });
        assert!(model.read_with(cx, |m, _| !m.core(&idle).unwrap().live()));
        let mut closing = Holding::new();
        for id in [&shared, &queued, &report, &idle] {
            closing.insert((mid, id.clone()), 1);
        }
        let (by_close, by_quit) =
            cx.update(|cx| (chats_lost(Some(&closing), cx), chats_lost(None, cx)));
        assert_eq!(
            by_close,
            ChatLoss {
                chats: 2,
                remote: 0
            }
        );
        assert_eq!(
            by_quit,
            ChatLoss {
                chats: 4,
                remote: 1
            }
        );
        drop(leases);
    }

    #[gpui::test]
    fn release_with_other_lease_keeps_running(cx: &mut TestAppContext) {
        let model = model(cx);
        let (id, _, tx) = working_chat(&model, cx);
        let (a, _b) = model.read_with(cx, |m, _| (m.lease(&id).unwrap(), m.lease(&id).unwrap()));
        drop(a);
        model.update(cx, |m, cx| m.release(&id, cx));
        tx.try_send(ChatEvent::TextDelta { text: "hi".into() })
            .unwrap();
        cx.run_until_parked();
        model.read_with(cx, |m, _| {
            let c = m.core(&id).expect("still held");
            assert!(c.session.is_some() && c.transcript.busy);
            assert_eq!(
                c.transcript.items.last(),
                Some(&sai_chat::Item::Assistant("hi".into()))
            );
        });
    }

    /// The events a subscriber gets are exactly those applied to the
    /// core: folded into a fresh transcript, they give the core's.
    #[gpui::test]
    fn emitted_events_fold_to_core_transcript(cx: &mut TestAppContext) {
        let model = model(cx);
        let seen = record(&model, cx);
        let (id, session, tx) = working_chat(&model, cx);
        // No view shows it: the model sends the queue itself.
        let _lease = model.read_with(cx, |m, _| m.lease(&id).unwrap());
        model.update(cx, |m, cx| {
            m.push(&id, ChatEvent::User { text: "go".into() }, cx);
            m.queue(&id, "next".into(), cx);
        });
        let ask = |id: &str, tool: &str| ChatEvent::Approval {
            id: id.into(),
            title: "Allow?".into(),
            detail: String::new(),
            tool: tool.into(),
        };
        for ev in [
            ChatEvent::TextDelta { text: "hi".into() },
            ask("a1", "mcp__sai-rs__canvas_write"),
            ask("a2", "Bash"),
            ChatEvent::ApprovalAnswered {
                id: "a2".into(),
                allow: false,
            },
            done(),
        ] {
            tx.try_send(ev).unwrap();
        }
        cx.run_until_parked();
        assert_eq!(session.calls(), ["respond a1 true", "send next"]);
        let mut folded = Transcript::default();
        for ev in chat_events(&seen.borrow(), &id).concat() {
            folded.apply(&ev);
        }
        model.read_with(cx, |m, _| {
            let t = &m.core(&id).unwrap().transcript;
            // The scripted turn's own first message was applied directly.
            assert_eq!(&t.items[1..], &folded.items[..]);
            assert_eq!(t.busy, folded.busy);
            assert!(t.busy, "the queued message started a turn");
            assert!(
                !t.items.iter().any(|i| matches!(
                    i,
                    sai_chat::Item::Approval { id, .. } if id == "a1"
                )),
                "auto-allowed: no card"
            );
        });
    }

    #[gpui::test]
    fn send_restarts_stopped_session(cx: &mut TestAppContext) {
        let model = model(cx);
        let started: Rc<RefCell<Vec<ScriptedSession>>> = Rc::default();
        let s = started.clone();
        let id = model.update(cx, |m, cx| {
            m.start_override = Some(Box::new(move || {
                let session = ScriptedSession::default();
                s.borrow_mut().push(session.clone());
                let (_tx, rx) = async_channel::unbounded();
                (Box::new(session) as Box<dyn sai_chat::Session>, rx)
            }));
            m.new_chat(ProviderKind::Claude, None, cx)
        });
        let _lease = model.read_with(cx, |m, _| m.lease(&id).unwrap());
        model
            .update(cx, |m, cx| m.send(&id, "one".into(), None, cx))
            .unwrap();
        assert_eq!(started.borrow().len(), 1);
        model.update(cx, |m, cx| m.stop_session(&id, true, cx));
        assert!(model.read_with(cx, |m, _| m.core(&id).unwrap().session.is_none()));
        model
            .update(cx, |m, cx| m.send(&id, "two".into(), None, cx))
            .unwrap();
        let started = started.borrow();
        assert_eq!(started.len(), 2, "a new agent for the stopped one");
        assert_eq!(started[0].calls(), ["send one"]);
        assert_eq!(started[1].calls(), ["send two"]);
        model.read_with(cx, |m, _| {
            let c = m.core(&id).unwrap();
            assert!(c.log_path.as_ref().is_some_and(|p| p.is_file()), "logged");
        });
    }

    #[gpui::test]
    fn two_views_see_same_chat(cx: &mut TestAppContext) {
        let model = model(cx);
        let (id, _, tx) = working_chat(&model, cx);
        let (a, b) = model.read_with(cx, |m, _| (m.lease(&id).unwrap(), m.lease(&id).unwrap()));
        let first = record(&model, cx);
        let second = record(&model, cx);
        tx.try_send(ChatEvent::TextDelta { text: "hi".into() })
            .unwrap();
        cx.run_until_parked();
        let want = vec![vec![ChatEvent::TextDelta { text: "hi".into() }]];
        assert_eq!(chat_events(&first.borrow(), &id), want);
        assert_eq!(chat_events(&second.borrow(), &id), want);
        drop(a);
        model.update(cx, |m, cx| m.release(&id, cx));
        tx.try_send(done()).unwrap();
        cx.run_until_parked();
        assert!(
            model.read_with(cx, |m, _| m.core(&id).is_some()),
            "the other view still holds it"
        );
        drop(b);
        model.update(cx, |m, cx| m.release(&id, cx));
        assert!(model.read_with(cx, |m, _| m.core(&id).is_none()));
    }

    #[gpui::test]
    fn notify_event_on_approval(cx: &mut TestAppContext) {
        let model = model(cx);
        let seen = record(&model, cx);
        let (id, _, tx) = working_chat(&model, cx);
        let _lease = model.read_with(cx, |m, _| m.lease(&id).unwrap());
        tx.try_send(ChatEvent::Approval {
            id: "a1".into(),
            title: "Allow Bash?".into(),
            detail: String::new(),
            tool: "Bash".into(),
        })
        .unwrap();
        cx.run_until_parked();
        let notes: Vec<_> = seen
            .borrow()
            .iter()
            .filter_map(|e| match e {
                ProjectEvent::Notify {
                    kind,
                    chat_id,
                    message,
                    ..
                } => Some((*kind, chat_id.clone(), message.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            notes,
            [(
                notifications::Kind::NeedsYou,
                id.clone(),
                "Allow Bash?".into()
            )]
        );
        assert!(
            seen.borrow()
                .iter()
                .any(|e| matches!(e, ProjectEvent::Status { chat_id } if *chat_id == id)),
            "the chat needs the user now"
        );
    }

    /// The panel's answers reach the agent through the model.
    #[gpui::test]
    fn respond_and_answer_reach_the_session(cx: &mut TestAppContext) {
        let model = model(cx);
        let (id, session, _tx) = working_chat(&model, cx);
        let _lease = model.read_with(cx, |m, _| m.lease(&id).unwrap());
        let r = model.update(cx, |m, cx| m.respond(&id, "a1".into(), true, cx));
        assert_eq!(r, Answered::Sent);
        let r = model.update(cx, |m, cx| {
            m.answer(&id, "q1".into(), vec!["Yes".into()], None, cx)
        });
        assert_eq!(r, Answered::Sent);
        assert!(model.update(cx, |m, cx| m.interrupt(&id, Some("after".into()), cx)));
        assert_eq!(
            session.calls(),
            ["respond a1 true", "answer q1 [\"Yes\"] None", "interrupt"]
        );
        model.read_with(cx, |m, _| {
            let c = m.core(&id).unwrap();
            assert_eq!(c.queued, ["after"]);
            assert!(c.transcript.stop_requested);
        });
    }
}
