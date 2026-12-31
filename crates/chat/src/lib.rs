//! Chat core: provider-neutral events, provider adapters that run the
//! Claude / Codex / Antigravity CLIs, the transcript model and the
//! append-only chat log. No UI code.

pub mod archive;
pub mod attachments;
pub mod auth;
pub mod comments;
pub mod event;
pub mod log;
pub mod peer;
pub mod plugins;
pub mod process;
pub mod providers;
pub mod restart;
pub mod standing;
pub mod style_hint;
pub mod title;
pub mod transcript;

pub use event::{
    BackgroundTask, ChatEvent, ModelChoice, Question, QuestionOption, SubagentActivity, Usage,
    WorktreeRef,
};
pub use providers::{ApprovalMode, Injected, ProviderKind, Session, StartOptions};
pub use transcript::{ApprovalState, Item, ToolStatus, Transcript};
