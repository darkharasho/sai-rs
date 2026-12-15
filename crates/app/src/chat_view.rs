//! The chat pane: transcript, composer, provider picker, usage meter.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FollowMode, FontWeight, ListAlignment,
    ListState, MouseButton, SharedString, Subscription, Task, Window, div, list, prelude::*, px,
};
use sai_chat::{
    auth::AuthStatus,
    ApprovalMode, ApprovalState, ChatEvent, Item, ProviderKind, Session, StartOptions, ToolStatus,
    Transcript,
    log::{self, ChatLog, Header},
    providers,
};
use sai_theme::{FONT_MONO, FONT_SANS, Theme};
use sai_ui::{InputEvent, TextInput, keycap, label, markdown, panel_header};

use crate::{actions::FocusChat, app_settings::AppSettings};

gpui::actions!(chat, [StopTurn, CycleProvider]);

pub struct ChatView {
    focus: FocusHandle,
    provider: ProviderKind,
    transcript: Transcript,
    session: Option<Box<dyn Session>>,
    log: Option<ChatLog>,
    log_path: Option<PathBuf>,
    chat_id: String,
    cwd: PathBuf,
    composer: Entity<TextInput>,
    list: ListState,
    expanded: HashSet<usize>,
    turn_started: Option<Instant>,
    /// This window's id, so agent tool calls open tabs here.
    window_id: u64,
    /// Messages typed while a turn was running; sent in order afterwards.
    queued: Vec<String>,
    _events: Option<Task<()>>,
    _ticker: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

fn approval_mode(s: &str) -> ApprovalMode {
    match s {
        "auto-edits" | "auto_edits" | "acceptEdits" => ApprovalMode::AutoEdits,
        "bypass" | "yolo" => ApprovalMode::Bypass,
        _ => ApprovalMode::Ask,
    }
}

/// Args that give a provider the sai-rs MCP tools (canvases, previews…).
fn bridge_args(provider: ProviderKind, window: u64, cx: &App) -> Vec<String> {
    let Some(crate::Bridge(info)) = cx.try_global::<crate::Bridge>() else { return Vec::new() };
    let Ok(exe) = std::env::current_exe() else { return Vec::new() };
    let exe = exe.to_string_lossy().into_owned();
    match provider {
        ProviderKind::Claude => {
            let path = sai_settings::data_dir().join(format!("mcp-bridge-{}-{window}.json", std::process::id()));
            let json = sai_bridge::claude_mcp_config(&exe, info, window).to_string();
            if sai_settings::write_atomic(&path, json.as_bytes()).is_err() {
                return Vec::new();
            }
            vec!["--mcp-config".into(), path.to_string_lossy().into_owned()]
        }
        ProviderKind::Codex => sai_bridge::codex_overrides(&exe, info, window),
        // agy only supports persistent `agy mcp add`; don't touch the user's config.
        ProviderKind::Antigravity => Vec::new(),
    }
}

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

impl ChatView {
    pub fn new(cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer =
            cx.new(|cx| TextInput::new("Ask anything…  (Enter to send, Shift+Enter for a new line)", cx).multiline());
        let subs = vec![cx.subscribe_in(&composer, window, |this, _, ev, _, cx| {
            if let InputEvent::Submit = ev {
                this.submit(cx);
            }
        })];
        let provider = ProviderKind::from_id(&AppSettings::get(cx).chat.provider)
            .unwrap_or(ProviderKind::Claude);
        let list = ListState::new(0, ListAlignment::Top, px(600.));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            focus: cx.focus_handle(),
            provider,
            transcript: Transcript::default(),
            session: None,
            log: None,
            log_path: None,
            chat_id: uuid::Uuid::new_v4().to_string(),
            cwd,
            composer,
            list,
            expanded: HashSet::new(),
            turn_started: None,
            window_id: window.window_handle().window_id().as_u64(),
            queued: Vec::new(),
            _events: None,
            _ticker: None,
            _subs: subs,
        }
    }

    pub fn composer_focus(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }

    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }

    /// Start over with an empty chat (the old one stays in history).
    pub fn new_chat(&mut self, cx: &mut Context<Self>) {
        self.stop_session();
        self.transcript = Transcript::default();
        self.log = None;
        self.log_path = None;
        self.chat_id = uuid::Uuid::new_v4().to_string();
        self.expanded.clear();
        self.list.reset(0);
        self.provider = ProviderKind::from_id(&AppSettings::get(cx).chat.provider)
            .unwrap_or(ProviderKind::Claude);
        cx.notify();
    }

    /// Load a saved chat. The provider session resumes on the next message.
    pub fn open_saved(&mut self, path: &Path, cx: &mut Context<Self>) {
        match log::load(path) {
            Ok((header, transcript)) => {
                self.stop_session();
                self.provider = ProviderKind::from_id(&header.provider).unwrap_or(self.provider);
                self.chat_id = header.chat_id;
                self.cwd = header.project;
                self.list.reset(transcript.items.len());
                self.transcript = transcript;
                self.log = ChatLog::append_to(path).ok();
                self.log_path = Some(path.to_path_buf());
                self.expanded.clear();
                self.list.scroll_to_end();
            }
            Err(e) => self.push_local(ChatEvent::Error { message: format!("Can't open chat: {e}") }, cx),
        }
        cx.notify();
    }

    /// A turn is running.
    pub fn busy(&self) -> bool {
        self.transcript.busy
    }

    fn stop_session(&mut self) {
        self.queued.clear();
        self.session = None;
        self._events = None;
        self._ticker = None;
        self.turn_started = None;
    }

    fn cycle_provider(&mut self, _: &CycleProvider, _: &mut Window, cx: &mut Context<Self>) {
        if !self.transcript.items.is_empty() {
            return; // A chat stays with its provider.
        }
        let all = ProviderKind::ALL;
        let i = all.iter().position(|p| *p == self.provider).unwrap_or(0);
        self.provider = all[(i + 1) % all.len()];
        self.stop_session();
        cx.notify();
    }

    fn ensure_session(&mut self, cx: &mut Context<Self>) -> bool {
        if self.session.is_some() {
            return true;
        }
        let settings = &AppSettings::get(cx).chat;
        let (model, extra) = match self.provider {
            ProviderKind::Claude => (&settings.claude_model, &settings.claude_args),
            ProviderKind::Codex => (&settings.codex_model, &settings.codex_args),
            ProviderKind::Antigravity => (&settings.antigravity_model, &settings.antigravity_args),
        };
        let mut extra_args = extra.clone();
        extra_args.extend(bridge_args(self.provider, self.window_id, cx));
        let opts = StartOptions {
            cwd: self.cwd.clone(),
            resume: self.transcript.session_id.clone(),
            model: (!model.is_empty()).then(|| model.clone()),
            approvals: approval_mode(&settings.approvals),
            extra_args,
        };
        let (tx, rx) = async_channel::unbounded::<ChatEvent>();
        match providers::start(self.provider, opts, tx) {
            Ok(session) => {
                self.session = Some(session);
                self._events = Some(cx.spawn(async move |this, cx| {
                    while let Ok(ev) = rx.recv().await {
                        // Drain whatever else arrived so a burst of deltas is one update.
                        let mut batch = vec![ev];
                        while let Ok(more) = rx.try_recv() {
                            batch.push(more);
                        }
                        if this.update(cx, |this, cx| this.on_events(batch, cx)).is_err() {
                            break;
                        }
                    }
                }));
                true
            }
            Err(e) => {
                self.push_local(ChatEvent::Error { message: e.to_string() }, cx);
                false
            }
        }
    }

    fn ensure_log(&mut self) {
        if self.log.is_some() {
            return;
        }
        let header = Header {
            chat_id: self.chat_id.clone(),
            provider: self.provider.id().into(),
            project: self.cwd.clone(),
            created: log::now_secs(),
        };
        let dir = log::chats_dir();
        if let Ok(l) = ChatLog::create(&dir, &header) {
            self.log_path = Some(dir.join(format!("{}.jsonl", self.chat_id)));
            self.log = Some(l);
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).text().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.composer.update(cx, |c, cx| c.set_text("", cx));
        if self.transcript.busy {
            self.queued.push(text);
            cx.notify();
            return;
        }
        self.send_text(text, cx);
    }

    fn send_text(&mut self, text: String, cx: &mut Context<Self>) {
        if !self.ensure_session(cx) {
            return;
        }
        self.ensure_log();
        self.push_local(ChatEvent::User { text: text.clone() }, cx);
        if let Some(s) = self.session.as_mut()
            && let Err(e) = s.send(&text)
        {
            self.session = None;
            self.push_local(ChatEvent::Error { message: format!("Couldn't send: {e}") }, cx);
            self.transcript.busy = false;
            return;
        }
        self.turn_started = Some(Instant::now());
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let busy = this.update(cx, |this, cx| {
                    cx.notify();
                    this.transcript.busy
                });
                if !matches!(busy, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn stop_turn(&mut self, _: &StopTurn, _: &mut Window, cx: &mut Context<Self>) {
        if self.transcript.busy
            && let Some(s) = self.session.as_mut()
        {
            s.interrupt();
            self.push_local(ChatEvent::Notice { text: "Stopped".into() }, cx);
        }
    }

    fn answer(&mut self, id: String, allow: bool, cx: &mut Context<Self>) {
        if let Some(s) = self.session.as_mut()
            && let Err(e) = s.respond(&id, allow)
        {
            self.push_local(ChatEvent::Error { message: format!("Couldn't answer: {e}") }, cx);
            return;
        }
        self.push_local(ChatEvent::ApprovalAnswered { id, allow }, cx);
    }

    /// Apply an event that originates here (user message, local errors).
    fn push_local(&mut self, ev: ChatEvent, cx: &mut Context<Self>) {
        self.on_events(vec![ev], cx);
    }

    fn on_events(&mut self, events: Vec<ChatEvent>, cx: &mut Context<Self>) {
        let old_len = self.transcript.items.len();
        let mut first_changed = old_len.saturating_sub(1);
        if events.iter().any(|e| matches!(e, ChatEvent::Error { .. })) {
            // Errors are often an expired login; the sign-in bar shows if so.
            crate::provider_auth::refresh(self.provider, cx);
        }
        for ev in &events {
            // Auto-allowed sai-rs tools don't need a card (answered below).
            if let ChatEvent::Approval { tool, .. } = ev
                && tool.starts_with("mcp__sai-rs__")
            {
                continue;
            }
            if let Some(log) = self.log.as_mut() {
                let _ = log.record(ev);
            }
            // In-place updates to earlier items (tool results, approvals).
            let target = match ev {
                ChatEvent::ToolEnd { id, .. } | ChatEvent::ToolOutputDelta { id, .. } => {
                    self.transcript.items.iter().rposition(|i| matches!(i, Item::Tool { id: t, .. } if t == id))
                }
                ChatEvent::ApprovalAnswered { id, .. } => self
                    .transcript
                    .items
                    .iter()
                    .rposition(|i| matches!(i, Item::Approval { id: t, .. } if t == id)),
                ChatEvent::TurnDone { .. } => Some(0),
                _ => None,
            };
            if let Some(t) = target {
                first_changed = first_changed.min(t);
            }
            if let ChatEvent::Exited { .. } = ev {
                self.session = None;
                self._events = None;
            }
            self.transcript.apply(ev);
        }
        if !self.transcript.busy {
            self.turn_started = None;
        }
        let send_next = !self.transcript.busy && !self.queued.is_empty();
        // sai-rs's own tools only draw tabs and write canvases: allow them.
        for ev in &events {
            if let ChatEvent::Approval { id, tool, .. } = ev
                && tool.starts_with("mcp__sai-rs__")
            {
                let id = id.clone();
                let this = cx.entity().downgrade();
                cx.defer(move |cx| {
                    let _ = this.update(cx, |this, cx| this.answer(id, true, cx));
                });
            }
        }
        let new_len = self.transcript.items.len();
        let from = first_changed.min(old_len);
        self.list.splice(from..old_len, new_len - from);
        cx.notify();
        if send_next {
            let next = self.queued.remove(0);
            self.send_text(next, cx);
        }
    }

    // ---- rendering -----------------------------------------------------

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.expanded.remove(&ix) {
            self.expanded.insert(ix);
        }
        self.list.splice(ix..ix + 1, 1);
        cx.notify();
    }

    fn render_item(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = *cx.global::<Theme>();
        let font_size = AppSettings::get(cx).ui.font_size;
        let Some(item) = self.transcript.items.get(ix) else {
            return div().into_any_element();
        };
        let expanded = self.expanded.contains(&ix);
        let body = match item {
            Item::User(text) => div()
                .p(px(12.))
                .bg(t.raised)
                .border_1()
                .border_color(t.line)
                .text_color(t.fg)
                .font_family(FONT_SANS)
                .text_size(px(font_size))
                .child(label("You", t.fg).mb(px(6.)))
                .child(text.clone())
                .into_any_element(),
            Item::Assistant(text) => div()
                .child(label(self.provider.label(), t.accent).mb(px(6.)))
                .child(markdown::render(text, format!("m{ix}"), font_size, &t))
                .into_any_element(),
            Item::Thinking(text) if text.trim().is_empty() => return div().into_any_element(),
            Item::Thinking(text) => {
                let shown: String = if expanded {
                    text.clone()
                } else {
                    text.lines().filter(|l| !l.trim().is_empty()).take(2).collect::<Vec<_>>().join("\n")
                };
                div()
                    .id(("think", ix))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
                    .pl(px(10.))
                    .border_l_2()
                    .border_color(t.line)
                    .child(label(if expanded { "Thinking ▾" } else { "Thinking ▸" }, t.faint).mb(px(4.)))
                    .child(
                        div()
                            .font_family(FONT_SANS)
                            .text_size(px(font_size * 0.92))
                            .text_color(t.muted)
                            .italic()
                            .child(shown),
                    )
                    .into_any_element()
            }
            Item::Tool { name, input, output, status, .. } => {
                let (glyph, color) = match status {
                    ToolStatus::Running => ("●", t.accent),
                    ToolStatus::Done => ("✓", t.green),
                    ToolStatus::Failed => ("✕", t.red),
                };
                let summary = providers::summarize_input(name, input);
                let lines: Vec<&str> = output.lines().collect();
                let show_output = !output.trim().is_empty()
                    && (expanded || *status == ToolStatus::Running || *status == ToolStatus::Failed);
                let tail: String = if expanded {
                    output.clone()
                } else {
                    lines[lines.len().saturating_sub(6)..].join("\n")
                };
                div()
                    .border_1()
                    .border_color(t.line)
                    .bg(t.surface)
                    .font_family(FONT_MONO)
                    .text_size(px(11.5))
                    .child(
                        div()
                            .id(("tool", ix))
                            .h(px(26.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx)))
                            .child(div().text_color(color).child(glyph))
                            .child(div().text_color(t.fg).font_weight(FontWeight::BOLD).child(name.clone()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(t.muted)
                                    .child(summary),
                            )
                            .when(lines.len() > 6 && !expanded, |d| {
                                d.child(div().text_color(t.faint).child(format!("{} lines", lines.len())))
                            }),
                    )
                    .when(show_output, |d| {
                        d.child(
                            div()
                                .px(px(10.))
                                .py(px(6.))
                                .border_t_1()
                                .border_color(t.line)
                                .bg(t.bg)
                                .text_color(if *status == ToolStatus::Failed { t.red } else { t.muted })
                                .child(tail),
                        )
                    })
                    .into_any_element()
            }
            Item::Approval { id, title, detail, state } => {
                let pending = *state == ApprovalState::Pending;
                let id_allow = id.clone();
                let id_deny = id.clone();
                div()
                    .border_1()
                    .border_color(if pending { t.accent } else { t.line })
                    .bg(t.surface)
                    .p(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(label(title.clone(), if pending { t.accent } else { t.muted }))
                    .when(!detail.is_empty(), |d| {
                        d.child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(11.5))
                                .text_color(t.fg)
                                .child(detail.clone()),
                        )
                    })
                    .child(if pending {
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id(("allow", ix))
                                    .px(px(10.))
                                    .h(px(22.))
                                    .flex()
                                    .items_center()
                                    .bg(t.accent)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.answer(id_allow.clone(), true, cx)
                                    }))
                                    .child(label("Allow", t.accent_ink)),
                            )
                            .child(
                                div()
                                    .id(("deny", ix))
                                    .px(px(10.))
                                    .h(px(22.))
                                    .flex()
                                    .items_center()
                                    .border_1()
                                    .border_color(t.line_strong)
                                    .cursor_pointer()
                                    .hover(|d| d.bg(t.highlight))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.answer(id_deny.clone(), false, cx)
                                    }))
                                    .child(label("Deny", t.muted)),
                            )
                    } else {
                        div().child(label(
                            if *state == ApprovalState::Allowed { "Allowed" } else { "Denied" },
                            t.faint,
                        ))
                    })
                    .into_any_element()
            }
            Item::Notice(text) => div()
                .font_family(FONT_MONO)
                .text_size(px(11.))
                .text_color(t.faint)
                .child(format!("— {text}"))
                .into_any_element(),
            Item::Error(text) => div()
                .p(px(10.))
                .border_1()
                .border_color(t.red)
                .text_color(t.red)
                .font_family(FONT_MONO)
                .text_size(px(11.5))
                .child(text.clone())
                .into_any_element(),
        };
        div().px(px(22.)).pt(px(if ix == 0 { 18. } else { 12. })).child(body).into_any_element()
    }

    /// Shown while the current provider isn't signed in, or is signing in.
    fn auth_bar(&self, t: &Theme, cx: &App) -> Option<AnyElement> {
        use crate::provider_auth::{
            CancelSignIn, OpenSignInPage, PasteSignInCode, ProviderAuth, sign_in_action,
        };
        let auth = cx.try_global::<ProviderAuth>()?;
        let kind = self.provider;
        let pending = auth.pending_for(kind);
        let status = auth.status(kind);
        if pending.is_none() && !matches!(status, Some(AuthStatus::SignedOut)) {
            return None;
        }
        let message = auth.message.get(&kind).cloned();
        let button = |id: &'static str, text: &'static str, primary: bool, action: Box<dyn gpui::Action>| {
            div()
                .id(id)
                .h(px(20.))
                .px(px(8.))
                .flex()
                .items_center()
                .cursor_pointer()
                .when(primary, |d| d.bg(t.accent))
                .when(!primary, |d| d.border_1().border_color(t.line).hover(|d| d.bg(t.highlight)))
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
            bar = bar
                .child(div().text_color(t.accent).child("●"))
                .child(
                    div()
                        .flex_1()
                        .text_color(t.muted)
                        .child(message.unwrap_or_else(|| "Finish signing in in your browser".into())),
                )
                .when(p.url.is_some(), |d| {
                    d.child(button("auth-open", "Open page", false, Box::new(OpenSignInPage)))
                })
                .when(kind == ProviderKind::Claude, |d| {
                    d.child(button("auth-paste", "Paste code", false, Box::new(PasteSignInCode)))
                })
                .child(button("auth-cancel", "Cancel", false, Box::new(CancelSignIn)));
        } else {
            let text = message
                .filter(|m| m.starts_with("Sign"))
                .unwrap_or_else(|| format!("Not signed in to {}", kind.label()).into());
            bar = bar
                .child(div().text_color(t.red).child("●"))
                .child(div().flex_1().text_color(t.muted).child(text))
                .child(button("auth-sign-in", "Sign in", true, sign_in_action(kind)));
        }
        Some(bar.into_any_element())
    }

    fn footer(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = AppSettings::get(cx);
        let ui = &s.ui;
        let approvals = approval_mode(&s.chat.approvals);
        let composer_focused = self.composer.focus_handle(cx).is_focused(window);
        let busy = self.transcript.busy;
        let can_switch = self.transcript.items.is_empty();
        let usage = self.transcript.last_usage.clone();
        let meter = usage.and_then(|u| {
            let used = u.context_tokens.unwrap_or(u.input_tokens + u.cache_read_tokens + u.cache_write_tokens);
            u.context_window.map(|w| (used, w))
        });
        let elapsed = self.turn_started.map(|s| s.elapsed().as_secs_f32());
        let auth_color = match cx
            .try_global::<crate::provider_auth::ProviderAuth>()
            .and_then(|a| a.status(self.provider))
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
            .children(self.queued.iter().enumerate().map(|(i, q)| {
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
                                if i < this.queued.len() {
                                    this.queued.remove(i);
                                }
                                cx.notify();
                            }))
                            .child("✕"),
                    )
            }))
            .child(
                div()
                    .px(px(12.))
                    .py(px(10.))
                    .font_family(FONT_SANS)
                    .text_size(px(ui.font_size))
                    .line_height(px(ui.font_size + 7.))
                    .text_color(t.fg)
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
                                d.cursor_pointer()
                                    .hover(|d| d.bg(t.highlight))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.cycle_provider(&CycleProvider, window, cx)
                                    }))
                            })
                            .child(div().text_color(auth_color).child("●"))
                            .child(label(self.provider.label(), t.fg))
                            .when(can_switch, |d| d.child(div().text_color(t.faint).child("⇄"))),
                    )
                    .child(
                        div()
                            .h_full()
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .border_r_1()
                            .border_color(t.line)
                            .child(label(
                                match approvals {
                                    ApprovalMode::Ask => "Ask",
                                    ApprovalMode::AutoEdits => "Auto edits",
                                    ApprovalMode::Bypass => "Bypass",
                                },
                                if approvals == ApprovalMode::Bypass { t.red } else { t.muted },
                            )),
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
                                div()
                                    .w(px(40.))
                                    .h(px(4.))
                                    .bg(t.highlight)
                                    .child(
                                        div()
                                            .h_full()
                                            .w(px((pct as f32 / 100.) * 40.))
                                            .bg(if pct > 85. { t.red } else { t.accent }),
                                    ),
                            )
                            .child(format!("{} / {}", fmt_tokens(used), fmt_tokens(window)))
                    }))
                    .when(self.transcript.total_cost_usd > 0., |d| {
                        d.child(
                            div()
                                .px(px(6.))
                                .text_color(t.faint)
                                .child(format!("${:.3}", self.transcript.total_cost_usd)),
                        )
                    })
                    .child(div().flex_1())
                    .children(elapsed.map(|e| {
                        div()
                            .px(px(10.))
                            .flex()
                            .gap(px(6.))
                            .text_color(t.muted)
                            .child(div().text_color(t.accent).child(format!("[{:02}:{:04.1}]", (e / 60.) as u32, e % 60.)))
                            .child("WORKING")
                    }))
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
                            .on_click(cx.listener(|this, _, window, cx| this.stop_turn(&StopTurn, window, cx)))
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
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx)))
                            .child(label("Send", t.accent_ink))
                    }),
            )
    }
}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let keys = window.keystroke_text_for(&FocusChat, cx);
        let empty = self.transcript.items.is_empty();
        let title: SharedString = self.transcript.title().unwrap_or_else(|| "Chat".into()).into();
        div()
            .key_context("Chat")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::stop_turn))
            .on_action(cx.listener(Self::cycle_provider))
            .size_full()
            .flex()
            .flex_col()
            .child(panel_header(&t, "01", &title, Some(keycap(&t, keys))))
            .child(if empty {
                div()
                    .flex_1()
                    .p(px(22.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .font_family(FONT_MONO)
                            .text_size(px(11.5))
                            .text_color(t.muted)
                            .child(div().text_color(t.accent).child("[00:00.0]"))
                            .child(format!("READY · {}", self.provider.label().to_uppercase()))
                            .child(div().w(px(7.)).h(px(13.)).bg(t.accent)),
                    )
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(11.))
                            .text_color(t.faint)
                            .child(format!("{}", self.cwd.display())),
                    )
                    .into_any_element()
            } else {
                list(self.list.clone(), cx.processor(|this, ix: usize, window, cx| this.render_item(ix, window, cx)))
                    .flex_1()
                    .pb(px(16.))
                    .into_any_element()
            })
            .child(self.footer(&t, window, cx))
            .on_mouse_down(MouseButton::Left, |_, _, _| {})
    }
}
