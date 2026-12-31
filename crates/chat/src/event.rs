//! Provider-neutral chat events. Every provider adapter turns its CLI's
//! output into these; the transcript and the log only ever see these.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The git worktree a chat works in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorktreeRef {
    pub path: PathBuf,
    pub branch: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// USD, when the provider reports it.
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// Tokens currently in the context window, when known.
    #[serde(default)]
    pub context_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
}

/// One question of an AskUserQuestion call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub question: String,
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    #[serde(default, rename = "multiSelect")]
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// A model the user's account can use.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelChoice {
    /// What the provider calls it, e.g. `gpt-6-sol`.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// Work the agent left running in the background (a shell, a subagent…).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BackgroundTask {
    pub id: String,
    /// Provider's task type, e.g. `local_bash`, `local_agent`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    /// The tool call that started it, when known.
    #[serde(default)]
    pub tool_id: Option<String>,
}

impl BackgroundTask {
    /// Short label for the kind of work.
    pub fn kind_label(&self) -> String {
        match self.kind.as_str() {
            "local_bash" => "shell".into(),
            k if k.contains("agent") => "agent".into(),
            "" => "task".into(),
            k => k.trim_start_matches("local_").replace('_', " "),
        }
    }
}

/// What a subagent is doing. Only follow mode uses these: the transcript,
/// the log and the meters ignore them (the parent's tool card stands for
/// the subagent there).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum SubagentActivity {
    Started {
        /// Provider's agent type (`Explore`, `general-purpose`…), if any.
        #[serde(default)]
        kind: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        background: bool,
    },
    ToolStart {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolEnd {
        id: String,
        is_error: bool,
    },
    /// Finished, failed or stopped.
    Done,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatEvent {
    /// The provider's own session/thread id, used to resume later.
    Session {
        id: String,
        #[serde(default)]
        model: Option<String>,
    },
    /// What the user sent (logged so a transcript can be rebuilt from the log).
    User {
        text: String,
    },
    /// The user added a message to the running turn (logged). It waits in
    /// [`crate::Transcript::injected`] until the agent takes it in.
    Injected {
        text: String,
    },
    /// The agent took in an injected message (Claude's replay of it, Codex's
    /// user message item for the steer). From here on it's a user message.
    InjectDelivered {
        text: String,
    },
    /// The running turn won't take an injected message (it ended first).
    /// The app sends it as a normal message instead.
    InjectFailed {
        text: String,
    },
    /// Streamed assistant text. Appends to the current assistant block.
    TextDelta {
        text: String,
    },
    /// A complete assistant message. Replaces the streamed text of the
    /// current block if the provider sends both.
    Text {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    /// Complete thinking text (the log stores this instead of deltas).
    Thinking {
        text: String,
    },
    ToolStart {
        id: String,
        name: String,
        /// Raw tool input as JSON.
        input: serde_json::Value,
    },
    ToolOutputDelta {
        id: String,
        text: String,
    },
    ToolEnd {
        id: String,
        output: String,
        is_error: bool,
    },
    /// The provider asks to run something. Answer with `Session::respond`.
    Approval {
        id: String,
        title: String,
        detail: String,
        /// Tool name when known (e.g. `Bash`, `mcp__sai-rs__render_html`).
        #[serde(default)]
        tool: String,
    },
    /// How the user answered an approval (logged; providers don't send this).
    ApprovalAnswered {
        id: String,
        allow: bool,
    },
    /// The agent asks the user to pick from options (Claude's
    /// AskUserQuestion). Answer with `Session::answer_questions`.
    Question {
        id: String,
        questions: Vec<Question>,
    },
    /// How the user answered a [`ChatEvent::Question`]: one answer per
    /// question (empty when skipped), or a typed reply instead.
    QuestionAnswered {
        id: String,
        answers: Vec<String>,
        #[serde(default)]
        reply: Option<String>,
    },
    /// The provider began a turn. Usually right after a user message, but
    /// Claude also starts one by itself when a background task finishes.
    TurnStarted,
    /// Everything still running in the background; replaces the last list.
    BackgroundTasks {
        tasks: Vec<BackgroundTask>,
    },
    TurnDone {
        #[serde(default)]
        usage: Option<Usage>,
        #[serde(default)]
        stop_reason: Option<String>,
    },
    /// Non-fatal notice from the provider (rate limits, retries…).
    Notice {
        text: String,
    },
    Error {
        message: String,
    },
    /// The turn failed because the account can't use its model; these it
    /// can, the provider's default first. Not logged: the list goes stale.
    ModelChoices {
        models: Vec<ModelChoice>,
    },
    /// The chat's worktree (logged; the latest one wins).
    Worktree {
        path: PathBuf,
        branch: String,
    },
    /// Subagent tool activity, tagged with the agent: Claude's parent tool
    /// call id, or Codex's agent thread id. Not logged.
    Subagent {
        agent: String,
        activity: SubagentActivity,
    },
    /// The provider process ended.
    Exited {
        code: Option<i32>,
        stderr_tail: String,
    },
}

/// The error shown when a provider process ends badly: `code` is None
/// when a signal ended it (a crash, or the system ran out of memory).
pub fn exit_message(code: Option<i32>, stderr_tail: &str) -> String {
    let mut msg = match code {
        Some(c) => format!("The agent stopped unexpectedly (exit code {c})"),
        None => "The agent was killed by a signal (it crashed or ran out of memory)".to_string(),
    };
    let tail = stderr_tail.trim();
    if !tail.is_empty() {
        msg.push_str(":\n");
        msg.push_str(tail);
    }
    msg
}

/// The error shown when a provider needs the user to sign in again.
pub fn signed_out_message(provider: &str) -> String {
    format!("{provider} isn't signed in. Use Sign in above the message box.")
}

impl ChatEvent {
    /// Deltas are high-volume; the log stores the final text instead.
    pub fn is_delta(&self) -> bool {
        matches!(
            self,
            ChatEvent::TextDelta { .. }
                | ChatEvent::ThinkingDelta { .. }
                | ChatEvent::ToolOutputDelta { .. }
        )
    }
}
