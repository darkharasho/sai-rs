//! The folding fixtures (`fixtures/v1/fold/*.json`): a `ChatEvent` list and
//! the items `Transcript::apply` makes of it, from an empty chat. The
//! desktop's transcript is the oracle; devices fold the events and compare
//! (docs/link-protocol.md, "Folding").
//!
//! The test fails when a fixture on disk differs from what the transcript
//! makes now. Rewrite them with:
//!
//! ```sh
//! SAI_UPDATE_FIXTURES=1 cargo test -p sai-link --test fold_fixtures
//! ```

use std::path::PathBuf;

use sai_chat::{ChatEvent, Transcript, transcript::TOOL_OUTPUT_CAP};
use serde_json::{Value, json};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/v1/fold")
}

/// Every scenario: its file name and its events (as JSON, so they read
/// like the wire).
fn scenarios() -> Vec<(&'static str, Vec<Value>)> {
    vec![
        ("text_blocks", text_blocks()),
        ("thinking", thinking()),
        ("tools", tools()),
        ("approvals", approvals()),
        ("questions", questions()),
        ("injected", injected()),
        ("exits", exits()),
        ("metadata_and_notices", metadata_and_notices()),
        ("chat_events_fixture", chat_events_fixture()),
        ("tool_output_cap", tool_output_cap()),
    ]
}

fn done() -> Value {
    json!({"kind": "turn_done", "usage": null, "stop_reason": "end_turn"})
}

/// Deltas extend the open block, `text` replaces it, a turn end closes it.
fn text_blocks() -> Vec<Value> {
    vec![
        json!({"kind": "text_delta", "text": "before any user "}),
        json!({"kind": "user", "text": "say hi"}),
        json!({"kind": "turn_started"}),
        json!({"kind": "text_delta", "text": "Hel"}),
        json!({"kind": "text_delta", "text": "lo"}),
        json!({"kind": "text", "text": "Hello!"}),
        json!({"kind": "text_delta", "text": " and é ✓ 👋"}),
        done(),
        // A new turn of the agent's own: a new block, not the old one.
        json!({"kind": "turn_started"}),
        json!({"kind": "text_delta", "text": "back"}),
        json!({"kind": "text", "text": "back again"}),
        done(),
        json!({"kind": "text", "text": "a whole message"}),
        json!({"kind": "user", "text": "next"}),
        json!({"kind": "text", "text": "replaced? no: after a user item"}),
        json!({"kind": "text_delta", "text": " (extended)"}),
    ]
}

fn thinking() -> Vec<Value> {
    vec![
        json!({"kind": "user", "text": "think"}),
        json!({"kind": "thinking_delta", "text": "hmm "}),
        json!({"kind": "thinking_delta", "text": "let me see"}),
        json!({"kind": "thinking", "text": "hmm, let me see."}),
        json!({"kind": "text_delta", "text": "Answer"}),
        json!({"kind": "thinking_delta", "text": "more thought"}),
        json!({"kind": "thinking", "text": "final thought"}),
        done(),
        json!({"kind": "thinking", "text": "after the turn"}),
    ]
}

fn tools() -> Vec<Value> {
    vec![
        json!({"kind": "user", "text": "run things"}),
        json!({"kind": "text_delta", "text": "Running"}),
        json!({"kind": "tool_start", "id": "t1", "name": "Bash", "input": {}}),
        // Announced again with its full input: updated in place.
        json!({"kind": "tool_start", "id": "t1", "name": "Bash", "input": {"command": "ls -la"}}),
        json!({"kind": "tool_output_delta", "id": "t1", "text": "a\n"}),
        json!({"kind": "tool_output_delta", "id": "t1", "text": "b\n"}),
        json!({"kind": "tool_output_delta", "id": "nope", "text": "ignored"}),
        // Empty final output keeps what streamed.
        json!({"kind": "tool_end", "id": "t1", "output": "", "is_error": false}),
        json!({"kind": "text_delta", "text": "after the tool"}),
        json!({"kind": "tool_start", "id": "t2", "name": "Read", "input": {"file_path": "/tmp/x"}}),
        json!({"kind": "tool_output_delta", "id": "t2", "text": "partial"}),
        json!({"kind": "tool_end", "id": "t2", "output": "No such file", "is_error": true}),
        // An end with no start: a tool named `tool`.
        json!({"kind": "tool_end", "id": "t3", "output": "orphan output", "is_error": false}),
        json!({"kind": "tool_start", "id": "t4", "name": "Grep", "input": {"pattern": "x"}}),
        json!({"kind": "tool_start", "id": "t5", "name": "Edit", "input": null}),
        json!({"kind": "tool_end", "id": "t5", "output": "edited", "is_error": false}),
        // Still running at the turn end: done.
        done(),
        // The same id again, later: the latest one is updated.
        json!({"kind": "user", "text": "again"}),
        json!({"kind": "tool_start", "id": "t1", "name": "Bash", "input": {"command": "pwd"}}),
        json!({"kind": "tool_end", "id": "t1", "output": "/home", "is_error": false}),
    ]
}

fn approvals() -> Vec<Value> {
    vec![
        json!({"kind": "user", "text": "go"}),
        json!({"kind": "approval", "id": "a1", "title": "Run rm", "detail": "rm -rf target", "tool": "Bash"}),
        json!({"kind": "approval", "id": "a2", "title": "Edit main.rs", "detail": "", "tool": ""}),
        json!({"kind": "approval_answered", "id": "a1", "allow": true}),
        json!({"kind": "approval_answered", "id": "zz", "allow": true}),
        json!({"kind": "notice", "text": "waiting"}),
        // a2 is still pending: the turn end expires it.
        done(),
        json!({"kind": "user", "text": "again"}),
        json!({"kind": "approval", "id": "a3", "title": "Write file", "detail": "x.txt", "tool": "Write"}),
        json!({"kind": "approval_answered", "id": "a3", "allow": false}),
        // Answered twice: the state follows the latest answer.
        json!({"kind": "approval_answered", "id": "a3", "allow": true}),
        json!({"kind": "approval", "id": "a4", "title": "Run ls", "detail": "ls", "tool": "Bash"}),
    ]
}

fn questions() -> Vec<Value> {
    let qs = json!([
        {"question": "Which fix?", "header": "Fix", "options": [
            {"label": "Import", "description": "add the use"},
            {"label": "Rename", "description": ""}
        ], "multiSelect": false},
        {"question": "Which files?", "header": "Files", "options": [
            {"label": "a.rs", "description": ""},
            {"label": "b.rs", "description": ""}
        ], "multiSelect": true}
    ]);
    vec![
        json!({"kind": "user", "text": "ask me"}),
        json!({"kind": "question", "id": "q1", "questions": qs}),
        json!({"kind": "question_answered", "id": "q1", "answers": ["Import", "a.rs, b.rs"]}),
        json!({"kind": "question", "id": "q2", "questions": [{"question": "Why?", "header": "", "options": [], "multiSelect": false}]}),
        json!({"kind": "question_answered", "id": "q2", "answers": [""], "reply": "because"}),
        json!({"kind": "question", "id": "q3", "questions": [{"question": "Skip me?"}]}),
        json!({"kind": "question_answered", "id": "zz", "answers": ["x"]}),
        done(),
        json!({"kind": "user", "text": "more"}),
        json!({"kind": "question", "id": "q4", "questions": [{"question": "Left open", "header": "Open", "options": [{"label": "Yes"}], "multiSelect": false}]}),
    ]
}

fn injected() -> Vec<Value> {
    vec![
        json!({"kind": "user", "text": "go"}),
        json!({"kind": "text_delta", "text": "Runn"}),
        json!({"kind": "injected", "text": "also"}),
        json!({"kind": "text_delta", "text": "ing"}),
        json!({"kind": "tool_start", "id": "1", "name": "Bash", "input": {}}),
        json!({"kind": "inject_delivered", "text": "also"}),
        json!({"kind": "inject_delivered", "text": "never injected"}),
        json!({"kind": "text_delta", "text": "ok"}),
        done(),
        // Taken in a turn of its own.
        json!({"kind": "user", "text": "second"}),
        json!({"kind": "injected", "text": "more"}),
        done(),
        json!({"kind": "turn_started"}),
        json!({"kind": "inject_delivered", "text": "more"}),
        done(),
        // Never seen taken in: settles after a second turn end.
        json!({"kind": "user", "text": "third"}),
        json!({"kind": "injected", "text": "x1"}),
        json!({"kind": "injected", "text": "x2"}),
        done(),
        done(),
        // Refused after the turn: releases it.
        json!({"kind": "user", "text": "fourth"}),
        json!({"kind": "injected", "text": "late"}),
        done(),
        json!({"kind": "inject_failed", "text": "late"}),
        // Refused mid-turn: the turn goes on.
        json!({"kind": "user", "text": "fifth"}),
        json!({"kind": "injected", "text": "y"}),
        json!({"kind": "inject_failed", "text": "y"}),
        json!({"kind": "inject_failed", "text": "unknown"}),
        json!({"kind": "text_delta", "text": "still busy"}),
    ]
}

fn exits() -> Vec<Value> {
    vec![
        json!({"kind": "user", "text": "go"}),
        json!({"kind": "approval", "id": "a1", "title": "Run", "detail": "x", "tool": "Bash"}),
        json!({"kind": "question", "id": "q1", "questions": [{"question": "?"}]}),
        json!({"kind": "background_tasks", "tasks": [{"id": "b1", "kind": "local_bash", "description": "sleep", "tool_id": "t1"}]}),
        json!({"kind": "exited", "code": 1, "stderr_tail": "  boom\npanicked  \n"}),
        // An exit after it stays exited: no busy from these.
        json!({"kind": "turn_started"}),
        json!({"kind": "user", "text": "clean"}),
        json!({"kind": "exited", "code": 0, "stderr_tail": "   "}),
        json!({"kind": "user", "text": "warned"}),
        json!({"kind": "exited", "code": 0, "stderr_tail": "warning: x"}),
        json!({"kind": "user", "text": "killed"}),
        json!({"kind": "injected", "text": "kept"}),
        json!({"kind": "exited", "code": null, "stderr_tail": ""}),
        json!({"kind": "inject_delivered", "text": "kept"}),
        json!({"kind": "user", "text": "exit 137"}),
        json!({"kind": "exited", "code": 137, "stderr_tail": ""}),
    ]
}

fn metadata_and_notices() -> Vec<Value> {
    vec![
        json!({"kind": "session", "id": "s-1", "model": "opus"}),
        json!({"kind": "session", "id": "s-1"}),
        json!({"kind": "worktree", "path": "/tmp/wt", "branch": "sai/x"}),
        json!({"kind": "user", "text": "hi"}),
        json!({"kind": "text_delta", "text": "one"}),
        json!({"kind": "notice", "text": "rate limited, retrying"}),
        json!({"kind": "text_delta", "text": "two"}),
        json!({"kind": "error", "message": "something failed"}),
        json!({"kind": "subagent", "agent": "t9", "activity": {"what": "done"}}),
        json!({"kind": "text_delta", "text": "three"}),
        json!({"kind": "background_tasks", "tasks": [{"id": "b1", "kind": "local_bash", "description": "watch", "tool_id": null}]}),
        json!({"kind": "turn_done", "usage": {"input_tokens": 1, "output_tokens": 2, "cost_usd": 0.01}, "stop_reason": null}),
        json!({"kind": "turn_done"}),
    ]
}

/// The batch of `chat_events.json`, from an empty chat.
fn chat_events_fixture() -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/v1/chat_events.json");
    let msg: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    msg["data"]["events"].as_array().unwrap().clone()
}

/// Output past the cap: streamed (the start goes, on a line boundary) and
/// final (start and end kept), with multi-byte text so byte counts and
/// char boundaries matter.
fn tool_output_cap() -> Vec<Value> {
    // 40 bytes a line: 34 ASCII bytes, three 2-byte chars.
    let line = |i: usize| format!("{i:06} ééé .........................\n");
    let chunk = |from: usize, n: usize| (from..from + n).map(line).collect::<String>();
    let per = TOOL_OUTPUT_CAP / 40;
    let mut evs = vec![
        json!({"kind": "user", "text": "lots"}),
        json!({"kind": "tool_start", "id": "s", "name": "Bash", "input": {"command": "yes"}}),
        json!({"kind": "tool_output_delta", "id": "s", "text": chunk(0, per - 10)}),
        // Crosses the cap: drops to about half.
        json!({"kind": "tool_output_delta", "id": "s", "text": chunk(per - 10, 30)}),
        json!({"kind": "tool_output_delta", "id": "s", "text": "tail line\n"}),
    ];
    // A final output just over the cap, where the cut points land inside
    // a 2-byte char.
    let mut big = "é".repeat(TOOL_OUTPUT_CAP / 2 + 3);
    big.insert(0, 'x');
    evs.push(json!({"kind": "tool_start", "id": "f", "name": "Read", "input": {}}));
    evs.push(json!({"kind": "tool_end", "id": "f", "output": big, "is_error": false}));
    evs.push(json!({"kind": "tool_end", "id": "g", "output": "under the cap", "is_error": true}));
    evs.push(done());
    evs
}

/// The fixture for `events`: the canonical events, the items, and
/// `working` after them and after each event.
fn fold(events: &[Value]) -> Value {
    let evs: Vec<ChatEvent> = events
        .iter()
        .map(|e| serde_json::from_value(e.clone()).unwrap_or_else(|err| panic!("{e}: {err}")))
        .collect();
    let mut t = Transcript::default();
    let mut trace = Vec::with_capacity(evs.len());
    for e in &evs {
        t.apply(e);
        trace.push(t.working());
    }
    json!({
        "events": evs,
        "items": t.items,
        "working": t.working(),
        "working_after": trace,
    })
}

#[test]
fn fold_fixtures_are_current() {
    let dir = dir();
    let update = std::env::var_os("SAI_UPDATE_FIXTURES").is_some();
    if update {
        std::fs::create_dir_all(&dir).unwrap();
    }
    let mut names = Vec::new();
    let mut stale = Vec::new();
    for (name, events) in scenarios() {
        let want = fold(&events);
        let path = dir.join(format!("{name}.json"));
        names.push(format!("{name}.json"));
        if update {
            let mut text = serde_json::to_string(&want).unwrap();
            text.push('\n');
            std::fs::write(&path, text).unwrap();
            continue;
        }
        let have: Option<Value> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        if have.as_ref() != Some(&want) {
            stale.push(name);
        }
    }
    let extra: Vec<String> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !names.contains(n))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        stale.is_empty() && extra.is_empty(),
        "fold fixtures are stale {stale:?} or unknown {extra:?}: run \
         SAI_UPDATE_FIXTURES=1 cargo test -p sai-link --test fold_fixtures"
    );
}

/// The scenarios reach every rule they're meant to (so a change to the
/// transcript can't quietly make one trivial).
#[test]
fn fold_scenarios_cover_the_rules() {
    let items = |name: &str| {
        let (_, evs) = scenarios().into_iter().find(|(n, _)| *n == name).unwrap();
        fold(&evs)["items"].as_array().unwrap().clone()
    };
    let kinds = |v: &[Value]| {
        v.iter()
            .map(|i| i["kind"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert!(kinds(&items("approvals")).contains(&"approval".to_string()));
    let ap = items("approvals");
    let states: Vec<&str> = ap
        .iter()
        .filter(|i| i["kind"] == "approval")
        .map(|i| i["value"]["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["allowed", "expired", "allowed", "pending"]);
    let cap = items("tool_output_cap");
    let s = cap[1]["value"]["output"].as_str().unwrap();
    assert!(s.starts_with("… (earlier output truncated)\n"));
    let f = cap[2]["value"]["output"].as_str().unwrap();
    assert!(f.contains("\n… (output truncated)\n"));
    let exits = items("exits");
    let errors = exits.iter().filter(|i| i["kind"] == "error").count();
    assert_eq!(errors, 4, "code 1, code 0 with stderr, signal, 137");
}
