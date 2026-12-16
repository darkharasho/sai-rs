//! Claude Code over `claude -p --input-format stream-json`.
//!
//! One long-lived process per chat. User turns are JSON lines on stdin.
//! Approvals use the same control protocol as the Agent SDK
//! (`--permission-prompt-tool stdio`): the CLI sends a `control_request`
//! with subtype `can_use_tool`, we answer with a `control_response`.
//! Interrupts are a `control_request` with subtype `interrupt`, so the
//! process (and its context) survives a stop.

use std::{
    collections::HashMap,
    ffi::OsString,
    io,
    path::Path,
    sync::{Arc, Mutex},
};

use async_channel::Sender;
use serde_json::{Value, json};

use super::{ApprovalMode, Session, StartOptions, summarize_input};
use crate::{
    event::{ChatEvent, Usage},
    process::{LineParser, Process, Writer},
};

type PendingInputs = Arc<Mutex<HashMap<String, Value>>>;

pub struct ClaudeSession {
    process: Process,
    pending: PendingInputs,
}

pub fn args(opts: &StartOptions) -> Vec<OsString> {
    let mut a: Vec<OsString> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
        "--permission-mode",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    a.push(
        match opts.approvals {
            ApprovalMode::Ask => "default",
            ApprovalMode::AutoEdits => "acceptEdits",
            ApprovalMode::Bypass => "bypassPermissions",
        }
        .into(),
    );
    if let Some(m) = &opts.model {
        a.push("--model".into());
        a.push(m.into());
    }
    if let Some(id) = &opts.resume {
        a.push("--resume".into());
        a.push(id.into());
    }
    for d in &opts.extra_dirs {
        a.push("--add-dir".into());
        a.push(d.into());
    }
    a.extend(opts.extra_args.iter().map(Into::into));
    a
}

impl ClaudeSession {
    pub fn start(
        program: &Path,
        opts: StartOptions,
        events: Sender<ChatEvent>,
    ) -> io::Result<Self> {
        let pending = PendingInputs::default();
        let parser = ClaudeParser {
            pending: pending.clone(),
            ..Default::default()
        };
        // Lets the TodoWrite-style task tools appear on newer CLIs (as sai does).
        let env = [("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1")];
        let process = Process::spawn(program, &args(&opts), &opts.cwd, &env, parser, events)?;
        Ok(Self { process, pending })
    }

    fn control_request(writer: &Writer, request: Value) -> io::Result<()> {
        writer.write_json(&json!({
            "type": "control_request",
            "request_id": uuid::Uuid::new_v4().to_string(),
            "request": request,
        }))
    }
}

impl Session for ClaudeSession {
    fn send(&mut self, text: &str) -> io::Result<()> {
        self.process.writer.write_json(&json!({
            "type": "user",
            "message": { "role": "user", "content": text },
        }))
    }

    fn interrupt(&mut self) {
        if Self::control_request(&self.process.writer, json!({ "subtype": "interrupt" })).is_err() {
            self.process.kill();
        }
    }

    fn respond(&mut self, approval_id: &str, allow: bool) -> io::Result<()> {
        let input = self
            .pending
            .lock()
            .unwrap()
            .remove(approval_id)
            .unwrap_or(Value::Null);
        let response = if allow {
            json!({ "behavior": "allow", "updatedInput": input })
        } else {
            json!({ "behavior": "deny", "message": "The user denied this action." })
        };
        self.process.writer.write_json(&json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": approval_id, "response": response },
        }))
    }
}

#[derive(Default)]
pub struct ClaudeParser {
    pending: PendingInputs,
    session_sent: bool,
    model: Option<String>,
    /// `total_cost_usd` is cumulative per process; turn cost is the difference.
    last_total_cost: f64,
}

fn tool_result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|i| match i.get("type").and_then(Value::as_str) {
                Some("text") => i.get("text").and_then(Value::as_str).map(str::to_string),
                Some("image") => Some("[image]".to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

impl ClaudeParser {
    fn usage(&mut self, d: &Value) -> Usage {
        let u = &d["usage"];
        let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
        let total_cost = d.get("total_cost_usd").and_then(Value::as_f64);
        let cost = total_cost.map(|t| {
            let c = (t - self.last_total_cost).max(0.);
            self.last_total_cost = t;
            c
        });
        let context_window = d
            .get("modelUsage")
            .and_then(Value::as_object)
            .and_then(|m| {
                m.values()
                    .find_map(|v| v.get("contextWindow").and_then(Value::as_u64))
            });
        let input = n("input_tokens");
        let cache_read = n("cache_read_input_tokens");
        let cache_write = n("cache_creation_input_tokens");
        Usage {
            input_tokens: input,
            output_tokens: n("output_tokens"),
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
            cost_usd: cost,
            context_tokens: None,
            context_window,
        }
    }
}

impl LineParser for ClaudeParser {
    fn line(&mut self, line: &str, out: &mut Vec<ChatEvent>, _writer: &Writer) {
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let ty = d.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "system" && d.get("subtype").and_then(Value::as_str) == Some("init") {
            self.model = d.get("model").and_then(Value::as_str).map(str::to_string);
        }
        if !self.session_sent
            && let Some(id) = d.get("session_id").and_then(Value::as_str)
            && !id.is_empty()
            && ty == "system"
            && d.get("subtype").and_then(Value::as_str) == Some("init")
        {
            self.session_sent = true;
            out.push(ChatEvent::Session {
                id: id.to_string(),
                model: self.model.clone(),
            });
        }
        // Subagent traffic carries a parent tool id; the parent's tool card
        // stands for it.
        let top_level = d.get("parent_tool_use_id").is_none_or(Value::is_null);
        match ty {
            "stream_event" if top_level => {
                let ev = &d["event"];
                if ev.get("type").and_then(Value::as_str) == Some("content_block_delta") {
                    let delta = &ev["delta"];
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(t) = delta.get("text").and_then(Value::as_str) {
                                out.push(ChatEvent::TextDelta {
                                    text: t.to_string(),
                                });
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
                                out.push(ChatEvent::ThinkingDelta {
                                    text: t.to_string(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "assistant" if top_level => {
                let Some(blocks) = d["message"]["content"].as_array() else {
                    return;
                };
                for b in blocks {
                    match b.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = b.get("text").and_then(Value::as_str) {
                                out.push(ChatEvent::Text {
                                    text: t.to_string(),
                                });
                            }
                        }
                        Some("thinking") => {
                            if let Some(t) = b.get("thinking").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                out.push(ChatEvent::Thinking {
                                    text: t.to_string(),
                                });
                            }
                        }
                        Some("tool_use") => out.push(ChatEvent::ToolStart {
                            id: b["id"].as_str().unwrap_or_default().to_string(),
                            name: b["name"].as_str().unwrap_or("tool").to_string(),
                            input: b.get("input").cloned().unwrap_or(Value::Null),
                        }),
                        _ => {}
                    }
                }
            }
            "user" if top_level => {
                let Some(blocks) = d["message"]["content"].as_array() else {
                    return;
                };
                for b in blocks {
                    if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                        out.push(ChatEvent::ToolEnd {
                            id: b["tool_use_id"].as_str().unwrap_or_default().to_string(),
                            output: tool_result_text(&b["content"]),
                            is_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                        });
                    }
                }
            }
            "control_request" => {
                let req = &d["request"];
                if req.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
                    return;
                }
                let id = d["request_id"].as_str().unwrap_or_default().to_string();
                let name = req["tool_name"].as_str().unwrap_or("tool");
                let input = req.get("input").cloned().unwrap_or(Value::Null);
                let display = req
                    .get("display_name")
                    .and_then(Value::as_str)
                    .unwrap_or(name);
                let mut detail = summarize_input(name, &input);
                if let Some(desc) = req.get("description").and_then(Value::as_str)
                    && !desc.is_empty()
                    && desc != detail
                {
                    detail = if detail.is_empty() {
                        desc.to_string()
                    } else {
                        format!("{detail}\n{desc}")
                    };
                }
                self.pending.lock().unwrap().insert(id.clone(), input);
                out.push(ChatEvent::Approval {
                    id,
                    title: format!("Allow {display}?"),
                    detail,
                    tool: name.to_string(),
                });
            }
            "result" => {
                let usage = self.usage(&d);
                let is_error = d.get("is_error").and_then(Value::as_bool).unwrap_or(false)
                    || d.get("subtype")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.starts_with("error"));
                if is_error {
                    let msg = d
                        .get("result")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| d.get("errors").map(|e| e.to_string()))
                        .unwrap_or_else(|| "Claude reported an error".into());
                    out.push(ChatEvent::Error { message: msg });
                }
                out.push(ChatEvent::TurnDone {
                    usage: Some(usage),
                    stop_reason: d
                        .get("stop_reason")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
            }
            "system" if d.get("subtype").and_then(Value::as_str) == Some("compact_boundary") => {
                out.push(ChatEvent::Notice {
                    text: "Context compacted".into(),
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(lines: &[&str]) -> Vec<ChatEvent> {
        let mut p = ClaudeParser::default();
        let w = Writer::closed();
        let mut out = Vec::new();
        for l in lines {
            p.line(l, &mut out, &w);
        }
        out
    }

    /// Shapes captured from claude 2.1.325.
    #[test]
    fn real_turn() {
        let ev = parse(&[
            r#"{"type":"system","subtype":"init","cwd":"/tmp","session_id":"s1","model":"claude-haiku-5-5"}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}},"session_id":"s1","parent_tool_use_id":null}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"touch x"}}]},"parent_tool_use_id":null,"session_id":"s1"}"#,
            r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","display_name":"Bash","input":{"command":"touch x"},"description":"Create x"}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t1","type":"tool_result","content":"(Bash completed with no output)","is_error":false}]},"parent_tool_use_id":null}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","session_id":"s1","total_cost_usd":0.0044,"usage":{"input_tokens":2,"cache_creation_input_tokens":20940,"cache_read_input_tokens":12920,"output_tokens":4},"modelUsage":{"claude-haiku-5-5":{"contextWindow":200000}}}"#,
        ]);
        assert_eq!(
            ev[0],
            ChatEvent::Session {
                id: "s1".into(),
                model: Some("claude-haiku-5-5".into())
            }
        );
        assert_eq!(ev[1], ChatEvent::TextDelta { text: "hi".into() });
        assert!(matches!(&ev[2], ChatEvent::ToolStart { name, .. } if name == "Bash"));
        assert!(
            matches!(&ev[3], ChatEvent::Approval { id, detail, .. } if id == "r1" && detail.starts_with("touch x"))
        );
        assert!(matches!(
            &ev[4],
            ChatEvent::ToolEnd {
                is_error: false,
                ..
            }
        ));
        let ChatEvent::TurnDone { usage: Some(u), .. } = &ev[5] else {
            panic!("{:?}", ev[5])
        };
        assert_eq!(u.context_window, Some(200000));
        assert_eq!(u.cost_usd, Some(0.0044));
    }

    #[test]
    fn subagent_frames_are_skipped() {
        let ev = parse(&[
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"sub"}},"parent_tool_use_id":"t9"}"#,
        ]);
        assert!(ev.is_empty());
    }

    #[test]
    fn args_map_approvals() {
        let opts = StartOptions {
            cwd: ".".into(),
            resume: Some("abc".into()),
            model: None,
            approvals: ApprovalMode::Bypass,
            extra_args: vec![],
            extra_dirs: vec!["/other".into()],
        };
        let a: Vec<String> = args(&opts)
            .into_iter()
            .map(|s| s.into_string().unwrap())
            .collect();
        assert!(
            a.windows(2)
                .any(|w| w == ["--permission-mode", "bypassPermissions"])
        );
        assert!(a.windows(2).any(|w| w == ["--resume", "abc"]));
        assert!(a.windows(2).any(|w| w == ["--add-dir", "/other"]));
    }
}
