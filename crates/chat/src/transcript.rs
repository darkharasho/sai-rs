//! The chat as the UI shows it, built by folding [`ChatEvent`]s.

use crate::event::{BackgroundTask, ChatEvent, Question, Usage, WorktreeRef};

#[derive(Clone, Debug, PartialEq)]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ApprovalState {
    Pending,
    Allowed,
    Denied,
}

#[derive(Clone, Debug, PartialEq)]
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
        answers: Option<Vec<String>>,
        reply: Option<String>,
    },
    Notice(String),
    Error(String),
}

#[derive(Clone, Debug, Default)]
pub struct Transcript {
    pub items: Vec<Item>,
    pub session_id: Option<String>,
    pub model: Option<String>,
    /// True between a user message and the provider's TurnDone.
    pub busy: bool,
    /// Work the agent left running between turns.
    pub background: Vec<BackgroundTask>,
    pub last_usage: Option<Usage>,
    pub total_cost_usd: f64,
    pub exited: bool,
    /// The chat's git worktree, from the latest `Worktree` event.
    pub worktree: Option<WorktreeRef>,
    /// Set at turn end so the next text starts a new block instead of
    /// extending the previous turn's.
    block_closed: bool,
}

impl Transcript {
    pub fn apply(&mut self, ev: &ChatEvent) {
        match ev {
            ChatEvent::Session { id, model } => {
                self.session_id = Some(id.clone());
                if model.is_some() {
                    self.model = model.clone();
                }
            }
            ChatEvent::User { text } => {
                self.items.push(Item::User(text.clone()));
                self.busy = true;
                self.exited = false;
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
                            *o = output.clone();
                        }
                        *s = status;
                    }
                    _ => self.items.push(Item::Tool {
                        id: id.clone(),
                        name: "tool".into(),
                        input: serde_json::Value::Null,
                        output: output.clone(),
                        status,
                    }),
                }
            }
            ChatEvent::Approval {
                id, title, detail, ..
            } => self.items.push(Item::Approval {
                id: id.clone(),
                title: title.clone(),
                detail: detail.clone(),
                state: ApprovalState::Pending,
            }),
            ChatEvent::ApprovalAnswered { id, allow } => {
                for item in self.items.iter_mut().rev() {
                    if let Item::Approval { id: i, state, .. } = item
                        && i == id
                    {
                        *state = if *allow {
                            ApprovalState::Allowed
                        } else {
                            ApprovalState::Denied
                        };
                        break;
                    }
                }
            }
            ChatEvent::Question { id, questions } => self.items.push(Item::Question {
                id: id.clone(),
                questions: questions.clone(),
                answers: None,
                reply: None,
            }),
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
            ChatEvent::TurnDone { usage, .. } => {
                self.busy = false;
                self.block_closed = true;
                for item in &mut self.items {
                    match item {
                        Item::Tool { status, .. } if *status == ToolStatus::Running => {
                            *status = ToolStatus::Done;
                        }
                        // The turn ended without an answer (stopped).
                        Item::Question { answers, .. } if answers.is_none() => {
                            *answers = Some(Vec::new());
                        }
                        _ => {}
                    }
                }
                if let Some(u) = usage {
                    self.total_cost_usd += u.cost_usd.unwrap_or(0.);
                    self.last_usage = Some(u.clone());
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
                self.busy = false;
                self.exited = true;
                self.background.clear();
                let clean = matches!(code, Some(0) | None) && stderr_tail.trim().is_empty();
                if !clean {
                    let mut msg = format!(
                        "Provider exited ({})",
                        code.map_or("signal".into(), |c| c.to_string())
                    );
                    if !stderr_tail.trim().is_empty() {
                        msg.push_str(":\n");
                        msg.push_str(stderr_tail.trim());
                    }
                    self.items.push(Item::Error(msg));
                }
            }
        }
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
            Item::User(t) => Some(t.lines().next().unwrap_or("").chars().take(80).collect()),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
}
