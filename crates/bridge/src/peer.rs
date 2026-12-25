//! Definitions of the `peer_*` tools: hand chats to the user's other paired
//! computers. The app answers them (on their own threads: they block).

use serde_json::{Value, json};

pub(crate) fn tools() -> Vec<Value> {
    let s = |props: Value, required: &[&str]| json!({ "type": "object", "properties": props, "required": required });
    let chat = |extra: Value| {
        let mut props = json!({
            "machine": { "type": "string", "description": "The computer's name, as peer_list shows it" },
            "chat_id": { "type": "string" }
        });
        if let (Some(p), Some(e)) = (props.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        props
    };
    vec![
        json!({
            "name": "peer_list",
            "description": "List the user's other computers paired with sai-rs: online or not, OS and CPU architecture, cores, memory, installed agent CLIs, how many chats are working there, whether it accepts agent chats from here, and whether it has a clone of this project (or would clone it). Use it before handing work to another machine.",
            "inputSchema": s(json!({}), &[])
        }),
        json!({
            "name": "peer_chat_start",
            "description": "Start an agent chat on another of the user's computers, in that machine's clone of this project (matched by git remote), in a fresh git worktree there so the owner's checkout is untouched. A machine without a clone clones this project's origin first (https or ssh, with its own git credentials) and its agent sets the project up (toolchains, dependencies, a first build) before the task; peer_chat_read says PREPARING meanwhile. Use it to run work that needs another OS (say a Windows build or test), a bigger machine, or to run several pieces in parallel: call it once per piece. Give `machine`, or leave it out and sai-rs picks an online computer that accepts agent chats, has the project (or can clone it; ones that have it come first) and fits `os`/`provider`/`min_memory_gb` (least busy first; `effort: high` prefers the biggest machine). The prompt must stand alone: the other agent sees nothing of this chat. Approvals there are answered by the user on that machine, never by you; approvals never run looser than that machine's default. Returns the machine and chat_id for peer_chat_read.",
            "inputSchema": s(json!({
                "prompt": { "type": "string", "description": "The complete task for the other agent" },
                "machine": { "type": "string", "description": "Computer name; omit to let sai-rs pick" },
                "os": { "type": "string", "description": "linux, macos or windows" },
                "effort": { "type": "string", "enum": ["low", "medium", "high"], "description": "How demanding the job is. Picks the machine and, for Claude, the model (haiku, sonnet, opus) unless `model` is given. Default medium." },
                "provider": { "type": "string", "enum": ["claude", "codex", "antigravity"], "description": "Agent CLI to run there (default: that machine's default)" },
                "model": { "type": "string", "description": "Model name for the provider (overrides effort's choice)" },
                "min_memory_gb": { "type": "number" },
                "approval_mode": { "type": "string", "enum": ["ask", "auto-edits", "bypass"], "description": "Ask for this autonomy; capped at the machine's default" }
            }), &["prompt"])
        }),
        json!({
            "name": "peer_chat_read",
            "description": "Read what a chat on another computer did since your last read (its messages, tool calls, errors), and whether it is DONE, WORKING, or WAITING for its owner's approval or answer. `wait_s` (max 600) waits for the running turn to finish before returning; poll again if it's still working.",
            "inputSchema": s(chat(json!({
                "wait_s": { "type": "integer", "description": "Seconds to wait for the turn to end (default 0)" }
            })), &["machine", "chat_id"])
        }),
        json!({
            "name": "peer_chat_send",
            "description": "Send a follow-up message to a chat on another computer (queued if it's mid-turn).",
            "inputSchema": s(chat(json!({ "message": { "type": "string" } })), &["machine", "chat_id", "message"])
        }),
        json!({
            "name": "peer_chat_stop",
            "description": "Stop the running turn of a chat on another computer.",
            "inputSchema": s(chat(json!({})), &["machine", "chat_id"])
        }),
        json!({
            "name": "peer_diff",
            "description": "Bring back what a chat on another computer changed in its worktree (commits, edits and new files together) as one git patch. With apply: true it is applied to this project's working tree (uncommitted) with git apply; otherwise the patch is returned for you to review.",
            "inputSchema": s(chat(json!({
                "apply": { "type": "boolean", "description": "Apply it here (default false)" }
            })), &["machine", "chat_id"])
        }),
    ]
}

/// Whether `name` is one of these tools.
pub fn is_peer(name: &str) -> bool {
    name.starts_with("peer_")
}
