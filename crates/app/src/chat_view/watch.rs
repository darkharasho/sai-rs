//! Live CI cards for the `watch_github_run` tool: polling a GitHub
//! Actions run and drawing its jobs.

use std::time::{Duration, Instant};

use gpui::{AnyElement, Context, Task, div, prelude::*, px};
use sai_chat::Item;
use sai_github::runs::{self, Run, State as RunState};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::card::{self, Tone};

use super::ChatView;

/// A live CI card's state; polling stops when the task drops.
pub(super) struct Watch {
    owner: String,
    repo: String,
    run: Option<Run>,
    error: Option<String>,
    _task: Task<()>,
}

/// Whether a tool call is drawn as a live CI card.
pub(super) fn is_watch(name: &str) -> bool {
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

impl ChatView {
    /// Follow the CI runs of a chat just shown: the newest few cards (each
    /// polls GitHub); older ones load when clicked.
    pub(super) fn start_watches(&mut self, cx: &mut Context<Self>) {
        let calls: Vec<(String, serde_json::Value)> = self
            .chat
            .core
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
    pub(super) fn ensure_watch(
        &mut self,
        id: &str,
        input: &serde_json::Value,
        cx: &mut Context<Self>,
    ) {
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
        let after = if self.chat.core.transcript.busy {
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
            .core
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
    pub(super) fn watch_card(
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
                .child(card::body(t).child(line))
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
        let title = div()
            .flex()
            .gap(px(space::XS))
            .child(run.workflow.clone())
            .child(div().text_color(t.muted).child(format!(
                "· {}",
                if run.branch.is_empty() {
                    &run.title
                } else {
                    &run.branch
                }
            )));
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
                        .body(t)
                        .flex()
                        .items_center()
                        .gap(px(space::S))
                        .px(px(space::M))
                        .py(px(space::XS))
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
        let mut body = card::body(t);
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
}
