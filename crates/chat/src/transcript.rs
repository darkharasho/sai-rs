//! The chat as the UI shows it, built by folding [`ChatEvent`]s.

use serde::{Deserialize, Serialize};

use crate::event::{BackgroundTask, ChatEvent, ModelChoice, Question, Usage, WorktreeRef};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalState {
    Pending,
    Allowed,
    Denied,
    /// The turn or the agent ended before it was answered.
    Expired,
}

/// Tool output kept per call; past this only the end is kept.
pub const TOOL_OUTPUT_CAP: usize = 256 << 10;
const TRUNCATED: &str = "… (earlier output truncated)\n";
const CUT: &str = "\n… (output truncated)\n";

/// Wire form (sai link): `{"kind": "user", "value": "text"}`; struct variants
/// carry their fields as `value`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Item {
    User(String),
    Assistant(String),
    Thinking(String),
    Tool {
        id: String,
        name: String,
        input: serde_json::Value,
        output: String,
        status: ToolStatus,
    },
    Approval {
        id: String,
        title: String,
        detail: String,
        state: ApprovalState,
    },
    Question {
        id: String,
        questions: Vec<Question>,
        /// `None` while waiting; then one answer per question (empty when
        /// skipped).
        #[serde(default)]
        answers: Option<Vec<String>>,
        #[serde(default)]
        reply: Option<String>,
    },
    Notice(String),
    Error(String),
}

#[derive(Clone, Debug, Default)]
pub struct Transcript {
    pub items: Vec<Item>,
    /// When each item was sent (a reply: finished), in Unix seconds.
    times: Vec<Option<u64>>,
    pub session_id: Option<String>,
    pub model: Option<String>,
    /// Models to pick from, while the last turn's error is that the account
    /// can't use its model.
    pub model_choices: Vec<ModelChoice>,
    /// True between a user message and the provider's TurnDone.
    pub busy: bool,
    /// Work the agent left running between turns.
    pub background: Vec<BackgroundTask>,
    pub last_usage: Option<Usage>,
    pub total_cost_usd: f64,
    pub exited: bool,
    /// The chat's git worktree, from the latest `Worktree` event.
    pub worktree: Option<WorktreeRef>,
    /// The user asked to stop the current turn (set by the UI).
    pub stop_requested: bool,
    /// The last turn ended because the user stopped it.
    pub turn_stopped: bool,
    /// Set at turn end so the next text starts a new block instead of
    /// extending the previous turn's.
    block_closed: bool,
    /// Approvals and questions waiting on the user.
    pending: usize,
    /// Messages injected into the running turn that the agent hasn't taken
    /// in yet, oldest first. Not in `items` until it does: they land where
    /// the agent read them.
    pub injected: Vec<String>,
    /// A turn ended with injected messages still waiting. The chat stays
    /// busy through the next turn end, which is where Claude takes them
    /// (Codex's refusal comes as `InjectFailed` before then).
    inject_grace: bool,
}

impl Transcript {
    pub fn apply(&mut self, ev: &ChatEvent) {
        self.apply_at(ev, Some(crate::log::now_secs()));
    }

    /// [`Self::apply`] for an event from `at` (`None`: not known, from a log
    /// older than times).
    pub fn apply_at(&mut self, ev: &ChatEvent, at: Option<u64>) {
        self.fold(ev);
        self.times.resize(self.items.len(), at);
        if let ChatEvent::TextDelta { .. } | ChatEvent::Text { .. } = ev
            && let Some(last) = self.times.last_mut()
        {
            *last = at;
        }
    }

    /// When item `ix` was sent, in Unix seconds, if known.
    pub fn sent_at(&self, ix: usize) -> Option<u64> {
        self.times.get(ix).copied().flatten()
    }

    fn fold(&mut self, ev: &ChatEvent) {
        match ev {
            ChatEvent::Session { id, model } => {
                self.session_id = Some(id.clone());
                if model.is_some() {
                    self.model = model.clone();
                }
            }
            ChatEvent::User { text } => {
                self.model_choices.clear();
                self.items.push(Item::User(text.clone()));
                self.busy = true;
                self.exited = false;
                self.stop_requested = false;
                self.turn_stopped = false;
            }
            ChatEvent::Injected { text } => self.injected.push(text.clone()),
            ChatEvent::InjectDelivered { text } => {
                if let Some(i) = self.injected.iter().position(|t| t == text) {
                    self.injected.remove(i);
                    self.items.push(Item::User(text.clone()));
                    self.inject_grace = false;
                    if !self.exited {
                        self.busy = true;
                    }
                }
            }
            ChatEvent::InjectFailed { text } => {
                if let Some(i) = self.injected.iter().position(|t| t == text) {
                    self.injected.remove(i);
                }
                if self.injected.is_empty() && std::mem::take(&mut self.inject_grace) {
                    // Only the injected message kept the turn going.
                    self.busy = false;
                }
            }
            ChatEvent::TextDelta { text } => match self.open_block() {
                Some(Item::Assistant(s)) => s.push_str(text),
                _ => self.items.push(Item::Assistant(text.clone())),
            },
            ChatEvent::Text { text } => match self.open_block() {
                Some(Item::Assistant(s)) => *s = text.clone(),
                _ => self.items.push(Item::Assistant(text.clone())),
            },
            ChatEvent::ThinkingDelta { text } => match self.open_block() {
                Some(Item::Thinking(s)) => s.push_str(text),
                _ => self.items.push(Item::Thinking(text.clone())),
            },
            ChatEvent::Thinking { text } => match self.open_block() {
                Some(Item::Thinking(s)) => *s = text.clone(),
                _ => self.items.push(Item::Thinking(text.clone())),
            },
            ChatEvent::ToolStart { id, name, input } => {
                // Some providers announce a tool twice (streamed, then final);
                // update in place.
                if let Some(Item::Tool {
                    input: i, name: n, ..
                }) = self.tool_mut(id)
                {
                    *i = input.clone();
                    *n = name.clone();
                } else {
                    self.items.push(Item::Tool {
                        id: id.clone(),
                        name: name.clone(),
                        input: input.clone(),
                        output: String::new(),
                        status: ToolStatus::Running,
                    });
                }
            }
            ChatEvent::ToolOutputDelta { id, text } => {
                if let Some(Item::Tool { output, .. }) = self.tool_mut(id) {
                    output.push_str(text);
                    keep_tail(output);
                }
            }
            ChatEvent::ToolEnd {
                id,
                output,
                is_error,
            } => {
                let status = if *is_error {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Done
                };
                match self.tool_mut(id) {
                    Some(Item::Tool {
                        output: o,
                        status: s,
                        ..
                    }) => {
                        if !output.is_empty() {
                            *o = capped(output);
                        }
                        *s = status;
                    }
                    _ => self.items.push(Item::Tool {
                        id: id.clone(),
                        name: "tool".into(),
                        input: serde_json::Value::Null,
                        output: capped(output),
                        status,
                    }),
                }
            }
            ChatEvent::Approval {
                id, title, detail, ..
            } => {
                self.items.push(Item::Approval {
                    id: id.clone(),
                    title: title.clone(),
                    detail: detail.clone(),
                    state: ApprovalState::Pending,
                });
                self.pending += 1;
            }
            ChatEvent::ApprovalAnswered { id, allow } => {
                for item in self.items.iter_mut().rev() {
                    if let Item::Approval { id: i, state, .. } = item
                        && i == id
                    {
                        if *state == ApprovalState::Pending {
                            self.pending -= 1;
                        }
                        *state = if *allow {
                            ApprovalState::Allowed
                        } else {
                            ApprovalState::Denied
                        };
                        break;
                    }
                }
            }
            ChatEvent::Question { id, questions } => {
                self.items.push(Item::Question {
                    id: id.clone(),
                    questions: questions.clone(),
                    answers: None,
                    reply: None,
                });
                self.pending += 1;
            }
            ChatEvent::QuestionAnswered {
                id,
                answers: a,
                reply: r,
            } => {
                for item in self.items.iter_mut().rev() {
                    if let Item::Question {
                        id: i,
                        answers,
                        reply,
                        ..
                    } = item
                        && i == id
                    {
                        if answers.is_none() {
                            self.pending -= 1;
                        }
                        *answers = Some(a.clone());
                        *reply = r.clone();
                        break;
                    }
                }
            }
            ChatEvent::TurnStarted => {
                if !self.exited {
                    self.busy = true;
                }
            }
            ChatEvent::BackgroundTasks { tasks } => self.background = tasks.clone(),
            // Follow mode only: subagents stay behind their parent's tool card.
            ChatEvent::Subagent { .. } => {}
            ChatEvent::ModelChoices { models } => self.model_choices = models.clone(),
            ChatEvent::TurnDone { usage, .. } => {
                self.busy = false;
                self.block_closed = true;
                self.turn_stopped = std::mem::take(&mut self.stop_requested);
                for item in &mut self.items {
                    if let Item::Tool { status, .. } = item
                        && *status == ToolStatus::Running
                    {
                        *status = ToolStatus::Done;
                    }
                }
                // The turn ended without an answer (stopped).
                self.expire_pending();
                if let Some(u) = usage {
                    self.total_cost_usd += u.cost_usd.unwrap_or(0.);
                    self.last_usage = Some(u.clone());
                }
                if !self.injected.is_empty() {
                    if std::mem::take(&mut self.inject_grace) {
                        // A second turn end and still not seen: the agent
                        // read them without saying so.
                        self.settle_injected();
                    } else {
                        // Claude takes them in a turn of its own next.
                        self.inject_grace = true;
                        self.busy = true;
                    }
                }
            }
            ChatEvent::Notice { text } => self.items.push(Item::Notice(text.clone())),
            ChatEvent::Error { message } => {
                self.items.push(Item::Error(message.clone()));
            }
            ChatEvent::Worktree { path, branch } => {
                self.worktree = Some(WorktreeRef {
                    path: path.clone(),
                    branch: branch.clone(),
                });
            }
            ChatEvent::Exited { code, stderr_tail } => {
                // Injected messages stay in `injected` for the app to put
                // back in the message box.
                self.busy = false;
                self.inject_grace = false;
                self.exited = true;
                self.background.clear();
                self.expire_pending();
                // No exit code means a signal: a crash or an OOM kill,
                // unless the user's Stop ended it.
                let stopped = std::mem::take(&mut self.stop_requested);
                self.turn_stopped = stopped;
                let clean = match code {
                    Some(0) => stderr_tail.trim().is_empty(),
                    None => stopped,
                    Some(_) => false,
                };
                if !clean {
                    self.items
                        .push(Item::Error(crate::event::exit_message(*code, stderr_tail)));
                }
            }
        }
    }

    /// Injected messages still waiting become plain user messages (a
    /// reloaded chat, or a turn that took them without saying so).
    pub fn settle_injected(&mut self) {
        for text in std::mem::take(&mut self.injected) {
            self.items.push(Item::User(text));
        }
        let last = self.times.last().copied().flatten();
        self.times.resize(self.items.len(), last);
        self.inject_grace = false;
    }

    /// An approval or a question is waiting on the user.
    pub fn waiting_on_user(&self) -> bool {
        self.pending > 0
    }

    /// Mark unanswered approvals and questions as over: nothing can answer
    /// them any more (the turn or the agent ended, or the chat was reloaded).
    pub fn expire_pending(&mut self) {
        if self.pending == 0 {
            return;
        }
        for item in &mut self.items {
            match item {
                Item::Approval { state, .. } if *state == ApprovalState::Pending => {
                    *state = ApprovalState::Expired;
                }
                Item::Question { answers, .. } if answers.is_none() => {
                    *answers = Some(Vec::new());
                }
                _ => {}
            }
        }
        self.pending = 0;
    }

    /// Running a turn, or has work going in the background.
    pub fn working(&self) -> bool {
        self.busy || !self.background.is_empty()
    }

    /// The background task a tool call started, while it runs.
    pub fn background_task(&self, tool_id: &str) -> Option<&BackgroundTask> {
        self.background
            .iter()
            .find(|t| t.tool_id.as_deref() == Some(tool_id))
    }

    /// The last item, unless the previous turn ended since it was written.
    fn open_block(&mut self) -> Option<&mut Item> {
        if std::mem::take(&mut self.block_closed) {
            return None;
        }
        self.items.last_mut()
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut Item> {
        self.items
            .iter_mut()
            .rev()
            .find(|i| matches!(i, Item::Tool { id: t, .. } if t == id))
    }

    /// Short title for the chat list: the first user message's first line.
    pub fn title(&self) -> Option<String> {
        self.items.iter().find_map(|i| match i {
            Item::User(t) => Some(crate::log::title_of(t)),
            _ => None,
        })
    }
}

/// Index at or after `i` that starts a char.
fn ceil_char(s: &str, mut i: usize) -> usize {
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Streaming output over the cap: drop the start (down to half the cap,
/// so this runs rarely), keeping whole lines.
fn keep_tail(out: &mut String) {
    if out.len() <= TOOL_OUTPUT_CAP {
        return;
    }
    let mut cut = ceil_char(out, out.len() - TOOL_OUTPUT_CAP / 2);
    if let Some(nl) = out[cut..].find('\n') {
        cut += nl + 1;
    }
    *out = format!("{TRUNCATED}{}", &out[cut..]);
}

/// A final result over the cap: its start and end.
fn capped(out: &str) -> String {
    if out.len() <= TOOL_OUTPUT_CAP {
        return out.to_string();
    }
    let head = ceil_char(out, TOOL_OUTPUT_CAP / 2);
    let tail = ceil_char(out, out.len() - TOOL_OUTPUT_CAP / 2);
    format!("{}{CUT}{}", &out[..head], &out[tail..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn item_serde_roundtrip() {
        use crate::event::QuestionOption;
        let items = vec![
            Item::User("hi".into()),
            Item::Assistant("hello".into()),
            Item::Thinking("hmm".into()),
            Item::Tool {
                id: "t1".into(),
                name: "Bash".into(),
                input: json!({"command": "ls"}),
                output: "a\nb".into(),
                status: ToolStatus::Done,
            },
            Item::Approval {
                id: "a1".into(),
                title: "Run ls".into(),
                detail: "ls".into(),
                state: ApprovalState::Pending,
            },
            Item::Question {
                id: "q1".into(),
                questions: vec![Question {
                    question: "Which?".into(),
                    header: "Pick".into(),
                    options: vec![QuestionOption {
                        label: "A".into(),
                        description: String::new(),
                    }],
                    multi_select: true,
                }],
                answers: Some(vec!["A".into()]),
                reply: None,
            },
            Item::Notice("n".into()),
            Item::Error("e".into()),
        ];
        for item in items {
            let v = serde_json::to_value(&item).unwrap();
            let back: Item = serde_json::from_value(v.clone()).unwrap();
            assert_eq!(back, item, "{v}");
        }
        assert_eq!(
            serde_json::to_value(Item::User("hi".into())).unwrap(),
            json!({"kind": "user", "value": "hi"})
        );
        assert_eq!(
            serde_json::to_value(ToolStatus::Failed).unwrap(),
            json!("failed")
        );
    }

    #[test]
    fn deltas_then_final_text_replace() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "hi".into() });
        t.apply(&ChatEvent::TextDelta { text: "Hel".into() });
        t.apply(&ChatEvent::TextDelta { text: "lo".into() });
        assert_eq!(t.items[1], Item::Assistant("Hello".into()));
        t.apply(&ChatEvent::Text {
            text: "Hello!".into(),
        });
        assert_eq!(t.items.len(), 2);
        assert_eq!(t.items[1], Item::Assistant("Hello!".into()));
        assert!(t.busy);
        t.apply(&ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        });
        assert!(!t.busy);
    }

    /// An injected message waits outside the items and lands where the
    /// agent read it, after the work it didn't see.
    #[test]
    fn injected_messages_land_where_they_are_taken_in() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.apply(&ChatEvent::TextDelta {
            text: "Runn".into(),
        });
        t.apply(&ChatEvent::Injected {
            text: "also".into(),
        });
        assert_eq!(t.injected, ["also"]);
        t.apply(&ChatEvent::TextDelta { text: "ing".into() });
        t.apply(&ChatEvent::ToolStart {
            id: "1".into(),
            name: "Bash".into(),
            input: json!({}),
        });
        assert_eq!(t.items[1], Item::Assistant("Running".into()));
        t.apply(&ChatEvent::InjectDelivered {
            text: "also".into(),
        });
        assert!(t.injected.is_empty());
        assert_eq!(t.items[3], Item::User("also".into()));
        t.apply(&ChatEvent::TextDelta { text: "ok".into() });
        assert_eq!(t.items[4], Item::Assistant("ok".into()));
        t.apply(&done());
        assert!(!t.busy);
    }

    /// Claude ends the turn before a tool boundary, then takes the message
    /// in a turn of its own: the chat stays busy across both.
    #[test]
    fn a_turn_ending_first_keeps_the_chat_busy_for_the_next() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.apply(&ChatEvent::Injected {
            text: "more".into(),
        });
        t.apply(&done());
        assert!(t.busy, "the injected message is answered next");
        t.apply(&ChatEvent::TurnStarted);
        t.apply(&ChatEvent::InjectDelivered {
            text: "more".into(),
        });
        assert_eq!(t.items.last(), Some(&Item::User("more".into())));
        t.apply(&done());
        assert!(!t.busy);
    }

    /// Never seen taken in: after a second turn end it reads as sent.
    #[test]
    fn injected_messages_settle_after_a_second_turn_end() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.apply(&ChatEvent::Injected {
            text: "more".into(),
        });
        t.apply(&done());
        t.apply(&done());
        assert!(!t.busy);
        assert!(t.injected.is_empty());
        assert_eq!(t.items.last(), Some(&Item::User("more".into())));
    }

    /// Codex refuses a steer that comes after its turn: the app takes the
    /// message back, and the chat isn't held busy for it.
    #[test]
    fn a_refused_inject_releases_the_turn() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.apply(&ChatEvent::Injected {
            text: "late".into(),
        });
        t.apply(&done());
        assert!(t.busy);
        t.apply(&ChatEvent::InjectFailed {
            text: "late".into(),
        });
        assert!(!t.busy);
        assert!(t.injected.is_empty());
        assert_eq!(t.items.len(), 1);
        // Refused mid-turn: the turn itself goes on.
        t.apply(&ChatEvent::User { text: "go".into() });
        t.apply(&ChatEvent::Injected { text: "x".into() });
        t.apply(&ChatEvent::InjectFailed { text: "x".into() });
        assert!(t.busy);
    }

    #[test]
    fn exit_leaves_injected_messages_for_the_app() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.apply(&ChatEvent::Injected {
            text: "more".into(),
        });
        t.apply(&ChatEvent::Exited {
            code: Some(1),
            stderr_tail: String::new(),
        });
        assert!(!t.busy);
        assert_eq!(t.injected, ["more"]);
    }

    #[test]
    fn tools_update_in_place() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::ToolStart {
            id: "1".into(),
            name: "Bash".into(),
            input: json!({}),
        });
        t.apply(&ChatEvent::ToolStart {
            id: "1".into(),
            name: "Bash".into(),
            input: json!({"command": "ls"}),
        });
        t.apply(&ChatEvent::ToolEnd {
            id: "1".into(),
            output: "a\nb".into(),
            is_error: false,
        });
        assert_eq!(t.items.len(), 1);
        let Item::Tool {
            input,
            output,
            status,
            ..
        } = &t.items[0]
        else {
            panic!()
        };
        assert_eq!(input["command"], "ls");
        assert_eq!(output, "a\nb");
        assert_eq!(*status, ToolStatus::Done);
    }

    #[test]
    fn background_tasks_outlive_the_turn() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.apply(&ChatEvent::BackgroundTasks {
            tasks: vec![BackgroundTask {
                id: "b1".into(),
                kind: "local_bash".into(),
                description: "sleep".into(),
                tool_id: Some("t1".into()),
            }],
        });
        t.apply(&ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        });
        assert!(!t.busy);
        assert!(t.working());
        assert!(t.background_task("t1").is_some());
        // Claude reports back on its own when the task ends.
        t.apply(&ChatEvent::BackgroundTasks { tasks: vec![] });
        t.apply(&ChatEvent::TurnStarted);
        assert!(t.busy);
        t.apply(&ChatEvent::Exited {
            code: Some(0),
            stderr_tail: String::new(),
        });
        t.apply(&ChatEvent::TurnStarted);
        assert!(!t.working());
    }

    #[test]
    fn text_after_tool_starts_new_block() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::TextDelta { text: "a".into() });
        t.apply(&ChatEvent::ToolStart {
            id: "1".into(),
            name: "X".into(),
            input: json!(null),
        });
        t.apply(&ChatEvent::TextDelta { text: "b".into() });
        assert_eq!(t.items.len(), 3);
    }

    fn done() -> ChatEvent {
        ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        }
    }

    fn approval(id: &str) -> ChatEvent {
        ChatEvent::Approval {
            id: id.into(),
            title: "Allow?".into(),
            detail: String::new(),
            tool: "Bash".into(),
        }
    }

    #[test]
    fn unanswered_approvals_expire_with_the_turn() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.apply(&approval("a1"));
        t.apply(&approval("a2"));
        assert!(t.waiting_on_user());
        t.apply(&ChatEvent::ApprovalAnswered {
            id: "a1".into(),
            allow: true,
        });
        assert!(t.waiting_on_user());
        t.apply(&done());
        assert!(!t.waiting_on_user());
        assert!(matches!(
            t.items[1],
            Item::Approval {
                state: ApprovalState::Allowed,
                ..
            }
        ));
        assert!(matches!(
            t.items[2],
            Item::Approval {
                state: ApprovalState::Expired,
                ..
            }
        ));
    }

    #[test]
    fn exit_expires_questions_and_approvals() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.apply(&approval("a1"));
        t.apply(&ChatEvent::Question {
            id: "q1".into(),
            questions: Vec::new(),
        });
        assert!(t.waiting_on_user());
        t.apply(&ChatEvent::Exited {
            code: Some(0),
            stderr_tail: String::new(),
        });
        assert!(!t.waiting_on_user());
        assert!(matches!(
            t.items[2],
            Item::Question {
                answers: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn pending_count_survives_many_items() {
        let mut t = Transcript::default();
        t.apply(&approval("a1"));
        for i in 0..100 {
            t.apply(&ChatEvent::Notice {
                text: i.to_string(),
            });
        }
        assert!(t.waiting_on_user(), "not only the last 50 items");
    }

    #[test]
    fn a_signal_is_a_crash_unless_the_user_stopped() {
        let killed = ChatEvent::Exited {
            code: None,
            stderr_tail: String::new(),
        };
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.apply(&killed);
        assert!(matches!(t.items.last(), Some(Item::Error(e)) if e.contains("signal")));
        assert!(!t.turn_stopped);

        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.stop_requested = true;
        t.apply(&killed);
        assert_eq!(t.items.len(), 1, "no error card");
        assert!(t.turn_stopped);
    }

    #[test]
    fn stopped_turns_are_marked() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        t.stop_requested = true;
        t.apply(&done());
        assert!(t.turn_stopped);
        assert!(!t.stop_requested);
        t.apply(&ChatEvent::TurnStarted);
        t.apply(&done());
        assert!(!t.turn_stopped, "the agent's own next turn wasn't stopped");
    }

    #[test]
    fn tool_output_is_capped() {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::ToolStart {
            id: "1".into(),
            name: "Bash".into(),
            input: json!({}),
        });
        let line = "x".repeat(99) + "\n";
        for _ in 0..10_000 {
            t.apply(&ChatEvent::ToolOutputDelta {
                id: "1".into(),
                text: line.clone(),
            });
        }
        let Item::Tool { output, .. } = &t.items[0] else {
            panic!()
        };
        assert!(output.len() <= TOOL_OUTPUT_CAP);
        assert!(output.starts_with(TRUNCATED));
        assert!(output.ends_with(&line), "keeps the end");
        let big = "é".repeat(TOOL_OUTPUT_CAP);
        t.apply(&ChatEvent::ToolEnd {
            id: "1".into(),
            output: big,
            is_error: false,
        });
        let Item::Tool { output, .. } = &t.items[0] else {
            panic!()
        };
        assert!(output.len() <= TOOL_OUTPUT_CAP + CUT.len() + 4);
        assert!(output.contains(CUT));
    }

    #[test]
    fn model_choices_last_until_the_next_message() {
        let mut t = Transcript::default();
        let models = vec![ModelChoice {
            id: "m".into(),
            name: "M".into(),
            description: String::new(),
        }];
        t.apply(&ChatEvent::ModelChoices {
            models: models.clone(),
        });
        assert_eq!(t.model_choices, models);
        t.apply(&ChatEvent::User { text: "x".into() });
        assert!(t.model_choices.is_empty());
    }
}
