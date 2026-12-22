//! What belongs to a chat's agent rather than to a view of it: the provider
//! session, the transcript, the log and the messages queued for the agent.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::Task;
use sai_chat::{ApprovalMode, ChatEvent, ProviderKind, Session, Transcript, log::ChatLog};

pub struct ChatCore {
    #[allow(dead_code)] // Read once cores live in `ProjectModel`.
    pub(crate) chat_id: String,
    pub(crate) provider: ProviderKind,
    /// The user chose this chat's provider (don't switch it for them).
    pub(crate) provider_pinned: bool,
    pub(crate) transcript: Transcript,
    pub(crate) session: Option<Box<dyn Session>>,
    /// Forwards the session's events.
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
    /// Background work just ended between turns; Claude reports on it in a
    /// turn of its own, so the agent must live until that turn is done.
    pub(crate) report_due: bool,
    /// Said once that this provider can't take messages mid-turn.
    pub(crate) inject_noticed: bool,
    /// The device the chat was started from, when not this desktop
    /// (written to the log's header).
    pub(crate) origin: Option<String>,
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
            report_due: false,
            inject_noticed: false,
            origin: None,
        }
    }

    /// Still has something to do or show (worth keeping the agent alive).
    pub(crate) fn live(&self) -> bool {
        self.session.is_some()
            && (self.transcript.working() || self.report_due || !self.queued.is_empty())
    }

    /// End the agent process. Injected messages it hadn't taken in and
    /// queued ones are returned, oldest first, as sent.
    pub(crate) fn stop_session(&mut self) -> Vec<String> {
        let mut unsent = std::mem::take(&mut self.transcript.injected);
        unsent.append(&mut self.queued);
        self.session = None;
        self.events = None;
        self.turn_started = None;
        self.last_turn = None;
        self.report_due = false;
        unsent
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
}
