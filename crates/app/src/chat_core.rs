//! What belongs to a chat's agent rather than to a view of it: the provider
//! session, the transcript, the log and the messages queued for the agent.
//! Cores live in a [`crate::project_model::ProjectModel`], so a chat keeps
//! running with no window showing it.

use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::Task;
use sai_chat::{
    ApprovalMode, ChatEvent, Item, ProviderKind, Session, Transcript,
    log::{self, ChatLog},
};

use crate::{chat_view::ChatStatus, notifications};

/// `chat.approvals` as an approval mode.
pub(crate) fn approval_mode(s: &str) -> ApprovalMode {
    match s {
        "auto-edits" | "auto_edits" | "acceptEdits" => ApprovalMode::AutoEdits,
        "bypass" | "yolo" => ApprovalMode::Bypass,
        _ => ApprovalMode::Ask,
    }
}

/// An approval mode as [`approval_mode`] reads it.
pub(crate) fn approval_id(m: ApprovalMode) -> &'static str {
    match m {
        ApprovalMode::Ask => "ask",
        ApprovalMode::AutoEdits => "auto-edits",
        ApprovalMode::Bypass => "bypass",
    }
}

/// What another computer's agent asked for, never looser than this
/// desktop's default.
pub(crate) fn capped_mode(asked: Option<ApprovalMode>, default: ApprovalMode) -> ApprovalMode {
    let rank = |m| match m {
        ApprovalMode::Ask => 0,
        ApprovalMode::AutoEdits => 1,
        ApprovalMode::Bypass => 2,
    };
    match asked {
        Some(a) if rank(a) < rank(default) => a,
        _ => default,
    }
}

/// Whether a chat was started by an agent on a paired computer.
pub(crate) fn from_agent(origin: Option<&str>) -> bool {
    origin.is_some_and(|o| o.ends_with(" · agent"))
}

/// The approval id of a sai-rs tool call, which is allowed without asking:
/// those tools only draw tabs and write canvases.
pub(crate) fn auto_allowed(ev: &ChatEvent) -> Option<&str> {
    match ev {
        ChatEvent::Approval { id, tool, .. } if tool.starts_with("mcp__sai-rs__") => Some(id),
        _ => None,
    }
}

/// A chat's title: its summarized one, else its first message.
pub(crate) fn title_of(chat_id: &str, transcript: &Transcript) -> String {
    sai_chat::title::read(&log::chats_dir(), chat_id)
        .or_else(|| transcript.title())
        .unwrap_or_default()
}

/// The desktop notification a batch of events calls for, if any: a chat
/// needs the user, or its turn ended (not when the user stopped it, nor
/// when a queued message goes out next).
pub(crate) fn notification_for(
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

/// How many views hold a chat, and how many show it.
#[derive(Default)]
pub(crate) struct Holds {
    leases: Cell<usize>,
    shown: Cell<usize>,
}

impl Holds {
    pub(crate) fn held(&self) -> bool {
        self.leases.get() > 0
    }

    pub(crate) fn shown(&self) -> bool {
        self.shown.get() > 0
    }

    /// How many leases hold the chat.
    pub(crate) fn leases(&self) -> usize {
        self.leases.get()
    }
}

/// A hold on a chat: while one exists, the chat's core stays in its
/// [`crate::project_model::ProjectModel`] and its agent keeps running.
/// Holders are the desktop's chat panes and (with sai link) remote
/// clients; when the last one lets go and calls `release`, the agent
/// stops. A view that shows the chat says so ([`ChatLease::set_shown`]):
/// it then sends the queue and handles messages the agent didn't take
/// itself. A holder that never sets it (a remote client) leaves that to
/// the model.
pub struct ChatLease {
    holds: Rc<Holds>,
    shown: Cell<bool>,
}

impl ChatLease {
    pub(crate) fn new(holds: Rc<Holds>) -> Self {
        holds.leases.set(holds.leases.get() + 1);
        Self {
            holds,
            shown: Cell::new(false),
        }
    }

    pub(crate) fn set_shown(&self, shown: bool) {
        if self.shown.replace(shown) != shown {
            let n = self.holds.shown.get();
            self.holds
                .shown
                .set(if shown { n + 1 } else { n.saturating_sub(1) });
        }
    }
}

impl Drop for ChatLease {
    fn drop(&mut self) {
        self.set_shown(false);
        let n = self.holds.leases.get();
        self.holds.leases.set(n.saturating_sub(1));
    }
}

/// What the core did that the view holding the chat's [`ChatState`] must
/// apply to it (comments and the composer are the view's).
///
/// [`ChatState`]: crate::chat_view
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Handoff {
    /// A message landed as this item: comments sent with an injected
    /// message point at it.
    pub(crate) landed: Option<usize>,
    /// An injected message went back to being typed: its comments are
    /// pending again.
    pub(crate) comments_unsent: bool,
    /// Messages the agent will never get, as sent, oldest first: back to
    /// the composer.
    pub(crate) unsent: Vec<String>,
}

pub struct ChatCore {
    pub(crate) chat_id: String,
    pub(crate) provider: ProviderKind,
    /// The user chose this chat's provider (don't switch it for them).
    pub(crate) provider_pinned: bool,
    pub(crate) transcript: Transcript,
    pub(crate) session: Option<Box<dyn Session>>,
    /// Forwards the session's events to the project model.
    pub(crate) events: Option<Task<()>>,
    pub(crate) log: Option<ChatLog>,
    pub(crate) log_path: Option<PathBuf>,
    /// The first failure to write the chat log, shown until the chat closes.
    pub(crate) log_error: Option<String>,
    /// The main project root (what the chat log records as its project).
    pub(crate) project: PathBuf,
    /// Where the agent runs: the chat's worktree, or `project`.
    pub(crate) cwd: PathBuf,
    /// Approval mode the running session uses.
    pub(crate) session_mode: ApprovalMode,
    pub(crate) turn_started: Option<Instant>,
    /// How long the last finished turn took ("✻ Worked for 12s").
    pub(crate) last_turn: Option<Duration>,
    /// Messages typed while a turn was running; sent in order afterwards.
    pub(crate) queued: Vec<String>,
    /// Asked to pause for a restart: queued messages wait.
    pub(crate) pausing: bool,
    /// Background work just ended between turns; Claude reports on it in a
    /// turn of its own, so the agent must live until that turn is done.
    pub(crate) report_due: bool,
    /// Said once that this provider can't take messages mid-turn.
    pub(crate) inject_noticed: bool,
    /// The device the chat was started from, when not this desktop
    /// (written to the log's header).
    pub(crate) origin: Option<String>,
    pub(crate) holds: Rc<Holds>,
    pub(crate) handoff: Handoff,
    /// Events applied to the transcript since the model last told its
    /// subscribers, in order: folded into a fresh transcript they give
    /// this one.
    pub(crate) applied: Vec<ChatEvent>,
    /// The transcript changed outside `applied` (a non-event change):
    /// subscribers must take a fresh copy of the chat.
    pub(crate) reset_due: bool,
    /// When the chat was started, seconds since the Unix epoch.
    pub(crate) created: u64,
    /// This chat's approval mode, set by a remote client; `None` follows
    /// the `chat.approvals` setting.
    pub(crate) approvals: Option<ApprovalMode>,
    /// Model this chat's agent runs, instead of the provider's setting
    /// (an agent on another desktop asked for one).
    pub(crate) model: Option<String>,
}

impl ChatCore {
    pub(crate) fn new(chat_id: String, provider: ProviderKind, project: PathBuf) -> Self {
        Self {
            chat_id,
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
            pausing: false,
            report_due: false,
            inject_noticed: false,
            origin: None,
            holds: Rc::default(),
            handoff: Handoff::default(),
            applied: Vec::new(),
            reset_due: false,
            created: log::now_secs(),
            approvals: None,
            model: None,
        }
    }

    /// Still has something to do or show (worth keeping the agent alive).
    pub(crate) fn live(&self) -> bool {
        self.session.is_some()
            && (self.transcript.working() || self.report_due || !self.queued.is_empty())
    }

    /// What the chat is doing, for the chat list (`Complete` is a view's).
    pub(crate) fn status(&self) -> Option<ChatStatus> {
        let t = &self.transcript;
        if t.waiting_on_user() {
            Some(ChatStatus::NeedsYou)
        } else if t.busy {
            Some(ChatStatus::Running)
        } else if !t.background.is_empty() {
            Some(ChatStatus::Background)
        } else {
            None
        }
    }

    /// End the agent process. Injected messages it hadn't taken in and
    /// queued ones are returned, oldest first, as sent.
    pub(crate) fn stop_session(&mut self) -> Vec<String> {
        self.reset_due |= !self.transcript.injected.is_empty() || !self.queued.is_empty();
        let mut unsent = std::mem::take(&mut self.transcript.injected);
        unsent.retain(|t| !sai_chat::restart::is_pause(t));
        unsent.append(&mut self.queued);
        self.session = None;
        self.events = None;
        self.turn_started = None;
        self.last_turn = None;
        self.report_due = false;
        unsent
    }

    /// End the agent process; injected and queued messages go back to the
    /// composer of the view holding the chat.
    pub(crate) fn stop_to_composer(&mut self) {
        let unsent = self.stop_session();
        self.handoff.unsent.extend(unsent);
    }

    /// End the agent process, keeping injected messages it hadn't taken in
    /// queued (as typed) ahead of the others, for after the next turn.
    pub(crate) fn stop_keeping_queue(&mut self) {
        self.reset_due |= !self.transcript.injected.is_empty();
        let mut injected = std::mem::take(&mut self.transcript.injected);
        injected.retain(|t| !sai_chat::restart::is_pause(t));
        let mut queued: Vec<String> = injected.iter().map(|t| self.uninject(t)).collect();
        queued.append(&mut self.queued);
        self.stop_session();
        self.queued = queued;
    }

    /// An injected message the agent didn't take, as typed: its comments
    /// are pending again (they go with the next message).
    pub(crate) fn uninject(&mut self, text: &str) -> String {
        let (sent, rest) = sai_chat::comments::split(text);
        if sent.is_empty() {
            return text.to_string();
        }
        self.handoff.comments_unsent = true;
        rest.trim_start().to_string()
    }

    /// Messages the running turn refused, first in the queue, as typed.
    pub(crate) fn requeue_refused(&mut self, events: &[ChatEvent]) {
        let refused: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                // The turn it asked to end is over.
                ChatEvent::InjectFailed { text } if sai_chat::restart::is_pause(text) => None,
                ChatEvent::InjectFailed { text } => Some(text.clone()),
                _ => None,
            })
            .collect();
        for (i, text) in refused.iter().enumerate() {
            let text = self.uninject(text);
            self.queued.insert(i, text);
        }
    }

    /// Apply the agent's events: log them, auto-allow sai-rs tools and keep
    /// the turn's timing. `shown` is whether a view shows the chat; if not,
    /// queued messages go out once a turn ends here, and messages that
    /// can't go out any more go back to the composer.
    pub(crate) fn apply_agent(&mut self, events: &[ChatEvent], shown: bool) {
        for ev in events {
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
        if self.transcript.busy && self.turn_started.is_none() {
            // A turn the agent started by itself (a background task ended).
            self.turn_started = Some(Instant::now());
            self.last_turn = None;
        }
        if !self.transcript.busy
            && let Some(started) = self.turn_started.take()
        {
            self.last_turn = Some(started.elapsed());
        }
        // Refused by the turn (it ended first): next in line, as typed.
        self.requeue_refused(events);
        if shown {
            return; // The view sends the queue and restores lost messages.
        }
        if self.session.is_none() && !self.transcript.injected.is_empty() {
            self.reset_due = true;
            let mut lost = std::mem::take(&mut self.transcript.injected);
            lost.retain(|t| !sai_chat::restart::is_pause(t));
            self.unsent_notice(lost, "injected");
        }
        if !self.transcript.busy && !self.pausing && !self.queued.is_empty() {
            let next = self.queued.remove(0);
            let sent = self.session.as_mut().is_some_and(|s| s.send(&next).is_ok());
            if sent {
                self.record(&ChatEvent::User { text: next });
                self.turn_started = Some(Instant::now());
                self.last_turn = None;
            } else {
                let mut unsent = vec![next];
                unsent.append(&mut self.queued);
                self.unsent_notice(unsent, "queued");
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
        self.handoff.unsent.extend(unsent);
    }

    /// Log and apply one event. A message landing as an item is noted for
    /// the comments sent with it.
    pub(crate) fn record(&mut self, ev: &ChatEvent) {
        let landing = match ev {
            ChatEvent::InjectDelivered { text } => self.transcript.injected.contains(text),
            ChatEvent::User { .. } => true,
            _ => false,
        };
        if landing && self.handoff.landed.is_none() {
            self.handoff.landed = Some(self.transcript.items.len());
        }
        self.log_event(ev);
        self.transcript.apply(ev);
        self.applied.push(ev.clone());
    }

    /// Write `ev` to the chat log, remembering the first failure.
    pub(crate) fn log_event(&mut self, ev: &ChatEvent) {
        if let Some(log) = self.log.as_mut()
            && let Err(e) = log.record(ev)
            && self.log_error.is_none()
        {
            self.log_error = Some(e.to_string());
        }
    }

    /// The last message the user sent, without its comments (to retry).
    pub(crate) fn retry_text(&self) -> Option<String> {
        self.transcript.items.iter().rev().find_map(|i| match i {
            Item::User(t) => Some(sai_chat::comments::split(t).1.trim().to_string()),
            _ => None,
        })
    }

    pub(crate) fn has_user_messages(&self) -> bool {
        self.transcript
            .items
            .iter()
            .any(|i| matches!(i, Item::User(_)))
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

    /// A chat out of view with its agent working.
    fn parked(fake: &Fake) -> ChatCore {
        let mut p = ChatCore::new("c".into(), ProviderKind::Claude, PathBuf::new());
        p.transcript.apply(&ChatEvent::User { text: "go".into() });
        p.session = Some(Box::new(fake.clone()));
        p.turn_started = Some(Instant::now());
        p
    }

    fn on_events(p: &mut ChatCore, events: Vec<ChatEvent>) {
        p.apply_agent(&events, false);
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
        on_events(&mut p, vec![ChatEvent::TextDelta { text: "hi".into() }]);
        assert!(p.live());
        on_events(&mut p, vec![done()]);
        assert!(!p.live());
        assert!(p.last_turn.is_some(), "the turn's length is kept");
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
        on_events(
            &mut p,
            vec![ChatEvent::BackgroundTasks { tasks: vec![task] }, done()],
        );
        assert!(p.live(), "the background shell still runs");
        on_events(&mut p, vec![ChatEvent::BackgroundTasks { tasks: vec![] }]);
        assert!(p.live(), "Claude reports on it next");
        on_events(&mut p, vec![ChatEvent::TurnStarted]);
        assert!(p.turn_started.is_some());
        on_events(
            &mut p,
            vec![
                ChatEvent::Text {
                    text: "done".into(),
                },
                done(),
            ],
        );
        assert!(!p.live());
    }

    #[test]
    fn background_chat_sends_queued_messages() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["next".into()];
        on_events(&mut p, vec![done()]);
        assert_eq!(*fake.0.lock().unwrap(), ["send next"]);
        assert!(p.live(), "the queued message started a new turn");
        on_events(&mut p, vec![done()]);
        assert!(!p.live());
    }

    /// A shown chat's view sends the queue itself.
    #[test]
    fn shown_chat_leaves_the_queue_to_its_view() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["next".into()];
        p.apply_agent(&[done()], true);
        assert!(fake.0.lock().unwrap().is_empty());
        assert_eq!(p.queued, ["next"]);
    }

    #[test]
    fn background_chat_allows_sai_rs_tools() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        on_events(
            &mut p,
            vec![ChatEvent::Approval {
                id: "a1".into(),
                title: String::new(),
                detail: String::new(),
                tool: "mcp__sai-rs__canvas_write".into(),
            }],
        );
        assert_eq!(*fake.0.lock().unwrap(), ["respond a1 true"]);
    }

    #[test]
    fn background_chat_keeps_queued_messages_when_the_agent_exits() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["one".into(), "two".into()];
        on_events(
            &mut p,
            vec![ChatEvent::Exited {
                code: Some(1),
                stderr_tail: String::new(),
            }],
        );
        assert!(fake.0.lock().unwrap().is_empty(), "nothing sent");
        assert!(!p.live());
        assert!(p.queued.is_empty());
        assert_eq!(p.handoff.unsent, ["one", "two"]);
        assert!(matches!(
            p.transcript.items.last(),
            Some(Item::Notice(n)) if n.starts_with("2 queued messages")
        ));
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
        p.queued = vec!["later".into()];
        on_events(&mut p, vec![ChatEvent::Injected { text: text.clone() }]);
        on_events(&mut p, vec![ChatEvent::InjectFailed { text }, done()]);
        assert_eq!(*fake.0.lock().unwrap(), ["send also this"]);
        assert_eq!(p.queued, ["later"]);
        assert!(p.handoff.comments_unsent);
        assert!(p.live());
    }

    /// Claude ends its turn before reading the injected message, then
    /// answers it in a turn of its own: the queue waits for that one.
    #[test]
    fn background_chat_waits_for_an_injected_message_before_its_queue() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.queued = vec!["later".into()];
        on_events(
            &mut p,
            vec![ChatEvent::Injected {
                text: "more".into(),
            }],
        );
        on_events(&mut p, vec![done()]);
        assert!(fake.0.lock().unwrap().is_empty(), "the turn isn't over");
        assert!(p.live());
        on_events(
            &mut p,
            vec![
                ChatEvent::TurnStarted,
                ChatEvent::InjectDelivered {
                    text: "more".into(),
                },
            ],
        );
        on_events(&mut p, vec![done()]);
        assert_eq!(*fake.0.lock().unwrap(), ["send later"]);
    }

    #[test]
    fn background_chat_keeps_injected_messages_when_the_agent_exits() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        on_events(
            &mut p,
            vec![ChatEvent::Injected {
                text: "more".into(),
            }],
        );
        on_events(
            &mut p,
            vec![ChatEvent::Exited {
                code: Some(1),
                stderr_tail: String::new(),
            }],
        );
        assert!(p.transcript.injected.is_empty());
        assert_eq!(p.handoff.unsent, ["more"]);
        assert!(matches!(
            p.transcript.items.last(),
            Some(Item::Notice(n)) if n.starts_with("An injected message")
        ));
    }

    /// A message that lands as an item is noted, for the comments sent
    /// with it.
    #[test]
    fn injected_message_landing_is_noted() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.handoff = Handoff::default();
        on_events(&mut p, vec![ChatEvent::Injected { text: "x".into() }]);
        on_events(&mut p, vec![ChatEvent::TextDelta { text: "hi".into() }]);
        let at = p.transcript.items.len();
        assert_eq!(p.handoff.landed, None);
        on_events(
            &mut p,
            vec![ChatEvent::InjectDelivered { text: "x".into() }],
        );
        assert_eq!(p.handoff.landed, Some(at));
        assert_eq!(p.transcript.items[at], Item::User("x".into()));
    }

    #[test]
    fn stopping_a_chat_returns_injected_messages_first() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.transcript
            .apply(&ChatEvent::Injected { text: "now".into() });
        p.queued = vec!["later".into()];
        p.stop_to_composer();
        assert!(p.session.is_none());
        assert_eq!(p.handoff.unsent, ["now", "later"]);
    }

    /// Stopping the shown chat keeps what it had for the agent queued.
    #[test]
    fn stopping_keeping_the_queue_puts_injected_first() {
        let fake = Fake::default();
        let mut p = parked(&fake);
        p.transcript
            .apply(&ChatEvent::Injected { text: "now".into() });
        p.queued = vec!["later".into()];
        p.stop_keeping_queue();
        assert!(p.session.is_none());
        assert_eq!(p.queued, ["now", "later"]);
        assert!(p.handoff.unsent.is_empty());
    }

    #[test]
    fn leases_count_holders_and_viewers() {
        let holds = Rc::new(Holds::default());
        let a = ChatLease::new(holds.clone());
        let b = ChatLease::new(holds.clone());
        a.set_shown(true);
        a.set_shown(true);
        assert!(holds.held() && holds.shown());
        drop(a);
        assert!(holds.held() && !holds.shown());
        b.set_shown(true);
        drop(b);
        assert!(!holds.held() && !holds.shown());
    }
}
