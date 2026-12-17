//! Per-chat state: what a chat keeps while it's shown or parked, the
//! messages held while its worktree is prepared, and the notifications
//! its events call for.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::Task;
use sai_chat::{ApprovalMode, ChatEvent, Item, ProviderKind, Session, Transcript, log::ChatLog};

use crate::notifications;

use super::comments::{Comment, Draft};

/// A canvas task the user ticked since the last message:
/// (canvas, task, state before, state now).
type CanvasUpdate = (String, String, bool, bool);

/// `Comment::sent_in` for comments that went with an injected message the
/// agent hasn't taken in yet (it isn't an item until then).
pub(super) const WITH_INJECTED: usize = usize::MAX;

/// What sending does while the agent works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BusySend {
    /// Send it after the turn.
    Queue,
    /// Into the running turn, read at the agent's next step (queues where
    /// the provider can't).
    Inject,
    /// Stop the turn and send it first.
    Interrupt,
}

impl BusySend {
    /// Per `chat.send_while_busy`; `alt` (ctrl/cmd-enter) is the most
    /// useful other one: interrupt, or inject when Enter interrupts.
    pub(super) fn for_setting(setting: &str, alt: bool) -> Self {
        match (setting, alt) {
            ("queue", false) => Self::Queue,
            ("interrupt", false) => Self::Interrupt,
            ("interrupt", true) => Self::Inject,
            (_, true) => Self::Interrupt,
            _ => Self::Inject,
        }
    }

    /// For the key hints: "queues", "injects", "interrupts".
    pub(super) fn verb(self, provider: ProviderKind) -> &'static str {
        match self {
            Self::Inject if provider.can_inject() => "injects",
            Self::Queue | Self::Inject => "queues",
            Self::Interrupt => "interrupts",
        }
    }
}

/// The approval id of a sai-rs tool call, which is allowed without asking:
/// those tools only draw tabs and write canvases.
pub(super) fn auto_allowed(ev: &ChatEvent) -> Option<&str> {
    match ev {
        ChatEvent::Approval { id, tool, .. } if tool.starts_with("mcp__sai-rs__") => Some(id),
        _ => None,
    }
}

/// Everything that belongs to one chat rather than to the pane. The shown
/// chat's lives in `ChatView::chat`. A chat switched away from keeps its
/// state in `ChatView::parked` while its agent is still working (it keeps
/// running and logging until the turn and any background work end) or
/// while it holds unsent work (composer text, comments, canvas ticks).
/// Otherwise it's dropped: the log on disk has everything, and reopening
/// resumes the provider session.
pub(super) struct ChatState {
    pub(super) chat_id: String,
    pub(super) provider: ProviderKind,
    /// The user chose this chat's provider (don't switch it for them).
    pub(super) provider_pinned: bool,
    pub(super) transcript: Transcript,
    pub(super) session: Option<Box<dyn Session>>,
    /// Forwards the session's events to the view.
    pub(super) events: Option<Task<()>>,
    pub(super) log: Option<ChatLog>,
    pub(super) log_path: Option<PathBuf>,
    /// The first failure to write the chat log, shown until the chat closes.
    pub(super) log_error: Option<String>,
    /// The main project root (what the chat log records as its project).
    pub(super) project: PathBuf,
    /// Where the agent runs: the chat's worktree, or `project`.
    pub(super) cwd: PathBuf,
    /// Approval mode the running session uses.
    pub(super) session_mode: ApprovalMode,
    pub(super) turn_started: Option<Instant>,
    /// How long the last finished turn took ("✻ Worked for 12s").
    pub(super) last_turn: Option<Duration>,
    /// Messages typed while a turn was running; sent in order afterwards.
    pub(super) queued: Vec<String>,
    /// Comments on the agent's output, pending or already sent.
    pub(super) comments: Vec<Comment>,
    /// Files and images to send with the next message.
    pub(super) attachments: Vec<sai_chat::attachments::Attachment>,
    /// Canvas tasks the user ticked since the last message.
    pub(super) canvas_updates: Vec<CanvasUpdate>,
    /// The comment being written, if any.
    pub(super) draft: Option<Draft>,
    /// The composer's text while the chat is out of view.
    pub(super) composer: String,
    pub(super) expanded: HashSet<usize>,
    /// Open activity runs, by their first item (apart from `expanded`,
    /// which is that same item's own output).
    pub(super) open_runs: HashSet<usize>,
    /// Options picked on pending questions: question id → per question.
    pub(super) picks: HashMap<String, Vec<Vec<usize>>>,
    /// Background work just ended between turns; Claude reports on it in a
    /// turn of its own, so a parked agent must live until that turn is done.
    report_due: bool,
    /// Said once that this provider can't take messages mid-turn.
    pub(super) inject_noticed: bool,
}

impl ChatState {
    pub(super) fn new(provider: ProviderKind, project: PathBuf) -> Self {
        Self {
            chat_id: uuid::Uuid::new_v4().to_string(),
            provider,
            provider_pinned: false,
            transcript: Transcript::default(),
            session: None,
            events: None,
            log: None,
            log_path: None,
            log_error: None,
            cwd: project.clone(),
            project,
            session_mode: ApprovalMode::Ask,
            turn_started: None,
            last_turn: None,
            queued: Vec::new(),
            comments: Vec::new(),
            attachments: Vec::new(),
            canvas_updates: Vec::new(),
            draft: None,
            composer: String::new(),
            expanded: HashSet::new(),
            open_runs: HashSet::new(),
            picks: HashMap::new(),
            report_due: false,
            inject_noticed: false,
        }
    }

    /// Still has something to do or show (worth keeping the agent alive).
    pub(super) fn live(&self) -> bool {
        self.session.is_some()
            && (self.transcript.working() || self.report_due || !self.queued.is_empty())
    }

    /// Holds work the user hasn't sent yet (worth keeping out of view).
    pub(super) fn has_unsent(&self) -> bool {
        !self.composer.trim().is_empty()
            || self.comments.iter().any(|c| c.sent_in.is_none())
            || !self.canvas_updates.is_empty()
            || self.draft.is_some()
    }

    /// End the agent process (the transcript and unsent work stay; injected
    /// and queued messages go back to the composer).
    pub(super) fn stop_session(&mut self) {
        let mut unsent = std::mem::take(&mut self.transcript.injected);
        unsent.append(&mut self.queued);
        self.restore_unsent(unsent);
        self.session = None;
        self.events = None;
        self.turn_started = None;
        self.last_turn = None;
        self.report_due = false;
    }

    /// An injected message the agent didn't take, as typed: its comments
    /// are pending again (they go with the next message).
    pub(super) fn uninject(&mut self, text: &str) -> String {
        let (sent, rest) = sai_chat::comments::split(text);
        if sent.is_empty() {
            return text.to_string();
        }
        for c in &mut self.comments {
            if c.sent_in == Some(WITH_INJECTED) {
                c.sent_in = None;
            }
        }
        rest.trim_start().to_string()
    }

    /// Ahead of applying `ev`: comments sent with an injected message point
    /// at it once it becomes an item.
    pub(super) fn before_apply(&mut self, ev: &ChatEvent) {
        let landing = match ev {
            ChatEvent::InjectDelivered { text } => self.transcript.injected.contains(text),
            ChatEvent::User { .. } => true,
            _ => false,
        };
        if landing {
            let at = self.transcript.items.len();
            for c in &mut self.comments {
                if c.sent_in == Some(WITH_INJECTED) {
                    c.sent_in = Some(at);
                }
            }
        }
    }

    /// Messages the running turn refused, first in the queue, as typed.
    pub(super) fn requeue_refused(&mut self, events: &[ChatEvent]) {
        let refused: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                ChatEvent::InjectFailed { text } => Some(text.clone()),
                _ => None,
            })
            .collect();
        for (i, text) in refused.iter().enumerate() {
            let text = self.uninject(text);
            self.queued.insert(i, text);
        }
    }

    /// Put messages that couldn't be sent back ahead of the composer text.
    pub(super) fn restore_unsent(&mut self, texts: Vec<String>) {
        // Attachment lines go back to being chips, sent comments to cards.
        let texts: Vec<String> = texts
            .into_iter()
            .map(|t| {
                let t = self.uninject(&t);
                let (text, atts) = sai_chat::attachments::split(&t);
                for a in atts {
                    if !self.attachments.iter().any(|b| b.path == a.path) {
                        self.attachments.push(a);
                    }
                }
                text
            })
            .filter(|t| !t.trim().is_empty())
            .collect();
        if texts.is_empty() {
            return;
        }
        let mut all = texts.join("\n\n");
        if !self.composer.trim().is_empty() {
            all.push_str("\n\n");
            all.push_str(&self.composer);
        }
        self.composer = all;
    }

    /// Apply events while out of view: log them, auto-allow sai-rs tools,
    /// and send queued messages once a turn ends. Messages that can't go
    /// out any more go back to the chat's composer.
    pub(super) fn on_events(&mut self, events: Vec<ChatEvent>) {
        for ev in &events {
            if let Some(id) = auto_allowed(ev) {
                if let Some(s) = self.session.as_mut()
                    && s.respond(id, true).is_ok()
                {
                    self.record(&ChatEvent::ApprovalAnswered {
                        id: id.to_string(),
                        allow: true,
                    });
                }
                continue;
            }
            match ev {
                ChatEvent::Exited { .. } => {
                    self.session = None;
                    self.events = None;
                    self.report_due = false;
                }
                ChatEvent::BackgroundTasks { tasks }
                    if tasks.is_empty()
                        && !self.transcript.background.is_empty()
                        && !self.transcript.busy =>
                {
                    self.report_due = true;
                }
                ChatEvent::TurnDone { .. } => self.report_due = false,
                _ => {}
            }
            self.record(ev);
        }
        self.requeue_refused(&events);
        if self.session.is_none() && !self.transcript.injected.is_empty() {
            let lost = std::mem::take(&mut self.transcript.injected);
            self.unsent_notice(lost, "injected");
        }
        if self.transcript.busy && self.turn_started.is_none() {
            // A turn the agent started by itself.
            self.turn_started = Some(Instant::now());
        }
        if !self.transcript.busy {
            self.turn_started = None;
            if !self.queued.is_empty() {
                let next = self.queued.remove(0);
                let sent = self.session.as_mut().is_some_and(|s| s.send(&next).is_ok());
                if sent {
                    self.record(&ChatEvent::User { text: next });
                    self.turn_started = Some(Instant::now());
                } else {
                    let mut unsent = vec![next];
                    unsent.append(&mut self.queued);
                    self.unsent_notice(unsent, "queued");
                }
            }
        }
    }

    /// Queued or injected (`kind`) messages the agent will never get: back
    /// to the composer, with a line in the chat saying so.
    fn unsent_notice(&mut self, unsent: Vec<String>, kind: &str) {
        let n = unsent.iter().filter(|t| !t.trim().is_empty()).count();
        if n == 0 {
            return;
        }
        let what = if n == 1 {
            format!(
                "{} {kind} message wasn't sent",
                if kind == "injected" { "An" } else { "A" }
            )
        } else {
            format!("{n} {kind} messages weren't sent")
        };
        let back = if n == 1 { "it's" } else { "they're" };
        self.record(&ChatEvent::Notice {
            text: format!("{what}; {back} back in the message box."),
        });
        self.restore_unsent(unsent);
    }

    fn record(&mut self, ev: &ChatEvent) {
        self.before_apply(ev);
        self.log_event(ev);
        self.transcript.apply(ev);
    }

    /// Write `ev` to the chat log, remembering the first failure.
    pub(super) fn log_event(&mut self, ev: &ChatEvent) {
        if let Some(log) = self.log.as_mut()
            && let Err(e) = log.record(ev)
            && self.log_error.is_none()
        {
            self.log_error = Some(e.to_string());
        }
    }
}

/// The desktop notification a batch of events calls for, if any: a chat
/// needs the user, or its turn ended (not when the user stopped it, nor
/// when a queued message goes out next).
pub(super) fn notification_for(
    events: &[ChatEvent],
    t: &Transcript,
    more_queued: bool,
) -> Option<(notifications::Kind, String)> {
    use notifications::Kind;
    let needs = events.iter().rev().find_map(|ev| match ev {
        ChatEvent::Approval { title, .. } if auto_allowed(ev).is_none() => Some(title.clone()),
        ChatEvent::Question { questions, .. } => Some(
            questions
                .first()
                .map(|q| q.question.clone())
                .unwrap_or_default(),
        ),
        _ => None,
    });
    if let Some(m) = needs {
        return Some((Kind::NeedsYou, m));
    }
    let exited = events.iter().any(|e| matches!(e, ChatEvent::Exited { .. }));
    let ended = exited
        || events
            .iter()
            .any(|e| matches!(e, ChatEvent::TurnDone { .. }));
    if !ended || t.busy || t.turn_stopped || more_queued {
        return None;
    }
    let first_line = |m: &str| m.lines().next().unwrap_or("").chars().take(120).collect();
    let error = events.iter().find_map(|e| match e {
        ChatEvent::Error { message } => Some(first_line(message)),
        _ => None,
    });
    let crashed = || match t.items.last() {
        Some(Item::Error(m)) if exited => Some(first_line(m)),
        _ => None,
    };
    Some(match error.or_else(crashed) {
        Some(m) => (Kind::Failed, m),
        None => (Kind::Done, String::new()),
    })
}

/// Messages held per chat while its worktree is being created. A chat in
/// `pending` has a prepare in flight; there is never more than one. A
/// prepare that finished while the user was on another chat leaves its
/// messages in `ready`, sent when that chat is opened again.
#[derive(Default)]
pub(super) struct Held {
    pending: HashMap<String, Vec<String>>,
    ready: HashMap<String, Ready>,
}

/// Held messages whose worktree prepare is over.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Ready {
    pub(super) texts: Vec<String>,
    /// The worktree couldn't be made: send in the project folder without
    /// trying again.
    pub(super) failed: bool,
}

impl Held {
    pub(super) fn preparing(&self, chat_id: &str) -> bool {
        self.pending.contains_key(chat_id)
    }

    /// Hold `text` for `chat_id`. True when no prepare is in flight for it
    /// yet (the caller starts one). An empty text (send comments) after
    /// another adds nothing: the comments ride along with the first send.
    pub(super) fn hold(&mut self, chat_id: &str, text: String) -> bool {
        match self.pending.get_mut(chat_id) {
            Some(held) => {
                if !text.is_empty() || held.is_empty() {
                    held.push(text);
                }
                false
            }
            None => {
                self.pending.insert(chat_id.to_string(), vec![text]);
                true
            }
        }
    }

    /// The prepare for `chat_id` finished: its held messages, in order.
    pub(super) fn finish(&mut self, chat_id: &str) -> Vec<String> {
        self.pending.remove(chat_id).unwrap_or_default()
    }

    /// The prepare finished while the user was elsewhere: keep its
    /// messages for when the chat is opened again. False if there were none.
    pub(super) fn finish_away(&mut self, chat_id: &str, failed: bool) -> bool {
        let texts = self.finish(chat_id);
        if texts.is_empty() {
            return false;
        }
        let r = self.ready.entry(chat_id.to_string()).or_default();
        r.texts.extend(texts);
        r.failed |= failed;
        true
    }

    /// Messages waiting for `chat_id` to be opened (each handed out once).
    pub(super) fn take_ready(&mut self, chat_id: &str) -> Option<Ready> {
        self.ready.remove(chat_id)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{Arc, Mutex},
    };

    use super::*;

    /// Records what the chat asked the agent to do.
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Vec<String>>>);

    impl Session for Fake {
        fn send(&mut self, text: &str) -> io::Result<()> {
            self.0.lock().unwrap().push(format!("send {text}"));
            Ok(())
        }
        fn interrupt(&mut self) {}
        fn respond(&mut self, id: &str, allow: bool) -> io::Result<()> {
            self.0.lock().unwrap().push(format!("respond {id} {allow}"));
            Ok(())
        }
    }

    fn parked(fake: &Fake) -> ChatState {
        let mut p = ChatState::new(ProviderKind::Claude, PathBuf::new());
        p.transcript.apply(&ChatEvent::User { text: "go".into() });
        p.session = Some(Box::new(fake.clone()));
        p.turn_started = Some(Instant::now());
        p
    }

    fn done() -> ChatEvent {
        ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        }
    }

    #[test]
    fn background_chat_keeps_running_until_turn_ends() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        assert!(p.live());
        p.on_events(vec![ChatEvent::TextDelta { text: "hi".into() }]);
        assert!(p.live());
        p.on_events(vec![done()]);
        assert!(!p.live());
    }

    /// Background work keeps a parked agent alive past its turn, and
    /// until Claude's own report on it is done.
    #[test]
    fn background_chat_waits_for_background_work_and_its_report() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        let task = sai_chat::BackgroundTask {
            id: "b1".into(),
            kind: "local_bash".into(),
            description: "sleep".into(),
            tool_id: None,
        };
        p.on_events(vec![
            ChatEvent::BackgroundTasks { tasks: vec![task] },
            done(),
        ]);
        assert!(p.live(), "the background shell still runs");
        p.on_events(vec![ChatEvent::BackgroundTasks { tasks: vec![] }]);
        assert!(p.live(), "Claude reports on it next");
        p.on_events(vec![ChatEvent::TurnStarted]);
        assert!(p.turn_started.is_some());
        p.on_events(vec![
            ChatEvent::Text {
                text: "done".into(),
            },
            done(),
        ]);
        assert!(!p.live());
    }

    #[test]
    fn background_chat_sends_queued_messages() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["next".into()];
        p.on_events(vec![done()]);
        assert_eq!(*fake.0.lock().unwrap(), ["send next"]);
        assert!(p.live(), "the queued message started a new turn");
        p.on_events(vec![done()]);
        assert!(!p.live());
    }

    #[test]
    fn held_messages_start_one_prepare_and_keep_order() {
        let mut h = Held::default();
        assert!(!h.preparing("a"));
        assert!(
            h.hold("a", "one".into()),
            "first message starts the prepare"
        );
        assert!(h.preparing("a"));
        // Away and back (or a second send path): no second prepare.
        assert!(!h.hold("a", "two".into()));
        assert!(h.hold("b", "other".into()), "other chats are independent");
        assert!(!h.hold("a", "three".into()));
        assert_eq!(h.finish("a"), ["one", "two", "three"]);
        assert!(!h.preparing("a"));
        assert!(h.preparing("b"));
        assert!(h.finish("a").is_empty());
    }

    #[test]
    fn held_send_comments_never_replaces_messages() {
        let mut h = Held::default();
        h.hold("a", "msg".into());
        assert!(!h.hold("a", String::new()));
        assert_eq!(h.finish("a"), ["msg"], "comments ride along with msg");
        h.hold("a", String::new());
        h.hold("a", "later".into());
        assert_eq!(h.finish("a"), ["", "later"]);
    }

    #[test]
    fn held_messages_wait_for_reopen_when_user_switched_away() {
        let mut h = Held::default();
        h.hold("a", "one".into());
        h.hold("a", "two".into());
        assert!(h.finish_away("a", false), "kept, not dropped");
        assert!(!h.preparing("a"));
        assert!(h.take_ready("b").is_none());
        assert_eq!(
            h.take_ready("a"),
            Some(Ready {
                texts: vec!["one".into(), "two".into()],
                failed: false,
            })
        );
        assert!(h.take_ready("a").is_none(), "sent exactly once");
    }

    #[test]
    fn held_messages_after_failure_are_ready_and_marked() {
        let mut h = Held::default();
        assert!(!h.finish_away("a", true), "nothing held, nothing kept");
        h.hold("a", "one".into());
        assert!(h.finish_away("a", true));
        let r = h.take_ready("a").unwrap();
        assert_eq!(r.texts, ["one"]);
        assert!(r.failed);
    }

    #[test]
    fn background_chat_allows_sai_rs_tools() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.on_events(vec![ChatEvent::Approval {
            id: "a1".into(),
            title: String::new(),
            detail: String::new(),
            tool: "mcp__sai-rs__canvas_write".into(),
        }]);
        assert_eq!(*fake.0.lock().unwrap(), ["respond a1 true"]);
    }

    #[test]
    fn background_chat_keeps_queued_messages_when_the_agent_exits() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["one".into(), "two".into()];
        p.composer = "typed".into();
        p.on_events(vec![ChatEvent::Exited {
            code: Some(1),
            stderr_tail: String::new(),
        }]);
        assert!(fake.0.lock().unwrap().is_empty(), "nothing sent");
        assert!(!p.live());
        assert!(p.queued.is_empty());
        assert_eq!(p.composer, "one\n\ntwo\n\ntyped");
        assert!(p.has_unsent(), "kept until reopened");
        assert!(matches!(
            p.transcript.items.last(),
            Some(Item::Notice(n)) if n.starts_with("2 queued messages")
        ));
    }

    #[test]
    fn unsent_work_is_per_chat() {
        let mut c = ChatState::new(ProviderKind::Claude, PathBuf::new());
        assert!(!c.has_unsent());
        c.composer = "  ".into();
        assert!(!c.has_unsent(), "whitespace isn't work");
        c.canvas_updates.push(("c".into(), "t".into(), false, true));
        assert!(c.has_unsent());
        c.canvas_updates.clear();
        c.restore_unsent(vec![String::new(), "msg".into()]);
        assert_eq!(c.composer, "msg");
        assert!(c.has_unsent());
    }

    #[test]
    fn auto_allow_is_only_for_sai_rs_tools() {
        let ev = |tool: &str| ChatEvent::Approval {
            id: "a".into(),
            title: String::new(),
            detail: String::new(),
            tool: tool.into(),
        };
        assert_eq!(auto_allowed(&ev("mcp__sai-rs__notify")), Some("a"));
        assert_eq!(auto_allowed(&ev("Bash")), None);
        assert_eq!(auto_allowed(&ev("mcp__other__sai-rs")), None);
    }

    #[test]
    fn notifications_for_turn_ends_and_requests() {
        use notifications::Kind;
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        let ask = ChatEvent::Approval {
            id: "a".into(),
            title: "Allow Bash?".into(),
            detail: String::new(),
            tool: "Bash".into(),
        };
        assert_eq!(
            notification_for(std::slice::from_ref(&ask), &t, false),
            Some((Kind::NeedsYou, "Allow Bash?".into()))
        );
        let sai = ChatEvent::Approval {
            id: "b".into(),
            title: String::new(),
            detail: String::new(),
            tool: "mcp__sai-rs__notify".into(),
        };
        assert_eq!(notification_for(&[sai], &t, false), None, "auto-allowed");
        assert_eq!(notification_for(&[], &t, false), None);
        t.apply(&done());
        assert_eq!(
            notification_for(&[done()], &t, false),
            Some((Kind::Done, String::new()))
        );
        assert_eq!(notification_for(&[done()], &t, true), None, "queued next");
        let err = ChatEvent::Error {
            message: "Rate limited\nmore".into(),
        };
        assert_eq!(
            notification_for(&[err, done()], &t, false),
            Some((Kind::Failed, "Rate limited".into()))
        );
        // A turn the user stopped stays quiet.
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.stop_requested = true;
        t.apply(&done());
        assert_eq!(notification_for(&[done()], &t, false), None);
        // A crash reads as a failure.
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        let killed = ChatEvent::Exited {
            code: None,
            stderr_tail: String::new(),
        };
        t.apply(&killed);
        assert!(matches!(
            notification_for(&[killed], &t, false),
            Some((Kind::Failed, m)) if m.contains("signal")
        ));
    }

    #[test]
    fn enter_and_ctrl_enter_while_busy() {
        use BusySend::*;
        let f = BusySend::for_setting;
        assert_eq!((f("queue", false), f("queue", true)), (Queue, Interrupt));
        assert_eq!((f("inject", false), f("inject", true)), (Inject, Interrupt));
        assert_eq!(
            (f("interrupt", false), f("interrupt", true)),
            (Interrupt, Inject)
        );
        assert_eq!(Inject.verb(ProviderKind::Claude), "injects");
        assert_eq!(Inject.verb(ProviderKind::Codex), "injects");
        assert_eq!(Inject.verb(ProviderKind::Antigravity), "queues");
    }

    /// Codex refused a steer out of view: it goes out next, as typed, and
    /// its comments are pending again.
    #[test]
    fn background_chat_sends_a_refused_inject_next() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        let text = sai_chat::comments::compose(
            &[sai_chat::comments::Sent {
                quote: "q".into(),
                text: "c".into(),
            }],
            "also this",
        );
        p.comments
            .push(Comment::sent("q", "c", Some(WITH_INJECTED)));
        p.queued = vec!["later".into()];
        p.on_events(vec![ChatEvent::Injected { text: text.clone() }]);
        p.on_events(vec![ChatEvent::InjectFailed { text }, done()]);
        assert_eq!(*fake.0.lock().unwrap(), ["send also this"]);
        assert_eq!(p.queued, ["later"]);
        assert_eq!(p.comments[0].sent_in, None);
        assert!(p.live());
    }

    /// Claude ends its turn before reading the injected message, then
    /// answers it in a turn of its own: the queue waits for that one.
    #[test]
    fn background_chat_waits_for_an_injected_message_before_its_queue() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["later".into()];
        p.on_events(vec![ChatEvent::Injected {
            text: "more".into(),
        }]);
        p.on_events(vec![done()]);
        assert!(fake.0.lock().unwrap().is_empty(), "the turn isn't over");
        assert!(p.live());
        p.on_events(vec![
            ChatEvent::TurnStarted,
            ChatEvent::InjectDelivered {
                text: "more".into(),
            },
        ]);
        p.on_events(vec![done()]);
        assert_eq!(*fake.0.lock().unwrap(), ["send later"]);
    }

    #[test]
    fn background_chat_keeps_injected_messages_when_the_agent_exits() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.on_events(vec![ChatEvent::Injected {
            text: "more".into(),
        }]);
        p.on_events(vec![ChatEvent::Exited {
            code: Some(1),
            stderr_tail: String::new(),
        }]);
        assert!(p.transcript.injected.is_empty());
        assert_eq!(p.composer, "more");
        assert!(matches!(
            p.transcript.items.last(),
            Some(Item::Notice(n)) if n.starts_with("An injected message")
        ));
    }

    /// Comments sent with an injected message point at it once it lands.
    #[test]
    fn injected_comments_follow_their_message() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.comments
            .push(Comment::sent("q", "c", Some(WITH_INJECTED)));
        p.on_events(vec![ChatEvent::Injected { text: "x".into() }]);
        p.on_events(vec![ChatEvent::TextDelta { text: "hi".into() }]);
        let at = p.transcript.items.len();
        p.on_events(vec![ChatEvent::InjectDelivered { text: "x".into() }]);
        assert_eq!(p.comments[0].sent_in, Some(at));
        assert_eq!(p.transcript.items[at], Item::User("x".into()));
    }

    #[test]
    fn stopping_a_chat_returns_injected_messages_first() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.transcript
            .apply(&ChatEvent::Injected { text: "now".into() });
        p.queued = vec!["later".into()];
        p.stop_session();
        assert_eq!(p.composer, "now\n\nlater");
    }

    #[test]
    fn stopping_a_chat_out_of_view_keeps_its_queue() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["later".into()];
        p.stop_session();
        assert!(p.session.is_none());
        assert_eq!(p.composer, "later");
        assert!(p.has_unsent());
    }
}
