//! MCP server for provider CLIs, inside the running app.
//!
//! The app listens on a random 127.0.0.1 port and speaks MCP's streamable
//! HTTP transport there (see [`http`]): provider CLIs connect to
//! `http://127.0.0.1:<port>/mcp/<window>` with a per-run bearer token, so no
//! helper process starts per chat. The MCP part is minimal: `initialize`,
//! `tools/list` and `tools/call`. Tool calls are handed to the UI thread
//! over a channel and answered when it replies.

mod http;
mod peer;
mod remote;

pub use peer::is_peer;

use std::{
    io,
    net::{SocketAddr, TcpListener},
    sync::Arc,
    thread,
};

use serde_json::{Value, json};

/// Env var Codex reads the bearer token from.
pub const TOKEN_ENV: &str = "SAI_RS_MCP_TOKEN";
pub const SERVER_NAME: &str = "sai-rs";
const PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Clone, Debug)]
pub struct BridgeInfo {
    pub addr: SocketAddr,
    pub token: String,
}

impl BridgeInfo {
    /// The MCP endpoint for one window's chats, or for one chat in it
    /// (its tool calls then say which chat made them).
    pub fn url(&self, window: u64, chat: Option<&str>) -> String {
        match chat {
            Some(c) => format!("http://{}{}/{window}/{c}", self.addr, http::PATH),
            None => format!("http://{}{}/{window}", self.addr, http::PATH),
        }
    }
}

pub struct ToolCall {
    /// Window id from the request's URL, when known.
    pub window: Option<u64>,
    /// The chat that made the call, when its endpoint names it.
    pub chat: Option<String>,
    pub name: String,
    pub args: Value,
    pub reply: async_channel::Sender<ToolResult>,
}

#[derive(Clone, Debug)]
pub struct ToolResult {
    pub text: String,
    pub is_error: bool,
}

impl ToolResult {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }
    pub fn err(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }
}

/// Tool definitions advertised to providers.
pub fn tools() -> Value {
    let mut all = base_tools();
    if let Some(list) = all.as_array_mut() {
        list.extend(remote::tools());
        list.extend(peer::tools());
    }
    all
}

fn base_tools() -> Value {
    let s = |props: Value, required: &[&str]| json!({ "type": "object", "properties": props, "required": required });
    json!([
        {
            "name": "render_html",
            "description": "Show an HTML/CSS/JS snippet in a sai-rs web tab so the user can see it. Use for UI mockups, previews and small interactive demos. The snippet must be self-contained.",
            "inputSchema": s(json!({
                "html": { "type": "string", "description": "Full HTML document or fragment" },
                "title": { "type": "string", "description": "Tab title" }
            }), &["html"])
        },
        {
            "name": "render_mermaid",
            "description": "Render a Mermaid diagram (flowchart, sequence, class, state, ER, gantt…) in a sai-rs tab.",
            "inputSchema": s(json!({
                "code": { "type": "string", "description": "Mermaid source" },
                "title": { "type": "string" }
            }), &["code"])
        },
        {
            "name": "open_url",
            "description": "Open a web page in a sai-rs browser tab.",
            "inputSchema": s(json!({ "url": { "type": "string" } }), &["url"])
        },
        {
            "name": "open_file",
            "description": "Open a file in the sai-rs editor beside the chat, optionally at a line. Use it when the user asks to see or open a file, or when you want them to look at a particular place in one.",
            "inputSchema": s(json!({
                "path": { "type": "string", "description": "Absolute, or relative to the folder you work in" },
                "line": { "type": "integer", "description": "1-based line to show" }
            }), &["path"])
        },
        {
            "name": "canvas_write",
            "description": "Create or replace a canvas: a Markdown page shown live in a sai-rs tab that the user can read and tick. Use for plans, checklists and step-by-step instructions. GFM task lists (- [ ]) become clickable checkboxes. Start with a '# Title'. Read the canvas first if it exists and keep the user's ticks.",
            "inputSchema": s(json!({
                "name": { "type": "string", "description": "Short name; saved as .sai/canvas/<name>.md in the project" },
                "content": { "type": "string", "description": "Full Markdown content" }
            }), &["name", "content"])
        },
        {
            "name": "canvas_read",
            "description": "Read a canvas's current Markdown, including the user's ticks and notes.",
            "inputSchema": s(json!({ "name": { "type": "string" } }), &["name"])
        },
        {
            "name": "canvas_list",
            "description": "List the project's canvases.",
            "inputSchema": s(json!({}), &[])
        },
        {
            "name": "watch_github_run",
            "description": "Show a live card in the sai-rs chat that follows a GitHub Actions run until it finishes. Call it right after you git push, push a tag, run `gh workflow run`, or create a release, instead of pasting a run URL or polling the run yourself. Give owner and repo plus either run_id, or the branch (and optionally the workflow file) to follow its newest run; or just the run's URL.",
            "inputSchema": s(json!({
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "branch": { "type": "string", "description": "Follow the newest run on this branch (or tag)" },
                "workflow": { "type": "string", "description": "Workflow file name, e.g. release.yml" },
                "run_id": { "type": "integer" },
                "url": { "type": "string", "description": "https://github.com/<owner>/<repo>/actions/runs/<id>" }
            }), &[])
        },
        {
            "name": "notify",
            "description": "Show a short notice in the sai-rs status bar.",
            "inputSchema": s(json!({ "message": { "type": "string" } }), &["message"])
        }
    ])
}

/// Start listening. Tool calls arrive on the returned receiver.
pub fn serve() -> io::Result<(BridgeInfo, async_channel::Receiver<ToolCall>)> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let info = BridgeInfo {
        addr: listener.local_addr()?,
        token: uuid::Uuid::new_v4().simple().to_string(),
    };
    let (tx, rx) = async_channel::unbounded();
    // Remote assist sessions end on their own (the friend closes their
    // window), so the app hears about them as a status-bar notice.
    let notices = tx.clone();
    sai_remote::tech::set_observer(move |status| {
        if let Some(message) = remote::notice(status) {
            let (reply, _) = async_channel::bounded(1);
            let _ = notices.send_blocking(ToolCall {
                window: None,
                chat: None,
                name: "notify".into(),
                args: json!({ "message": message }),
                reply,
            });
        }
    });
    let token = Arc::new(info.token.clone());
    thread::Builder::new()
        .name("mcp-http-accept".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let tx = tx.clone();
                let token = token.clone();
                let _ = thread::Builder::new()
                    .name("mcp-http-conn".into())
                    .spawn(move || {
                        let _ = http::serve(stream, &token, &tx);
                    });
            }
        })?;
    Ok((info, rx))
}

/// A tool call carries at most a canvas or an HTML page.
const MESSAGE_MAX: u64 = 32 << 20;

/// Answer one JSON-RPC message (None for notifications).
fn respond(
    msg: &Value,
    tx: &async_channel::Sender<ToolCall>,
    window: Option<u64>,
    chat: Option<&str>,
) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg.get("method")?.as_str().unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": msg.pointer("/params/protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL_VERSION),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
            "instructions": "sai-rs editor tools: open files in the editor for the user (open_file), show HTML, Mermaid diagrams and web pages in editor tabs, and keep live Markdown canvases (plans, checklists) the user can tick (write those with canvas_write, not to a .md file), and follow GitHub Actions runs in live chat cards. remote_* tools work on another person's computer with their consent: they run sai-assist, read you a 9-digit code, call remote_connect with it and click Allow; then remote_run (PowerShell on Windows, sh elsewhere), remote_read_file, remote_write_file, remote_list_dir and remote_system_info act as their user while they watch every step. Tell them what you are about to do, keep changes small, and call remote_disconnect when done. peer_* tools hand work to the user's own other computers paired with sai-rs (peer_list, peer_chat_start, peer_chat_read, peer_diff): use them for work that needs another OS or more power, or to run pieces in parallel.",
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = msg
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = msg
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or(json!({}));
            if remote::is_remote(&name) {
                // Blocks (waits for the friend), so it stays on this thread.
                let r = remote::call(&name, &args);
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "content": [{ "type": "text", "text": r.text }], "isError": r.is_error },
                }));
            }
            let (reply, wait) = async_channel::bounded(1);
            let r = if tx
                .send_blocking(ToolCall {
                    window,
                    chat: chat.map(str::to_string),
                    name,
                    args,
                    reply,
                })
                .is_ok()
            {
                wait.recv_blocking()
                    .unwrap_or_else(|_| ToolResult::err("sai-rs dropped the call"))
            } else {
                ToolResult::err("sai-rs isn't running")
            };
            json!({ "content": [{ "type": "text", "text": r.text }], "isError": r.is_error })
        }
        "resources/list" => json!({ "resources": [] }),
        "prompts/list" => json!({ "prompts": [] }),
        _ => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {method}") },
            }));
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// Claude's `--mcp-config` JSON for this server.
pub fn claude_mcp_config(info: &BridgeInfo, window: u64, chat: Option<&str>) -> Value {
    json!({
        "mcpServers": {
            SERVER_NAME: {
                "type": "http",
                "url": info.url(window, chat),
                "headers": { "Authorization": format!("Bearer {}", info.token) },
            }
        }
    })
}

/// Codex `-c` overrides for this server. Codex reads the token from
/// [`TOKEN_ENV`], which the caller sets on its process, so the token stays
/// off the command line.
pub fn codex_overrides(info: &BridgeInfo, window: u64, chat: Option<&str>) -> Vec<String> {
    let q = |s: &str| serde_json::to_string(s).unwrap_or_default();
    vec![
        "-c".into(),
        format!(
            "mcp_servers.{SERVER_NAME}.url={}",
            q(&info.url(window, chat))
        ),
        "-c".into(),
        format!(
            "mcp_servers.{SERVER_NAME}.bearer_token_env_var={}",
            q(TOKEN_ENV)
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::{Read, Write},
        net::TcpStream,
        time::{Duration, Instant},
    };

    struct Reply {
        status: u16,
        head: String,
        body: Vec<u8>,
    }

    impl Reply {
        fn json(&self) -> Value {
            serde_json::from_slice(&self.body).unwrap()
        }
    }

    /// Send raw bytes and read the whole response (the server always closes).
    fn raw(info: &BridgeInfo, bytes: &[u8]) -> Reply {
        let mut s = TcpStream::connect(info.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        let _ = s.write_all(bytes);
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        let split = out
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map_or(out.len(), |i| i + 4);
        let head = String::from_utf8_lossy(&out[..split]).to_string();
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        Reply {
            status,
            head,
            body: out[split..].to_vec(),
        }
    }

    fn request(info: &BridgeInfo, method: &str, path: &str, headers: &str, body: &str) -> Reply {
        raw(
            info,
            format!(
                "{method} {path} HTTP/1.1\r\nHost: {}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
                info.addr,
                body.len()
            )
            .as_bytes(),
        )
    }

    fn post(info: &BridgeInfo, path: &str, body: Value) -> Reply {
        let auth = format!(
            "Authorization: Bearer {}\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\n",
            info.token
        );
        request(info, "POST", path, &auth, &body.to_string())
    }

    /// A fake UI thread that answers tool calls with `name:window:message`.
    fn serve_echo() -> BridgeInfo {
        let (info, rx) = serve().unwrap();
        thread::spawn(move || {
            while let Ok(call) = rx.recv_blocking() {
                let text = format!(
                    "{}:{:?}:{}",
                    call.name,
                    call.window,
                    call.args["message"].as_str().unwrap_or("")
                );
                let _ = call.reply.send_blocking(ToolResult::ok(text));
            }
        });
        info
    }

    #[test]
    fn round_trip_over_http() {
        let info = serve_echo();
        let path = "/mcp/42";
        let r = post(
            &info,
            path,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        );
        assert_eq!(r.status, 200, "{}", r.head);
        assert!(r.head.contains("Content-Type: application/json"));
        assert_eq!(r.json()["result"]["serverInfo"]["name"], "sai-rs");
        assert_eq!(r.json()["result"]["protocolVersion"], "2025-11-25");

        let r = post(
            &info,
            path,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        );
        assert_eq!(r.status, 202);
        assert!(r.body.is_empty());

        let r = post(
            &info,
            path,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        );
        assert!(r.json()["result"]["tools"].as_array().unwrap().len() >= 5);

        let r = post(
            &info,
            path,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"notify","arguments":{"message":"hi"}}}),
        );
        assert_eq!(r.json()["id"], 3);
        assert_eq!(
            r.json()["result"]["content"][0]["text"],
            "notify:Some(42):hi"
        );
        assert_eq!(r.json()["result"]["isError"], false);

        // No window in the path: the call isn't routed to one.
        let r = post(
            &info,
            "/mcp",
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"notify","arguments":{"message":"x"}}}),
        );
        assert_eq!(r.json()["result"]["content"][0]["text"], "notify:None:x");

        // Unknown methods (e.g. a 2026 client's server/discover probe) are a
        // JSON-RPC error, which tells the client to fall back to initialize.
        let r = post(
            &info,
            path,
            json!({"jsonrpc":"2.0","id":5,"method":"server/discover"}),
        );
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["error"]["code"], -32601);

        let r = request(
            &info,
            "POST",
            path,
            &format!("Authorization: Bearer {}\r\n", info.token),
            "{not json",
        );
        assert_eq!(r.status, 400);
        assert_eq!(r.json()["error"]["code"], -32700);
    }

    #[test]
    fn remote_tools_run_on_the_connection_thread() {
        let (info, rx) = serve().unwrap();
        let r = post(
            &info,
            "/mcp/1",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        );
        let names: Vec<String> = r.json()["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        for n in [
            "open_file",
            "canvas_write",
            "remote_connect",
            "remote_run",
            "remote_read_file",
            "remote_write_file",
            "remote_list_dir",
            "remote_system_info",
            "remote_status",
            "remote_disconnect",
        ] {
            assert!(names.iter().any(|x| x == n), "{n}");
        }
        let call = |name: &str, args: Value| {
            post(
                &info,
                "/mcp/1",
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}}),
            )
            .json()["result"]
                .clone()
        };
        let r = call("remote_status", json!({}));
        assert_eq!(r["isError"], false);
        assert!(
            r["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("not connected")
        );
        let r = call("remote_run", json!({"command":"echo hi"}));
        assert_eq!(r["isError"], true);
        assert!(
            r["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("remote_connect")
        );
        let r = call("remote_connect", json!({"code":"12"}));
        assert_eq!(r["isError"], true);
        let r = call("remote_connect", json!({}));
        assert!(
            r["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("missing `code`")
        );
        // Never handed to the UI thread.
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn requests_without_the_token_are_refused() {
        let (info, rx) = serve().unwrap();
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"notify","arguments":{"message":"x"}}}).to_string();
        for auth in [
            "",
            "Authorization: Bearer nope\r\n",
            "Authorization: Basic abc\r\n",
            &format!("Authorization: Bearer {}x\r\n", info.token),
        ] {
            let r = request(&info, "POST", "/mcp/1", auth, &call);
            assert_eq!(r.status, 401, "{auth:?}");
            assert!(r.head.contains("WWW-Authenticate: Bearer"));
        }
        // Wrong path, even with the token.
        let r = request(
            &info,
            "POST",
            "/other",
            &format!("Authorization: Bearer {}\r\n", info.token),
            &call,
        );
        assert_eq!(r.status, 404);
        // A web page on another origin, even with the token.
        let r = request(
            &info,
            "POST",
            "/mcp/1",
            &format!(
                "Origin: http://evil.example\r\nAuthorization: Bearer {}\r\n",
                info.token
            ),
            &call,
        );
        assert_eq!(r.status, 403);
        assert!(rx.try_recv().is_err(), "no tool call got through");
        let r = request(
            &info,
            "POST",
            "/mcp/1",
            &format!(
                "Origin: http://localhost:3000\r\nAuthorization: Bearer {}\r\n",
                info.token
            ),
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
        );
        assert_eq!(r.status, 200);
    }

    #[test]
    fn size_limits() {
        let info = serve_echo();
        let auth = format!("Authorization: Bearer {}\r\n", info.token);
        // Refused from the header alone; the body is never read.
        let r = raw(
            &info,
            format!(
                "POST /mcp HTTP/1.1\r\n{auth}Content-Length: {}\r\n\r\n",
                MESSAGE_MAX + 1
            )
            .as_bytes(),
        );
        assert_eq!(r.status, 413);
        // No length, or a chunked body.
        let r = raw(
            &info,
            format!("POST /mcp HTTP/1.1\r\n{auth}\r\n").as_bytes(),
        );
        assert_eq!(r.status, 411);
        let r = raw(
            &info,
            format!("POST /mcp HTTP/1.1\r\n{auth}Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n")
                .as_bytes(),
        );
        assert_eq!(r.status, 411);
        // A head that never ends is cut off at HEAD_MAX.
        let mut junk = b"POST /mcp HTTP/1.1\r\nX: ".to_vec();
        junk.resize(http::HEAD_MAX as usize * 4, b'a');
        let r = raw(&info, &junk);
        assert_eq!(r.status, 400);
        // A large message within the limit goes through.
        let big = "x".repeat(4 << 20);
        let r = post(
            &info,
            "/mcp/1",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"render_html","arguments":{"message":big}}}),
        );
        assert_eq!(r.status, 200);
        assert_eq!(
            r.json()["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .len(),
            "render_html:Some(1):".len() + big.len()
        );
    }

    #[test]
    fn silent_and_slow_clients_time_out() {
        let (info, _rx) = serve().unwrap();
        // Says nothing.
        let t = Instant::now();
        let r = raw(&info, b"");
        assert_eq!(r.status, 0);
        assert!(t.elapsed() >= http::HEAD_TIMEOUT - Duration::from_millis(100));
        assert!(t.elapsed() < http::HEAD_TIMEOUT * 3);
        // Trickles its head a byte at a time: the deadline is for the whole
        // head, not per read.
        let mut s = TcpStream::connect(info.addr).unwrap();
        let t = Instant::now();
        let mut cut = false;
        for b in b"POST /mcp HTTP/1.1\r\nX-Slow: ".iter().cycle() {
            if s.write_all(&[*b]).is_err() || t.elapsed() > http::HEAD_TIMEOUT * 3 {
                cut = true;
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
        assert!(cut);
        assert!(t.elapsed() < http::HEAD_TIMEOUT * 3, "{:?}", t.elapsed());
    }

    #[test]
    fn no_sessions() {
        let info = serve_echo();
        let auth = format!("Authorization: Bearer {}\r\n", info.token);
        let r = post(
            &info,
            "/mcp/1",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
        );
        assert!(!r.head.to_ascii_lowercase().contains("mcp-session-id"));
        // A session id from the client is ignored, not checked.
        let r = request(
            &info,
            "POST",
            "/mcp/1",
            &format!("{auth}Mcp-Session-Id: made-up\r\nMCP-Protocol-Version: 2025-06-18\r\n"),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        );
        assert_eq!(r.status, 200);
        // No server-to-client stream, and no session to end.
        for method in ["GET", "DELETE"] {
            let r = request(&info, method, "/mcp/1", &auth, "");
            assert_eq!(r.status, 405, "{method}");
            assert!(r.head.contains("Allow: POST"));
        }
        // Every response closes the connection.
        assert!(r.head.contains("Connection: close"));
    }

    #[test]
    fn provider_configs() {
        let info = BridgeInfo {
            addr: "127.0.0.1:5".parse().unwrap(),
            token: "t".into(),
        };
        assert_eq!(
            claude_mcp_config(&info, 7, None),
            json!({"mcpServers":{"sai-rs":{
                "type":"http",
                "url":"http://127.0.0.1:5/mcp/7",
                "headers":{"Authorization":"Bearer t"}
            }}})
        );
        assert_eq!(
            codex_overrides(&info, 7, None),
            [
                "-c",
                "mcp_servers.sai-rs.url=\"http://127.0.0.1:5/mcp/7\"",
                "-c",
                "mcp_servers.sai-rs.bearer_token_env_var=\"SAI_RS_MCP_TOKEN\"",
            ]
        );
    }
}
