//! Below the transcript: the live status line, background task rows,
//! the sign-in bar, the composer and its toolbar, and key hints.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Div, Focusable, MouseButton, SharedString, Stateful, Task, Window,
    canvas, div, prelude::*, px,
};
use sai_chat::{
    ApprovalMode, ApprovalState, Item, ProviderKind, ToolStatus, auth::AuthStatus, providers,
};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{Icon, icon};
use sai_ui::{
    keycap, label,
    text_input::{Backspace, Paste},
};

use crate::{
    app_settings::AppSettings,
    swarm::{
        jobs,
        watch::{Job, JobState},
    },
};

use super::{BusySend, ChatView, ChatViewEvent, CycleProvider, StopTurn, approval_mode};

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

/// The status line above the composer (spinner, elapsed time).
pub(super) struct LiveLine {
    pub(super) chat: gpui::WeakEntity<ChatView>,
}

impl Render for LiveLine {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let line = self
            .chat
            .upgrade()
            .and_then(|c| c.read(cx).live_line(&t, cx));
        div().flex_none().children(line)
    }
}

/// How long each background task shows when they cycle in one line.
const CYCLE: Duration = Duration::from_secs(3);

/// The background tasks above the composer: a row each, or, with
/// `chat.marquee_background_tasks` on, one line that cycles through them
/// (click it to step ahead). The cycling timer runs only while that line is
/// drawn and more than one task is running.
pub(super) struct BackgroundRows {
    pub(super) chat: gpui::WeakEntity<ChatView>,
    /// The task on the cycling line, by id (survives tasks coming and going).
    pub(super) shown: Option<String>,
    /// Last paint, so the timer stops when the line isn't drawn.
    pub(super) painted: std::rc::Rc<std::cell::Cell<Option<Instant>>>,
    pub(super) timer: Option<Task<()>>,
}

/// The index after `shown` in `ids`, wrapping; the first when `shown` is
/// gone or unset.
fn next_index(ids: &[&str], shown: Option<&str>) -> usize {
    match shown.and_then(|s| ids.iter().position(|i| *i == s)) {
        Some(i) => (i + 1) % ids.len().max(1),
        None => 0,
    }
}

impl BackgroundRows {
    fn tasks(&self, cx: &App) -> Vec<sai_chat::BackgroundTask> {
        self.chat
            .upgrade()
            .map(|c| c.read(cx).core(cx).transcript.background.clone())
            .unwrap_or_default()
    }

    fn advance(&mut self, cx: &mut Context<Self>) {
        let tasks = self.tasks(cx);
        let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        let i = next_index(&ids, self.shown.as_deref());
        self.shown = ids.get(i).map(|s| s.to_string());
        cx.notify();
    }

    fn ensure_timer(&mut self, cx: &mut Context<Self>) {
        if self.timer.is_some() {
            return;
        }
        self.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CYCLE).await;
                let go = this.update(cx, |this, cx| {
                    let drawn = this
                        .painted
                        .get()
                        .is_some_and(|p| p.elapsed() < CYCLE + Duration::from_millis(500));
                    let on = AppSettings::get(cx).chat.marquee_background_tasks;
                    if on && drawn && this.tasks(cx).len() > 1 {
                        this.advance(cx);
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

/// How often the peer rows' running times are redrawn.
const PEER_TICK: Duration = Duration::from_secs(10);

/// Jobs this chat's agent has running on other computers, a row each: the
/// computer, the task, what it's doing there and for how long. Clicking one
/// opens its transcript. With `chat.marquee_background_tasks` on, one line
/// cycles through them, but a job that needs someone keeps its own row. The
/// timer runs only while the rows are drawn.
pub(super) struct PeerRows {
    chat: gpui::WeakEntity<ChatView>,
    timer: Option<Task<()>>,
    /// The job on the cycling line, and since when.
    shown: Option<(String, Instant)>,
    /// The pointer is on the cycling line: it holds still, so a click (on
    /// its ✕, say) lands on the job it was meant for.
    hovered: bool,
}

/// What names a job among a chat's.
fn job_key(job: &Job) -> String {
    format!("{}/{}", job.watch.machine, job.watch.chat_id)
}

/// The jobs with a row each, and those that take turns on one line.
fn split_jobs(jobs: Vec<Job>, cycle: bool) -> (Vec<Job>, Vec<Job>) {
    if !cycle {
        return (jobs, Vec::new());
    }
    let (mut own, turns): (Vec<Job>, Vec<Job>) =
        jobs.into_iter().partition(|j| jobs::state_text(&j.state).1);
    if turns.len() > 1 {
        (own, turns)
    } else {
        own.extend(turns);
        (own, Vec::new())
    }
}

impl PeerRows {
    pub(super) fn new(chat: gpui::WeakEntity<ChatView>) -> Self {
        Self {
            chat,
            timer: None,
            shown: None,
            hovered: false,
        }
    }

    /// Which of `turns` the cycling line shows now, and for how long yet.
    /// Goes by the clock: a redraw in between neither skips nor holds it.
    fn turn(&mut self, turns: &[Job], now: Instant) -> (usize, Duration) {
        let keys: Vec<String> = turns.iter().map(job_key).collect();
        let ids: Vec<&str> = keys.iter().map(String::as_str).collect();
        let at = self
            .shown
            .as_ref()
            .and_then(|(k, _)| ids.iter().position(|i| i == k));
        if let (Some(i), Some((_, since))) = (at, &self.shown) {
            let shown_for = now.saturating_duration_since(*since);
            if self.hovered {
                return (i, CYCLE);
            }
            if shown_for < CYCLE {
                return (i, CYCLE - shown_for);
            }
        }
        let i = next_index(&ids, self.shown.as_ref().map(|(k, _)| k.as_str()));
        self.shown = Some((keys[i].clone(), now));
        (i, CYCLE)
    }

    fn row(&self, i: usize, job: Job, count: Option<(usize, usize)>, t: &Theme) -> Stateful<Div> {
        let (state, alert) = jobs::state_text(&job.state);
        let task = if job.watch.task.is_empty() {
            job.watch.chat_id.clone()
        } else {
            job.watch.task.clone()
        };
        let (open, stop) = (job.clone(), job.clone());
        let (chat, chat2) = (self.chat.clone(), self.chat.clone());
        div()
            .id(("peer-job", i))
            .px(px(space::M))
            .h(px(t.ty.row()))
            .flex()
            .items_center()
            .gap(px(space::S))
            .border_b_1()
            .border_color(t.line)
            .caption(t)
            .cursor_pointer()
            .hover(|d| d.bg(t.highlight))
            .on_click(move |_, _, cx| {
                let _ = chat.update(cx, |_, cx| {
                    cx.emit(ChatViewEvent::OpenPeer {
                        machine: open.watch.machine.clone(),
                        chat_id: open.watch.chat_id.clone(),
                        task: open.watch.task.clone(),
                    })
                });
            })
            .child(label(t, job.watch.machine.clone(), t.accent).flex_none())
            .children(count.map(|(i, n)| {
                div()
                    .flex_none()
                    .text_color(t.faint)
                    .child(format!("{i}/{n}"))
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_color(t.muted)
                    .child(task),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(gpui::relative(0.45))
                    .truncate()
                    .text_color(if alert { t.red } else { t.faint })
                    .child(state),
            )
            .when(job.watch.started > 0, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_color(t.faint)
                        .child(running_for(job.watch.started, sai_chat::log::now_secs())),
                )
            })
            .child(
                div()
                    .id(("stop-peer-job", i))
                    .flex_none()
                    .px(px(space::XS))
                    .text_color(t.faint)
                    .hover(|d| d.text_color(t.red))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let _ = chat2.update(cx, |c, cx| c.stop_peer(stop.clone(), window, cx));
                    })
                    .child(icon(t, Icon::Close)),
            )
    }
}

/// "45s", "4m", "1h 5m": how long ago `started` was.
fn running_for(started: u64, now: u64) -> String {
    let s = now.saturating_sub(started);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        _ => format!("{}h {}m", s / 3600, s % 3600 / 60),
    }
}

impl Render for PeerRows {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let jobs: Vec<Job> = self
            .chat
            .upgrade()
            .map(|c| {
                let id = &c.read(cx).chat.chat_id;
                jobs::of_chat(id, cx).cloned().collect()
            })
            .unwrap_or_default();
        let any = !jobs.is_empty();
        let (own, turns) = split_jobs(jobs, AppSettings::get(cx).chat.marquee_background_tasks);
        let turn = (!turns.is_empty()).then(|| self.turn(&turns, Instant::now()));
        if turn.is_none() {
            (self.shown, self.hovered) = (None, false);
        }
        // One tick per draw: it stops when the rows aren't drawn.
        let next = turn.map_or(PEER_TICK, |(_, left)| left.min(PEER_TICK));
        self.timer = any.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(next).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        let mut rows: Vec<_> = own
            .into_iter()
            .enumerate()
            .map(|(i, job)| self.row(i, job, None, &t).into_any_element())
            .collect();
        if let Some((i, _)) = turn {
            let line = self
                .row(usize::MAX, turns[i].clone(), Some((i + 1, turns.len())), &t)
                .on_hover(cx.listener(|this, on: &bool, _, cx| {
                    this.hovered = *on;
                    cx.notify();
                }));
            rows.push(line.into_any_element());
        }
        div().flex().flex_col().children(rows)
    }
}

/// `s` on one line, for a one-line row: a script's line breaks would draw
/// its other lines over the rows around it.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn task_row(
    t: &Theme,
    task: &sai_chat::BackgroundTask,
    count: Option<(usize, usize)>,
) -> gpui::Div {
    let text = if task.description.trim().is_empty() {
        task.id.clone()
    } else {
        one_line(&task.description)
    };
    div()
        .px(px(space::M))
        .h(px(t.ty.row()))
        .flex()
        .items_center()
        .gap(px(space::S))
        .border_b_1()
        .border_color(t.line)
        .caption(t)
        .child(label(t, "Background", t.accent))
        .children(count.map(|(i, n)| {
            div()
                .flex_none()
                .text_color(t.faint)
                .child(format!("{i}/{n}"))
        }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_color(t.muted)
                .child(text),
        )
        .child(
            div()
                .flex_none()
                .text_color(t.faint)
                .child(task.kind_label()),
        )
}

impl Render for BackgroundRows {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let tasks = self.tasks(cx);
        let cycle = AppSettings::get(cx).chat.marquee_background_tasks && tasks.len() > 1;
        if !cycle {
            return div()
                .flex()
                .flex_col()
                .children(tasks.iter().map(|task| task_row(&t, task, None)))
                .into_any_element();
        }
        let i = self
            .shown
            .as_deref()
            .and_then(|s| tasks.iter().position(|task| task.id == s))
            .unwrap_or(0);
        self.shown = Some(tasks[i].id.clone());
        self.ensure_timer(cx);
        let painted = self.painted.clone();
        task_row(&t, &tasks[i], Some((i + 1, tasks.len())))
            .id("bg-cycle")
            .cursor_pointer()
            .hover(|d| d.bg(t.highlight))
            .on_click(cx.listener(|this, _, _, cx| this.advance(cx)))
            .child(
                canvas(
                    move |_, _, _| painted.set(Some(Instant::now())),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            )
            .into_any_element()
    }
}

/// "Thought 3 times, read 2 files" from "thought 3 times, read 2 files".
pub(super) fn capitalize(s: &str) -> String {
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

/// What an agent is doing, going by its transcript's last item.
pub(crate) fn activity(last: Option<&Item>) -> Option<String> {
    Some(match last? {
        Item::Tool {
            name,
            input,
            status: ToolStatus::Running,
            ..
        } => tool_verb(name, &providers::summarize_input(name, input)),
        Item::Thinking(_) => "Thinking…".to_string(),
        Item::Assistant(_) => "Writing…".to_string(),
        Item::Approval {
            state: ApprovalState::Pending,
            ..
        } => "Waiting for your approval…".to_string(),
        Item::Question { answers: None, .. } => "Waiting for your answer…".to_string(),
        _ => return None,
    })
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

impl ChatView {
    /// Ask, then stop a job on another computer.
    fn stop_peer(&mut self, job: Job, window: &mut Window, cx: &mut Context<Self>) {
        let name = job.watch.machine.clone();
        let reachable = job.state != JobState::Offline;
        let (title, detail, go) = if reachable {
            (
                format!("Stop the job on {name}?"),
                "Its agent stops where it is. What it did so far stays on that computer.",
                "Stop",
            )
        } else {
            (
                format!("Stop waiting for {name}?"),
                "It can't be reached, so the job may still be running there.",
                "Stop Waiting",
            )
        };
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &title,
            Some(detail),
            &[go, "Cancel"],
            cx,
        );
        let dir = crate::link_host::link_dir(cx);
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let stopped = cx
                .background_executor()
                .spawn(async move { crate::swarm::watch::stop(&dir, &job.watch, reachable) })
                .await;
            if let Err(e) = stopped {
                let _ = this.update(cx, |this, cx| {
                    this.notice(format!("Couldn't stop the job on {name}: {e}"), cx)
                });
            }
        })
        .detach();
    }

    /// The delta-style status line above the composer: what the agent is
    /// doing right now, or how long the last turn took.
    fn live_line(&self, t: &Theme, cx: &App) -> Option<AnyElement> {
        let row = |glyph: SharedString, glyph_color, text: String, rest: String| {
            div()
                .flex_none()
                .px(px(space::XL))
                .h(px(t.ty.row()))
                .flex()
                .items_center()
                .gap(px(space::S))
                .body(t)
                // The frames differ in width and some come from a fallback
                // font; a fixed box centred both ways keeps them from
                // drifting to its top-left corner.
                .child(
                    div()
                        .flex_none()
                        .size(px(t.ty.body_line()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .body(t)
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
        let Some(started) = self
            .core(cx)
            .turn_started
            .filter(|_| self.core(cx).transcript.busy)
        else {
            return self.core(cx).last_turn.map(|d| {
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
        let items = &self.core(cx).transcript.items;
        let turn_start = items
            .iter()
            .rposition(|i| matches!(i, Item::User(_)))
            .map_or(0, |i| i + 1);
        let turn = &items[turn_start..];
        let tools = turn
            .iter()
            .filter(|i| matches!(i, Item::Tool { .. }))
            .count();
        let verb = activity(turn.last()).unwrap_or_else(|| {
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
        });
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

    /// Shown while the current provider isn't signed in, or is signing in.
    fn auth_bar(&self, t: &Theme, cx: &App) -> Option<AnyElement> {
        use crate::provider_auth::{
            CancelSignIn, OpenSignInPage, PasteSignInCode, ProviderAuth, sign_in_action,
        };
        let auth = cx.try_global::<ProviderAuth>()?;
        let kind = self.core(cx).provider;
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
                    .h(px(t.ty.row() - 4.))
                    .px(px(space::S))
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
                    .child(label(t, text, if primary { t.accent_ink } else { t.muted }))
            };
        let mut bar = div()
            .px(px(space::M))
            .min_h(px(30.))
            .flex()
            .items_center()
            .gap(px(space::S))
            .border_b_1()
            .border_color(t.line)
            .caption(t);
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

    pub(super) fn footer(
        &self,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let comments_bar = self.comments_bar(t, cx);
        let worktree_card = self.worktree_card(t, cx);
        let attachment_chips = self.attachment_chips(t, cx);
        let s = AppSettings::get(cx);
        let approvals = approval_mode(&s.chat.approvals);
        let composer_focused = self.composer.focus_handle(cx).is_focused(window);
        let busy = self.core(cx).transcript.busy;
        let can_switch = self.core(cx).transcript.items.is_empty();
        let usage = self.core(cx).transcript.last_usage.clone();
        let meter = usage.and_then(|u| {
            let used = u
                .context_tokens
                .unwrap_or(u.input_tokens + u.cache_read_tokens + u.cache_write_tokens);
            u.context_window.map(|w| (used, w))
        });
        let auth_color = match cx
            .try_global::<crate::provider_auth::ProviderAuth>()
            .and_then(|a| a.status(self.core(cx).provider))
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
            .when(
                jobs::of_chat(&self.chat.chat_id, cx).next().is_some(),
                |d| d.child(self.peer_rows.clone()),
            )
            .when(!self.core(cx).transcript.background.is_empty(), |d| {
                d.child(self.bg_rows.clone())
            })
            .children(self.core(cx).queued.iter().enumerate().map(|(i, q)| {
                // Who it's from, when that isn't the user.
                let (from, text) = match (sai_chat::restart::says(q), sai_chat::peer::parse(q)) {
                    (Some(says), _) => (Some((Icon::Reload, "sai-rs".to_string())), says),
                    (_, Some(m)) => (
                        Some((Icon::Swap, m.machine.to_string())),
                        if m.body.is_empty() { m.says } else { m.body },
                    ),
                    _ => (None, q.as_str()),
                };
                div()
                    .px(px(space::M))
                    .h(px(t.ty.row()))
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .border_b_1()
                    .border_color(t.line)
                    .caption(t)
                    .child(label(t, "Queued", t.accent))
                    .children(from.map(|(i, name)| {
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
                            .text_color(t.blue)
                            .child(icon(t, i))
                            .child(name)
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(t.muted)
                            .child(text.lines().next().unwrap_or("").to_string()),
                    )
                    .child(
                        div()
                            .id(("unqueue", i))
                            .px(px(space::XS))
                            .text_color(t.faint)
                            .cursor_pointer()
                            .hover(|d| d.text_color(t.red))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.with_model(cx, |m, id, cx| m.unqueue(id, i, cx));
                                cx.notify();
                            }))
                            .child(icon(t, Icon::Close)),
                    )
            }))
            .children(worktree_card)
            .children(attachment_chips)
            .child(
                div()
                    .px(px(space::M))
                    .py(px(space::S))
                    .body(t)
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
                    .h(px(t.ty.row()))
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(t.line)
                    .caption(t)
                    .child(
                        div()
                            .id("provider")
                            .h_full()
                            .px(px(space::M))
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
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
                            .child(label(t, self.core(cx).provider.label(), t.fg))
                            .when(can_switch, |d| {
                                d.child(icon(t, Icon::Swap).text_color(t.faint))
                            }),
                    )
                    .child(
                        div()
                            .id("approvals")
                            .h_full()
                            .px(px(space::M))
                            .flex()
                            .items_center()
                            .border_r_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_approvals(cx)))
                            .child(label(
                                t,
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
                            .px(px(space::M))
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
                            .border_r_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(|this, _, _, cx| this.pick_attachments(cx)))
                            .child(icon(t, Icon::Attach).text_color(t.faint))
                            .child(label(t, "Attach", t.muted)),
                    )
                    .children(meter.map(|(used, window)| {
                        let pct = (used as f64 / window as f64 * 100.).min(100.);
                        div()
                            .h_full()
                            .px(px(space::M))
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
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
                    .when(self.core(cx).transcript.total_cost_usd > 0., |d| {
                        d.child(
                            div()
                                .px(px(space::S))
                                .text_color(t.faint)
                                .child(format!("${:.3}", self.core(cx).transcript.total_cost_usd)),
                        )
                    })
                    .child(div().flex_1())
                    .child(if busy {
                        div()
                            .id("stop")
                            .h_full()
                            .px(px(space::M))
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
                            .bg(t.highlight)
                            .border_l_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.stop_turn(&StopTurn, window, cx)
                            }))
                            .child(label(t, "Stop", t.fg))
                            .child(keycap(t, "esc"))
                    } else {
                        div()
                            .id("send")
                            .h_full()
                            .px(px(space::M))
                            .flex()
                            .items_center()
                            .bg(t.accent)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.submit(false, cx)))
                            .child(label(t, "Send", t.accent_ink))
                    }),
            )
    }

    /// The empty chat's line of keys: send, and what Enter and ctrl-Enter
    /// do while the agent works (queue, inject or interrupt), switch
    /// provider, stop.
    pub(super) fn key_hints(&self, t: &Theme, window: &Window, cx: &App) -> impl IntoElement {
        // Written the way `keys_for` writes keys.
        let alt = if cfg!(target_os = "macos") {
            "cmd-ENTER"
        } else {
            "ctrl-ENTER"
        };
        let setting = &AppSettings::get(cx).chat.send_while_busy;
        let provider = self.core(cx).provider;
        let enter_busy = BusySend::for_setting(setting, false).verb(provider);
        let alt_busy = BusySend::for_setting(setting, true).verb(provider);
        let hint = |keys: String, what: String| {
            div()
                .flex()
                .items_center()
                .gap(px(space::XS))
                .child(keycap(t, keys))
                .child(div().text_color(t.faint).child(what))
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(14.))
            .gap_y(px(6.))
            .caption(t)
            .child(
                div()
                    .text_color(t.muted)
                    .child(self.core(cx).provider.label().to_uppercase()),
            )
            .child(hint(
                "ENTER".into(),
                format!("send ({enter_busy} while working)"),
            ))
            .child(hint(alt.into(), format!("{alt_busy} while working")))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_fit_a_one_line_row() {
        assert_eq!(
            one_line("for n in 1 2; do\n  sleep 20\r\n\tdone\n"),
            "for n in 1 2; do sleep 20 done"
        );
    }

    #[test]
    fn job_times_read_short() {
        assert_eq!(running_for(100, 145), "45s");
        assert_eq!(running_for(100, 100 + 260), "4m");
        assert_eq!(running_for(100, 100 + 3900), "1h 5m");
        assert_eq!(running_for(100, 90), "0s", "the clock went back");
    }

    #[test]
    fn jobs_take_turns_unless_one_needs_you() {
        let job = |machine: &str, state| Job {
            watch: crate::swarm::watch::Watch {
                machine: machine.into(),
                chat_id: "c".into(),
                asking_chat: "a".into(),
                root: "/p".into(),
                from: 0,
                task: String::new(),
                started: 0,
            },
            state,
        };
        let names =
            |j: &[Job]| -> Vec<String> { j.iter().map(|j| j.watch.machine.clone()).collect() };
        let all = vec![
            job("a", JobState::Working("Reading…".into())),
            job("b", JobState::NeedsOwner("approval".into())),
            job("c", JobState::Starting),
        ];
        let (own, turns) = split_jobs(all.clone(), true);
        assert_eq!(
            (names(&own), names(&turns)),
            (vec!["b".into()], vec!["a".into(), "c".into()])
        );
        let (own, turns) = split_jobs(all.clone(), false);
        assert_eq!((own.len(), turns.len()), (3, 0));
        // Nothing to take turns with.
        let (own, turns) = split_jobs(all[..2].to_vec(), true);
        assert_eq!((own.len(), turns.len()), (2, 0));

        let turns = [all[0].clone(), all[2].clone()];
        let mut rows = PeerRows::new(gpui::WeakEntity::new_invalid());
        let t0 = Instant::now();
        assert_eq!(rows.turn(&turns, t0), (0, CYCLE));
        // Redrawn early: the same job, for the time it has left.
        let (i, left) = rows.turn(&turns, t0 + CYCLE / 3);
        assert_eq!((i, left), (0, CYCLE - CYCLE / 3));
        assert_eq!(rows.turn(&turns, t0 + CYCLE).0, 1);
        rows.hovered = true;
        assert_eq!(
            rows.turn(&turns, t0 + CYCLE * 5).0,
            1,
            "held under the pointer"
        );
        rows.hovered = false;
        assert_eq!(rows.turn(&turns, t0 + CYCLE * 5).0, 0, "wraps");
    }

    #[test]
    fn cycle_steps_through_tasks_by_id() {
        let ids = ["a", "b", "c"];
        assert_eq!(next_index(&ids, None), 0);
        assert_eq!(next_index(&ids, Some("a")), 1);
        assert_eq!(next_index(&ids, Some("c")), 0, "wraps");
        assert_eq!(next_index(&ids, Some("gone")), 0, "restarts when it ended");
        assert_eq!(next_index(&[], Some("a")), 0);
    }

    /// The shared fixture the phone's port of the status line checks too.
    #[test]
    fn tool_verbs_match_fixture() {
        let fx: serde_json::Value =
            serde_json::from_str(include_str!("../../fixtures/tool_verbs.json")).unwrap();
        let cases = fx["cases"].as_array().unwrap();
        assert!(cases.len() >= 20);
        for c in cases {
            let name = c["name"].as_str().unwrap();
            let input = &c["input"];
            assert_eq!(
                tool_verb(name, &providers::summarize_input(name, input)),
                c["verb"].as_str().unwrap(),
                "{c}"
            );
        }
    }
}
