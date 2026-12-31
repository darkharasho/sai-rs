//! Codex over `codex app-server` (newline-delimited JSON-RPC without the
//! `jsonrpc` field).
//!
//! Handshake: `initialize` → `initialized` → `thread/start` (or
//! `thread/resume`). Each user message is a `turn/start`. Approvals arrive as
//! server requests (`item/*/requestApproval`) and are answered with
//! `{"decision": "accept" | "decline"}`. Field names were checked against
//! codex-cli 0.172 (note `approvalPolicy` is kebab-case: `on-request`).
//!
//! An injected message is a `turn/steer` on the active turn. Codex takes it
//! at its next step and reports it as a `userMessage` item carrying our
//! `clientUserMessageId`, always before `turn/completed`; a steer that
//! arrives after the turn ended fails ("no active turn to steer").

use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
    sync::{Arc, Mutex},
};

use async_channel::Sender;
use serde_json::{Value, json};

use super::{ApprovalMode, Injected, Session, StartOptions};
use crate::{
    attachments,
    event::{ChatEvent, ModelChoice, SubagentActivity, Usage},
    process::{LineParser, Process, Writer},
};

#[derive(Clone, Debug, PartialEq)]
enum Pending {
    Initialize,
    Thread,
    Turn,
    /// A `turn/steer`, by its client message id.
    Steer(String),
    /// `model/list`, after a turn failed on its model.
    Models,
    Other,
}

#[derive(Clone, Debug)]
enum ApprovalKind {
    Decision,
    Permissions(Value),
    /// A `requestUserInput` call, shown as a question: its question ids.
    Input(Vec<String>),
}

/// The reply to a `requestUserInput` call: per question id, its answer
/// (a typed reply answers the first question).
fn input_answers(ids: &[String], answers: &[String], reply: Option<&str>) -> Value {
    let map: serde_json::Map<String, Value> = ids
        .iter()
        .enumerate()
        .map(|(i, qid)| {
            let a = match reply {
                Some(r) if i == 0 => vec![r.to_string()],
                Some(_) => Vec::new(),
                None => answers
                    .get(i)
                    .filter(|a| !a.is_empty())
                    .map(|a| a.split(", ").map(str::to_string).collect())
                    .unwrap_or_default(),
            };
            (qid.clone(), json!({ "answers": a }))
        })
        .collect();
    json!({ "answers": map })
}

struct State {
    opts: StartOptions,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    thread_id: Option<String>,
    turn_id: Option<String>,
    /// Messages sent before the thread was ready.
    queued: Vec<String>,
    interrupt_queued: bool,
    approvals: HashMap<String, (Value, ApprovalKind)>,
    /// Steered messages not in the turn yet, oldest first.
    steers: Vec<Steer>,
}

struct Steer {
    /// Our `clientUserMessageId`.
    id: String,
    text: String,
    /// Codex accepted the steer.
    accepted: bool,
}

impl State {
    fn take_steer(&mut self, id: &str) -> Option<String> {
        let i = self.steers.iter().position(|s| s.id == id)?;
        Some(self.steers.remove(i).text)
    }
}

impl State {
    /// Add `text` to the active turn, if there is one.
    fn steer(&mut self, w: &Writer, text: &str, client_id: &str) -> io::Result<Injected> {
        let (Some(thread), Some(turn)) = (self.thread_id.clone(), self.turn_id.clone()) else {
            return Ok(Injected::Queue);
        };
        let params = json!({
            "threadId": thread,
            "expectedTurnId": turn,
            "input": input_items(text),
            "clientUserMessageId": client_id,
        });
        self.steers.push(Steer {
            id: client_id.to_string(),
            text: text.to_string(),
            accepted: false,
        });
        if let Err(e) = self.request(w, "turn/steer", params, Pending::Steer(client_id.into())) {
            self.take_steer(client_id);
            return Err(e);
        }
        Ok(Injected::Sent)
    }

    fn request(
        &mut self,
        w: &Writer,
        method: &str,
        params: Value,
        kind: Pending,
    ) -> io::Result<()> {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, kind);
        w.write_json(&json!({ "id": id, "method": method, "params": params }))
    }

    fn turn_params(&self, text: &str) -> Value {
        let cwd = self.opts.cwd.to_string_lossy().to_string();
        let roots: Vec<String> = std::iter::once(cwd.clone())
            .chain(
                self.opts
                    .extra_dirs
                    .iter()
                    .map(|d| d.to_string_lossy().into_owned()),
            )
            .collect();
        let (approval, sandbox) = match self.opts.approvals {
            ApprovalMode::Ask | ApprovalMode::AutoEdits => (
                "on-request",
                json!({ "type": "workspaceWrite", "writableRoots": roots, "networkAccess": true }),
            ),
            ApprovalMode::Bypass => ("never", json!({ "type": "dangerFullAccess" })),
        };
        let mut p = json!({
            "threadId": self.thread_id,
            "input": input_items(text),
            "cwd": cwd,
            "summary": "concise",
            "approvalPolicy": approval,
            "sandboxPolicy": sandbox,
        });
        if let Some(m) = &self.opts.model {
            p["model"] = json!(m);
        }
        p
    }

    fn start_turn(&mut self, w: &Writer, text: &str) -> io::Result<()> {
        let params = self.turn_params(text);
        self.request(w, "turn/start", params, Pending::Turn)
    }
}

/// A turn's `input`: the text, then each attached image as a
/// `localImage` (codex reads and sizes it; the text keeps the paths too).
fn input_items(text: &str) -> Value {
    let mut items = vec![json!({ "type": "text", "text": text })];
    items.extend(
        attachments::images(text)
            .into_iter()
            .filter(|p| p.is_file())
            .map(|p| json!({ "type": "localImage", "path": p })),
    );
    Value::Array(items)
}

pub struct CodexSession {
    process: Process,
    state: Arc<Mutex<State>>,
}

impl CodexSession {
    pub fn start(
        program: &Path,
        opts: StartOptions,
        events: Sender<ChatEvent>,
    ) -> io::Result<Self> {
        let cwd = opts.cwd.clone();
        let env_owned = opts.env.clone();
        let env: Vec<(&str, &str)> = env_owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut args: Vec<std::ffi::OsString> = vec!["app-server".into()];
        args.extend(opts.extra_args.iter().map(Into::into));
        let state = Arc::new(Mutex::new(State {
            opts,
            next_id: 0,
            pending: HashMap::new(),
            thread_id: None,
            turn_id: None,
            queued: Vec::new(),
            interrupt_queued: false,
            approvals: HashMap::new(),
            steers: Vec::new(),
        }));
        let parser = CodexParser {
            state: state.clone(),
            ..Default::default()
        };
        let process = Process::spawn(program, &args, &cwd, &env, parser, events)?;
        state.lock().unwrap().request(
            &process.writer,
            "initialize",
            json!({ "clientInfo": { "name": "sai-rs", "version": env!("CARGO_PKG_VERSION") } }),
            Pending::Initialize,
        )?;
        Ok(Self { process, state })
    }
}

impl Session for CodexSession {
    fn send(&mut self, text: &str) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.thread_id.is_none() {
            s.queued.push(text.to_string());
            return Ok(());
        }
        s.start_turn(&self.process.writer, text)
    }

    fn inject(&mut self, text: &str) -> io::Result<Injected> {
        let id = format!("sai-{}", uuid::Uuid::new_v4());
        self.state
            .lock()
            .unwrap()
            .steer(&self.process.writer, text, &id)
    }

    fn interrupt(&mut self) {
        let mut s = self.state.lock().unwrap();
        match (s.thread_id.clone(), s.turn_id.clone()) {
            (Some(thread), Some(turn)) => {
                let _ = s.request(
                    &self.process.writer,
                    "turn/interrupt",
                    json!({ "threadId": thread, "turnId": turn }),
                    Pending::Other,
                );
            }
            // turn/start hasn't answered yet; interrupt once it does.
            _ => s.interrupt_queued = true,
        }
    }

    fn set_model(&mut self, model: &str) -> bool {
        // Each turn names its model.
        self.state.lock().unwrap().opts.model = Some(model.to_string());
        true
    }

    fn respond(&mut self, approval_id: &str, allow: bool) -> io::Result<()> {
        let Some((raw_id, kind)) = self.state.lock().unwrap().approvals.remove(approval_id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Codex isn't waiting on that request any more",
            ));
        };
        let result = match kind {
            ApprovalKind::Input(ids) => input_answers(&ids, &[], None),
            ApprovalKind::Decision => {
                json!({ "decision": if allow { "accept" } else { "decline" } })
            }
            ApprovalKind::Permissions(requested) => {
                json!({ "permissions": if allow { requested } else { json!([]) } })
            }
        };
        self.process
            .writer
            .write_json(&json!({ "id": raw_id, "result": result }))
    }

    fn answer_questions(
        &mut self,
        id: &str,
        answers: &[String],
        reply: Option<&str>,
    ) -> io::Result<()> {
        let mut st = self.state.lock().unwrap();
        let Some((raw_id, ApprovalKind::Input(ids))) = st.approvals.remove(id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Codex isn't waiting on that question any more",
            ));
        };
        drop(st);
        let result = input_answers(&ids, answers, reply);
        self.process
            .writer
            .write_json(&json!({ "id": raw_id, "result": result }))
    }
}

#[derive(Default)]
pub struct CodexParser {
    state: Arc<Mutex<State>>,
    /// agentMessage items that streamed deltas (their completion is a no-op).
    streamed: HashSet<String>,
    /// Last agentMessage item that produced text, to separate messages.
    last_text_item: Option<String>,
    text_since_tool: bool,
    usage: Option<Usage>,
    /// The turn's last reported error: a failed turn repeats it as it ends.
    last_error: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            opts: StartOptions {
                cwd: ".".into(),
                resume: None,
                model: None,
                approvals: ApprovalMode::Ask,
                extra_args: vec![],
                extra_dirs: vec![],
                env: Vec::new(),
            },
            next_id: 0,
            pending: HashMap::new(),
            thread_id: None,
            turn_id: None,
            queued: Vec::new(),
            interrupt_queued: false,
            approvals: HashMap::new(),
            steers: Vec::new(),
        }
    }
}

/// The models in a `model/list` answer, Codex's default first.
fn model_choices(result: &Value) -> Vec<ModelChoice> {
    let mut models: Vec<&Value> = result["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["hidden"] != true)
        .collect();
    models.sort_by_key(|m| m["isDefault"] != true);
    models
        .into_iter()
        .filter_map(|m| {
            let id = s(m, "model").or_else(|| s(m, "id"))?;
            Some(ModelChoice {
                name: s(m, "displayName").unwrap_or_else(|| id.clone()),
                description: s(m, "description").unwrap_or_default(),
                id,
            })
        })
        .collect()
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

impl CodexParser {
    fn text(&mut self, item_id: &str, text: &str, out: &mut Vec<ChatEvent>) {
        if self.last_text_item.as_deref() != Some(item_id) {
            if self.text_since_tool {
                out.push(ChatEvent::TextDelta {
                    text: "\n\n".into(),
                });
            }
            self.last_text_item = Some(item_id.to_string());
        }
        self.text_since_tool = true;
        out.push(ChatEvent::TextDelta {
            text: text.to_string(),
        });
    }

    fn tool_start(&mut self, item: &Value, out: &mut Vec<ChatEvent>) {
        let Some((id, name, input)) = tool_call(item) else {
            return;
        };
        self.text_since_tool = false;
        out.push(ChatEvent::ToolStart { id, name, input });
    }

    fn tool_end(&mut self, item: &Value, out: &mut Vec<ChatEvent>) {
        if let Some((id, output, is_error)) = tool_result(item) {
            out.push(ChatEvent::ToolEnd {
                id,
                output,
                is_error,
            });
        }
    }

    /// Traffic from a sub-agent's own thread: its tool calls go to follow
    /// mode; its text, usage and turn end aren't the chat's.
    fn subagent_notification(&mut self, method: &str, thread: &str, p: &Value) -> Vec<ChatEvent> {
        let item = &p["item"];
        let activity = match method {
            "item/started" => tool_call(item)
                .map(|(id, name, input)| SubagentActivity::ToolStart { id, name, input }),
            "item/completed" => tool_result(item)
                .map(|(id, _, is_error)| SubagentActivity::ToolEnd { id, is_error }),
            _ => None,
        };
        activity
            .map(|activity| ChatEvent::Subagent {
                agent: thread.to_string(),
                activity,
            })
            .into_iter()
            .collect()
    }
}

/// A sub-agent starting or finishing, as the parent thread reports it.
fn subagent_activity(item: &Value) -> Option<ChatEvent> {
    let agent = s(item, "agentThreadId")?;
    let activity = match s(item, "kind").as_deref() {
        Some("started") => SubagentActivity::Started {
            kind: String::new(),
            // `/root/file_lines` → `file lines`
            description: s(item, "agentPath")
                .and_then(|p| p.rsplit('/').next().map(|n| n.replace('_', " ")))
                .unwrap_or_default(),
            background: false,
        },
        Some("completed" | "failed" | "interrupted" | "closed") => SubagentActivity::Done,
        _ => return None,
    };
    Some(ChatEvent::Subagent { agent, activity })
}

/// A tool item's id, the tool name the rest of sai-rs uses, and its input.
fn tool_call(item: &Value) -> Option<(String, String, Value)> {
    let id = s(item, "id").unwrap_or_default();
    let (name, input) = match item.get("type").and_then(Value::as_str) {
        Some("commandExecution") => (
            "Bash".to_string(),
            json!({ "command": s(item, "command").unwrap_or_default() }),
        ),
        Some("fileChange") => (
            "Edit".to_string(),
            item.get("changes").cloned().unwrap_or(Value::Null),
        ),
        Some("mcpToolCall") => (
            format!(
                "mcp__{}__{}",
                s(item, "server").unwrap_or_default(),
                s(item, "tool").unwrap_or_default()
            ),
            item.get("arguments").cloned().unwrap_or(Value::Null),
        ),
        Some("webSearch") => (
            "WebSearch".to_string(),
            json!({ "query": s(item, "query") }),
        ),
        Some("todoList") => (
            "TodoWrite".to_string(),
            item.get("items").cloned().unwrap_or(Value::Null),
        ),
        _ => return None,
    };
    Some((id, name, input))
}

/// A finished tool item's id, output and whether it failed.
fn tool_result(item: &Value) -> Option<(String, String, bool)> {
    let id = s(item, "id").unwrap_or_default();
    let status = s(item, "status").unwrap_or_default();
    let (output, failed) = match item.get("type").and_then(Value::as_str) {
        Some("commandExecution") => {
            let code = item.get("exitCode").and_then(Value::as_i64);
            let mut out = s(item, "aggregatedOutput").unwrap_or_default();
            if let Some(c) = code
                && c != 0
            {
                out.push_str(&format!("\n(exit {c})"));
            }
            (out, code.is_some_and(|c| c != 0))
        }
        Some("mcpToolCall") => {
            if let Some(msg) = item.pointer("/error/message").and_then(Value::as_str) {
                (msg.to_string(), true)
            } else {
                let text = item
                    .pointer("/result/content")
                    .and_then(Value::as_array)
                    .map(|c| {
                        c.iter()
                            .filter_map(|x| x.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                (text, false)
            }
        }
        Some("fileChange") | Some("webSearch") | Some("todoList") => (String::new(), false),
        _ => return None,
    };
    Some((
        id,
        output,
        failed || (!status.is_empty() && status != "completed"),
    ))
}

impl CodexParser {
    fn server_request(&mut self, d: &Value, method: &str, out: &mut Vec<ChatEvent>, w: &Writer) {
        let id = d["id"].clone();
        let p = &d["params"];
        let reply = |result: Value| {
            let _ = w.write_json(&json!({ "id": id, "result": result }));
        };
        match method {
            "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval" => {
                let key = id.to_string();
                let (title, detail, kind) = match method {
                    "item/commandExecution/requestApproval" => (
                        "Allow command?".to_string(),
                        s(p, "command").or(s(p, "reason")).unwrap_or_default(),
                        ApprovalKind::Decision,
                    ),
                    "item/fileChange/requestApproval" => (
                        "Allow file changes?".to_string(),
                        s(p, "reason")
                            .or_else(|| s(p, "grantRoot").map(|r| format!("Write access to {r}")))
                            .unwrap_or_default(),
                        ApprovalKind::Decision,
                    ),
                    _ => (
                        "Allow permissions?".to_string(),
                        p.get("permissions")
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                        ApprovalKind::Permissions(
                            p.get("permissions").cloned().unwrap_or(json!([])),
                        ),
                    ),
                };
                self.state
                    .lock()
                    .unwrap()
                    .approvals
                    .insert(key.clone(), (id.clone(), kind));
                let tool = method.split('/').nth(1).unwrap_or("").to_string();
                out.push(ChatEvent::Approval {
                    id: key,
                    title,
                    detail,
                    tool,
                });
            }
            "item/tool/requestUserInput" => {
                let key = id.to_string();
                let mut ids = Vec::new();
                let questions: Vec<crate::event::Question> = p["questions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|q| {
                        ids.push(s(q, "id").unwrap_or_default());
                        crate::event::Question {
                            question: s(q, "question").unwrap_or_default(),
                            header: s(q, "header").unwrap_or_default(),
                            options: q["options"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|o| crate::event::QuestionOption {
                                    label: s(o, "label").unwrap_or_default(),
                                    description: s(o, "description").unwrap_or_default(),
                                })
                                .collect(),
                            multi_select: false,
                        }
                    })
                    .collect();
                self.state
                    .lock()
                    .unwrap()
                    .approvals
                    .insert(key.clone(), (id.clone(), ApprovalKind::Input(ids)));
                out.push(ChatEvent::Question { id: key, questions });
            }
            "mcpServer/elicitation/request" => reply(json!({ "action": "decline" })),
            "item/tool/call" => reply(json!({
                "success": false,
                "contentItems": [{ "type": "inputText", "text": "Not supported by sai-rs" }],
            })),
            _ => {
                let _ = w.write_json(&json!({
                    "id": id,
                    "error": { "code": -32601, "message": format!("sai-rs doesn't handle {method}") },
                }));
            }
        }
    }

    fn response(&mut self, d: &Value, out: &mut Vec<ChatEvent>, w: &Writer) {
        let Some(id) = d.get("id").and_then(Value::as_u64) else {
            return;
        };
        let mut st = self.state.lock().unwrap();
        let Some(kind) = st.pending.remove(&id) else {
            return;
        };
        if let Some(err) = d.get("error") {
            if let Pending::Steer(id) = &kind {
                // The turn ended first: the app sends it as a new message.
                if let Some(text) = st.take_steer(id) {
                    out.push(ChatEvent::InjectFailed { text });
                }
                return;
            }
            if kind == Pending::Models {
                return; // The turn's own error is already in the chat.
            }
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("request failed");
            out.push(ChatEvent::Error {
                message: format!("Codex: {msg}"),
            });
            if kind == Pending::Turn {
                out.push(ChatEvent::TurnDone {
                    usage: None,
                    stop_reason: Some("error".into()),
                });
            }
            return;
        }
        let r = &d["result"];
        match kind {
            Pending::Initialize => {
                let _ = w.write_json(&json!({ "method": "initialized" }));
                let cwd = st.opts.cwd.to_string_lossy().to_string();
                let (method, params) = match st.opts.resume.clone() {
                    Some(t) => ("thread/resume", json!({ "threadId": t })),
                    None => ("thread/start", json!({ "cwd": cwd })),
                };
                let _ = st.request(w, method, params, Pending::Thread);
            }
            Pending::Thread => {
                let id = r
                    .pointer("/thread/id")
                    .or(r.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let model = r
                    .get("model")
                    .or(r.pointer("/thread/model"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(id) = id {
                    st.thread_id = Some(id.clone());
                    out.push(ChatEvent::Session { id, model });
                    for text in std::mem::take(&mut st.queued) {
                        let _ = st.start_turn(w, &text);
                    }
                }
            }
            Pending::Turn => {
                st.turn_id = r
                    .pointer("/turn/id")
                    .or(r.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if std::mem::take(&mut st.interrupt_queued)
                    && let (Some(thread), Some(turn)) = (st.thread_id.clone(), st.turn_id.clone())
                {
                    let _ = st.request(
                        w,
                        "turn/interrupt",
                        json!({ "threadId": thread, "turnId": turn }),
                        Pending::Other,
                    );
                }
            }
            Pending::Steer(id) => {
                if let Some(s) = st.steers.iter_mut().find(|s| s.id == id) {
                    s.accepted = true;
                }
            }
            Pending::Models => {
                let models = model_choices(r);
                if !models.is_empty() {
                    out.push(ChatEvent::ModelChoices { models });
                }
            }
            Pending::Other => {}
        }
    }
}

impl LineParser for CodexParser {
    fn line(&mut self, line: &str, out: &mut Vec<ChatEvent>, w: &Writer) {
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let method = d.get("method").and_then(Value::as_str).map(str::to_string);
        let has_id = d.get("id").is_some_and(|v| !v.is_null());
        match (method, has_id) {
            (None, true) => self.response(&d, out, w),
            (Some(m), true) => self.server_request(&d, &m, out, w),
            (Some(m), false) => {
                let p = &d["params"];
                // Sub-agents run in threads of their own on this connection.
                let main = self.state.lock().unwrap().thread_id.clone();
                if let (Some(thread), Some(main)) = (s(p, "threadId"), main)
                    && thread != main
                {
                    out.extend(self.subagent_notification(&m, &thread, p));
                    return;
                }
                if m == "item/started"
                    && p.pointer("/item/type").and_then(Value::as_str) == Some("subAgentActivity")
                {
                    out.extend(subagent_activity(&p["item"]));
                    return;
                }
                match m.as_str() {
                    "item/agentMessage/delta" => {
                        let item = s(p, "itemId").unwrap_or_default();
                        if let Some(t) = p.get("delta").and_then(Value::as_str) {
                            self.streamed.insert(item.clone());
                            self.text(&item, t, out);
                        }
                    }
                    "item/reasoning/summaryTextDelta" => {
                        if let Some(t) = p.get("delta").and_then(Value::as_str) {
                            out.push(ChatEvent::ThinkingDelta {
                                text: t.to_string(),
                            });
                        }
                    }
                    "item/commandExecution/outputDelta" => {
                        if let (Some(id), Some(t)) = (s(p, "itemId"), s(p, "delta")) {
                            out.push(ChatEvent::ToolOutputDelta { id, text: t });
                        }
                    }
                    "item/started"
                        if p.pointer("/item/type").and_then(Value::as_str)
                            == Some("userMessage") =>
                    {
                        let mut st = self.state.lock().unwrap();
                        if let Some(id) = s(&p["item"], "clientId")
                            && let Some(text) = st.take_steer(&id)
                        {
                            out.push(ChatEvent::InjectDelivered { text });
                        }
                    }
                    "item/started" => self.tool_start(&p["item"], out),
                    "item/completed" => {
                        let item = &p["item"];
                        if item.get("type").and_then(Value::as_str) == Some("agentMessage") {
                            let id = s(item, "id").unwrap_or_default();
                            // Final answers can arrive whole, with no deltas.
                            if !self.streamed.contains(&id)
                                && let Some(t) = item.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                self.text(&id, t, out);
                            }
                        } else {
                            self.tool_end(item, out);
                        }
                    }
                    "thread/tokenUsage/updated" => {
                        let u = &p["tokenUsage"];
                        let n = |ptr: &str| u.pointer(ptr).and_then(Value::as_u64).unwrap_or(0);
                        self.usage = Some(Usage {
                            input_tokens: n("/last/inputTokens"),
                            output_tokens: n("/last/outputTokens"),
                            cache_read_tokens: n("/last/cachedInputTokens"),
                            cache_write_tokens: n("/last/cacheWriteInputTokens"),
                            cost_usd: None,
                            context_tokens: u.pointer("/last/totalTokens").and_then(Value::as_u64),
                            context_window: u.get("modelContextWindow").and_then(Value::as_u64),
                        });
                    }
                    "turn/completed" => {
                        let turn = &p["turn"];
                        let status = s(turn, "status").unwrap_or_default();
                        if status == "failed" {
                            let msg = turn
                                .pointer("/error/message")
                                .and_then(Value::as_str)
                                .unwrap_or("turn failed");
                            if self.last_error.as_deref() != Some(msg) {
                                out.push(ChatEvent::Error {
                                    message: msg.to_string(),
                                });
                            }
                        }
                        self.last_error = None;
                        let mut st = self.state.lock().unwrap();
                        if turn
                            .pointer("/error/codexErrorInfo")
                            .and_then(Value::as_str)
                            == Some("modelNotFound")
                        {
                            let _ = st.request(w, "model/list", json!({}), Pending::Models);
                        }
                        st.turn_id = None;
                        // Accepted but never taken in (Codex always reports
                        // it before the turn ends): send it anew.
                        let (dropped, waiting): (Vec<Steer>, Vec<Steer>) =
                            std::mem::take(&mut st.steers)
                                .into_iter()
                                .partition(|s| s.accepted);
                        st.steers = waiting;
                        out.extend(
                            dropped
                                .into_iter()
                                .map(|s| ChatEvent::InjectFailed { text: s.text }),
                        );
                        drop(st);
                        self.last_text_item = None;
                        self.text_since_tool = false;
                        out.push(ChatEvent::TurnDone {
                            usage: self.usage.take(),
                            stop_reason: Some(status),
                        });
                    }
                    "error" => {
                        let msg = p
                            .pointer("/error/message")
                            .or(p.get("message"))
                            .and_then(Value::as_str)
                            .unwrap_or("Codex error");
                        self.last_error = Some(msg.to_string());
                        out.push(ChatEvent::Error {
                            message: msg.to_string(),
                        });
                    }
                    _ => {}
                }
            }
            (None, false) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attached_images_become_local_images() {
        assert_eq!(input_items("hi"), json!([{ "type": "text", "text": "hi" }]));
        let dir = std::env::temp_dir().join(format!("sai-codex-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("a.jpg");
        std::fs::write(&img, b"x").unwrap();
        let text = attachments::compose(
            "see",
            &[
                attachments::Attachment::new(img.clone()),
                attachments::Attachment::new(dir.join("b.rs")),
            ],
        );
        assert_eq!(
            input_items(&text),
            json!([
                { "type": "text", "text": text },
                { "type": "localImage", "path": img },
            ])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Notification shapes captured from codex-cli 0.172.
    #[test]
    fn real_turn() {
        let mut p = CodexParser::default();
        let w = Writer::closed();
        let mut out = Vec::new();
        for l in [
            r#"{"method":"item/started","params":{"item":{"type":"agentMessage","id":"m1","text":""},"threadId":"t","turnId":"u"}}"#,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"u","itemId":"m1","delta":"I'll run"}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","id":"m1","text":"I'll run"}}}"#,
            r#"{"method":"item/started","params":{"item":{"type":"commandExecution","id":"e1","command":"/bin/bash -lc 'touch x'","status":"inProgress"}}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"commandExecution","id":"e1","command":"x","status":"completed","aggregatedOutput":null,"exitCode":0}}}"#,
            r#"{"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"total":{"totalTokens":9},"last":{"totalTokens":20844,"inputTokens":20839,"cachedInputTokens":20703,"cacheWriteInputTokens":0,"outputTokens":5},"modelContextWindow":258400}}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","id":"m2","text":"done","phase":"final_answer"}}}"#,
            r#"{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"u","status":"completed"}}}"#,
        ] {
            p.line(l, &mut out, &w);
        }
        assert_eq!(
            out[0],
            ChatEvent::TextDelta {
                text: "I'll run".into()
            }
        );
        assert!(
            matches!(&out[1], ChatEvent::ToolStart { name, input, .. } if name == "Bash" && input["command"].as_str().unwrap().contains("touch"))
        );
        assert!(matches!(
            &out[2],
            ChatEvent::ToolEnd {
                is_error: false,
                ..
            }
        ));
        assert_eq!(
            out[3],
            ChatEvent::TextDelta {
                text: "done".into()
            }
        );
        let ChatEvent::TurnDone { usage: Some(u), .. } = &out[4] else {
            panic!("{:?}", out[4])
        };
        assert_eq!(u.context_window, Some(258400));
        assert_eq!(out.len(), 5);
    }

    /// Shapes captured from codex-cli 0.172 (trimmed): a spawned sub-agent
    /// runs in its own thread on the same connection. Its command goes to
    /// follow mode only; its message, usage and turn end aren't the chat's.
    #[test]
    fn subagent_thread_is_for_follow_only() {
        let mut p = CodexParser::default();
        p.state.lock().unwrap().thread_id = Some("main".into());
        let w = Writer::closed();
        let mut out = Vec::new();
        for l in [
            r#"{"method":"item/started","params":{"item":{"type":"subAgentActivity","model":"gpt-5.6-terra","reasoningEffort":"medium","id":"call_1","kind":"started","agentThreadId":"sub","agentPath":"/root/file_lines","startedAtMs":1,"completedAtMs":null},"threadId":"main","turnId":"u"}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"subAgentActivity","id":"call_1","kind":"started","agentThreadId":"sub","agentPath":"/root/file_lines"},"threadId":"main","turnId":"u"}}"#,
            r#"{"method":"turn/started","params":{"threadId":"sub","turn":{"id":"su","status":"inProgress"}}}"#,
            r#"{"method":"item/started","params":{"item":{"type":"collabAgentToolCall","id":"call_2","tool":"wait","status":"inProgress","senderThreadId":"main","receiverThreadIds":[],"agentsStates":{}},"threadId":"main","turnId":"u"}}"#,
            r#"{"method":"item/started","params":{"item":{"type":"commandExecution","id":"call_3","command":"/bin/bash -lc 'cat f1.txt f2.txt'","cwd":"/tmp/follow-scratch","status":"inProgress"},"threadId":"sub","turnId":"su"}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"commandExecution","id":"call_3","command":"/bin/bash -lc 'cat f1.txt f2.txt'","status":"completed","aggregatedOutput":"file1 line 1\n","exitCode":0},"threadId":"sub","turnId":"su"}}"#,
            r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"sub","tokenUsage":{"last":{"totalTokens":99999,"inputTokens":1,"outputTokens":1},"modelContextWindow":1}}}"#,
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"sub","turnId":"su","itemId":"m9","delta":"f1: file1 line 1"}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","id":"m9","text":"f1: file1 line 1"},"threadId":"sub","turnId":"su"}}"#,
            r#"{"method":"item/started","params":{"item":{"type":"subAgentActivity","id":"subagent-completed-1","kind":"completed","agentThreadId":"sub","agentPath":"/root/file_lines"},"threadId":"main","turnId":"u"}}"#,
            r#"{"method":"turn/completed","params":{"threadId":"sub","turn":{"id":"su","status":"completed"}}}"#,
        ] {
            p.line(l, &mut out, &w);
        }
        let sub = |agent: &str, activity| ChatEvent::Subagent {
            agent: agent.into(),
            activity,
        };
        assert_eq!(
            out,
            vec![
                sub(
                    "sub",
                    SubagentActivity::Started {
                        kind: String::new(),
                        description: "file lines".into(),
                        background: false,
                    }
                ),
                sub(
                    "sub",
                    SubagentActivity::ToolStart {
                        id: "call_3".into(),
                        name: "Bash".into(),
                        input: json!({"command": "/bin/bash -lc 'cat f1.txt f2.txt'"}),
                    }
                ),
                sub(
                    "sub",
                    SubagentActivity::ToolEnd {
                        id: "call_3".into(),
                        is_error: false,
                    }
                ),
                sub("sub", SubagentActivity::Done),
            ]
        );
    }

    fn lines(buf: &Mutex<Vec<u8>>) -> Vec<Value> {
        String::from_utf8(buf.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn parser_in_turn() -> CodexParser {
        let p = CodexParser::default();
        {
            let mut st = p.state.lock().unwrap();
            st.thread_id = Some("th".into());
            st.turn_id = Some("tu".into());
            st.next_id = 5;
        }
        p
    }

    #[test]
    fn no_active_turn_means_queue() {
        let p = CodexParser::default();
        let (w, buf) = Writer::capture();
        let r = p.state.lock().unwrap().steer(&w, "x", "c1").unwrap();
        assert_eq!(r, Injected::Queue);
        assert!(buf.lock().unwrap().is_empty());
    }

    /// Request and notification shapes from codex-cli 0.172.
    #[test]
    fn inject_steers_the_active_turn_and_lands_with_its_client_id() {
        let mut p = parser_in_turn();
        let (w, buf) = Writer::capture();
        let r = p
            .state
            .lock()
            .unwrap()
            .steer(&w, "say BANANA", "c1")
            .unwrap();
        assert_eq!(r, Injected::Sent);
        assert_eq!(
            lines(&buf),
            [json!({
                "id": 5,
                "method": "turn/steer",
                "params": {
                    "threadId": "th",
                    "expectedTurnId": "tu",
                    "input": [{ "type": "text", "text": "say BANANA" }],
                    "clientUserMessageId": "c1",
                },
            })]
        );
        let mut out = Vec::new();
        for l in [
            r#"{"id":5,"result":{"turnId":"tu"}}"#,
            r#"{"method":"item/started","params":{"item":{"type":"userMessage","id":"m","clientId":null,"content":[{"type":"text","text":"other"}]},"threadId":"th","turnId":"tu"}}"#,
            r#"{"method":"item/started","params":{"item":{"type":"userMessage","id":"m2","clientId":"c1","content":[{"type":"text","text":"say BANANA","text_elements":[]}]},"threadId":"th","turnId":"tu"}}"#,
            r#"{"method":"item/completed","params":{"item":{"type":"userMessage","id":"m2","clientId":"c1","content":[{"type":"text","text":"say BANANA","text_elements":[]}]},"threadId":"th","turnId":"tu"}}"#,
            r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"tu","status":"completed"}}}"#,
        ] {
            p.line(l, &mut out, &w);
        }
        assert_eq!(
            out[0],
            ChatEvent::InjectDelivered {
                text: "say BANANA".into()
            }
        );
        assert!(matches!(out[1], ChatEvent::TurnDone { .. }));
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn steer_after_the_turn_ended_fails_back_to_the_app() {
        let mut p = parser_in_turn();
        let (w, _) = Writer::capture();
        p.state.lock().unwrap().steer(&w, "late", "c1").unwrap();
        let mut out = Vec::new();
        p.line(
            r#"{"id":5,"error":{"code":-32600,"message":"no active turn to steer"}}"#,
            &mut out,
            &w,
        );
        assert_eq!(
            out,
            [ChatEvent::InjectFailed {
                text: "late".into()
            }]
        );
    }

    /// Accepted but not taken in when the turn ends (interrupted, say).
    #[test]
    fn accepted_steers_left_at_turn_end_fail_back() {
        let mut p = parser_in_turn();
        let (w, _) = Writer::capture();
        p.state.lock().unwrap().steer(&w, "one", "c1").unwrap();
        p.state.lock().unwrap().steer(&w, "two", "c2").unwrap();
        let mut out = Vec::new();
        p.line(r#"{"id":5,"result":{"turnId":"tu"}}"#, &mut out, &w);
        p.line(
            r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"tu","status":"interrupted"}}}"#,
            &mut out,
            &w,
        );
        assert_eq!(out[0], ChatEvent::InjectFailed { text: "one".into() });
        assert!(matches!(out[1], ChatEvent::TurnDone { .. }));
        assert_eq!(out.len(), 2, "two's answer is still to come");
        p.line(
            r#"{"id":6,"error":{"code":-32600,"message":"no active turn to steer"}}"#,
            &mut out,
            &w,
        );
        assert_eq!(out[2], ChatEvent::InjectFailed { text: "two".into() });
    }

    #[test]
    fn approval_request_roundtrip_key() {
        let mut p = CodexParser::default();
        let w = Writer::closed();
        let mut out = Vec::new();
        p.line(
            r#"{"id":7,"method":"item/commandExecution/requestApproval","params":{"threadId":"t","turnId":"u","command":"rm -rf build","availableDecisions":["accept","decline"]}}"#,
            &mut out,
            &w,
        );
        assert!(
            matches!(&out[0], ChatEvent::Approval { id, detail, .. } if id == "7" && detail == "rm -rf build")
        );
        assert!(p.state.lock().unwrap().approvals.contains_key("7"));
    }

    #[test]
    fn request_user_input_becomes_a_question() {
        let mut p = CodexParser::default();
        let mut out = Vec::new();
        p.line(
            r#"{"id":9,"method":"item/tool/requestUserInput","params":{"threadId":"t","turnId":"u","itemId":"i","isBlocking":true,"questions":[{"id":"q1","header":"Pick","question":"Which?","options":[{"label":"A","description":"first"},{"label":"B","description":""}]},{"id":"q2","header":"","question":"Why?","options":null}]}}"#,
            &mut out,
            &Writer::closed(),
        );
        let ChatEvent::Question { id, questions } = &out[0] else {
            panic!("{out:?}")
        };
        assert_eq!(id, "9");
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].options[1].label, "B");
        assert!(questions[1].options.is_empty());
        assert_eq!(
            input_answers(
                &["q1".into(), "q2".into()],
                &["A".into(), String::new()],
                None
            ),
            json!({ "answers": { "q1": { "answers": ["A"] }, "q2": { "answers": [] } } })
        );
        assert_eq!(
            input_answers(&["q1".into()], &[], Some("because")),
            json!({ "answers": { "q1": { "answers": ["because"] } } })
        );
    }

    /// Shapes from codex-cli 0.172: the error comes twice, then the turn
    /// ends; `model/list` says what the account can use.
    #[test]
    fn unusable_model_shows_one_error_then_offers_models() {
        let mut p = parser_in_turn();
        let (w, buf) = Writer::capture();
        let mut out = Vec::new();
        let msg =
            "The 'gpt-5.6-terra' model is not supported when using Codex with a ChatGPT account.";
        let error = json!({ "message": msg, "codexErrorInfo": "modelNotFound" });
        for l in [
            json!({ "method": "error", "params": {
                "error": error, "willRetry": false, "threadId": "th", "turnId": "tu" } }),
            json!({ "method": "turn/completed", "params": { "threadId": "th",
                "turn": { "id": "tu", "status": "failed", "error": error } } }),
        ] {
            p.line(&l.to_string(), &mut out, &w);
        }
        assert_eq!(
            out,
            [
                ChatEvent::Error {
                    message: msg.into()
                },
                ChatEvent::TurnDone {
                    usage: None,
                    stop_reason: Some("failed".into()),
                },
            ]
        );
        assert_eq!(
            lines(&buf),
            [json!({ "id": 5, "method": "model/list", "params": {} })]
        );
        out.clear();
        let list = json!({ "id": 5, "result": { "nextCursor": null, "data": [
            { "id": "gpt-6-sol", "model": "gpt-6-sol", "displayName": "GPT-6-Sol",
              "description": "Everyday work.", "hidden": false, "isDefault": false },
            { "id": "secret", "model": "secret", "displayName": "Secret",
              "description": "", "hidden": true, "isDefault": false },
            { "id": "gpt-6.3-astra", "model": "gpt-6.3-astra", "displayName": "GPT-6.3-Astra",
              "description": "Most capable.", "hidden": false, "isDefault": true },
        ] } });
        p.line(&list.to_string(), &mut out, &w);
        let choice = |id: &str, name: &str, description: &str| ModelChoice {
            id: id.into(),
            name: name.into(),
            description: description.into(),
        };
        assert_eq!(
            out,
            [ChatEvent::ModelChoices {
                models: vec![
                    choice("gpt-6.3-astra", "GPT-6.3-Astra", "Most capable."),
                    choice("gpt-6-sol", "GPT-6-Sol", "Everyday work."),
                ]
            }]
        );
    }

    #[test]
    fn other_failures_dont_ask_for_models() {
        let mut p = parser_in_turn();
        let (w, buf) = Writer::capture();
        let mut out = Vec::new();
        p.line(
            r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"tu","status":"failed","error":{"message":"busy","codexErrorInfo":"serverOverloaded"}}}}"#,
            &mut out,
            &w,
        );
        assert_eq!(
            out[0],
            ChatEvent::Error {
                message: "busy".into()
            }
        );
        assert!(buf.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_model_list_adds_no_second_error() {
        let mut p = parser_in_turn();
        p.state.lock().unwrap().pending.insert(5, Pending::Models);
        let mut out = Vec::new();
        p.line(
            r#"{"id":5,"error":{"code":-32603,"message":"offline"}}"#,
            &mut out,
            &Writer::closed(),
        );
        assert_eq!(out, []);
    }
}
