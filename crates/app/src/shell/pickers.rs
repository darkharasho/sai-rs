//! The command palette and the pickers built on it: commands, quick open,
//! projects, folders, branches and a worktree's changed files.

use std::path::{Path, PathBuf};

use gpui::{Context, Focusable, Window, prelude::*};

use crate::{
    actions::*,
    file_tree,
    host::Host,
    palette::{Command, CommandPalette, PaletteEvent},
};

use super::{CommandPalette_, Shell};

pub(super) enum PickerKind {
    Commands,
    Files(Vec<PathBuf>),
    /// Files a reference in the chat may mean, and the line it gave.
    FilesAt(Vec<PathBuf>, Option<u64>),
    /// Deleted chats, to restore one.
    DeletedChats(Vec<String>),
    Projects(Vec<PathBuf>),
    /// Added workspace folders, to remove one.
    Folders(Vec<PathBuf>),
    Branches(PathBuf, Vec<String>),
    /// A chat's changed files: (worktree, merge base, paths in it).
    WorktreeFiles(PathBuf, String, Vec<String>),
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

impl Shell {
    pub(super) fn open_picker(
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
                (Some(PickerKind::FilesAt(files, line)), Some(ix)) => {
                    if let Some(path) = files.get(ix).cloned() {
                        this.open_file_at(&path, line, window, cx);
                    }
                }
                (Some(PickerKind::DeletedChats(ids)), Some(ix)) => {
                    if let Some(id) = ids.get(ix).cloned() {
                        this.restore_chat(&id, cx);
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

    pub(super) fn command_palette(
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
    pub(super) fn quick_open(
        &mut self,
        _: &QuickOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            if fresh {
                "Open file… (listing files)"
            } else {
                "Open file…"
            },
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

    /// Choose between the files a reference in the chat may mean.
    pub(super) fn pick_file(
        &mut self,
        files: &[(PathBuf, String)],
        line: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (paths, items) = file_items(files);
        self.open_picker(
            items,
            "Which file?",
            PickerKind::FilesAt(paths, line),
            window,
            cx,
        );
    }

    pub(super) fn remove_folder_picker(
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

    pub(super) fn switch_branch_picker(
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

    pub(super) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        self.sync_webviews(cx);
        let target = self.prev_focus.take().unwrap_or_else(|| self.focus.clone());
        window.focus(&target, cx);
        cx.notify();
    }
}
