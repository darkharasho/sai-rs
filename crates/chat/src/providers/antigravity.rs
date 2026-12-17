//! Antigravity over `agy --output-format stream-json --input-format
//! stream-json --print ""`.
//!
//! One process per turn; follow-ups pass `--conversation <id>`. The prompt
//! goes over stdin as one `{"event":"user"}` line, so it has no
//! command-line length limit. Print mode can't pause for approvals; the approval mode picks flags at
//! launch instead. The streamed event schema isn't documented, so parsing
//! is defensive; the shapes handled are the ones agy 1.5.32 printed (see
//! the tests).

use std::{
    collections::HashSet,
    ffi::OsString,
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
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

    pub fn args(opts: &StartOptions, conversation: Option<&str>) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec![
            "--output-format".into(),
            "stream-json".into(),
            "--input-format".into(),
            "stream-json".into(),
        ];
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
        // Print mode, with the prompt read from stdin.
        a.push("--print".into());
        a.push("".into());
        a
    }
}

impl Session for AgySession {
    fn send(&mut self, text: &str) -> io::Result<()> {
        self.interrupt();
        let conversation = self.conversation.lock().unwrap().clone();
        let args = Self::args(&self.opts, conversation.as_deref());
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
        // A long prompt fills the pipe before agy reads it: write it off
        // the UI thread. If agy exits first, its own exit reports why.
        let writer = process.writer.clone();
        let message = user_message(text);
        thread::Builder::new()
            .name("agy-prompt".into())
            .spawn(move || {
                let _ = writer.write_json(&message);
                writer.close();
            })?;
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

/// One turn's prompt for `--input-format stream-json`.
fn user_message(text: &str) -> Value {
    serde_json::json!({
        "event": "user",
        "message": {"role": "user", "content": text},
    })
}

#[derive(Default)]
pub struct AgyParser {
    conversation: Arc<Mutex<Option<String>>>,
    /// Set when sai-rs killed the process (Stop, or a newer message).
    stopped: Arc<AtomicBool>,
    session_sent: bool,
    saw_text: bool,
    saw_result: bool,
    /// This turn's usage, summed over its finished steps. The result
    /// frame's usage covers the whole conversation, not the turn.
    usage: Option<Usage>,
    /// Steps whose usage is already in `usage`.
    counted: HashSet<u64>,
    /// Tool steps already announced (agy repeats the call when it's done).
    tools: HashSet<String>,
}

fn first_str<'a>(v: &'a Value, paths: &[&str]) -> Option<&'a str> {
    paths.iter().find_map(|p| {
        v.pointer(p)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    })
}

/// A step state agy won't update again (`DONE`, `ERROR`, `CANCELED`…).
fn finished(state: &str) -> bool {
    !matches!(
        state,
        "" | "ACTIVE" | "PENDING" | "QUEUED" | "RUNNING" | "WAITING" | "GENERATING"
    )
}

fn tokens(u: &Value, k: &str) -> u64 {
    u.get(k).and_then(Value::as_u64).unwrap_or(0)
}

impl AgyParser {
    /// One `{"event":"step_update"}` frame. agy 1.5.32 streams each step
    /// (the user's input, a model response, a tool call, a subagent) as
    /// updates keyed by `step_index`: an `agent_response` step carries its
    /// reply as `text_delta` pieces, and a `tool` step its call in
    /// `tool_info`, repeated with `output` or `error` once it's done.
    fn step(&mut self, s: &Value, out: &mut Vec<ChatEvent>) {
        let index = s.get("step_index").and_then(Value::as_u64);
        let state = s.get("state").and_then(Value::as_str).unwrap_or("");
        let conversation = first_str(s, &["/conversation_id"]).unwrap_or("agy");
        // Tools get the step as their id; the conversation keeps step
        // numbers unique across turns.
        let id = format!("{conversation}#{}", index.unwrap_or(0));
        if let Some(t) = s.get("tool_info").filter(|t| t.is_object()) {
            let name = first_str(t, &["/name"])
                .or(first_str(s, &["/tool_name"]))
                .unwrap_or("tool");
            if self.tools.insert(id.clone()) {
                out.push(ChatEvent::ToolStart {
                    id: id.clone(),
                    name: name.to_string(),
                    input: t.get("parameters").cloned().unwrap_or(Value::Null),
                });
            }
            if finished(state) {
                let error = t.get("error").filter(|e| !e.is_null());
                let output = match (t.get("output"), error) {
                    (Some(Value::String(o)), _) => o.clone(),
                    (_, Some(e)) => first_str(e, &["/message"])
                        .map(str::to_string)
                        .unwrap_or_else(|| e.to_string()),
                    (Some(o), None) => o.to_string(),
                    (None, None) => String::new(),
                };
                out.push(ChatEvent::ToolEnd {
                    id,
                    output,
                    is_error: error.is_some() || !matches!(state, "DONE" | "COMPLETED"),
                });
            }
        } else if let Some(sub) = s.pointer("/subagent_info/subagents/0") {
            let field = |k: &str| sub.get(k).cloned().unwrap_or(Value::Null);
            if self.tools.insert(id.clone()) {
                out.push(ChatEvent::ToolStart {
                    id: id.clone(),
                    name: first_str(s, &["/tool_name"])
                        .unwrap_or("invoke_subagent")
                        .to_string(),
                    input: serde_json::json!({
                        "description": field("role"),
                        "subagent_type": field("type_name"),
                        "prompt": field("initial_prompt"),
                    }),
                });
            }
            if finished(state) {
                out.push(ChatEvent::ToolEnd {
                    id,
                    output: String::new(),
                    is_error: !matches!(state, "DONE" | "COMPLETED"),
                });
            }
        } else if let Some(t) = first_str(s, &["/text_delta"]) {
            self.saw_text = true;
            out.push(ChatEvent::TextDelta {
                text: t.to_string(),
            });
        }
        if let Some(u) = s.get("usage").filter(|u| u.is_object())
            && index.is_none_or(|i| self.counted.insert(i))
        {
            let total = self.usage.get_or_insert_with(Usage::default);
            total.input_tokens += tokens(u, "input_tokens");
            total.output_tokens += tokens(u, "output_tokens");
            total.cache_read_tokens += tokens(u, "cache_read_tokens");
            // The latest model call's prompt is what the context holds.
            total.context_tokens = Some(tokens(u, "input_tokens") + tokens(u, "cache_read_tokens"));
        }
    }

    fn result(&mut self, d: &Value, out: &mut Vec<ChatEvent>) {
        self.saw_result = true;
        let r = d.get("result").unwrap_or(d);
        let failed = r.get("status").and_then(Value::as_str) == Some("ERROR")
            || r.get("finished_reason").and_then(Value::as_str) == Some("error");
        if !self.saw_text
            && let Some(t) = first_str(r, &["/response", "/text"])
        {
            // Nothing streamed (an older agy, or a reply with no steps).
            out.push(ChatEvent::Text {
                text: t.to_string(),
            });
        }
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
        }
        let usage = self.usage.take().unwrap_or_else(|| {
            let u = &r["usage"];
            Usage {
                input_tokens: tokens(u, "input_tokens"),
                output_tokens: tokens(u, "output_tokens"),
                cache_read_tokens: tokens(u, "cache_read_tokens"),
                ..Default::default()
            }
        });
        out.push(ChatEvent::TurnDone {
            usage: Some(usage),
            stop_reason: r
                .get("finished_reason")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    }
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
                    "/step_update/conversation_id",
                    "/result/conversation_id",
                ],
            )
        {
            self.session_sent = true;
            *self.conversation.lock().unwrap() = Some(id.to_string());
            out.push(ChatEvent::Session {
                id: id.to_string(),
                model: first_str(&d, &["/init/model"]).map(str::to_string),
            });
        }
        match d.get("event").and_then(Value::as_str).unwrap_or("") {
            "step_update" => {
                if let Some(s) = d.get("step_update").filter(|s| s.is_object()) {
                    self.step(s, out);
                }
            }
            "result" => self.result(&d, out),
            _ => {}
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
    use crate::{Item, ToolStatus, Transcript};

    /// Frames from agy 1.5.32 (`--output-format stream-json`, model
    /// gemini-4-hydrogen-low): a reply, a shell command, a file read and a
    /// summary. Ids are shortened, the tool list and the `ls` output cut.
    const TOOL_TURN: &[&str] = &[
        r#"{"event":"init","conversation_id":"c1","init":{"model":"gemini-4-hydrogen-low","cwd":"/tmp/proj","tools":["read_file","run_command"],"permission_mode":"request-review"}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":0,"state":"DONE","step_type":"user_input"}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Checking now"}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"."}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"\n","duration_seconds":3.9,"usage":{"input_tokens":12173,"output_tokens":134,"thinking_tokens":84,"cache_read_tokens":0,"total_tokens":12307}}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"ls /tmp/proj"}}}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","duration_seconds":0.09,"tool_info":{"name":"run_command","parameters":{"CommandLine":"ls /tmp/proj"},"output":"Command exited with code 0.\n\nCommand output:\nnotes.txt\r\n"}}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":3,"state":"DONE","step_type":"agent_response","duration_seconds":3.7,"usage":{"input_tokens":2746,"output_tokens":41,"thinking_tokens":13,"cache_read_tokens":9947,"total_tokens":2787}}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":4,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/tmp/proj/notes.txt"}}}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":4,"state":"DONE","step_type":"tool","tool_name":"read_file","duration_seconds":0.07,"tool_info":{"name":"read_file","parameters":{"Path":"/tmp/proj/notes.txt"},"output":"2 lines, 40 bytes"}}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":5,"state":"ACTIVE","step_type":"agent_response","text_delta":"The secret w"}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":5,"state":"ACTIVE","step_type":"agent_response","text_delta":"ord is pineapple."}}"#,
        r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":5,"state":"DONE","step_type":"agent_response","text_delta":"\n","duration_seconds":6.1,"usage":{"input_tokens":2134,"output_tokens":80,"thinking_tokens":31,"cache_read_tokens":10644,"total_tokens":2214}}}"#,
        r#"{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"Checking now.\nThe secret word is pineapple.\n","duration_seconds":13.8,"num_turns":1,"usage":{"input_tokens":17053,"output_tokens":255,"thinking_tokens":128,"cache_read_tokens":20591,"total_tokens":17308}}}"#,
    ];

    fn parse(p: &mut AgyParser, lines: &[&str]) -> Vec<ChatEvent> {
        let mut out = Vec::new();
        for l in lines {
            p.line(l, &mut out, &Writer::closed());
        }
        out
    }

    fn transcript(events: &[ChatEvent]) -> Transcript {
        let mut t = Transcript::default();
        t.apply(&ChatEvent::User { text: "go".into() });
        for e in events {
            t.apply(e);
        }
        t
    }

    #[test]
    fn replies_stream_in_order_around_tool_steps() {
        let mut p = AgyParser::default();
        let out = parse(&mut p, TOOL_TURN);
        assert!(
            matches!(&out[0], ChatEvent::Session { id, model: Some(m) } if id == "c1" && m == "gemini-4-hydrogen-low")
        );
        assert_eq!(p.conversation.lock().unwrap().as_deref(), Some("c1"));
        let starts = out
            .iter()
            .filter(|e| matches!(e, ChatEvent::ToolStart { .. }))
            .count();
        assert_eq!(starts, 2, "each tool is announced once");
        assert!(
            !out.iter().any(|e| matches!(e, ChatEvent::Text { .. })),
            "the result repeats streamed text: {out:?}"
        );
        let t = transcript(&out);
        let shape: Vec<String> = t
            .items
            .iter()
            .map(|i| match i {
                Item::User(_) => "user".into(),
                Item::Assistant(s) => format!("text {s:?}"),
                Item::Tool {
                    id,
                    name,
                    output,
                    status,
                    ..
                } => format!(
                    "{id} {name} {status:?} {}",
                    output.lines().next().unwrap_or("")
                ),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            shape,
            [
                "user",
                "text \"Checking now.\\n\"",
                "c1#2 run_command Done Command exited with code 0.",
                "c1#4 read_file Done 2 lines, 40 bytes",
                "text \"The secret word is pineapple.\\n\"",
            ]
        );
    }

    #[test]
    fn usage_is_the_turns_steps_not_the_conversation() {
        let mut p = AgyParser::default();
        let out = parse(&mut p, TOOL_TURN);
        let Some(ChatEvent::TurnDone {
            usage: Some(u),
            stop_reason: None,
        }) = out.last()
        else {
            panic!("{out:?}")
        };
        assert_eq!(u.input_tokens, 12173 + 2746 + 2134);
        assert_eq!(u.output_tokens, 134 + 41 + 80);
        assert_eq!(u.cache_read_tokens, 9947 + 10644);
        assert_eq!(u.context_tokens, Some(2134 + 10644));
        // A follow-up turn's result counts the whole conversation (here
        // 12884 from the turn before); the step has this turn's share.
        let mut p = AgyParser::default();
        let out = parse(
            &mut p,
            &[
                r#"{"event":"step_update","step_update":{"conversation_id":"c2","step_index":4,"state":"ACTIVE","step_type":"agent_response","text_delta":"7"}}"#,
                r#"{"event":"step_update","step_update":{"conversation_id":"c2","step_index":4,"state":"DONE","step_type":"agent_response","text_delta":"\n","duration_seconds":4.9,"usage":{"input_tokens":2448,"output_tokens":29,"thinking_tokens":27,"cache_read_tokens":0,"total_tokens":2477}}}"#,
                r#"{"event":"result","result":{"conversation_id":"c2","status":"SUCCESS","response":"7\n","duration_seconds":10.9,"num_turns":2,"usage":{"input_tokens":15332,"output_tokens":57,"thinking_tokens":53,"cache_read_tokens":0,"total_tokens":15389}}}"#,
            ],
        );
        assert!(
            matches!(out.last(), Some(ChatEvent::TurnDone { usage: Some(u), .. }) if u.input_tokens == 2448)
        );
    }

    #[test]
    fn failed_and_silent_tools_finish() {
        let mut p = AgyParser::default();
        let out = parse(
            &mut p,
            &[
                // A read that failed.
                r#"{"event":"step_update","step_update":{"conversation_id":"c3","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/tmp/proj/missing.txt"}}}}"#,
                r#"{"event":"step_update","step_update":{"conversation_id":"c3","step_index":2,"state":"ERROR","step_type":"tool","tool_name":"read_file","duration_seconds":0.06,"tool_info":{"name":"read_file","parameters":{"Path":"/tmp/proj/missing.txt"},"error":{"type":"TOOL_ERROR","message":"file does not exist"}}}}"#,
                // An image read: done, but no output.
                r#"{"event":"step_update","step_update":{"conversation_id":"c3","step_index":3,"state":"DONE","step_type":"tool","tool_name":"read_file","duration_seconds":0.5,"tool_info":{"name":"read_file","parameters":{"Path":"/tmp/proj/red.png"}}}}"#,
            ],
        );
        let ends: Vec<_> = out
            .iter()
            .filter_map(|e| match e {
                ChatEvent::ToolEnd {
                    id,
                    output,
                    is_error,
                } => Some((id.as_str(), output.as_str(), *is_error)),
                _ => None,
            })
            .collect();
        assert_eq!(
            ends,
            [("c3#2", "file does not exist", true), ("c3#3", "", false)]
        );
    }

    #[test]
    fn subagents_show_as_tools() {
        let mut p = AgyParser::default();
        let out = parse(
            &mut p,
            &[
                r#"{"event":"step_update","step_update":{"conversation_id":"c4","step_index":2,"state":"ACTIVE","step_type":"subagent","tool_name":"invoke_subagent","subagent_info":{"subagents":[{"type_name":"research","role":"File Reader","initial_prompt":"Read notes.txt and report the secret word."}]}}}"#,
                r#"{"event":"step_update","step_update":{"conversation_id":"c4","step_index":2,"state":"DONE","step_type":"subagent","tool_name":"invoke_subagent","duration_seconds":1.9,"subagent_info":{"subagents":[{"type_name":"research","role":"File Reader","initial_prompt":"Read notes.txt and report the secret word.","conversation_id":"c5","log_uri":"file:///tmp/brain/c5/transcript.jsonl","workspace_uris":["file:///tmp/proj"]}]}}}"#,
                r#"{"event":"step_update","step_update":{"conversation_id":"c4","step_index":4,"state":"DONE","step_type":"system_message","duration_seconds":0.0001}}"#,
                r#"{"event":"step_update","step_update":{"conversation_id":"c4","step_index":5,"state":"DONE","step_type":"agent_response","text_delta":"It is pineapple.\n"}}"#,
            ],
        );
        let t = transcript(&out);
        assert!(matches!(
            &t.items[1],
            Item::Tool { name, input, status: ToolStatus::Done, .. }
                if name == "invoke_subagent" && input["description"] == "File Reader"
        ));
        assert!(matches!(&t.items[2], Item::Assistant(s) if s == "It is pineapple.\n"));
        assert_eq!(t.items.len(), 3);
    }

    #[test]
    fn a_result_without_steps_still_shows_its_reply() {
        let mut p = AgyParser::default();
        let out = parse(
            &mut p,
            &[
                r#"{"event":"result","result":{"conversation_id":"c6","status":"SUCCESS","response":"hello there\n","duration_seconds":3.7,"num_turns":1,"usage":{"input_tokens":12884,"output_tokens":3,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":12887}}}"#,
            ],
        );
        assert!(matches!(&out[1], ChatEvent::Text { text } if text == "hello there\n"));
        assert!(
            matches!(&out[2], ChatEvent::TurnDone { usage: Some(u), .. } if u.input_tokens == 12884)
        );
    }

    #[test]
    fn a_stopped_turn_keeps_what_streamed() {
        let mut p = AgyParser::default();
        let mut out = parse(&mut p, &TOOL_TURN[..11]);
        p.stopped.store(true, Ordering::SeqCst);
        p.finish(None, String::new(), &mut out);
        assert!(!out.iter().any(|e| matches!(e, ChatEvent::Error { .. })));
        let t = transcript(&out);
        assert!(matches!(t.items.last(), Some(Item::Assistant(s)) if s == "The secret w"));
        assert!(!t.busy);
    }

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
    fn the_prompt_goes_over_stdin() {
        let opts = StartOptions {
            cwd: ".".into(),
            resume: None,
            model: None,
            approvals: ApprovalMode::Ask,
            extra_args: vec![],
            extra_dirs: vec![],
            env: Vec::new(),
        };
        let a = AgySession::args(&opts, Some("c1"));
        let n = a.len();
        assert_eq!(
            a[..4],
            [
                "--output-format",
                "stream-json",
                "--input-format",
                "stream-json"
            ]
        );
        assert_eq!(a[n - 2..], ["--print", ""]);
        // The shape agy 1.5.32 accepts; it needs `event` and
        // `message.content`. Prompts over the command-line limit work.
        let (w, buf) = Writer::capture();
        w.write_json(&user_message("hi\nthere")).unwrap();
        let line = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert_eq!(line.matches('\n').count(), 1, "one line: {line:?}");
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"event": "user", "message": {"role": "user", "content": "hi\nthere"}})
        );
    }
}
