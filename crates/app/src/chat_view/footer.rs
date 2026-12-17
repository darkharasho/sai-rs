//! Below the transcript: the live status line, background task rows,
//! the sign-in bar, the composer and its toolbar, and key hints.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Focusable, MouseButton, SharedString, Task, Window, canvas, div,
    prelude::*, px,
};
use sai_chat::{
    ApprovalMode, ApprovalState, Item, ProviderKind, ToolStatus, auth::AuthStatus, providers,
};
use sai_theme::{FONT_MONO, FONT_SANS, Theme};
use sai_ui::{
    keycap, label,
    text_input::{Backspace, Paste},
};

use crate::app_settings::AppSettings;

use super::{BusySend, ChatView, CycleProvider, StopTurn, approval_mode};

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
        let line = self.chat.upgrade().and_then(|c| c.read(cx).live_line(&t));
        div().flex_none().children(line)
    }
}

/// Marquee speed (px per second) and the pause at each end.
const MARQUEE_SPEED: f32 = 25.;
const MARQUEE_PAUSE: f32 = 1.5;
/// One marquee step: 1 px at `MARQUEE_SPEED`.
const MARQUEE_TICK: Duration = Duration::from_millis(40);

/// How far (px) a line `overflow` px too wide is scrolled `t` seconds in:
/// a pause, a steady scroll to the end, a pause, and back.
fn marquee_offset(overflow: f32, t: f32) -> f32 {
    if overflow <= 0. {
        return 0.;
    }
    let travel = overflow / MARQUEE_SPEED;
    let m = t % (2. * (MARQUEE_PAUSE + travel));
    let x = if m < MARQUEE_PAUSE {
        0.
    } else if m < MARQUEE_PAUSE + travel {
        (m - MARQUEE_PAUSE) * MARQUEE_SPEED
    } else if m < 2. * MARQUEE_PAUSE + travel {
        overflow
    } else {
        overflow - (m - 2. * MARQUEE_PAUSE - travel) * MARQUEE_SPEED
    };
    x.clamp(0., overflow).round()
}

/// Widths measured at the last paint, per row: (box, text).
type Widths = std::rc::Rc<std::cell::RefCell<Vec<(f32, f32)>>>;

/// The background task rows above the composer. With
/// `chat.marquee_background_tasks` on, a label too long for its row
/// scrolls, driven by a timer that runs only while such a row is drawn.
pub(super) struct BackgroundRows {
    pub(super) chat: gpui::WeakEntity<ChatView>,
    pub(super) widths: Widths,
    /// Last paint, so the timer stops when the rows aren't drawn.
    pub(super) painted: std::rc::Rc<std::cell::Cell<Option<Instant>>>,
    pub(super) started: Instant,
    pub(super) timer: Option<Task<()>>,
}

impl BackgroundRows {
    fn overflowing(&self) -> bool {
        self.widths.borrow().iter().any(|(b, t)| t - b > 1.)
    }

    fn ensure_timer(&mut self, cx: &mut Context<Self>) {
        if self.timer.is_some() {
            return;
        }
        self.started = Instant::now();
        self.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(MARQUEE_TICK).await;
                let go = this.update(cx, |this, cx| {
                    let drawn = this
                        .painted
                        .get()
                        .is_some_and(|p| p.elapsed() < Duration::from_millis(500));
                    let on = AppSettings::get(cx).chat.marquee_background_tasks;
                    if on && drawn && this.overflowing() {
                        cx.notify();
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

impl Render for BackgroundRows {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let tasks = self
            .chat
            .upgrade()
            .map(|c| c.read(cx).chat.transcript.background.clone())
            .unwrap_or_default();
        let marquee = AppSettings::get(cx).chat.marquee_background_tasks;
        {
            let mut w = self.widths.borrow_mut();
            w.resize(tasks.len(), (0., 0.));
        }
        if marquee && !tasks.is_empty() {
            // Stops by itself after one tick when nothing overflows.
            self.ensure_timer(cx);
        }
        let elapsed = self.started.elapsed().as_secs_f32();
        let painted = self.painted.clone();
        div()
            .flex()
            .flex_col()
            .children(tasks.iter().enumerate().map(|(i, task)| {
                let text = if task.description.is_empty() {
                    task.id.clone()
                } else {
                    task.description.clone()
                };
                let (box_w, text_w) = self.widths.borrow().get(i).copied().unwrap_or_default();
                let offset = if marquee {
                    marquee_offset(text_w - box_w, elapsed)
                } else {
                    0.
                };
                let widths = self.widths.clone();
                let measure_box = canvas(
                    {
                        let widths = widths.clone();
                        move |b, _, _| {
                            if let Some(w) = widths.borrow_mut().get_mut(i) {
                                w.0 = f32::from(b.size.width);
                            }
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full();
                let painted = painted.clone();
                let measure_text = canvas(
                    move |b, _, _| {
                        if let Some(w) = widths.borrow_mut().get_mut(i) {
                            w.1 = f32::from(b.size.width);
                        }
                        painted.set(Some(Instant::now()));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full();
                div()
                    .px(px(12.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(t.line)
                    .font_family(FONT_MONO)
                    .text_size(px(11.))
                    .child(label("Background", t.accent))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .overflow_hidden()
                            .child(measure_box)
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(px(-offset))
                                    .flex()
                                    .items_center()
                                    .whitespace_nowrap()
                                    .text_color(t.muted)
                                    .child(text)
                                    .child(measure_text),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.faint)
                            .child(task.kind_label()),
                    )
            }))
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
    /// The delta-style status line above the composer: what the agent is
    /// doing right now, or how long the last turn took.
    fn live_line(&self, t: &Theme) -> Option<AnyElement> {
        let row = |glyph: SharedString, glyph_color, text: String, rest: String| {
            div()
                .flex_none()
                .px(px(22.))
                .h(px(26.))
                .flex()
                .items_center()
                .gap(px(8.))
                .font_family(FONT_MONO)
                .text_size(px(11.5))
                // The frames differ in width and some come from a fallback
                // font; a fixed box centred both ways keeps them from
                // drifting to its top-left corner.
                .child(
                    div()
                        .flex_none()
                        .size(px(14.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .line_height(px(14.))
                        .text_size(px(13.))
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
        let Some(started) = self.chat.turn_started.filter(|_| self.chat.transcript.busy) else {
            return self.chat.last_turn.map(|d| {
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
        let items = &self.chat.transcript.items;
        let turn_start = items
            .iter()
            .rposition(|i| matches!(i, Item::User(_)))
            .map_or(0, |i| i + 1);
        let turn = &items[turn_start..];
        let tools = turn
            .iter()
            .filter(|i| matches!(i, Item::Tool { .. }))
            .count();
        let verb = match turn.last() {
            Some(Item::Tool {
                name,
                input,
                status: ToolStatus::Running,
                ..
            }) => tool_verb(name, &providers::summarize_input(name, input)),
            Some(Item::Thinking(_)) => "Thinking…".to_string(),
            Some(Item::Assistant(_)) => "Writing…".to_string(),
            Some(Item::Approval {
                state: ApprovalState::Pending,
                ..
            }) => "Waiting for your approval…".to_string(),
            Some(Item::Question { answers: None, .. }) => "Waiting for your answer…".to_string(),
            _ => {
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
            }
        };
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
        let kind = self.chat.provider;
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
                    .h(px(20.))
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
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
                    .child(label(text, if primary { t.accent_ink } else { t.muted }))
            };
        let mut bar = div()
            .px(px(12.))
            .min_h(px(30.))
            .flex()
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(t.line)
            .font_family(FONT_MONO)
            .text_size(px(11.));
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
        let ui = &s.ui;
        let approvals = approval_mode(&s.chat.approvals);
        let composer_focused = self.composer.focus_handle(cx).is_focused(window);
        let busy = self.chat.transcript.busy;
        let can_switch = self.chat.transcript.items.is_empty();
        let usage = self.chat.transcript.last_usage.clone();
        let meter = usage.and_then(|u| {
            let used = u
                .context_tokens
                .unwrap_or(u.input_tokens + u.cache_read_tokens + u.cache_write_tokens);
            u.context_window.map(|w| (used, w))
        });
        let auth_color = match cx
            .try_global::<crate::provider_auth::ProviderAuth>()
            .and_then(|a| a.status(self.chat.provider))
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
            .when(!self.chat.transcript.background.is_empty(), |d| {
                d.child(self.bg_rows.clone())
            })
            .children(self.chat.queued.iter().enumerate().map(|(i, q)| {
                div()
                    .px(px(12.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(t.line)
                    .font_family(FONT_MONO)
                    .text_size(px(11.))
                    .child(label("Queued", t.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(t.muted)
                            .child(q.lines().next().unwrap_or("").to_string()),
                    )
                    .child(
                        div()
                            .id(("unqueue", i))
                            .px(px(4.))
                            .text_color(t.faint)
                            .cursor_pointer()
                            .hover(|d| d.text_color(t.red))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if i < this.chat.queued.len() {
                                    this.chat.queued.remove(i);
                                }
                                cx.notify();
                            }))
                            .child("✕"),
                    )
            }))
            .children(worktree_card)
            .children(attachment_chips)
            .child(
                div()
                    .px(px(12.))
                    .py(px(10.))
                    .font_family(FONT_SANS)
                    .text_size(px(ui.font_size))
                    .line_height(px(ui.font_size + 7.))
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
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(t.line)
                    .font_family(FONT_MONO)
                    .text_size(px(10.5))
                    .child(
                        div()
                            .id("provider")
                            .h_full()
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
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
                            .child(label(self.chat.provider.label(), t.fg))
                            .when(can_switch, |d| {
                                d.child(div().text_color(t.faint).child("⇄"))
                            }),
                    )
                    .child(
                        div()
                            .id("approvals")
                            .h_full()
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .border_r_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_approvals(cx)))
                            .child(label(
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
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .border_r_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(|this, _, _, cx| this.pick_attachments(cx)))
                            .child(div().text_color(t.faint).child("+"))
                            .child(label("Attach", t.muted)),
                    )
                    .children(meter.map(|(used, window)| {
                        let pct = (used as f64 / window as f64 * 100.).min(100.);
                        div()
                            .h_full()
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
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
                    .when(self.chat.transcript.total_cost_usd > 0., |d| {
                        d.child(
                            div()
                                .px(px(6.))
                                .text_color(t.faint)
                                .child(format!("${:.3}", self.chat.transcript.total_cost_usd)),
                        )
                    })
                    .child(div().flex_1())
                    .child(if busy {
                        div()
                            .id("stop")
                            .h_full()
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .bg(t.highlight)
                            .border_l_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.stop_turn(&StopTurn, window, cx)
                            }))
                            .child(label("Stop", t.fg))
                            .child(keycap(t, "esc"))
                    } else {
                        div()
                            .id("send")
                            .h_full()
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .bg(t.accent)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.submit(false, cx)))
                            .child(label("Send", t.accent_ink))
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
        let provider = self.chat.provider;
        let enter_busy = BusySend::for_setting(setting, false).verb(provider);
        let alt_busy = BusySend::for_setting(setting, true).verb(provider);
        let hint = |keys: String, what: String| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(keycap(t, keys))
                .child(div().text_color(t.faint).child(what))
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(14.))
            .gap_y(px(6.))
            .font_family(FONT_MONO)
            .text_size(px(11.))
            .child(
                div()
                    .text_color(t.muted)
                    .child(self.chat.provider.label().to_uppercase()),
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
    fn marquee_pauses_scrolls_and_comes_back() {
        assert_eq!(marquee_offset(0., 3.), 0., "fits: never moves");
        let o = 50.; // 2 s of travel at 25 px/s
        assert_eq!(marquee_offset(o, 0.), 0.);
        assert_eq!(marquee_offset(o, 1.4), 0., "pause at the start");
        assert_eq!(marquee_offset(o, 2.5), 25.);
        assert_eq!(marquee_offset(o, 3.6), o, "pause at the end");
        assert_eq!(marquee_offset(o, 4.9), o);
        assert_eq!(marquee_offset(o, 6.0), 25., "on the way back");
        assert_eq!(marquee_offset(o, 7.0), 0., "one cycle later");
    }
}
