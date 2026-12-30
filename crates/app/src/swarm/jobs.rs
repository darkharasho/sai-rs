//! The jobs agents here have running on other computers, for the UI: the
//! rows above the composer, the chat list, the workspace squares, and a
//! read-only tab with a job's transcript. The watcher ([`super::watch`])
//! knows their state; this carries it to the UI thread.

use std::{path::Path, time::Duration};

use gpui::{
    App, Context, ListAlignment, ListState, SharedString, Task, Window, div, list, prelude::*, px,
};
use sai_chat::{ApprovalState, Item, ToolStatus, providers, restart};
use sai_theme::{Theme, space};
use sai_ui::{TypeExt, label, markdown};

use super::{
    client,
    watch::{self, Job, JobState},
};

/// How often an open transcript tab looks for more.
const EVERY: Duration = Duration::from_secs(4);
/// Longest line shown for a tool call.
const LINE_MAX: usize = 200;

/// Every job running on another computer, oldest first.
#[derive(Default)]
pub struct PeerJobs(pub Vec<Job>);

impl gpui::Global for PeerJobs {}

/// Follow the watcher's jobs. Call once, before the watches restart.
pub fn init(cx: &mut App) {
    let (tx, rx) = async_channel::bounded(1);
    watch::set_changed(tx);
    cx.set_global(PeerJobs(watch::jobs()));
    cx.spawn(async move |cx| {
        while rx.recv().await.is_ok() {
            cx.update(|cx| cx.set_global(PeerJobs(watch::jobs())));
        }
    })
    .detach();
}

fn all(cx: &App) -> &[Job] {
    cx.try_global::<PeerJobs>().map_or(&[], |j| &j.0)
}

/// The jobs chat `id` is waiting on.
pub fn of_chat<'a>(id: &'a str, cx: &'a App) -> impl Iterator<Item = &'a Job> {
    all(cx).iter().filter(move |j| j.watch.asking_chat == id)
}

/// The jobs the chats of the project at `root` are waiting on.
pub fn of_project<'a>(root: &'a Path, cx: &'a App) -> impl Iterator<Item = &'a Job> {
    all(cx).iter().filter(move |j| j.watch.root == root)
}

/// Index of the first item that can still change (a running tool, an
/// unanswered card), else of the last one: where to read again from.
fn reread_from(items: &[Item]) -> usize {
    items
        .iter()
        .position(|i| {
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
        })
        .unwrap_or(items.len().saturating_sub(1))
}

/// A job's transcript on the other computer, read-only.
pub struct PeerView {
    machine: String,
    chat_id: String,
    task: String,
    items: Vec<Item>,
    list: ListState,
    loaded: bool,
    /// Working (or getting ready) when last looked at.
    busy: bool,
    error: Option<String>,
    _poll: Task<()>,
}

impl PeerView {
    pub fn new(machine: String, chat_id: String, task: String, cx: &mut Context<Self>) -> Self {
        let dir = crate::link_host::link_dir(cx);
        let (m, id) = (machine.clone(), chat_id.clone());
        let poll = cx.spawn(async move |this, cx| {
            loop {
                // A finished job is read again only once it's followed up.
                let Ok((want, from)) = this.update(cx, |this, cx| {
                    let running = all(cx).iter().any(|j| this.shows(&j.watch));
                    (
                        !this.loaded || this.busy || running,
                        reread_from(&this.items),
                    )
                }) else {
                    return;
                };
                if want {
                    let (dir, m, id) = (dir.clone(), m.clone(), id.clone());
                    let got = cx
                        .background_executor()
                        .spawn(async move { client::snapshot(&dir, &m, &id, from as u64) })
                        .await;
                    if this
                        .update(cx, |this, cx| this.take(from, got, cx))
                        .is_err()
                    {
                        return;
                    }
                }
                cx.background_executor().timer(EVERY).await;
            }
        });
        let list = ListState::new(0, ListAlignment::Bottom, px(400.));
        Self {
            machine,
            chat_id,
            task,
            items: Vec::new(),
            list,
            loaded: false,
            busy: false,
            error: None,
            _poll: poll,
        }
    }

    pub fn title(&self) -> String {
        format!("{} · job", self.machine)
    }

    pub fn is(&self, machine: &str, chat_id: &str) -> bool {
        self.machine == machine && self.chat_id == chat_id
    }

    fn shows(&self, w: &watch::Watch) -> bool {
        self.is(&w.machine, &w.chat_id)
    }

    fn take(&mut self, from: usize, got: Result<client::Snap, String>, cx: &mut Context<Self>) {
        match got {
            Ok(s) if (s.total as usize) < from => {
                // Reloaded there with fewer items: read it all again.
                self.items.clear();
                self.list.reset(0);
            }
            Ok(s) => {
                self.error = s.error;
                self.busy = s.busy || s.preparing.is_some();
                self.loaded = true;
                let old = self.items.len();
                self.items.truncate(from);
                self.items.extend(s.items);
                let from = from.min(old);
                self.list.splice(from..old, self.items.len() - from);
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    fn item(&self, ix: usize, t: &Theme) -> gpui::AnyElement {
        let Some(item) = self.items.get(ix) else {
            return div().into_any_element();
        };
        let line = |color, text: String| {
            div()
                .caption(t)
                .text_color(color)
                .truncate()
                .child(text.lines().next().unwrap_or("").to_string())
        };
        let md = |text: &str| markdown::render(text, format!("peer-{ix}"), t.ty.sm(), t);
        if restart::is_repeat(&self.items, ix) {
            return div().into_any_element();
        }
        let body = match item {
            _ if let Some(says) = restart::label(item) => line(t.muted, format!("↻ {says}")),
            Item::User(text) => div()
                .px(px(space::M))
                .py(px(space::S))
                .bg(t.surface)
                .border_l_1()
                .border_color(t.accent)
                .child(md(sai_chat::peer::body(text))),
            Item::Assistant(text) => md(text),
            Item::Thinking(_) => return div().into_any_element(),
            Item::Tool {
                name,
                input,
                status,
                ..
            } => {
                let what: String = providers::summarize_input(name, input)
                    .chars()
                    .take(LINE_MAX)
                    .collect();
                let color = match status {
                    ToolStatus::Running => t.accent,
                    ToolStatus::Failed => t.red,
                    _ => t.faint,
                };
                line(color, format!("{name} {what}"))
            }
            Item::Approval { title, state, .. } => match state {
                ApprovalState::Pending => line(t.red, format!("Needs approval: {title}")),
                s => line(t.faint, format!("Approval {s:?}: {title}").to_lowercase()),
            },
            Item::Question {
                questions, answers, ..
            } => {
                let q: Vec<&str> = questions.iter().map(|q| q.question.as_str()).collect();
                match answers {
                    None => line(t.red, format!("Needs an answer: {}", q.join(" / "))),
                    Some(a) => line(t.faint, format!("{} → {}", q.join(" / "), a.join(" / "))),
                }
            }
            Item::Notice(text) => line(t.faint, text.clone()),
            Item::Error(text) => line(t.red, text.clone()),
        };
        div()
            .px(px(space::XL))
            .py(px(space::XS))
            .child(body)
            .into_any_element()
    }
}

/// A job's state as its row shows it, and whether it needs the user.
pub fn state_text(s: &JobState) -> (SharedString, bool) {
    match s {
        JobState::Starting => ("Starting…".into(), false),
        JobState::Preparing(stage) => (format!("Preparing: {stage}…").into(), false),
        JobState::Working(what) => (what.clone().into(), false),
        JobState::NeedsOwner(what) => (format!("Needs {what} there").into(), true),
        JobState::Offline => ("Can't reach it".into(), true),
    }
}

impl Render for PeerView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let state = all(cx)
            .iter()
            .find(|j| self.shows(&j.watch))
            .map(|j| state_text(&j.state));
        let (state, alert) = match (state, &self.error) {
            (_, Some(_)) => ("Can't read it".into(), true),
            (Some(s), None) => s,
            (None, None) if !self.loaded => ("Loading…".into(), false),
            (None, None) if self.busy => ("Working…".into(), false),
            (None, None) => ("Finished".into(), false),
        };
        let me = cx.entity().downgrade();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .child(
                div()
                    .flex_none()
                    .h(px(t.ty.row()))
                    .px(px(space::M))
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .border_b_1()
                    .border_color(t.line)
                    .caption(&t)
                    .child(label(&t, self.machine.clone(), t.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_color(t.muted)
                            .child(self.task.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .max_w(gpui::relative(0.5))
                            .truncate()
                            .text_color(if alert { t.red } else { t.faint })
                            .child(state),
                    ),
            )
            .when_some(self.error.clone(), |d, e| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(space::XL))
                        .py(px(space::M))
                        .caption(&t)
                        .text_color(t.red)
                        .child(e),
                )
            })
            .child(
                div().flex_1().min_h(px(0.)).child(
                    list(self.list.clone(), move |ix, _, cx| {
                        let t = *cx.global::<Theme>();
                        me.upgrade()
                            .map(|v| v.read(cx).item(ix, &t))
                            .unwrap_or_else(|| div().into_any_element())
                    })
                    .size_full()
                    .py(px(space::M)),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rereads_from_the_first_open_item() {
        let tool = |status| Item::Tool {
            id: "t".into(),
            name: "Bash".into(),
            input: serde_json::Value::Null,
            output: String::new(),
            status,
        };
        assert_eq!(reread_from(&[]), 0);
        let done = vec![Item::User("go".into()), Item::Assistant("hi".into())];
        assert_eq!(reread_from(&done), 1, "a reply may still be streaming");
        let open = vec![
            Item::User("go".into()),
            tool(ToolStatus::Running),
            tool(ToolStatus::Running),
            Item::Assistant("hi".into()),
        ];
        assert_eq!(reread_from(&open), 1);
    }
}
