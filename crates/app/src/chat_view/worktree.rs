//! The chat's worktree: creating it before the first message, its work
//! summary card, and merging or discarding it.

use std::path::{Path, PathBuf};

use gpui::{AnyElement, Context, div, prelude::*, px};
use sai_chat::{
    ChatEvent, ProviderKind,
    log::{self, ChatLog, Header},
};
use sai_git::{MergeOutcome, WorkSummary};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::label;

use crate::chat_worktree;

use super::{ChatView, ChatViewEvent};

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

impl ChatView {
    /// Recount the worktree's changes off the UI thread.
    pub(super) fn refresh_work(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.worktree_dir(cx).map(Path::to_path_buf) else {
            if self.work.take().is_some() {
                cx.notify();
            }
            return;
        };
        let (chat_id, project) = (self.chat.chat_id.clone(), self.core(cx).project.clone());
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
                if this.chat.chat_id == chat_id && this.worktree_dir(cx) == Some(dir.as_path()) {
                    this.work = work;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The worktree card's MERGE/DISCARD can run now.
    fn can_close_worktree(&self, cx: &gpui::App) -> bool {
        !self.core(cx).transcript.busy
            && !self.held.preparing(&self.chat.chat_id)
            && !self.closing.contains(&self.chat.chat_id)
    }

    /// Commit leftover edits, merge the chat's branch into the main
    /// checkout's branch, then remove the worktree and branch.
    pub fn merge(&mut self, cx: &mut Context<Self>) {
        let (Some(dir), Some(branch)) = (
            self.worktree_dir(cx).map(Path::to_path_buf),
            self.worktree_branch(cx).map(str::to_string),
        ) else {
            return;
        };
        if !self.can_close_worktree(cx) {
            return;
        }
        let label = self.branch_label();
        let title = self
            .chat_title(cx)
            .unwrap_or_else(|| format!("sai-rs chat {label}"));
        let project = self.core(cx).project.clone();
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
            self.worktree_dir(cx).map(Path::to_path_buf),
            self.worktree_branch(cx).map(str::to_string),
        ) else {
            return;
        };
        if !self.can_close_worktree(cx) {
            return;
        }
        let label = self.branch_label();
        let project = self.core(cx).project.clone();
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
        self.stop_session(cx);
        let chat_id = self.chat.chat_id.clone();
        let log_path = self.core(cx).log_path.clone();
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
                if this.worktree_dir(cx).is_none() {
                    this.stop_session(cx);
                    let project = this.core(cx).project.clone();
                    this.set_cwd(project, cx);
                }
                this.work = None;
                this.refresh_work(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Create the chat's worktree off the UI thread, holding `text` (and
    /// anything typed meanwhile) until it's ready.
    pub(super) fn prepare_worktree(
        &mut self,
        text: String,
        at: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        if !self.held.hold(&self.chat.chat_id, text) {
            return; // One prepare per chat; this one waits on it.
        }
        let chat_id = self.chat.chat_id.clone();
        let project = self.core(cx).project.clone();
        let provider = self.core(cx).provider;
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
            // Still in the project model (running, held, or parked): record
            // it through the chat's core, which has its log open.
            if self.project.read(cx).core(chat_id).is_some() {
                if let Ok(p) = result {
                    self.project.update(cx, |m, cx| {
                        m.ensure_log(chat_id, cx);
                        m.push(
                            chat_id,
                            ChatEvent::Worktree {
                                path: p.path,
                                branch: p.branch,
                            },
                            cx,
                        );
                    });
                }
                cx.notify();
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
                        project: self.core(cx).project.clone(),
                        created: log::now_secs(),
                        origin: None,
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
                self.ensure_log(cx);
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
        if !self.has_pending_comments(cx) {
            // A held "send comments" whose comments are gone (reopening the
            // chat clears them) would send nothing and stall the queue.
            held.retain(|t| !t.is_empty());
        }
        // Straight to the agent: planning again would retry a failed
        // worktree for a chat that has no messages yet.
        self.send_held(held, false, cx);
        cx.notify();
    }

    /// `SAI/3F2A  4 files  +120 −18   [DIFF] [MERGE] [DISCARD]` above the
    /// composer while the chat's worktree holds work.
    pub(super) fn worktree_card(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.worktree_dir(cx)?;
        let work = self.work()?;
        let enabled = self.can_close_worktree(cx);
        let button = |id: &'static str, text: &'static str, action, on: bool| {
            div()
                .id(id)
                .h(px(t.ty.row() - 4.))
                .px(px(space::S))
                .flex()
                .items_center()
                .border_1()
                .border_color(t.line)
                .when(on, |d| {
                    d.cursor_pointer().hover(|d| d.bg(t.highlight)).on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(ChatViewEvent::Worktree(action))),
                    )
                })
                .child(label(t, text, if on { t.muted } else { t.faint }))
        };
        Some(
            div()
                .px(px(space::M))
                .h(px(t.ty.row()))
                .flex()
                .items_center()
                .gap(px(space::S))
                .border_b_1()
                .border_color(t.line)
                .caption(t)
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
