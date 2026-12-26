//! Git sidebar: branch, changes, stage/unstage/discard, commit (with an
//! AI-written message), push and pull.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton, PromptLevel,
    SharedString, Task, Window, actions, div, prelude::*, px, uniform_list,
};
use sai_git::{Change, FileStatus, Status};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{Icon, caret, icon};
use sai_ui::{InputEvent, TextInput, Tone, button, label, segment, small_button};

actions!(
    git,
    [
        /// Commit the staged changes with the message in the git panel.
        Commit,
        Push,
        Pull,
        /// Re-read git status.
        Refresh,
        /// Have Claude write a commit message for the staged changes.
        GenerateCommitMessage,
        /// Stop the running push, pull or message.
        CancelGitOperation
    ]
);

pub enum GitEvent {
    /// Show this file's diff (staged or working tree).
    OpenDiff {
        path: PathBuf,
        staged: bool,
        untracked: bool,
    },
    /// A confirmation for the status bar ("Pushed").
    Notice(SharedString),
}

impl EventEmitter<GitEvent> for GitPanel {}

/// Why "Write message" can't run (it uses the claude CLI), once the
/// sign-in check says so; `None` while it may work.
fn message_unavailable(cx: &App) -> Option<&'static str> {
    use sai_chat::{ProviderKind, auth::AuthStatus};
    let auth = cx.try_global::<crate::provider_auth::ProviderAuth>()?;
    match auth.status(ProviderKind::Claude)? {
        AuthStatus::Missing => Some("Commit messages need the claude CLI"),
        AuthStatus::SignedOut => Some("Sign in to Claude to write commit messages"),
        _ => None,
    }
}

pub struct GitPanel {
    focus: FocusHandle,
    cwd: PathBuf,
    root: Option<PathBuf>,
    /// Repos of the workspace's folders, when there are several.
    repos: Vec<PathBuf>,
    /// Repos of the workspace's extra folders (the root slot follows the chat).
    folder_repos: Vec<PathBuf>,
    status: Status,
    message: Entity<TextInput>,
    /// The operation running, and how to stop it.
    busy: Option<(SharedString, Arc<AtomicBool>)>,
    /// The last operation's failure; stays until the next one starts.
    error: Option<SharedString>,
    /// `git status` failing; stays until it works again.
    status_error: Option<SharedString>,
    /// A short reason something is off (not a failure); cleared by the
    /// next operation.
    note: Option<SharedString>,
    /// Bumped whenever the folders change, so a slower repo lookup that
    /// finishes late is dropped.
    roots_gen: u64,
    pub visible: bool,
    _poll: Task<()>,
    _subs: Vec<gpui::Subscription>,
}

fn change_color(t: &Theme, c: &Change) -> gpui::Rgba {
    match c {
        Change::Added | Change::Untracked => t.green,
        Change::Deleted => t.red,
        Change::Conflicted => t.red,
        _ => t.yellow,
    }
}

/// How often a shown panel (and a device following `git/<root>` over
/// link) looks at the repository again.
pub(crate) const POLL: Duration = Duration::from_secs(3);

/// The line of git's stderr worth showing: its `fatal:` or `error:` line,
/// else the first line.
pub(crate) fn summary(err: &str) -> String {
    let lines = || err.lines().map(str::trim).filter(|l| !l.is_empty());
    lines()
        .find_map(|l| {
            l.strip_prefix("fatal: ")
                .or_else(|| l.strip_prefix("error: "))
        })
        .or_else(|| lines().next())
        .unwrap_or("failed")
        .to_string()
}

/// The repos to offer: the active root's first, then the extra workspace
/// folders' (deduped).
fn with_repo(extras: &[PathBuf], active: Option<&PathBuf>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = active.cloned().into_iter().collect();
    for r in extras {
        if !v.contains(r) {
            v.push(r.clone());
        }
    }
    v
}

impl GitPanel {
    pub fn new(cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| {
            TextInput::new("Commit message (Enter to commit)", cx)
                .multiline()
                .max_lines(10)
        });
        let subs = vec![cx.subscribe_in(&message, window, |this, _, ev, _, cx| {
            if let InputEvent::Submit | InputEvent::SubmitAlt = ev {
                this.commit(cx);
            }
        })];
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let go = this.update(cx, |this, _| this.visible && this.busy.is_none());
                match go {
                    Ok(true) => {
                        let _ = this.update(cx, |this, cx| this.refresh(cx));
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        });
        let mut this = Self {
            focus: cx.focus_handle(),
            root: None,
            repos: Vec::new(),
            folder_repos: Vec::new(),
            cwd: cwd.clone(),
            status: Status::default(),
            message,
            busy: None,
            error: None,
            status_error: None,
            note: None,
            roots_gen: 0,
            visible: false,
            _poll: poll,
            _subs: subs,
        };
        this.set_cwd(cwd, cx);
        this
    }

    pub fn branch(&self) -> Option<&str> {
        self.status.branch.as_deref()
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// Follow the active chat: work in `cwd`'s repo (a chat's worktree).
    /// The other workspace folders' repos stay listed.
    pub fn set_cwd(&mut self, cwd: PathBuf, cx: &mut Context<Self>) {
        self.cwd = cwd.clone();
        self.roots_gen += 1;
        let generation = self.roots_gen;
        // `git rev-parse` runs off the UI thread; switching chats calls this.
        cx.spawn(async move |this, cx| {
            let repo = cx
                .background_executor()
                .spawn(async move { sai_git::repo_root(&cwd) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.roots_gen != generation {
                    return;
                }
                this.repos = with_repo(&this.folder_repos, repo.as_ref());
                if repo != this.root {
                    this.select_repo(repo, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The workspace's folders changed: offer each one's repo.
    pub fn set_folders(&mut self, folders: &[PathBuf], cx: &mut Context<Self>) {
        // `folders[0]` is the workspace root slot: the active root, which
        // `set_cwd` tracks. Only the extra folders are fixed.
        let extra: Vec<PathBuf> = folders.iter().skip(1).cloned().collect();
        let cwd = self.cwd.clone();
        self.roots_gen += 1;
        let generation = self.roots_gen;
        cx.spawn(async move |this, cx| {
            let (extras, active) = cx
                .background_executor()
                .spawn(async move {
                    let mut extras: Vec<PathBuf> = Vec::new();
                    for f in &extra {
                        if let Some(r) = sai_git::repo_root(f)
                            && !extras.contains(&r)
                        {
                            extras.push(r);
                        }
                    }
                    (extras, sai_git::repo_root(&cwd))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.roots_gen != generation {
                    return;
                }
                let repos = with_repo(&extras, active.as_ref());
                if this.root.as_ref().is_none_or(|r| !repos.contains(r)) {
                    let first = repos.first().cloned();
                    if first != this.root {
                        this.select_repo(first, cx);
                    }
                }
                this.folder_repos = extras;
                this.repos = repos;
                cx.notify();
            });
        })
        .detach();
    }

    fn select_repo(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.root = root;
        self.status = Status::default();
        self.error = None;
        self.status_error = None;
        self.refresh(cx);
        cx.notify();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let dir = root.clone();
            let st = cx
                .background_executor()
                .spawn(async move { sai_git::status(&dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // The user switched repos while this ran.
                if this.root.as_ref() != Some(&root) {
                    return;
                }
                match st {
                    Ok(s) => {
                        this.status = s;
                        this.status_error = None;
                    }
                    Err(e) => this.status_error = Some(e.to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Run a git operation off the UI thread, then refresh. One at a time:
    /// a second click while one runs does nothing (two would race on
    /// git's index lock). `op` should stop when its flag is set.
    fn run(
        &mut self,
        what: &'static str,
        op: impl FnOnce(PathBuf, &AtomicBool) -> std::io::Result<String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.busy = Some((what.into(), cancel.clone()));
        self.error = None;
        self.note = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { op(root, &cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match res {
                    Ok(out) => {
                        let first = out.lines().find(|l| !l.trim().is_empty());
                        // Staging and the like say nothing; that's fine.
                        if let Some(first) = first {
                            cx.emit(GitEvent::Notice(first.to_string().into()));
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                        cx.emit(GitEvent::Notice(format!("{what} cancelled").into()));
                    }
                    Err(e) => this.error = Some(summary(&e.to_string()).into()),
                }
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Stop the running operation, if it can be stopped.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some((_, flag)) = &self.busy {
            flag.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    pub fn push(&mut self, cx: &mut Context<Self>) {
        self.run("Pushing", |r, stop| sai_git::push(&r, stop), cx);
    }

    pub fn pull(&mut self, cx: &mut Context<Self>) {
        self.run("Pulling", |r, stop| sai_git::pull(&r, stop), cx);
    }

    fn toggle_stage(&mut self, f: &FileStatus, cx: &mut Context<Self>) {
        let path = f.path.clone();
        if f.staged.is_some() && f.unstaged.is_none() {
            self.run(
                "Unstaging",
                move |r, _| sai_git::unstage(&r, &[&path]).map(|_| String::new()),
                cx,
            );
        } else {
            self.run(
                "Staging",
                move |r, _| sai_git::stage(&r, &[&path]).map(|_| String::new()),
                cx,
            );
        }
    }

    fn stage_all(&mut self, cx: &mut Context<Self>) {
        self.run(
            "Staging",
            |r, _| sai_git::stage_all(&r).map(|_| String::new()),
            cx,
        );
    }

    fn discard(&mut self, f: &FileStatus, window: &mut Window, cx: &mut Context<Self>) {
        let path = f.path.clone();
        let untracked = f.unstaged == Some(Change::Untracked);
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Discard changes to {path}?"),
            Some(if untracked {
                "The file will be deleted."
            } else {
                "This can't be undone."
            }),
            &["Discard", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |this, cx| {
                    this.run(
                        "Discarding",
                        move |r, _| sai_git::discard(&r, &path, untracked).map(|_| String::new()),
                        cx,
                    )
                });
            }
        })
        .detach();
    }

    pub fn commit(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let msg = self.message.read(cx).text().trim().to_string();
        if msg.is_empty() {
            self.error = Some("Write a commit message first".into());
            cx.notify();
            return;
        }
        if !self.status.files.iter().any(|f| f.staged.is_some()) {
            self.error = Some("Nothing staged".into());
            cx.notify();
            return;
        }
        self.message.update(cx, |m, cx| m.set_text("", cx));
        self.run("Committing", move |r, _| sai_git::commit(&r, &msg), cx);
    }

    pub fn generate_message(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        let reason = message_unavailable(cx);
        let claude = sai_chat::process::find_binary("claude");
        let Some(claude) = claude.filter(|_| reason.is_none()) else {
            self.note = Some(
                reason
                    .unwrap_or("Commit messages need the claude CLI")
                    .into(),
            );
            cx.notify();
            return;
        };
        self.note = None;
        let model = crate::app_settings::AppSettings::get(cx)
            .git
            .commit_model
            .clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.busy = Some(("Writing message".into(), cancel.clone()));
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let diff = sai_git::staged_diff(&root)?;
                    if diff.trim().is_empty() {
                        return Err(std::io::Error::other("Nothing staged"));
                    }
                    let diff: String = diff.chars().take(60_000).collect();
                    let prompt = "Write a git commit message for the staged diff on stdin. First line: imperative summary under 72 chars. Then a blank line and 1-4 short bullet points only if useful. Output only the message: no code fences, no trailers or sign-offs.";
                    let mut cmd = sai_host::command(claude, &[]);
                    cmd.args(["-p", prompt, "--model", &model, "--output-format", "text"])
                        .current_dir(&root);
                    let out = sai_git::output_limited(
                        cmd,
                        Some(diff.into_bytes()),
                        Duration::from_secs(120),
                        &cancel,
                    )?;
                    if !out.status.success() {
                        return Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_string()));
                    }
                    Ok(String::from_utf8_lossy(&out.stdout).trim().trim_matches('`').trim().to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match res {
                    Ok(msg) => this.message.update(cx, |m, cx| m.set_text(msg, cx)),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => this.error = Some(e.to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn file_row(
        &self,
        t: &Theme,
        f: &FileStatus,
        staged_section: bool,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let change = if staged_section {
            f.staged.clone()
        } else {
            f.unstaged.clone()
        }
        .unwrap_or(Change::Modified);
        let color = change_color(t, &change);
        let name = Path::new(&f.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = Path::new(&f.path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let open = f.clone();
        let toggle = f.clone();
        let disc = f.clone();
        let root = self.root.clone().unwrap_or_default();
        let untracked = change == Change::Untracked;
        let group = SharedString::from(format!("git-row-{staged_section}-{ix}"));
        div()
            .id((if staged_section { "staged" } else { "unstaged" }, ix))
            .group(group.clone())
            .w_full()
            .h(px(t.ty.row()))
            .px(px(space::M))
            .flex()
            .items_center()
            .gap(px(space::XS))
            .cursor_pointer()
            .hover(|d| d.bg(t.raised))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(GitEvent::OpenDiff {
                    path: root.join(&open.path),
                    staged: staged_section,
                    untracked,
                });
            }))
            .child(div().w(px(10.)).text_color(color).child(change.letter()))
            .child(div().text_color(t.fg).whitespace_nowrap().child(name))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(t.faint)
                    .child(dir),
            )
            .when(!staged_section, |d| {
                d.child(
                    div()
                        .id(("discard", ix))
                        .invisible()
                        .group_hover(group.clone(), |s| s.visible())
                        .px(px(space::XS))
                        .text_color(t.faint)
                        .hover(|s| s.text_color(t.red))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.discard(&disc, window, cx);
                        }))
                        .child(icon(t, Icon::Undo)),
                )
            })
            .child(
                div()
                    .id(("toggle", ix))
                    .invisible()
                    .group_hover(group, |s| s.visible())
                    .px(px(space::XS))
                    .text_color(t.muted)
                    .hover(|s| s.text_color(t.fg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_stage(&toggle, cx);
                    }))
                    .child(icon(
                        t,
                        if staged_section {
                            Icon::Minus
                        } else {
                            Icon::Plus
                        },
                    )),
            )
    }
}

impl Focusable for GitPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// One line of the file list.
enum Row {
    Header {
        staged: bool,
        count: usize,
    },
    File {
        file: FileStatus,
        staged: bool,
        ix: usize,
    },
    Clean,
}

impl GitPanel {
    fn rows(&self) -> Vec<Row> {
        let files = &self.status.files;
        let staged: Vec<&FileStatus> = files.iter().filter(|f| f.staged.is_some()).collect();
        let unstaged: Vec<&FileStatus> = files.iter().filter(|f| f.unstaged.is_some()).collect();
        let mut rows = Vec::with_capacity(staged.len() + unstaged.len() + 3);
        if !staged.is_empty() {
            rows.push(Row::Header {
                staged: true,
                count: staged.len(),
            });
            rows.extend(staged.iter().enumerate().map(|(ix, f)| Row::File {
                file: (*f).clone(),
                staged: true,
                ix,
            }));
        }
        rows.push(Row::Header {
            staged: false,
            count: unstaged.len(),
        });
        rows.extend(unstaged.iter().enumerate().map(|(ix, f)| Row::File {
            file: (*f).clone(),
            staged: false,
            ix,
        }));
        if staged.is_empty() && unstaged.is_empty() {
            rows.push(Row::Clean);
        }
        rows
    }

    fn render_row(&self, t: &Theme, row: Row, cx: &mut Context<Self>) -> gpui::AnyElement {
        match row {
            Row::Header { staged, count } => div()
                .w_full()
                .h(px(t.ty.row()))
                .px(px(space::M))
                .flex()
                .items_center()
                .child(label(
                    t,
                    format!("{} · {count}", if staged { "Staged" } else { "Changes" }),
                    t.muted,
                ))
                .child(div().flex_1())
                .when(!staged && count > 0, |d| {
                    d.child(
                        div()
                            .id("stage-all")
                            .cursor_pointer()
                            .text_color(t.faint)
                            .hover(|s| s.text_color(t.fg))
                            .on_click(cx.listener(|this, _, _, cx| this.stage_all(cx)))
                            .flex()
                            .items_center()
                            .child(icon(t, Icon::Plus))
                            .child("all"),
                    )
                })
                .into_any_element(),
            Row::File { file, staged, ix } => {
                self.file_row(t, &file, staged, ix, cx).into_any_element()
            }
            Row::Clean => div()
                .h(px(t.ty.row()))
                .px(px(space::M))
                .flex()
                .items_center()
                .text_color(t.faint)
                .child("Working tree clean.")
                .into_any_element(),
        }
    }
}

impl Render for GitPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        if self.root.is_none() {
            return div()
                .p(px(space::M))
                .text_color(t.faint)
                .child("Not a git repository.")
                .into_any_element();
        }
        let s = &self.status;
        let branch = s.branch.clone().unwrap_or_else(|| "detached".into());
        let sync = match (s.ahead, s.behind) {
            (0, 0) => String::new(),
            (a, b) => format!("↑{a} ↓{b}"),
        };
        let busy = self.busy.as_ref().map(|(what, _)| what.clone());
        let tone = |tone: Tone| tone.unless(busy.is_some());
        let row_count = self.rows().len();
        let current = self.root.clone();
        let repo_tabs = (self.repos.len() > 1).then(|| {
            div()
                .px(px(space::S))
                .py(px(space::XS))
                .flex()
                .flex_wrap()
                .gap(px(space::XS))
                .border_b_1()
                .border_color(t.line)
                .children(self.repos.iter().enumerate().map(|(i, repo)| {
                    let on = current.as_ref() == Some(repo);
                    let repo = repo.clone();
                    segment(&t, ("repo", i), crate::file_tree::folder_name(&repo), on).on_click(
                        cx.listener(move |this, _, _, cx| {
                            if this.root.as_ref() != Some(&repo) {
                                this.select_repo(Some(repo.clone()), cx);
                            }
                        }),
                    )
                }))
        });
        let error = self.status_error.clone().or_else(|| self.error.clone());
        let note = self.note.clone().filter(|_| error.is_none());
        let no_message = message_unavailable(cx);
        div()
            .key_context("GitPanel")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .children(repo_tabs)
            .child(
                div()
                    .px(px(space::M))
                    .py(px(space::S))
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        div()
                            .id("branch-switch")
                            // Shrinks before the Pull and Push buttons do.
                            .min_w(px(0.))
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
                            .px(px(space::XS))
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(crate::actions::SwitchBranch), cx)
                            })
                            .child(icon(&t, Icon::Branch).text_color(t.accent))
                            .child(
                                div()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_color(t.fg)
                                    .child(branch),
                            )
                            .child(caret(&t, true).text_color(t.faint)),
                    )
                    .child(div().text_color(t.faint).child(sync))
                    .child(div().flex_1())
                    .child(
                        button(&t, "pull", "Pull", tone(Tone::Normal)).when(busy.is_none(), |d| {
                            d.on_click(cx.listener(|this, _, _, cx| this.pull(cx)))
                        }),
                    )
                    .child(
                        button(&t, "push", "Push", tone(Tone::Normal)).when(busy.is_none(), |d| {
                            d.on_click(cx.listener(|this, _, _, cx| this.push(cx)))
                        }),
                    ),
            )
            .child(
                div()
                    .p(px(space::S))
                    .flex()
                    .flex_col()
                    .gap(px(space::XS))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        div()
                            .p(px(space::XS))
                            .min_h(px(44.))
                            .border_1()
                            .border_color(t.line)
                            .bg(t.bg)
                            .text_color(t.fg)
                            .child(self.message.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
                            .child(
                                button(&t, "commit", "Commit", tone(Tone::Primary))
                                    .when(busy.is_none(), |d| {
                                        d.on_click(cx.listener(|this, _, _, cx| this.commit(cx)))
                                    }),
                            )
                            .child(
                                button(
                                    &t,
                                    "gen",
                                    "Write message",
                                    tone(Tone::Normal.unless(no_message.is_some())),
                                )
                                .when_some(no_message, |d, why| {
                                    d.tooltip(sai_ui::Tooltip::text(why, None))
                                })
                                .when(
                                    busy.is_none() && no_message.is_none(),
                                    |d| {
                                        d.on_click(
                                            cx.listener(|this, _, _, cx| this.generate_message(cx)),
                                        )
                                    },
                                ),
                            ),
                    )
                    .children(busy.clone().map(|b| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
                            .child(div().flex_1().text_color(t.accent).child(format!("{b}…")))
                            .child(
                                small_button(&t, "git-cancel", "Cancel", Tone::Normal)
                                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                            )
                    }))
                    .children(error.map(|e| div().caption(&t).text_color(t.red).child(e)))
                    .children(note.map(|n| div().caption(&t).text_color(t.faint).child(n))),
            )
            .child(
                uniform_list(
                    "git-files",
                    row_count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let t = *cx.global::<Theme>();
                        let rows = this.rows();
                        rows.into_iter()
                            .enumerate()
                            .filter(|(i, _)| range.contains(i))
                            .map(|(_, row)| this.render_row(&t, row, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .py(px(space::XS)),
            )
            .on_mouse_down(MouseButton::Left, |_, _, _| {})
            .into_any_element()
    }
}

#[cfg(test)]
mod repo_tests {
    use super::*;

    #[test]
    fn error_summary_prefers_fatal_line() {
        let err = "fatal: No configured push destination.\nEither specify the URL\n\n    git push <name>\n";
        assert_eq!(summary(err), "No configured push destination.");
        assert_eq!(summary("hook declined\n"), "hook declined");
    }

    #[test]
    fn active_repo_replaces_the_root_slot() {
        let (main, wt, extra) = (
            PathBuf::from("/main"),
            PathBuf::from("/wt"),
            PathBuf::from("/extra"),
        );
        // Single folder: one repo, worktree or main.
        assert_eq!(with_repo(&[], Some(&wt)), vec![wt.clone()]);
        assert_eq!(with_repo(&[], Some(&main)), vec![main.clone()]);
        // Extra folder kept throughout, deduped.
        let ex = [extra.clone()];
        assert_eq!(with_repo(&ex, Some(&wt)), vec![wt, extra.clone()]);
        assert_eq!(with_repo(&ex, Some(&main)), vec![main, extra.clone()]);
        assert_eq!(with_repo(&ex, Some(&extra)), vec![extra]);
    }
}
