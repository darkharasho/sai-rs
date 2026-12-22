//! The `remote_*` tools: remote assist on a friend's computer. They block
//! (connecting waits for the friend to click Allow), so they run on the
//! connection thread, never the UI thread.

use sai_remote::{
    proto::{Op, render},
    tech::{self, Status, TechError},
};
use serde_json::{Value, json};

use crate::ToolResult;

pub(crate) fn tools() -> Vec<Value> {
    let s = |props: Value, required: &[&str]| json!({ "type": "object", "properties": props, "required": required });
    let friend = "The person sees every action live in their sai-assist window and can end the session at any time, and they may decline a single action (you then get an error saying so; don't retry it, ask them). Everything runs as their own user, never elevated.";
    vec![
        json!({
            "name": "remote_connect",
            "description": "Start a remote assist session on another person's computer. They run the small sai-assist app, read you the 9-digit code it shows, and must click Allow; this call waits up to 2 minutes for that. Codes work once and last 15 minutes. Only one session at a time. Other remote_* tools fail until this succeeds. Returns the computer's hostname, user, OS and shell. Use remote_disconnect when you're done.",
            "inputSchema": s(json!({
                "code": { "type": "string", "description": "The 9-digit code, e.g. 482 913 557 (spaces and dashes are fine)" }
            }), &["code"])
        }),
        json!({
            "name": "remote_run",
            "description": format!("Run a command on the connected computer and get its exit code, stdout and stderr. Windows runs it in PowerShell (powershell.exe), macOS and Linux in sh. {friend} Default timeout 60 s (max 600; the command is killed after that); each output stream is cut at 100 KB. Nothing interactive: stdin is empty, so pass flags like -y. Prefer small, clear steps and tell the person what you're about to do."),
            "inputSchema": s(json!({
                "command": { "type": "string", "description": "Shell command (PowerShell on Windows)" },
                "cwd": { "type": "string", "description": "Working directory (default: where sai-assist was started)" },
                "timeout_s": { "type": "integer", "description": "Seconds before the command is killed (default 60, max 600)" }
            }), &["command"])
        }),
        json!({
            "name": "remote_read_file",
            "description": format!("Read a text file on the connected computer. Returns up to 256 KB per call; if the file is longer the result says so, so call again with `offset` (a byte offset). {friend}"),
            "inputSchema": s(json!({
                "path": { "type": "string", "description": "Absolute path, or relative to where sai-assist was started" },
                "offset": { "type": "integer", "description": "Byte offset to start at (default 0)" }
            }), &["path"])
        }),
        json!({
            "name": "remote_write_file",
            "description": format!("Create or overwrite a text file on the connected computer (parent folders are created). Keep content under about 700 KB. Read the file first if you're changing one that exists, and tell the person what you're changing. {friend}"),
            "inputSchema": s(json!({
                "path": { "type": "string" },
                "content": { "type": "string", "description": "Full file content (UTF-8)" }
            }), &["path", "content"])
        }),
        json!({
            "name": "remote_list_dir",
            "description": format!("List a folder on the connected computer: folders first, then files with sizes. {friend}"),
            "inputSchema": s(json!({ "path": { "type": "string" } }), &["path"])
        }),
        json!({
            "name": "remote_system_info",
            "description": "Hostname, user, OS and version, CPU architecture, shell, home and temp folders of the connected computer.",
            "inputSchema": s(json!({}), &[])
        }),
        json!({
            "name": "remote_status",
            "description": "Whether a remote assist session is open, and with which computer; or why the last one ended.",
            "inputSchema": s(json!({}), &[])
        }),
        json!({
            "name": "remote_disconnect",
            "description": "End the remote assist session. The person's sai-assist window shows that it ended. Do this when the work is done.",
            "inputSchema": s(json!({}), &[])
        }),
    ]
}

pub(crate) fn is_remote(name: &str) -> bool {
    name.starts_with("remote_")
}

fn text(r: Result<String, TechError>) -> ToolResult {
    match r {
        Ok(t) => ToolResult::ok(t),
        Err(e) => ToolResult::err(e.to_string()),
    }
}

/// Handle a `remote_*` call. Blocks.
pub(crate) fn call(name: &str, args: &Value) -> ToolResult {
    let s = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
    let n = |k: &str| args.get(k).and_then(Value::as_u64);
    let need = |k: &str| s(k).ok_or_else(|| TechError::Failed(format!("missing `{k}`")));
    let op = |op: Op| -> Result<String, TechError> {
        let out = tech::request(op.clone())?;
        Ok(render(&op, &out))
    };
    match name {
        "remote_connect" => text((|| {
            let hello = tech::connect(&need("code")?)?;
            Ok(format!(
                "Connected and allowed. {}\nThe person can see everything you do and can end the session. Start by saying hello and what you plan to check, then use remote_run, remote_read_file, remote_write_file and remote_list_dir. Call remote_disconnect when done.",
                Status::Connected(hello)
            ))
        })()),
        "remote_run" => text((|| {
            op(Op::Run {
                command: need("command")?,
                cwd: s("cwd"),
                timeout_s: n("timeout_s"),
            })
        })()),
        "remote_read_file" => text((|| {
            op(Op::ReadFile {
                path: need("path")?,
                offset: n("offset"),
                max_bytes: None,
            })
        })()),
        "remote_write_file" => text((|| {
            op(Op::WriteFile {
                path: need("path")?,
                content: need("content")?,
            })
        })()),
        "remote_list_dir" => text((|| {
            op(Op::ListDir {
                path: need("path")?,
            })
        })()),
        "remote_system_info" => text(op(Op::SystemInfo {})),
        "remote_status" => ToolResult::ok(tech::status().to_string()),
        "remote_disconnect" => {
            let was = tech::status();
            tech::disconnect();
            ToolResult::ok(if was.is_active() {
                "Disconnected; the person's sai-assist window shows the session ended."
            } else {
                "No session was open."
            })
        }
        _ => ToolResult::err(format!("unknown tool: {name}")),
    }
}

/// The status-bar line for a session change, if it deserves one.
pub(crate) fn notice(status: &Status) -> Option<String> {
    match status {
        Status::Connected(h) => Some(format!(
            "Remote assist: connected to {} ({})",
            h.hostname, h.user
        )),
        Status::Ended(why) => Some(format!("Remote assist ended: {why}")),
        _ => None,
    }
}
