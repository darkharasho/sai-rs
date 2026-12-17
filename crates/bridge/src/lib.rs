//! MCP bridge between provider CLIs and the running app.
//!
//! The app listens on a localhost TCP port. Provider CLIs start
//! `sai-rs mcp-bridge` as a normal stdio MCP server; that process connects to
//! the port, sends the token, then relays bytes both ways. The app side speaks
//! a minimal MCP (JSON-RPC 2.0, newline-delimited): `initialize`,
//! `tools/list` and `tools/call`. Tool calls are handed to the UI thread over
//! a channel and answered when it replies.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

/// Env var carrying `host:port/token` to the bridge process.
pub const ENV: &str = "SAI_RS_BRIDGE";
/// Env var naming the app window whose chat started the provider.
pub const WINDOW_ENV: &str = "SAI_RS_WINDOW";
pub const SERVER_NAME: &str = "sai-rs";
const PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Clone, Debug)]
pub struct BridgeInfo {
    pub addr: SocketAddr,
    pub token: String,
}

impl BridgeInfo {
    pub fn env_value(&self) -> String {
        format!("{}/{}", self.addr, self.token)
    }
}

pub struct ToolCall {
    /// Window id from the bridge client's environment, when known.
    pub window: Option<u64>,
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
    let token = Arc::new(info.token.clone());
    thread::Builder::new()
        .name("mcp-bridge-accept".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let tx = tx.clone();
                let token = token.clone();
                let _ = thread::Builder::new()
                    .name("mcp-bridge-conn".into())
                    .spawn(move || {
                        let _ = handle_connection(stream, &token, tx);
                    });
            }
        })?;
    Ok((info, rx))
}

/// How long a new connection has to send its hello line.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// The hello line is a token and a window id.
const HELLO_MAX: u64 = 4096;
/// A tool call carries at most a canvas or an HTML page.
const MESSAGE_MAX: u64 = 32 << 20;

fn handle_connection(
    stream: TcpStream,
    token: &str,
    tx: async_channel::Sender<ToolCall>,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    // Anything on this machine can connect: give it a few seconds and a
    // few KB to prove it has the token.
    stream.set_read_timeout(Some(HELLO_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let mut first = Vec::new();
    (&mut reader)
        .take(HELLO_MAX)
        .read_until(b'\n', &mut first)?;
    let first = String::from_utf8_lossy(&first);
    let mut hello = first.split_whitespace();
    if hello.next() != Some(token) {
        return Ok(()); // Wrong or missing token: drop the connection.
    }
    // A provider keeps its bridge open and idle between tool calls. Clear
    // the reader's own handle: on Windows a cloned socket keeps its timeout.
    reader.get_ref().set_read_timeout(None)?;
    writer.set_read_timeout(None)?;
    let window = hello.next().and_then(|w| w.parse::<u64>().ok());
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = (&mut reader)
            .take(MESSAGE_MAX)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        if line.last() != Some(&b'\n') && n as u64 == MESSAGE_MAX {
            // Too big to be ours; the stream can't be resynced.
            return Err(io::Error::other("bridge message over the size limit"));
        }
        let Ok(msg) = serde_json::from_slice::<Value>(line.trim_ascii()) else {
            continue;
        };
        if let Some(resp) = respond(&msg, &tx, window) {
            let mut out = serde_json::to_vec(&resp)?;
            out.push(b'\n');
            writer.write_all(&out)?;
            writer.flush()?;
        }
    }
}

/// Answer one JSON-RPC message (None for notifications).
fn respond(
    msg: &Value,
    tx: &async_channel::Sender<ToolCall>,
    window: Option<u64>,
) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": msg.pointer("/params/protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL_VERSION),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
            "instructions": "sai-rs editor tools: show HTML, Mermaid diagrams and web pages in editor tabs, and keep live Markdown canvases (plans, checklists) the user can tick, and follow GitHub Actions runs in live chat cards.",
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
            let (reply, wait) = async_channel::bounded(1);
            let r = if tx
                .send_blocking(ToolCall {
                    window,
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

/// `sai-rs mcp-bridge`: relay stdin/stdout to the app. Returns when either
/// side closes.
pub fn run_client() -> io::Result<()> {
    let spec = std::env::var(ENV).map_err(|_| io::Error::other(format!("{ENV} is not set")))?;
    let (addr, token) = spec
        .split_once('/')
        .ok_or_else(|| io::Error::other("bad bridge spec"))?;
    let mut stream = TcpStream::connect(addr)?;
    stream.set_nodelay(true)?;
    let window = std::env::var(WINDOW_ENV).unwrap_or_default();
    stream.write_all(format!("{token} {window}\n").as_bytes())?;
    let mut upstream = stream.try_clone()?;
    let to_app = thread::spawn(move || -> io::Result<()> {
        let mut stdin = io::stdin().lock();
        io::copy(&mut stdin, &mut upstream)?;
        upstream.shutdown(std::net::Shutdown::Write)
    });
    let mut stdout = io::stdout().lock();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stdout.write_all(&buf[..n])?;
        stdout.flush()?;
    }
    drop(to_app);
    Ok(())
}

/// Claude's `--mcp-config` JSON for this bridge.
/// `command` and `args` start the bridge (`sai-rs`, or `flatpak run …`).
pub fn claude_mcp_config(command: &str, args: &[String], info: &BridgeInfo, window: u64) -> Value {
    let args: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .chain(["mcp-bridge"])
        .collect();
    json!({
        "mcpServers": {
            SERVER_NAME: {
                "type": "stdio",
                "command": command,
                "args": args,
                "env": { ENV: info.env_value(), WINDOW_ENV: window.to_string() },
            }
        }
    })
}

/// Codex `-c` overrides for this bridge.
pub fn codex_overrides(
    command: &str,
    args: &[String],
    info: &BridgeInfo,
    window: u64,
) -> Vec<String> {
    let q = |s: &str| serde_json::to_string(s).unwrap_or_default();
    let args: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .chain(["mcp-bridge"])
        .collect();
    vec![
        "-c".into(),
        format!("mcp_servers.{SERVER_NAME}.command={}", q(command)),
        "-c".into(),
        format!(
            "mcp_servers.{SERVER_NAME}.args={}",
            serde_json::to_string(&args).unwrap_or_default()
        ),
        "-c".into(),
        format!(
            "mcp_servers.{SERVER_NAME}.env={{{ENV}={},{WINDOW_ENV}={}}}",
            q(&info.env_value()),
            q(&window.to_string())
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_to_end_over_tcp() {
        let (info, rx) = serve().unwrap();
        // Fake UI thread answering tool calls.
        thread::spawn(move || {
            while let Ok(call) = rx.recv_blocking() {
                assert_eq!(call.window, Some(42));
                let text = format!(
                    "{}:{}",
                    call.name,
                    call.args["message"].as_str().unwrap_or("")
                );
                let _ = call.reply.send_blocking(ToolResult::ok(text));
            }
        });
        let mut s = TcpStream::connect(info.addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        s.write_all(format!("{} 42\n", info.token).as_bytes())
            .unwrap();
        let mut send = |v: Value| {
            s.write_all(format!("{v}\n").as_bytes()).unwrap();
        };
        let mut read = || {
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            serde_json::from_str::<Value>(&l).unwrap()
        };
        send(
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
        );
        assert_eq!(read()["result"]["serverInfo"]["name"], "sai-rs");
        send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        send(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
        assert!(read()["result"]["tools"].as_array().unwrap().len() >= 5);
        send(
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"notify","arguments":{"message":"hi"}}}),
        );
        let resp = read();
        assert_eq!(resp["result"]["content"][0]["text"], "notify:hi");
        assert_eq!(resp["result"]["isError"], false);
    }

    #[test]
    fn wrong_token_is_dropped() {
        let (info, _rx) = serve().unwrap();
        let mut s = TcpStream::connect(info.addr).unwrap();
        s.write_all(b"nope\n{\"id\":1,\"method\":\"ping\"}\n")
            .unwrap();
        let mut buf = String::new();
        let n = BufReader::new(s).read_line(&mut buf).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn silent_connection_times_out() {
        let (info, _rx) = serve().unwrap();
        let s = TcpStream::connect(info.addr).unwrap();
        // Say nothing: the app drops the connection after HELLO_TIMEOUT.
        let t = std::time::Instant::now();
        let mut buf = String::new();
        let n = BufReader::new(s).read_line(&mut buf).unwrap_or(0);
        assert_eq!(n, 0);
        assert!(t.elapsed() >= HELLO_TIMEOUT - Duration::from_millis(100));
        assert!(t.elapsed() < HELLO_TIMEOUT * 3);
    }

    #[test]
    fn endless_hello_is_cut_off() {
        let (info, _rx) = serve().unwrap();
        let mut s = TcpStream::connect(info.addr).unwrap();
        // No newline, ever: the app stops reading after HELLO_MAX bytes.
        let junk = vec![b'a'; 64 * 1024];
        let _ = s.write_all(&junk);
        let mut buf = String::new();
        let n = BufReader::new(s).read_line(&mut buf).unwrap_or(0);
        assert_eq!(n, 0);
    }

    #[test]
    fn authenticated_connection_may_idle() {
        let (info, rx) = serve().unwrap();
        thread::spawn(move || {
            while let Ok(call) = rx.recv_blocking() {
                let _ = call.reply.send_blocking(ToolResult::ok("ok"));
            }
        });
        let mut s = TcpStream::connect(info.addr).unwrap();
        s.write_all(format!("{}\n", info.token).as_bytes()).unwrap();
        // Longer than the hello timeout.
        thread::sleep(HELLO_TIMEOUT + Duration::from_secs(1));
        s.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .unwrap();
        let mut l = String::new();
        BufReader::new(s).read_line(&mut l).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&l).unwrap()["id"], 1);
    }

    #[test]
    fn codex_overrides_are_toml() {
        let info = BridgeInfo {
            addr: "127.0.0.1:5".parse().unwrap(),
            token: "t".into(),
        };
        let o = codex_overrides("/bin/sai-rs", &[], &info, 7);
        assert_eq!(o[1], "mcp_servers.sai-rs.command=\"/bin/sai-rs\"");
        assert_eq!(o[3], "mcp_servers.sai-rs.args=[\"mcp-bridge\"]");
        assert_eq!(
            o[5],
            "mcp_servers.sai-rs.env={SAI_RS_BRIDGE=\"127.0.0.1:5/t\",SAI_RS_WINDOW=\"7\"}"
        );
    }
}
