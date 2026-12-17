//! Git sidebar: branch, changes, stage/unstage/discard, commit (with an
//! AI-written message), push and pull.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton, PromptLevel,
    SharedString, Task, Window, actions, div, prelude::*, px,
};
use sai_git::{Change, FileStatus, Status};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::{InputEvent, TextInput, label};

actions!(git, [Commit, Push, Pull, Refresh, GenerateCommitMessage]);

pub enum GitEvent {
    /// Show this file's diff (staged or working tree).
    OpenDiff {
        path: PathBuf,
        staged: bool,
        untracked: bool,
    },
}

impl EventEmitter<GitEvent> for GitPanel {}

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
    busy: Option<SharedString>,
    notice: Option<(SharedString, bool)>,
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
        let message =
            cx.new(|cx| {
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
                cx.background_executor().timer(Duration::from_secs(3)).await;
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
            root: sai_git::repo_root(&cwd),
            repos: Vec::new(),
            folder_repos: Vec::new(),
            cwd,
            status: Status::default(),
            message,
            busy: None,
            notice: None,
            visible: false,
            _poll: poll,
            _subs: subs,
        };
        this.refresh(cx);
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
        self.cwd = cwd;
        let repo = sai_git::repo_root(&self.cwd);
        self.repos = with_repo(&self.folder_repos, repo.as_ref());
        if repo != self.root {
            self.select_repo(repo, cx);
        }
        cx.notify();
    }

    /// The workspace's folders changed: offer each one's repo.
    pub fn set_folders(&mut self, folders: &[PathBuf], cx: &mut Context<Self>) {
        // `folders[0]` is the workspace root slot: the active root, which
        // `set_cwd` tracks. Only the extra folders are fixed.
        let mut extras: Vec<PathBuf> = Vec::new();
        for f in folders.iter().skip(1) {
            if let Some(r) = sai_git::repo_root(f)
                && !extras.contains(&r)
            {
                extras.push(r);
            }
        }
        let active = sai_git::repo_root(&self.cwd);
        let repos = with_repo(&extras, active.as_ref());
        if self.root.as_ref().is_none_or(|r| !repos.contains(r)) {
            let first = repos.first().cloned();
            if first != self.root {
                self.select_repo(first, cx);
            }
        }
        self.folder_repos = extras;
        self.repos = repos;
        cx.notify();
    }

    fn select_repo(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.root = root;
        self.status = Status::default();
        self.notice = None;
        self.refresh(cx);
        cx.notify();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone().or_else(|| sai_git::repo_root(&self.cwd)) else {
            return;
        };
        self.root = Some(root.clone());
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
                    Ok(s) => this.status = s,
                    Err(e) => this.notice = Some((e.to_string().into(), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Run a git operation off the UI thread, then refresh.
    fn run(
        &mut self,
        what: &'static str,
        op: impl FnOnce(PathBuf) -> std::io::Result<String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.busy = Some(what.into());
        self.notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { op(root) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.notice = Some(match res {
                    Ok(out) => {
                        let first = out
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .unwrap_or(what)
                            .to_string();
                        (first.into(), false)
                    }
                    Err(e) => (
                        e.to_string()
                            .lines()
                            .last()
                            .unwrap_or("failed")
                            .to_string()
                            .into(),
                        true,
                    ),
                });
                this.refresh(cx);
            });
        })
        .detach();
    }

    fn toggle_stage(&mut self, f: &FileStatus, cx: &mut Context<Self>) {
        let path = f.path.clone();
        if f.staged.is_some() && f.unstaged.is_none() {
            self.run(
                "Unstaging",
                move |r| sai_git::unstage(&r, &[&path]).map(|_| String::new()),
                cx,
            );
        } else {
            self.run(
                "Staging",
                move |r| sai_git::stage(&r, &[&path]).map(|_| String::new()),
                cx,
            );
        }
    }

    fn stage_all(&mut self, cx: &mut Context<Self>) {
        self.run(
            "Staging",
            |r| sai_git::stage_all(&r).map(|_| String::new()),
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
                        move |r| sai_git::discard(&r, &path, untracked).map(|_| String::new()),
                        cx,
                    )
                });
            }
        })
        .detach();
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        let msg = self.message.read(cx).text().trim().to_string();
        if msg.is_empty() {
            self.notice = Some(("Write a commit message first".into(), true));
            cx.notify();
            return;
        }
        if !self.status.files.iter().any(|f| f.staged.is_some()) {
            self.notice = Some(("Nothing staged".into(), true));
            cx.notify();
            return;
        }
        self.message.update(cx, |m, cx| m.set_text("", cx));
        self.run("Committing", move |r| sai_git::commit(&r, &msg), cx);
    }

    fn generate_message(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let Some(claude) = sai_chat::process::find_binary("claude") else {
            self.notice = Some(("Commit messages need the claude CLI".into(), true));
            cx.notify();
            return;
        };
        self.busy = Some("Writing message".into());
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
                    use std::io::Write;
                    let mut child = sai_host::command(claude, &[])
                        .args(["-p", prompt, "--model", "haiku", "--output-format", "text"])
                        .current_dir(&root)
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .spawn()?;
                    child.stdin.take().unwrap().write_all(diff.as_bytes())?;
                    let out = child.wait_with_output()?;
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
                    Err(e) => this.notice = Some((e.to_string().into(), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn button(
        t: &Theme,
        id: &'static str,
        text: &'static str,
        primary: bool,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .h(px(22.))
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
            .child(label(text, if primary { t.accent_ink } else { t.muted }))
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
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(6.))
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
                        .px(px(3.))
                        .text_color(t.faint)
                        .hover(|s| s.text_color(t.red))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.discard(&disc, window, cx);
                        }))
                        .child("↺"),
                )
            })
            .child(
                div()
                    .id(("toggle", ix))
                    .invisible()
                    .group_hover(group, |s| s.visible())
                    .px(px(3.))
                    .text_color(t.muted)
                    .hover(|s| s.text_color(t.fg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_stage(&toggle, cx);
                    }))
                    .child(if staged_section { "−" } else { "+" }),
            )
    }
}

impl Focusable for GitPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for GitPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        if self.root.is_none() {
            return div()
                .p(px(12.))
                .text_color(t.faint)
                .child("Not a git repository.")
                .into_any_element();
        }
        let s = &self.status;
        let staged: Vec<FileStatus> = s
            .files
            .iter()
            .filter(|f| f.staged.is_some())
            .cloned()
            .collect();
        let unstaged: Vec<FileStatus> = s
            .files
            .iter()
            .filter(|f| f.unstaged.is_some())
            .cloned()
            .collect();
        let branch = s.branch.clone().unwrap_or_else(|| "detached".into());
        let staged_rows: Vec<_> = staged
            .iter()
            .enumerate()
            .map(|(i, f)| self.file_row(&t, f, true, i, cx))
            .collect();
        let unstaged_rows: Vec<_> = unstaged
            .iter()
            .enumerate()
            .map(|(i, f)| self.file_row(&t, f, false, i, cx))
            .collect();
        let sync = match (s.ahead, s.behind) {
            (0, 0) => String::new(),
            (a, b) => format!("↑{a} ↓{b}"),
        };
        let current = self.root.clone();
        let repo_tabs = (self.repos.len() > 1).then(|| {
            div()
                .px(px(8.))
                .py(px(4.))
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .border_b_1()
                .border_color(t.line)
                .children(self.repos.iter().enumerate().map(|(i, repo)| {
                    let on = current.as_ref() == Some(repo);
                    let repo = repo.clone();
                    div()
                        .id(("repo", i))
                        .px(px(6.))
                        .border_1()
                        .border_color(if on { t.accent } else { t.line })
                        .text_color(if on { t.accent } else { t.muted })
                        .cursor_pointer()
                        .hover(|d| d.text_color(t.fg))
                        .child(crate::file_tree::folder_name(&repo))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.root.as_ref() != Some(&repo) {
                                this.select_repo(Some(repo.clone()), cx);
                            }
                        }))
                }))
        });
        div()
            .key_context("GitPanel")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .children(repo_tabs)
            .child(
                div()
                    .px(px(12.))
                    .py(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        div()
                            .id("branch-switch")
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .px(px(4.))
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(crate::actions::SwitchBranch), cx)
                            })
                            .child(div().text_color(t.accent).child("⎇"))
                            .child(div().text_color(t.fg).child(branch))
                            .child(div().text_color(t.faint).text_size(px(9.)).child("▾")),
                    )
                    .child(div().text_color(t.faint).child(sync))
                    .child(div().flex_1())
                    .child(Self::button(&t, "pull", "Pull", false).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.run("Pulling", |r| sai_git::pull(&r), cx)
                        }),
                    ))
                    .child(
                        Self::button(&t, "push", "Push", false).on_click(cx.listener(
                            |this, _, _, cx| this.run("Pushing", |r| sai_git::push(&r), cx),
                        )),
                    ),
            )
            .child(
                div()
                    .p(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        div()
                            .p(px(6.))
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
                            .gap(px(6.))
                            .child(
                                Self::button(&t, "commit", "Commit", true)
                                    .on_click(cx.listener(|this, _, _, cx| this.commit(cx))),
                            )
                            .child(
                                Self::button(&t, "gen", "Write message", false).on_click(
                                    cx.listener(|this, _, _, cx| this.generate_message(cx)),
                                ),
                            )
                            .child(div().flex_1())
                            .children(
                                self.busy
                                    .clone()
                                    .map(|b| div().text_color(t.accent).child(format!("{b}…"))),
                            ),
                    )
                    .children(self.notice.clone().map(|(n, err)| {
                        div()
                            .text_size(px(11.))
                            .text_color(if err { t.red } else { t.muted })
                            .child(n)
                    })),
            )
            .child(
                div()
                    .id("git-files")
                    .flex_1()
                    .overflow_y_scroll()
                    .py(px(4.))
                    .when(!staged.is_empty(), |d| {
                        d.child(
                            div()
                                .px(px(12.))
                                .py(px(4.))
                                .child(label(format!("Staged · {}", staged.len()), t.muted)),
                        )
                        .children(staged_rows)
                    })
                    .child(
                        div()
                            .px(px(12.))
                            .py(px(4.))
                            .flex()
                            .child(label(format!("Changes · {}", unstaged.len()), t.muted))
                            .child(div().flex_1())
                            .when(!unstaged.is_empty(), |d| {
                                d.child(
                                    div()
                                        .id("stage-all")
                                        .cursor_pointer()
                                        .text_color(t.faint)
                                        .hover(|s| s.text_color(t.fg))
                                        .on_click(cx.listener(|this, _, _, cx| this.stage_all(cx)))
                                        .child("+ all"),
                                )
                            }),
                    )
                    .children(unstaged_rows)
                    .when(staged.is_empty() && unstaged.is_empty(), |d| {
                        d.child(
                            div()
                                .px(px(12.))
                                .text_color(t.faint)
                                .child("Working tree clean."),
                        )
                    }),
            )
            .font_family(FONT_MONO)
            .on_mouse_down(MouseButton::Left, |_, _, _| {})
            .into_any_element()
    }
}

#[cfg(test)]
mod repo_tests {
    use super::*;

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
