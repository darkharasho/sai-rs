//! Provider adapters. Each one starts its CLI and maps its output to
//! [`ChatEvent`]s. Protocols were checked against the installed CLIs
//! (claude 2.1, codex 0.172, agy 1.5) and sai's TypeScript adapters.

pub mod antigravity;
pub mod claude;
pub mod codex;

use std::{io, path::PathBuf};

use async_channel::Sender;
use serde::{Deserialize, Serialize};

use crate::event::ChatEvent;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Claude,
    Codex,
    Antigravity,
}

impl ProviderKind {
    pub const ALL: [ProviderKind; 3] = [Self::Claude, Self::Codex, Self::Antigravity];

    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    pub fn binary(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "agy",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn install_hint(self) -> &'static str {
        match self {
            Self::Claude => "Install Claude Code: https://docs.claude.com/claude-code",
            Self::Codex => "Install Codex: npm install -g @openai/codex",
            Self::Antigravity => {
                "Install Antigravity: curl -fsSL https://antigravity.google/cli/install.sh | bash"
            }
        }
    }
}

/// How much the agent may do without asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalMode {
    /// Ask before anything the provider considers risky.
    #[default]
    Ask,
    /// Allow file edits in the project without asking.
    AutoEdits,
    /// Never ask. Full access.
    Bypass,
}

#[derive(Clone, Debug)]
pub struct StartOptions {
    pub cwd: PathBuf,
    /// Provider session/thread/conversation id to resume.
    pub resume: Option<String>,
    pub model: Option<String>,
    pub approvals: ApprovalMode,
    pub extra_args: Vec<String>,
    /// More folders the agent may read and write besides `cwd`.
    pub extra_dirs: Vec<PathBuf>,
    /// Extra environment variables for the agent process.
    pub env: Vec<(String, String)>,
}

/// A running chat with one provider.
pub trait Session: Send {
    fn send(&mut self, text: &str) -> io::Result<()>;
    /// Stop the current turn. The session stays usable.
    fn interrupt(&mut self);
    /// Answer an [`ChatEvent::Approval`].
    fn respond(&mut self, approval_id: &str, allow: bool) -> io::Result<()>;
    /// Switch approval mode mid-session. Returns false when the provider
    /// can't, and the session has to restart to pick it up.
    fn set_approvals(&mut self, mode: ApprovalMode) -> bool {
        let _ = mode;
        false
    }
    /// Answer a [`ChatEvent::Question`]: one answer per question, or a typed
    /// `reply` instead. Empty answers and no reply skips the question.
    fn answer_questions(
        &mut self,
        id: &str,
        answers: &[String],
        reply: Option<&str>,
    ) -> io::Result<()> {
        let _ = (answers, reply);
        self.respond(id, false)
    }
}

pub fn start(
    kind: ProviderKind,
    opts: StartOptions,
    events: Sender<ChatEvent>,
) -> io::Result<Box<dyn Session>> {
    let program = crate::process::find_binary(kind.binary()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("`{}` isn't on PATH. {}", kind.binary(), kind.install_hint()),
        )
    })?;
    Ok(match kind {
        ProviderKind::Claude => Box::new(claude::ClaudeSession::start(&program, opts, events)?),
        ProviderKind::Codex => Box::new(codex::CodexSession::start(&program, opts, events)?),
        ProviderKind::Antigravity => Box::new(antigravity::AgySession::new(program, opts, events)),
    })
}

/// One-line summary of a tool input for approval cards and tool headers.
pub fn summarize_input(name: &str, input: &serde_json::Value) -> String {
    let s = |k: &str| input.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let out = match name {
        "Bash" | "bash" | "shell" => s("command"),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => s("file_path").or(s("path")),
        "Glob" | "Grep" => s("pattern"),
        "WebFetch" => s("url"),
        "WebSearch" => s("query"),
        "Task" | "Agent" => s("description"),
        _ => None,
    };
    out.or_else(|| {
        input
            .as_object()
            .and_then(|o| o.values().find_map(|v| v.as_str().map(str::to_string)))
    })
    .unwrap_or_default()
    .lines()
    .next()
    .unwrap_or("")
    .chars()
    .take(200)
    .collect()
}
