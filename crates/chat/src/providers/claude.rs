//! Claude Code over `claude -p --input-format stream-json`.
//!
//! One long-lived process per chat. User turns are JSON lines on stdin.
//! Approvals use the same control protocol as the Agent SDK
//! (`--permission-prompt-tool stdio`): the CLI sends a `control_request`
//! with subtype `can_use_tool`, we answer with a `control_response`.
//! Interrupts are a `control_request` with subtype `interrupt`, so the
//! process (and its context) survives a stop.
//!
//! A user line written while a turn runs is taken into that same turn at
//! its next tool result; if the turn ends first, Claude answers it in a
//! turn of its own (even after an interrupt). `--replay-user-messages`
//! echoes each user line (`isReplay: true`) when Claude takes it in, which
//! is how an injected message is seen to land.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsString,
    io,
    path::Path,
    sync::{Arc, Mutex},
};

use async_channel::Sender;
use serde_json::{Value, json};

use super::{ApprovalMode, Injected, Session, StartOptions, summarize_input};
use crate::{
    attachments,
    event::{BackgroundTask, ChatEvent, Question, SubagentActivity, Usage},
    process::{LineParser, Process, Writer},
};

type PendingInputs = Arc<Mutex<HashMap<String, Value>>>;

/// User lines written and not replayed yet, oldest first: the text, and
/// whether it was injected into a running turn.
type Written = Arc<Mutex<VecDeque<(String, bool)>>>;
/// Replays that never come (a slash command, say) mustn't grow it forever.
const WRITTEN_MAX: usize = 64;

/// Write a user line and remember it until Claude replays it.
fn write_user(writer: &Writer, written: &Written, text: &str, injected: bool) -> io::Result<()> {
    {
        let mut w = written.lock().unwrap();
        if w.len() == WRITTEN_MAX {
            w.pop_front();
        }
        w.push_back((text.to_string(), injected));
    }
    let res = writer.write_json(&user_message(text));
    if res.is_err() {
        written.lock().unwrap().pop_back();
    }
    res
}

/// The text of a replayed user line: a string, or its text blocks.
fn replay_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The stream-json line for a user turn. Attached images also go as
/// base64 image blocks (the text keeps their paths too); an image that
/// can't be read is left to its path.
fn user_message(text: &str) -> Value {
    let images: Vec<Value> = attachments::images(text)
        .iter()
        .filter_map(|p| attachments::read_base64(p).ok())
        .map(|(media, data)| {
            json!({
                "type": "image",
                "source": { "type": "base64", "media_type": media, "data": data },
            })
        })
        .collect();
    let content = if images.is_empty() {
        json!(text)
    } else {
        let mut blocks = vec![json!({ "type": "text", "text": text })];
        blocks.extend(images);
        Value::Array(blocks)
    };
    json!({
        "type": "user",
        "message": { "role": "user", "content": content },
    })
}

pub struct ClaudeSession {
    process: Process,
    pending: PendingInputs,
    written: Written,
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
        "--replay-user-messages",
        "--permission-prompt-tool",
        "stdio",
        "--permission-mode",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    a.push(permission_mode(opts.approvals).into());
    // Lets the footer switch a running session into bypass later.
    a.push("--allow-dangerously-skip-permissions".into());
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

fn permission_mode(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::Ask => "default",
        ApprovalMode::AutoEdits => "acceptEdits",
        ApprovalMode::Bypass => "bypassPermissions",
    }
}

impl ClaudeSession {
    pub fn start(
        program: &Path,
        opts: StartOptions,
        events: Sender<ChatEvent>,
    ) -> io::Result<Self> {
        let pending = PendingInputs::default();
        let written = Written::default();
        let parser = ClaudeParser {
            pending: pending.clone(),
            written: written.clone(),
            ..Default::default()
        };
        // Lets the TodoWrite-style task tools appear on newer CLIs (as sai does).
        let mut env = vec![("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1")];
        env.extend(opts.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        let process = Process::spawn(program, &args(&opts), &opts.cwd, &env, parser, events)?;
        Ok(Self {
            process,
            pending,
            written,
        })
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
        write_user(&self.process.writer, &self.written, text, false)
    }

    fn inject(&mut self, text: &str) -> io::Result<Injected> {
        write_user(&self.process.writer, &self.written, text, true)?;
        Ok(Injected::Sent)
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
        self.reply(approval_id, response)
    }

    fn set_approvals(&mut self, mode: ApprovalMode) -> bool {
        Self::control_request(
            &self.process.writer,
            json!({ "subtype": "set_permission_mode", "mode": permission_mode(mode) }),
        )
        .is_ok()
    }

    fn answer_questions(
        &mut self,
        id: &str,
        answers: &[String],
        reply: Option<&str>,
    ) -> io::Result<()> {
        let input = self
            .pending
            .lock()
            .unwrap()
            .remove(id)
            .unwrap_or(Value::Null);
        let skipped = reply.is_none() && answers.iter().all(String::is_empty);
        let response = if skipped {
            json!({ "behavior": "deny", "message": "The user skipped the question." })
        } else {
            json!({ "behavior": "allow", "updatedInput": question_input(input, answers, reply) })
        };
        self.reply(id, response)
    }
}

impl ClaudeSession {
    fn reply(&self, request_id: &str, response: Value) -> io::Result<()> {
        self.process.writer.write_json(&json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": request_id, "response": response },
        }))
    }
}

/// AskUserQuestion's input with the user's answers added: `answers` maps
/// each question's text to the chosen label(s); `response` is a typed reply.
fn question_input(mut input: Value, answers: &[String], reply: Option<&str>) -> Value {
    let mut map = serde_json::Map::new();
    if let Some(qs) = input["questions"].as_array() {
        for (q, a) in qs.iter().zip(answers) {
            if let Some(text) = q["question"].as_str()
                && !a.is_empty()
            {
                map.insert(text.to_string(), Value::String(a.clone()));
            }
        }
    }
    if let Some(obj) = input.as_object_mut() {
        obj.insert("answers".into(), Value::Object(map));
        if let Some(r) = reply {
            obj.insert("response".into(), Value::String(r.to_string()));
        }
    }
    input
}

#[derive(Default)]
pub struct ClaudeParser {
    pending: PendingInputs,
    written: Written,
    session_sent: bool,
    model: Option<String>,
    /// `total_cost_usd` is cumulative per process; turn cost is the difference.
    last_total_cost: f64,
    /// Prompt size of this turn's latest top-level API call. `result.usage`
    /// sums every call in the turn, so it overstates the context window.
    context_tokens: Option<u64>,
    /// Running background tasks, as last reported.
    background: Vec<BackgroundTask>,
    /// Task id → the tool call that started it (`task_started` carries it;
    /// `background_tasks_changed` doesn't).
    task_tools: HashMap<String, String>,
    /// Tool calls that started a subagent still running (its frames carry
    /// that id as `parent_tool_use_id`).
    agents: HashSet<String>,
    /// The streaming thinking block only has text when it's written to the
    /// user (see [`is_update`]).
    updates: bool,
}

/// Newer models write their notes between tool calls, answers to injected
/// messages among them, as thinking blocks. Under this display their real
/// thinking comes without text, so any text is meant for the user.
fn shows_updates(frame: &Value) -> bool {
    frame.get("thinking_display").and_then(Value::as_str) == Some("updates")
}

/// Whether thinking block `ix` of an assistant frame is written to the user.
fn is_update(frame: &Value, ix: usize) -> bool {
    shows_updates(frame)
        || frame
            .get("narration_block_indexes")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|i| i.as_u64() == Some(ix as u64)))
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
            context_tokens: self.context_tokens.take(),
            context_window,
        }
    }
}

impl ClaudeParser {
    fn background_event(&mut self, subtype: &str, d: &Value, out: &mut Vec<ChatEvent>) {
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match subtype {
            "background_tasks_changed" => {
                let tasks = d["tasks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                self.background = tasks
                    .iter()
                    .map(|t| {
                        let id = s(t, "task_id");
                        BackgroundTask {
                            tool_id: self.task_tools.get(&id).cloned(),
                            kind: s(t, "task_type"),
                            description: s(t, "description"),
                            id,
                        }
                    })
                    .collect();
                let live: Vec<&str> = self.background.iter().map(|t| t.id.as_str()).collect();
                self.task_tools.retain(|id, _| live.contains(&id.as_str()));
            }
            "task_started" => {
                let (id, tool) = (s(d, "task_id"), s(d, "tool_use_id"));
                if id.is_empty() || tool.is_empty() {
                    return;
                }
                self.task_tools.insert(id.clone(), tool.clone());
                match self.background.iter_mut().find(|t| t.id == id) {
                    Some(t) if t.tool_id.is_none() => t.tool_id = Some(tool),
                    _ => return,
                }
            }
            _ => return,
        }
        out.push(ChatEvent::BackgroundTasks {
            tasks: self.background.clone(),
        });
    }
}

impl ClaudeParser {
    /// A subagent starting or ending, for follow mode. Foreground and
    /// background agents both report `task_started` and `task_notification`.
    fn subagent_event(&mut self, subtype: &str, d: &Value, out: &mut Vec<ChatEvent>) {
        let s = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let agent = s("tool_use_id");
        if agent.is_empty() {
            return;
        }
        let activity = match subtype {
            "task_started" if s("task_type") == "local_agent" => {
                self.agents.insert(agent.clone());
                SubagentActivity::Started {
                    kind: s("subagent_type"),
                    description: s("description"),
                    background: d
                        .get("is_backgrounded")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                }
            }
            "task_notification" if self.agents.remove(&agent) => SubagentActivity::Done,
            _ => return,
        };
        out.push(ChatEvent::Subagent { agent, activity });
    }

    /// A subagent's tool calls and results (frames with a parent tool id).
    fn subagent_frame(&mut self, ty: &str, agent: &str, d: &Value, out: &mut Vec<ChatEvent>) {
        let Some(blocks) = d["message"]["content"].as_array() else {
            return;
        };
        for b in blocks {
            let activity = match (ty, b.get("type").and_then(Value::as_str)) {
                ("assistant", Some("tool_use")) => SubagentActivity::ToolStart {
                    id: b["id"].as_str().unwrap_or_default().to_string(),
                    name: b["name"].as_str().unwrap_or("tool").to_string(),
                    input: b.get("input").cloned().unwrap_or(Value::Null),
                },
                ("user", Some("tool_result")) => SubagentActivity::ToolEnd {
                    id: b["tool_use_id"].as_str().unwrap_or_default().to_string(),
                    is_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                },
                _ => continue,
            };
            out.push(ChatEvent::Subagent {
                agent: agent.to_string(),
                activity,
            });
        }
    }
}

impl ClaudeParser {
    /// Claude took in a user line. Lines are taken in the order written;
    /// an injected one is now in the turn.
    fn replayed(&mut self, text: String, out: &mut Vec<ChatEvent>) {
        let mut w = self.written.lock().unwrap();
        let Some(i) = w.iter().position(|(t, _)| *t == text) else {
            return;
        };
        let injected = w[i].1;
        w.drain(..=i);
        if injected {
            out.push(ChatEvent::InjectDelivered { text });
        }
    }
}

impl LineParser for ClaudeParser {
    fn line(&mut self, line: &str, out: &mut Vec<ChatEvent>, _writer: &Writer) {
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let ty = d.get("type").and_then(Value::as_str).unwrap_or("");
        let subtype = d.get("subtype").and_then(Value::as_str).unwrap_or("");
        if ty == "system" && subtype == "init" {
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
        if ty == "system" && subtype == "init" {
            // Every turn opens with init, including the ones Claude starts
            // by itself when a background task finishes.
            out.push(ChatEvent::TurnStarted);
        }
        if ty == "system" {
            self.subagent_event(subtype, &d, out);
            self.background_event(subtype, &d, out);
        }
        if ty == "user" && d.get("isReplay").and_then(Value::as_bool) == Some(true) {
            self.replayed(replay_text(&d["message"]["content"]), out);
            return;
        }
        // Subagent traffic carries a parent tool id; the parent's tool card
        // stands for it. Only follow mode sees its tool calls.
        let top_level = d.get("parent_tool_use_id").is_none_or(Value::is_null);
        if let Some(agent) = d.get("parent_tool_use_id").and_then(Value::as_str)
            && matches!(ty, "assistant" | "user")
        {
            self.subagent_frame(ty, agent, &d, out);
            return;
        }
        match ty {
            "stream_event" if top_level => {
                let ev = &d["event"];
                if ev.get("type").and_then(Value::as_str) == Some("content_block_start") {
                    self.updates = shows_updates(&d);
                }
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
                                let text = t.to_string();
                                out.push(if self.updates && !t.is_empty() {
                                    ChatEvent::TextDelta { text }
                                } else {
                                    ChatEvent::ThinkingDelta { text }
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "assistant" if top_level => {
                if let Some(u) = d["message"].get("usage").filter(|u| u.is_object()) {
                    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let prompt = n("input_tokens")
                        + n("cache_read_input_tokens")
                        + n("cache_creation_input_tokens");
                    if prompt > 0 {
                        self.context_tokens = Some(prompt);
                    }
                }
                let Some(blocks) = d["message"]["content"].as_array() else {
                    return;
                };
                for (ix, b) in blocks.iter().enumerate() {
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
                                out.push(if is_update(&d, ix) {
                                    ChatEvent::Text {
                                        text: t.trim_end().to_string(),
                                    }
                                } else {
                                    ChatEvent::Thinking {
                                        text: t.to_string(),
                                    }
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
                if name == "AskUserQuestion"
                    && let Some(questions) = input
                        .get("questions")
                        .cloned()
                        .and_then(|q| serde_json::from_value::<Vec<Question>>(q).ok())
                        .filter(|q| !q.is_empty())
                {
                    self.pending.lock().unwrap().insert(id.clone(), input);
                    out.push(ChatEvent::Question { id, questions });
                    return;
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

    #[test]
    fn plain_messages_stay_a_string() {
        let m = user_message("hello");
        assert_eq!(m["type"], "user");
        assert_eq!(m["message"]["content"], "hello");
    }

    #[test]
    fn attached_images_become_image_blocks() {
        let dir = std::env::temp_dir().join(format!("sai-claude-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("shot.png");
        std::fs::write(&img, [0x89, b'P', b'N', b'G']).unwrap();
        let text = attachments::compose(
            "what is this?",
            &[
                attachments::Attachment::new(img.clone()),
                attachments::Attachment::new(dir.join("notes.md")),
                attachments::Attachment::new(dir.join("missing.png")),
            ],
        );
        let m = user_message(&text);
        let blocks = m["message"]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2, "text + the one readable image");
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[0]["text"], text.as_str());
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["source"]["type"], "base64");
        assert_eq!(blocks[1]["source"]["media_type"], "image/png");
        assert_eq!(blocks[1]["source"]["data"], "iVBORw==");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn lines(buf: &Mutex<Vec<u8>>) -> Vec<Value> {
        String::from_utf8(buf.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn args_ask_for_replays() {
        let opts = StartOptions {
            cwd: ".".into(),
            resume: None,
            model: None,
            approvals: ApprovalMode::Ask,
            extra_args: vec![],
            extra_dirs: vec![],
            env: vec![],
        };
        assert!(args(&opts).iter().any(|a| a == "--replay-user-messages"));
    }

    /// An injected message is the same stdin line as a normal one; only its
    /// replay tells the two apart.
    #[test]
    fn inject_writes_a_user_line_and_its_replay_delivers_it() {
        let (w, buf) = Writer::capture();
        let written = Written::default();
        write_user(&w, &written, "run it", false).unwrap();
        write_user(&w, &written, "also say BANANA", true).unwrap();
        assert_eq!(
            lines(&buf),
            [
                json!({"type":"user","message":{"role":"user","content":"run it"}}),
                json!({"type":"user","message":{"role":"user","content":"also say BANANA"}}),
            ]
        );
        let mut p = ClaudeParser {
            written: written.clone(),
            ..Default::default()
        };
        let mut out = Vec::new();
        // Shapes captured from claude 2.1.325 with --replay-user-messages.
        for l in [
            r#"{"type":"user","message":{"role":"user","content":"run it"},"session_id":"s","parent_tool_use_id":null,"uuid":"u1","timestamp":"t","isReplay":true}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t1","type":"tool_result","content":"done","is_error":false}]},"parent_tool_use_id":null,"session_id":"s"}"#,
            r#"{"type":"user","message":{"role":"user","content":"also say BANANA"},"session_id":"s","parent_tool_use_id":null,"uuid":"u2","timestamp":"t","isReplay":true}"#,
        ] {
            p.line(l, &mut out, &w);
        }
        assert!(matches!(&out[0], ChatEvent::ToolEnd { id, .. } if id == "t1"));
        assert_eq!(
            out[1],
            ChatEvent::InjectDelivered {
                text: "also say BANANA".into()
            }
        );
        assert_eq!(out.len(), 2, "a normal message's replay adds nothing");
        assert!(written.lock().unwrap().is_empty());
    }

    /// The same words sent, then injected: the first replay is the sent one.
    #[test]
    fn replays_match_in_the_order_written() {
        let (w, _) = Writer::capture();
        let written = Written::default();
        write_user(&w, &written, "yes", false).unwrap();
        write_user(&w, &written, "yes", true).unwrap();
        let mut p = ClaudeParser {
            written,
            ..Default::default()
        };
        let replay = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"yes"},{"type":"image","source":{}}]},"parent_tool_use_id":null,"isReplay":true}"#;
        let mut out = Vec::new();
        p.line(replay, &mut out, &w);
        assert!(out.is_empty());
        p.line(replay, &mut out, &w);
        assert_eq!(out, [ChatEvent::InjectDelivered { text: "yes".into() }]);
    }

    #[test]
    fn a_failed_write_is_forgotten() {
        let written = Written::default();
        assert!(write_user(&Writer::closed(), &written, "x", true).is_err());
        assert!(written.lock().unwrap().is_empty());
    }

    fn parse(lines: &[&str]) -> Vec<ChatEvent> {
        let mut p = ClaudeParser::default();
        let w = Writer::closed();
        let mut out = Vec::new();
        for l in lines {
            p.line(l, &mut out, &w);
        }
        out
    }

    /// Frames as Claude Code 2.1.358 sends them: thinking without text, then
    /// the answer to an injected message as a thinking block of its own.
    #[test]
    fn notes_to_the_user_in_thinking_blocks_are_replies() {
        let start = r#"{"type":"stream_event","thinking_display":"updates","event":{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}},"parent_tool_use_id":null}"#;
        let ev = parse(&[
            start,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":""}},"parent_tool_use_id":null}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"","signature":"x"}]},"parent_tool_use_id":null,"thinking_display":"updates"}"#,
            start,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"Stop the recording now.\n\n"}},"parent_tool_use_id":null}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"Stop the recording now.\n\n","signature":"x"}]},"parent_tool_use_id":null,"narration_block_indexes":[0],"thinking_display":"updates"}"#,
        ]);
        let mut t = crate::Transcript::default();
        for e in &ev {
            t.apply(e);
        }
        assert_eq!(
            t.items,
            [
                crate::Item::Thinking(String::new()),
                crate::Item::Assistant("Stop the recording now.".into()),
            ]
        );
    }

    /// Thinking that is shown as such (older models, summaries) stays so.
    #[test]
    fn shown_thinking_stays_thinking() {
        let ev = parse(&[
            r#"{"type":"stream_event","thinking_display":"summarized","event":{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}},"parent_tool_use_id":null}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Hmm."}},"parent_tool_use_id":null}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"Hmm."}]},"parent_tool_use_id":null}"#,
        ]);
        assert_eq!(
            ev,
            [
                ChatEvent::ThinkingDelta {
                    text: "Hmm.".into()
                },
                ChatEvent::Thinking {
                    text: "Hmm.".into()
                },
            ]
        );
    }

    #[test]
    fn ask_user_question_becomes_a_question() {
        let ev = parse(&[
            r#"{"type":"control_request","request_id":"q1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Show counts?","header":"Counts","options":[{"label":"Store page","description":"Only there"},{"label":"Everywhere","description":""}],"multiSelect":false}]}}}"#,
        ]);
        let ChatEvent::Question { id, questions } = &ev[0] else {
            panic!("{ev:?}")
        };
        assert_eq!(id, "q1");
        assert_eq!(questions[0].options[1].label, "Everywhere");
        assert!(!questions[0].multi_select);

        let input = serde_json::json!({"questions":[{"question":"A?"},{"question":"B?"}]});
        let out = question_input(input, &["x".into(), String::new()], None);
        assert_eq!(out["answers"], serde_json::json!({"A?": "x"}));
        assert!(out["questions"].is_array());
        let out = question_input(serde_json::json!({"questions":[]}), &[], Some("neither"));
        assert_eq!(out["response"], "neither");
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
        assert_eq!(ev[1], ChatEvent::TurnStarted);
        let ev = &ev[1..];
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

    /// `result.usage` sums every API call in the turn; the meter must show
    /// the last top-level call's prompt instead, ignoring subagent calls.
    #[test]
    fn context_is_last_call_not_turn_sum() {
        let ev = parse(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}],"usage":{"input_tokens":3,"cache_read_input_tokens":30000,"cache_creation_input_tokens":500,"output_tokens":40}},"parent_tool_use_id":null}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"sub"}],"usage":{"input_tokens":9,"cache_read_input_tokens":90000,"cache_creation_input_tokens":0,"output_tokens":5}},"parent_tool_use_id":"t1"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}],"usage":{"input_tokens":2,"cache_read_input_tokens":30500,"cache_creation_input_tokens":700,"output_tokens":12}},"parent_tool_use_id":null}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":5,"cache_read_input_tokens":60500,"cache_creation_input_tokens":1200,"output_tokens":52},"modelUsage":{"m":{"contextWindow":200000}}}"#,
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"usage":{"input_tokens":0}}"#,
        ]);
        let usages: Vec<_> = ev
            .iter()
            .filter_map(|e| match e {
                ChatEvent::TurnDone { usage: Some(u), .. } => Some(u),
                _ => None,
            })
            .collect();
        assert_eq!(usages[0].context_tokens, Some(2 + 30500 + 700));
        assert_eq!(usages[0].cache_read_tokens, 60500);
        // A turn with no assistant call doesn't reuse the previous turn's figure.
        assert_eq!(usages[1].context_tokens, None);
    }

    /// Shapes captured from claude 2.1.325: a background `sleep`, then the
    /// turn Claude starts by itself when it finishes.
    #[test]
    fn background_tasks() {
        let ev = parse(&[
            r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","run_id":"r","task_type":"local_bash","description":"Sleep 6 seconds"}]}"#,
            r#"{"type":"system","subtype":"task_started","task_id":"b1","run_id":"r","tool_use_id":"t1","description":"Sleep 6 seconds","is_backgrounded":true,"task_type":"local_bash"}"#,
            r#"{"type":"system","subtype":"task_updated","task_id":"b1","patch":{"status":"completed"}}"#,
            r#"{"type":"system","subtype":"task_notification","task_id":"b1","tool_use_id":"t1","status":"completed","summary":"done"}"#,
            r#"{"type":"system","subtype":"background_tasks_changed","tasks":[]}"#,
            r#"{"type":"system","subtype":"init","session_id":"s1","model":"m"}"#,
        ]);
        let lists: Vec<&Vec<BackgroundTask>> = ev
            .iter()
            .filter_map(|e| match e {
                ChatEvent::BackgroundTasks { tasks } => Some(tasks),
                _ => None,
            })
            .collect();
        assert_eq!(lists.len(), 3);
        assert_eq!(lists[0][0].tool_id, None);
        assert_eq!(lists[1][0].tool_id.as_deref(), Some("t1"));
        assert_eq!(lists[1][0].kind_label(), "shell");
        assert!(lists[2].is_empty());
        assert!(ev.contains(&ChatEvent::TurnStarted));
    }

    #[test]
    fn subagent_frames_are_skipped() {
        let ev = parse(&[
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"sub"}},"parent_tool_use_id":"t9"}"#,
        ]);
        assert!(ev.is_empty());
    }

    /// Shapes captured from claude 2.1.325 (trimmed): one foreground and one
    /// background agent, each reading a file. Both stream their tool calls
    /// into the main output tagged with the Agent call's id, the background
    /// one even after the main turn's `result`. Only `Subagent` events come
    /// out of them: no transcript items, and the context meter keeps the
    /// main agent's figure.
    #[test]
    fn subagent_tools_are_tagged_for_follow_only() {
        let ev = parse(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_fg","name":"Agent","input":{"description":"Read f1 and f2 first lines","subagent_type":"general-purpose","prompt":"…","run_in_background":false}}],"usage":{"input_tokens":2,"cache_read_input_tokens":1000,"cache_creation_input_tokens":0,"output_tokens":5}},"parent_tool_use_id":null}"#,
            r#"{"type":"system","subtype":"task_started","task_id":"a26a","run_id":"r1","tool_use_id":"toolu_fg","description":"Read f1 and f2 first lines","subagent_type":"general-purpose","is_backgrounded":false,"spawn_depth":1,"task_type":"local_agent","prompt":"…"}"#,
            r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"a7e2","run_id":"r2","task_type":"local_agent","subagent_type":"general-purpose","description":"Read f3 and f4 first lines"}]}"#,
            r#"{"type":"system","subtype":"task_started","task_id":"a7e2","run_id":"r2","tool_use_id":"toolu_bg","description":"Read f3 and f4 first lines","subagent_type":"general-purpose","is_backgrounded":true,"spawn_depth":1,"task_type":"local_agent","prompt":"…"}"#,
            r#"{"type":"system","subtype":"task_progress","task_id":"a26a","tool_use_id":"toolu_fg","description":"Reading f1.txt","last_tool_name":"Read"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_r1","name":"Read","input":{"file_path":"/tmp/follow-scratch/f1.txt"},"caller":{"type":"direct"}}],"usage":{"input_tokens":2,"cache_creation_input_tokens":34335,"cache_read_input_tokens":0,"output_tokens":17}},"parent_tool_use_id":"toolu_fg","agent_id":"a26a","subagent_type":"general-purpose","task_description":"Read f1 and f2 first lines"}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_r1","type":"tool_result","content":"1\tfile1 line 1\n"}]},"parent_tool_use_id":"toolu_fg","agent_id":"a26a"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"f1: file1 line 1"}]},"parent_tool_use_id":"toolu_fg"}"#,
            r#"{"type":"system","subtype":"task_notification","task_id":"a26a","tool_use_id":"toolu_fg","status":"completed","output_file":"/var/tmp/x/tasks/a26a.output","summary":"done"}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_fg","type":"tool_result","content":"f1: file1 line 1"}]},"parent_tool_use_id":null}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":4},"modelUsage":{}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_r3","name":"Read","input":{"file_path":"/tmp/follow-scratch/f3.txt"}}]},"parent_tool_use_id":"toolu_bg","agent_id":"a7e2"}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_r3","type":"tool_result","content":"oops","is_error":true}]},"parent_tool_use_id":"toolu_bg"}"#,
            r#"{"type":"system","subtype":"task_started","task_id":"bm3y","tool_use_id":"toolu_sleep","description":"sleep","is_backgrounded":false,"task_type":"local_bash"}"#,
            r#"{"type":"system","subtype":"task_notification","task_id":"bm3y","tool_use_id":"toolu_sleep","status":"completed","output_file":""}"#,
            r#"{"type":"system","subtype":"task_notification","task_id":"a7e2","tool_use_id":"toolu_bg","status":"completed","output_file":"/var/tmp/x/tasks/a7e2.output","summary":"done"}"#,
        ]);
        let sub: Vec<(&str, &SubagentActivity)> = ev
            .iter()
            .filter_map(|e| match e {
                ChatEvent::Subagent { agent, activity } => Some((agent.as_str(), activity)),
                _ => None,
            })
            .collect();
        assert_eq!(
            sub,
            vec![
                (
                    "toolu_fg",
                    &SubagentActivity::Started {
                        kind: "general-purpose".into(),
                        description: "Read f1 and f2 first lines".into(),
                        background: false,
                    }
                ),
                (
                    "toolu_bg",
                    &SubagentActivity::Started {
                        kind: "general-purpose".into(),
                        description: "Read f3 and f4 first lines".into(),
                        background: true,
                    }
                ),
                (
                    "toolu_fg",
                    &SubagentActivity::ToolStart {
                        id: "toolu_r1".into(),
                        name: "Read".into(),
                        input: serde_json::json!({"file_path": "/tmp/follow-scratch/f1.txt"}),
                    }
                ),
                (
                    "toolu_fg",
                    &SubagentActivity::ToolEnd {
                        id: "toolu_r1".into(),
                        is_error: false
                    }
                ),
                ("toolu_fg", &SubagentActivity::Done),
                (
                    "toolu_bg",
                    &SubagentActivity::ToolStart {
                        id: "toolu_r3".into(),
                        name: "Read".into(),
                        input: serde_json::json!({"file_path": "/tmp/follow-scratch/f3.txt"}),
                    }
                ),
                (
                    "toolu_bg",
                    &SubagentActivity::ToolEnd {
                        id: "toolu_r3".into(),
                        is_error: true
                    }
                ),
                ("toolu_bg", &SubagentActivity::Done),
            ]
        );
        // The transcript sees only the main agent: its Agent call and result.
        let mut t = crate::Transcript::default();
        for e in &ev {
            t.apply(e);
        }
        let tools: Vec<&str> = t
            .items
            .iter()
            .filter_map(|i| match i {
                crate::Item::Tool { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(tools, vec!["Agent"]);
        assert!(!ev.iter().any(|e| matches!(e, ChatEvent::Text { .. })));
        let ChatEvent::TurnDone { usage: Some(u), .. } = ev
            .iter()
            .find(|e| matches!(e, ChatEvent::TurnDone { .. }))
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(u.context_tokens, Some(1002));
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
            env: Vec::new(),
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
