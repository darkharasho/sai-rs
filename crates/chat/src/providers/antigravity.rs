//! Antigravity over `agy --output-format stream-json --print <prompt>`.
//!
//! One process per turn; follow-ups pass `--conversation <id>`. agy 1.5
//! takes the prompt as `--print`'s value, so it must come right after it.
//! Print mode can't pause for approvals; the approval mode picks flags at
//! launch instead. The streamed event schema isn't documented, so parsing
//! is defensive (as in sai); the final `{"event":"result"}` shape is known.

use std::{
    ffi::OsString,
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use async_channel::Sender;
use serde_json::Value;

use super::{ApprovalMode, Session, StartOptions};
use crate::{
    event::{ChatEvent, Usage},
    process::{LineParser, Process, Writer},
};

pub struct AgySession {
    program: PathBuf,
    opts: StartOptions,
    events: Sender<ChatEvent>,
    conversation: Arc<Mutex<Option<String>>>,
    /// The running turn's process, and the flag that tells its parser the
    /// process was stopped on purpose.
    current: Option<(Process, Arc<AtomicBool>)>,
}

/// Longest prompt passed on agy's command line. Windows caps a whole
/// command line at 32,767 UTF-16 units; Linux caps one argument at 128 KiB.
const PROMPT_LIMIT: usize = if cfg!(windows) {
    30_000
} else if cfg!(target_os = "macos") {
    500_000
} else {
    128 * 1024 - 1
};

/// The prompt goes on the command line, which has a size limit.
fn check_prompt(prompt: &str) -> io::Result<()> {
    // UTF-16 units on Windows, bytes elsewhere.
    let size = if cfg!(windows) {
        prompt.encode_utf16().count()
    } else {
        prompt.len()
    };
    if size <= PROMPT_LIMIT {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "This message is too long for Antigravity ({size} characters; the limit is \
             about {PROMPT_LIMIT}). Shorten it, or save the text to a file and ask \
             the agent to read it."
        ),
    ))
}

impl AgySession {
    pub fn new(program: PathBuf, opts: StartOptions, events: Sender<ChatEvent>) -> Self {
        let conversation = Arc::new(Mutex::new(opts.resume.clone()));
        Self {
            program,
            opts,
            events,
            conversation,
            current: None,
        }
    }

    pub fn args(opts: &StartOptions, conversation: Option<&str>, prompt: &str) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec!["--output-format".into(), "stream-json".into()];
        if let Some(c) = conversation {
            a.push("--conversation".into());
            a.push(c.into());
        }
        if let Some(m) = &opts.model {
            a.push("--model".into());
            a.push(m.into());
        }
        match opts.approvals {
            ApprovalMode::Ask => {}
            ApprovalMode::AutoEdits => a.extend(["--mode".into(), "accept-edits".into()]),
            ApprovalMode::Bypass => a.push("--dangerously-skip-permissions".into()),
        }
        for d in &opts.extra_dirs {
            a.push("--add-dir".into());
            a.push(d.into());
        }
        a.extend(opts.extra_args.iter().map(Into::into));
        a.push("--print".into());
        a.push(prompt.into());
        a
    }
}

impl Session for AgySession {
    fn send(&mut self, text: &str) -> io::Result<()> {
        check_prompt(text)?;
        self.interrupt();
        let conversation = self.conversation.lock().unwrap().clone();
        let args = Self::args(&self.opts, conversation.as_deref(), text);
        let stopped = Arc::new(AtomicBool::new(false));
        let parser = AgyParser {
            conversation: self.conversation.clone(),
            stopped: stopped.clone(),
            ..Default::default()
        };
        let env: Vec<(&str, &str)> = self
            .opts
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let process = Process::spawn(
            &self.program,
            &args,
            &self.opts.cwd,
            &env,
            parser,
            self.events.clone(),
        )?;
        process.writer.close();
        self.current = Some((process, stopped));
        Ok(())
    }

    fn interrupt(&mut self) {
        if let Some((p, stopped)) = self.current.take() {
            stopped.store(true, Ordering::SeqCst);
            p.kill();
        }
    }

    fn respond(&mut self, _approval_id: &str, _allow: bool) -> io::Result<()> {
        // Print mode never asks: the approval mode picks flags at launch.
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Antigravity can't take approvals while it runs",
        ))
    }
}

#[derive(Default)]
pub struct AgyParser {
    conversation: Arc<Mutex<Option<String>>>,
    /// Set when sai-rs killed the process (Stop, or a newer message).
    stopped: Arc<AtomicBool>,
    session_sent: bool,
    saw_text: bool,
    saw_result: bool,
}

fn first_str<'a>(v: &'a Value, paths: &[&str]) -> Option<&'a str> {
    paths.iter().find_map(|p| {
        v.pointer(p)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    })
}

impl LineParser for AgyParser {
    fn line(&mut self, line: &str, out: &mut Vec<ChatEvent>, _: &Writer) {
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if !self.session_sent
            && let Some(id) = first_str(
                &d,
                &[
                    "/conversation_id",
                    "/conversationId",
                    "/session_id",
                    "/sessionId",
                    "/init/conversation_id",
                    "/result/conversation_id",
                ],
            )
        {
            self.session_sent = true;
            *self.conversation.lock().unwrap() = Some(id.to_string());
            out.push(ChatEvent::Session {
                id: id.to_string(),
                model: None,
            });
        }
        let kind = d
            .get("event")
            .or(d.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if kind == "result" {
            self.saw_result = true;
            let r = d.get("result").unwrap_or(&d);
            let failed = r.get("status").and_then(Value::as_str) == Some("ERROR")
                || r.get("finished_reason").and_then(Value::as_str) == Some("error");
            if failed {
                let err = r
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Antigravity failed");
                let hint = if err.contains("authentication") {
                    " Use Sign in above the message box."
                } else {
                    ""
                };
                out.push(ChatEvent::Error {
                    message: format!("{err}.{hint}"),
                });
            } else if !self.saw_text
                && let Some(t) = first_str(r, &["/response", "/text"])
            {
                out.push(ChatEvent::Text {
                    text: t.to_string(),
                });
            }
            let u = &r["usage"];
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            out.push(ChatEvent::TurnDone {
                usage: Some(Usage {
                    input_tokens: n("input_tokens"),
                    output_tokens: n("output_tokens"),
                    cache_read_tokens: n("cache_read_tokens"),
                    ..Default::default()
                }),
                stop_reason: r
                    .get("finished_reason")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
            return;
        }
        // Tool updates.
        let tool = [
            "/tool_info",
            "/tool",
            "/step/tool_info",
            "/step_update/tool_info",
        ]
        .iter()
        .find_map(|p| d.pointer(p).filter(|v| v.is_object()));
        if let Some(t) = tool {
            let id = first_str(t, &["/id", "/call_id", "/callId"])
                .unwrap_or("tool")
                .to_string();
            let name = first_str(t, &["/name", "/tool_name"])
                .unwrap_or("tool")
                .to_string();
            let input = t
                .get("parameters")
                .or(t.get("input"))
                .cloned()
                .unwrap_or(Value::Null);
            out.push(ChatEvent::ToolStart {
                id: id.clone(),
                name,
                input,
            });
            let status = t.get("status").and_then(Value::as_str);
            let output = t.get("output").or(t.get("result"));
            if output.is_some() || matches!(status, Some("completed") | Some("failed")) {
                out.push(ChatEvent::ToolEnd {
                    id,
                    output: output
                        .map(|o| {
                            o.as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| o.to_string())
                        })
                        .unwrap_or_default(),
                    is_error: status == Some("failed"),
                });
            }
            return;
        }
        if kind.contains("thinking") || kind.contains("thought") {
            if let Some(t) = first_str(&d, &["/text", "/delta", "/content", "/content/text"]) {
                out.push(ChatEvent::ThinkingDelta {
                    text: t.to_string(),
                });
            }
            return;
        }
        if let Some(t) = first_str(
            &d,
            &[
                "/text",
                "/delta",
                "/content",
                "/content/text",
                "/step/content/text",
                "/step_update/content/text",
                "/message/content",
            ],
        ) {
            self.saw_text = true;
            out.push(ChatEvent::TextDelta {
                text: t.to_string(),
            });
        }
    }

    fn finish(&mut self, code: Option<i32>, stderr_tail: String, out: &mut Vec<ChatEvent>) {
        if self.saw_result {
            return;
        }
        let tail = stderr_tail.trim();
        // Stopped on purpose: the turn just ends.
        if !self.stopped.load(Ordering::SeqCst) && (code != Some(0) || !tail.is_empty()) {
            let message = if tail.contains("Authentication required") {
                crate::event::signed_out_message("Antigravity")
            } else {
                crate::event::exit_message(code, tail)
            };
            out.push(ChatEvent::Error { message });
        }
        out.push(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_failure_result() {
        // Captured from agy 1.5.31 without a login.
        let mut p = AgyParser::default();
        let mut out = Vec::new();
        p.line(
            r#"{"event":"result","result":{"conversation_id":"","status":"ERROR","response":"","error":"authentication failed or timed out","duration_seconds":0,"num_turns":0,"usage":{"input_tokens":0,"output_tokens":0,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":0},"finished_reason":"error"}}"#,
            &mut out,
            &Writer::closed(),
        );
        assert!(matches!(&out[0], ChatEvent::Error { message } if message.contains("Sign in")));
        assert!(matches!(out[1], ChatEvent::TurnDone { .. }));
        let mut tail = Vec::new();
        p.finish(Some(1), "Authentication required".into(), &mut tail);
        assert!(tail.is_empty(), "result already reported");
    }

    #[test]
    fn a_stopped_turn_ends_without_an_error() {
        let mut p = AgyParser::default();
        p.stopped.store(true, Ordering::SeqCst);
        let mut out = Vec::new();
        p.finish(None, String::new(), &mut out);
        assert!(matches!(out[..], [ChatEvent::TurnDone { .. }]), "{out:?}");
        let mut p = AgyParser::default();
        let mut out = Vec::new();
        p.finish(None, String::new(), &mut out);
        assert!(matches!(&out[0], ChatEvent::Error { message } if message.contains("signal")));
    }

    #[test]
    fn overlong_prompts_are_refused() {
        assert!(check_prompt("hi").is_ok());
        let e = check_prompt(&"x".repeat(PROMPT_LIMIT + 1)).unwrap_err();
        assert!(e.to_string().contains("too long"));
    }

    #[test]
    fn prompt_follows_print() {
        let opts = StartOptions {
            cwd: ".".into(),
            resume: None,
            model: None,
            approvals: ApprovalMode::Ask,
            extra_args: vec![],
            extra_dirs: vec![],
            env: Vec::new(),
        };
        let a = AgySession::args(&opts, Some("c1"), "hello --flag");
        let n = a.len();
        assert_eq!(a[n - 2], "--print");
        assert_eq!(a[n - 1], "hello --flag");
    }
}
