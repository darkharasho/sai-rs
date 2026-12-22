//! The helper window: one view that moves through the screens
//! (connecting, code, consent, connected, ended).

use std::time::{Duration, Instant};

use gpui::{
    ClickEvent, ClipboardItem, Context, FontWeight, HighlightStyle, InteractiveElement,
    IntoElement, ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled,
    StyledText, Window, div, prelude::FluentBuilder, px,
};
use sai_remote::{
    display_code,
    helper::{Event, HelperSession},
};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::card::mix;

use crate::widgets::{
    Kind, RADIUS, badge, button, check, checkbox, clock, color, dot, header, mono, prose,
    small_button,
};

/// `--demo` screens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Demo {
    Code,
    Consent,
    Connected,
    Ended,
}

impl Demo {
    pub fn parse(s: &str) -> Option<Demo> {
        Some(match s {
            "code" => Demo::Code,
            "consent" => Demo::Consent,
            "connected" => Demo::Connected,
            "ended" => Demo::Ended,
            _ => return None,
        })
    }
}

#[derive(Clone, PartialEq)]
enum Screen {
    Connecting,
    Code,
    Consent,
    Connected,
    Ended { reason: String, problem: bool },
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Running,
    Waiting,
    Done,
    Failed,
}

struct Entry {
    id: u64,
    summary: String,
    state: State,
    detail: String,
    /// Seconds into the session.
    at: u64,
    open: bool,
}

pub struct Assist {
    screen: Screen,
    session: Option<HelperSession>,
    code: String,
    expires_at: Option<Instant>,
    user: String,
    host: String,
    connected_at: Option<Instant>,
    log: Vec<Entry>,
    confirm_each: bool,
    copied: bool,
    /// The friend asked to end it (button or closing the window).
    ending: bool,
    closing: bool,
    scroll: ScrollHandle,
}

impl Assist {
    pub fn new(demo: Option<Demo>, cx: &mut Context<Self>) -> Self {
        let mut me = Assist {
            screen: Screen::Connecting,
            session: None,
            code: String::new(),
            expires_at: None,
            user: String::new(),
            host: String::new(),
            connected_at: None,
            log: Vec::new(),
            confirm_each: false,
            copied: false,
            ending: false,
            closing: false,
            scroll: ScrollHandle::new(),
        };
        // Once a second: the countdown and the elapsed time.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        match demo {
            Some(d) => me.demo(d),
            None => {
                let hello = sai_remote::exec::hello();
                me.user = hello.user;
                me.host = hello.hostname;
                me.begin(cx);
            }
        }
        me
    }

    fn demo(&mut self, d: Demo) {
        self.user = "alex".into();
        self.host = "LIVING-ROOM-PC".into();
        self.code = display_code("482913557");
        self.expires_at = Instant::now().checked_add(Duration::from_secs(14 * 60 + 32));
        self.screen = match d {
            Demo::Code => Screen::Code,
            Demo::Consent => Screen::Consent,
            Demo::Connected => Screen::Connected,
            Demo::Ended => Screen::Ended {
                reason: "The person helping you disconnected.".into(),
                problem: true,
            },
        };
        if d == Demo::Connected {
            self.confirm_each = true;
            self.connected_at = Instant::now().checked_sub(Duration::from_secs(4 * 60 + 7));
            let rows = [
                (
                    "Run: ipconfig /all",
                    State::Done,
                    "exit code: 0\nWindows IP Configuration\n  Host Name . . . : LIVING-ROOM-PC",
                    58,
                ),
                (
                    "Read file C:\\Users\\alex\\AppData\\hosts.bak",
                    State::Failed,
                    "couldn't read the file: access is denied",
                    96,
                ),
                (
                    "Write file C:\\Users\\alex\\Desktop\\fix.ps1",
                    State::Waiting,
                    "",
                    231,
                ),
            ];
            self.scroll.scroll_to_bottom();
            for (i, (summary, state, detail, at)) in rows.into_iter().enumerate() {
                self.log.push(Entry {
                    id: i as u64,
                    summary: summary.into(),
                    state,
                    detail: detail.into(),
                    at,
                    open: i == 0,
                });
            }
        }
    }

    /// Connect to the relay and wait for the code.
    fn begin(&mut self, cx: &mut Context<Self>) {
        self.screen = Screen::Connecting;
        self.code.clear();
        self.expires_at = None;
        self.connected_at = None;
        self.log.clear();
        self.confirm_each = false;
        self.copied = false;
        self.ending = false;
        match HelperSession::start() {
            Ok((session, events)) => {
                self.session = Some(session);
                cx.spawn(async move |this, cx| {
                    while let Ok(ev) = events.recv().await {
                        if this.update(cx, |a, cx| a.on_event(ev, cx)).is_err() {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(e) => {
                self.session = None;
                self.screen = Screen::Ended {
                    reason: format!("sai-assist couldn't start. ({e})"),
                    problem: true,
                };
            }
        }
        cx.notify();
    }

    fn on_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        match ev {
            Event::Code { code, expires_in } => {
                // For end-to-end tests that can't read the window.
                if std::env::var_os("SAI_ASSIST_DEBUG").is_some_and(|v| v == "1") {
                    eprintln!("sai-assist: code {code}");
                }
                self.code = display_code(&code);
                self.expires_at = Instant::now().checked_add(Duration::from_secs(expires_in));
                self.screen = Screen::Code;
            }
            Event::PeerJoined => self.screen = Screen::Consent,
            Event::Request {
                id,
                summary,
                needs_approval,
            } => {
                let at = self.elapsed();
                self.log.push(Entry {
                    id,
                    summary,
                    state: if needs_approval {
                        State::Waiting
                    } else {
                        State::Running
                    },
                    detail: String::new(),
                    at,
                    open: false,
                });
                self.scroll.scroll_to_bottom();
            }
            Event::Done {
                id,
                summary,
                ok,
                detail,
            } => {
                let state = if ok { State::Done } else { State::Failed };
                match self.log.iter_mut().find(|e| e.id == id) {
                    Some(e) => {
                        e.state = state;
                        e.detail = detail;
                    }
                    None => {
                        let at = self.elapsed();
                        self.log.push(Entry {
                            id,
                            summary,
                            state,
                            detail,
                            at,
                            open: false,
                        });
                    }
                }
                self.scroll.scroll_to_bottom();
            }
            Event::Ended { reason } => {
                self.session = None;
                if self.closing {
                    cx.quit();
                    return;
                }
                let expired = self.screen == Screen::Code
                    && self.expires_at.is_some_and(|t| Instant::now() >= t)
                    && !self.ending;
                self.screen = if expired {
                    Screen::Ended {
                        reason: "The code expired. Start a new session to get a fresh one.".into(),
                        problem: true,
                    }
                } else if self.ending && self.connected_at.is_none() && !reason.contains("said no")
                {
                    Screen::Ended {
                        reason: "You cancelled. Nothing was shared.".into(),
                        problem: false,
                    }
                } else {
                    let problem = !reason.starts_with("You ");
                    Screen::Ended { reason, problem }
                };
            }
        }
        cx.notify();
    }

    fn elapsed(&self) -> u64 {
        self.connected_at.map_or(0, |t| t.elapsed().as_secs())
    }

    /// Window close: end the session first (which kills anything still
    /// running), then quit when it has really ended.
    pub fn should_close(&mut self, cx: &mut Context<Self>) -> bool {
        match &self.session {
            Some(s) if !self.closing => {
                self.closing = true;
                s.end();
                // Don't hang if the session never answers.
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(Duration::from_secs(7)).await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
                false
            }
            Some(_) => false,
            None => true,
        }
    }

    fn end(&mut self, cx: &mut Context<Self>) {
        self.ending = true;
        match &self.session {
            Some(s) => s.end(),
            None => {
                self.screen = Screen::Ended {
                    reason: "You ended the session.".into(),
                    problem: false,
                }
            }
        }
        cx.notify();
    }

    fn allow(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &self.session {
            s.allow();
        }
        self.connected_at = Some(Instant::now());
        self.screen = Screen::Connected;
        cx.notify();
    }

    fn deny(&mut self, cx: &mut Context<Self>) {
        self.ending = true;
        match &self.session {
            Some(s) => s.deny(),
            None => {
                self.screen = Screen::Ended {
                    reason: "You said no, so nobody was connected.".into(),
                    problem: false,
                }
            }
        }
        cx.notify();
    }

    fn answer(&mut self, id: u64, approve: bool, cx: &mut Context<Self>) {
        match &self.session {
            Some(s) if approve => s.approve(id),
            Some(s) => s.decline(id),
            None => {
                if let Some(e) = self.log.iter_mut().find(|e| e.id == id) {
                    e.state = if approve { State::Done } else { State::Failed };
                    e.detail = if approve {
                        "Done.".into()
                    } else {
                        "the user declined this request".into()
                    };
                }
            }
        }
        if let Some(e) = self.log.iter_mut().find(|e| e.id == id)
            && e.state == State::Waiting
        {
            e.state = if approve {
                State::Running
            } else {
                State::Failed
            };
        }
        cx.notify();
    }

    fn set_confirm_each(&mut self, on: bool, cx: &mut Context<Self>) {
        self.confirm_each = on;
        if let Some(s) = &self.session {
            s.set_confirm_each(on);
        }
        if !on {
            for e in &mut self.log {
                if e.state == State::Waiting {
                    e.state = State::Running;
                }
            }
        }
        cx.notify();
    }

    // ---- screens ---------------------------------------------------------

    fn connecting(&self, t: &Theme) -> gpui::Div {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(
                prose(t, 20.)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.fg)
                    .child("Connecting\u{2026}"),
            )
            .child(
                prose(t, 14.)
                    .text_color(t.muted)
                    .child("Getting a code ready for you."),
            )
    }

    fn code_screen(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let left = self
            .expires_at
            .map_or(0, |e| e.saturating_duration_since(Instant::now()).as_secs());
        let code = self.code.clone();
        let copied = self.copied;
        div()
            .flex_1()
            .flex()
            .flex_col()
            .px(px(28.))
            .pt(px(32.))
            .pb(px(28.))
            .child(
                prose(t, 18.)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.fg)
                    .text_center()
                    .child("Read this code to the person helping you"),
            )
            .child(
                div()
                    .mt(px(24.))
                    .py(px(34.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(18.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(mix(t.accent, t.bg, 0.6))
                    .bg(t.surface)
                    .child(
                        mono(46.)
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.accent)
                            .child(self.code.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.))
                            .child(
                                small_button(
                                    t,
                                    "copy",
                                    if copied { "Copied" } else { "Copy code" },
                                    Kind::Neutral,
                                )
                                .on_click(cx.listener(
                                    move |a, _: &ClickEvent, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            code.clone(),
                                        ));
                                        a.copied = true;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                prose(t, 13.)
                                    .text_color(t.faint)
                                    .child(format!("Expires in {}", clock(left))),
                            ),
                    ),
            )
            .child(div().flex_1())
            .child(
                prose(t, 14.)
                    .text_color(t.muted)
                    .text_center()
                    .mb(px(16.))
                    .child("Nothing happens until you say yes."),
            )
            .child(
                button(t, "cancel", "Cancel", Kind::Neutral, 44.)
                    .w_full()
                    .on_click(cx.listener(|a, _, _, cx| a.end(cx))),
            )
    }

    fn consent_screen(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let (user, host) = (self.user.clone(), self.host.clone());
        let user = if user.is_empty() {
            "you".to_string()
        } else {
            user
        };
        let host = if host.is_empty() {
            "this computer".to_string()
        } else {
            host
        };
        let lead = "They'll be able to run commands and read and change files as ";
        let mid = " on ";
        let tail = ". You'll see everything they do here, and you can stop at any time.";
        let text = format!("{lead}{user}{mid}{host}{tail}");
        let u0 = lead.len();
        let h0 = u0 + user.len() + mid.len();
        let strong = HighlightStyle {
            font_weight: Some(FontWeight::SEMIBOLD),
            color: Some(color(t.fg)),
            ..Default::default()
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .px(px(28.))
            .pt(px(36.))
            .pb(px(28.))
            .child(
                div()
                    .flex()
                    .justify_center()
                    .child(badge(t, t.accent, 64., "?")),
            )
            .child(
                prose(t, 24.)
                    .mt(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.fg)
                    .text_center()
                    .child("Someone is ready to help"),
            )
            .child(
                prose(t, 16.)
                    .mt(px(14.))
                    .text_color(t.muted)
                    .text_center()
                    .child(StyledText::new(text).with_highlights([
                        (u0..u0 + user.len(), strong),
                        (h0..h0 + host.len(), strong),
                    ])),
            )
            .child(div().flex_1())
            .child(
                button(t, "allow", "Allow", Kind::Primary, 52.)
                    .w_full()
                    .on_click(cx.listener(|a, _, _, cx| a.allow(cx))),
            )
            .child(
                button(t, "deny", "Deny", Kind::Neutral, 44.)
                    .w_full()
                    .mt(px(10.))
                    .on_click(cx.listener(|a, _, _, cx| a.deny(cx))),
            )
    }

    fn row(
        &self,
        t: &Theme,
        e: &Entry,
        last: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let id = e.id;
        let (glyph, c) = match e.state {
            State::Running => ("\u{25cf}", t.accent),
            State::Waiting => ("", t.accent),
            State::Done => ("", t.green),
            State::Failed => ("\u{00d7}", t.red),
        };
        let waiting = e.state == State::Waiting;
        let icon = if waiting {
            // Pause bars.
            badge(t, c, 22., "")
                .gap(px(3.))
                .children([0, 1].map(|_| div().w(px(3.)).h(px(9.)).bg(c)))
        } else if e.state == State::Done {
            badge(t, c, 22., "").child(check(12., c))
        } else {
            badge(t, c, 22., glyph)
        };
        let has_detail = !e.detail.is_empty();
        div()
            .id(("row", id))
            .flex()
            .flex_col()
            .px(px(14.))
            .py(px(10.))
            .when(!last, |d| d.border_b_1().border_color(t.line))
            .when(waiting, |d| {
                d.bg(mix(t.accent, t.surface, 0.9))
                    .border_l_2()
                    .border_color(t.accent)
            })
            .child(
                div()
                    .id(("head", id))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .when(has_detail, |d| d.cursor_pointer())
                    .child(icon)
                    .child(
                        div().flex_1().min_w(px(0.)).child(
                            mono(12.)
                                .text_color(t.fg)
                                .when(!e.open, |d| d.truncate())
                                .child(e.summary.clone()),
                        ),
                    )
                    .child(
                        prose(t, 12.)
                            .flex_none()
                            .text_color(t.faint)
                            .child(clock(e.at)),
                    )
                    .when(has_detail, |d| {
                        d.child(
                            mono(10.)
                                .flex_none()
                                .w(px(10.))
                                .text_color(t.faint)
                                .child(if e.open { "\u{25b4}" } else { "\u{25be}" }),
                        )
                    })
                    .on_click(cx.listener(move |a, _, _, cx| {
                        if let Some(e) = a.log.iter_mut().find(|e| e.id == id) {
                            e.open = !e.open;
                        }
                        cx.notify();
                    })),
            )
            .when(waiting, |d| {
                d.child(
                    div()
                        .mt(px(10.))
                        .ml(px(32.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            small_button(t, ("ok", id), "Allow", Kind::Primary)
                                .on_click(cx.listener(move |a, _, _, cx| a.answer(id, true, cx))),
                        )
                        .child(
                            small_button(t, ("skip", id), "Skip", Kind::Neutral)
                                .on_click(cx.listener(move |a, _, _, cx| a.answer(id, false, cx))),
                        )
                        .child(prose(t, 12.).text_color(t.muted).child("Waiting for you")),
                )
            })
            .when(e.open && has_detail, |d| {
                d.child(
                    div()
                        .id(("detail", id))
                        .mt(px(8.))
                        .ml(px(32.))
                        .px(px(10.))
                        .py(px(8.))
                        .max_h(px(130.))
                        .overflow_y_scroll()
                        .rounded(px(4.))
                        .bg(t.bg)
                        .border_1()
                        .border_color(t.line)
                        .font_family(FONT_MONO)
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(t.muted)
                        .child(e.detail.clone()),
                )
            })
    }

    fn connected_screen(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let n = self.log.len();
        let rows: Vec<_> = self
            .log
            .iter()
            .enumerate()
            .map(|(i, e)| self.row(t, e, i + 1 == n, cx))
            .collect();
        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .px(px(28.))
            .pt(px(22.))
            .pb(px(24.))
            .gap(px(14.))
            .child(
                div()
                    .flex_none()
                    .h(px(42.))
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(RADIUS))
                    .bg(mix(t.green, t.bg, 0.84))
                    .border_1()
                    .border_color(mix(t.green, t.bg, 0.55))
                    .child(dot(t.green, 10.))
                    .child(
                        prose(t, 15.)
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.green)
                            .child("Connected \u{2014} helping now"),
                    )
                    .child(
                        mono(13.)
                            .text_color(mix(t.green, t.fg, 0.4))
                            .child(clock(self.elapsed())),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .child(
                        prose(t, 13.)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.muted)
                            .child("What they're doing"),
                    ),
            )
            .child(
                div()
                    .id("log")
                    .flex_1()
                    .min_h(px(0.))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(t.line)
                    .bg(t.surface)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .when(n == 0, |d| {
                        d.flex().items_center().justify_center().child(
                            prose(t, 13.)
                                .px(px(24.))
                                .text_center()
                                .text_color(t.faint)
                                .child("Nothing yet. Each thing they do will show up here."),
                        )
                    })
                    .children(rows),
            )
            .child(
                checkbox(t, "confirm", self.confirm_each, "Ask me before each action")
                    .flex_none()
                    .on_click(cx.listener(|a, _, _, cx| {
                        let on = !a.confirm_each;
                        a.set_confirm_each(on, cx)
                    })),
            )
            .child(
                button(t, "end", "End session", Kind::Danger, 48.)
                    .w_full()
                    .on_click(cx.listener(|a, _, _, cx| a.end(cx))),
            )
    }

    fn ended_screen(
        &self,
        t: &Theme,
        reason: &str,
        problem: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let c = if problem { t.red } else { t.muted };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .px(px(28.))
            .pt(px(44.))
            .pb(px(28.))
            .child(
                div()
                    .flex()
                    .justify_center()
                    .child(badge(t, c, 64., "\u{00d7}")),
            )
            .child(
                prose(t, 24.)
                    .mt(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.fg)
                    .text_center()
                    .child("Session ended"),
            )
            .child(
                prose(t, 16.)
                    .mt(px(12.))
                    .text_color(if problem {
                        mix(t.red, t.fg, 0.45)
                    } else {
                        t.body
                    })
                    .text_center()
                    .child(reason.to_string()),
            )
            .child(
                prose(t, 14.)
                    .mt(px(12.))
                    .text_color(t.muted)
                    .text_center()
                    .child("Nobody can reach your computer through sai-assist now."),
            )
            .child(div().flex_1())
            .child(
                button(t, "again", "Start a new session", Kind::Primary, 48.)
                    .w_full()
                    .on_click(cx.listener(|a, _, _, cx| a.begin(cx))),
            )
            .child(
                button(t, "close", "Close", Kind::Neutral, 44.)
                    .w_full()
                    .mt(px(10.))
                    .on_click(cx.listener(|_, _, _, cx| cx.quit())),
            )
    }
}

impl Render for Assist {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let body = match self.screen.clone() {
            Screen::Connecting => self.connecting(&t),
            Screen::Code => self.code_screen(&t, cx),
            Screen::Consent => self.consent_screen(&t, cx),
            Screen::Connected => self.connected_screen(&t, cx),
            Screen::Ended { reason, problem } => self.ended_screen(&t, &reason, problem, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .child(header(&t))
            .child(body)
    }
}
