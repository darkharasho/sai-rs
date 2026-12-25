//! MCP's streamable HTTP transport, the small part of it the provider CLIs
//! use: one JSON-RPC message per POST, answered with one JSON body.
//!
//! Every response closes the connection. Tool calls are rare and this is
//! loopback, so a new connection per message costs nothing, and it avoids
//! the race where a client reuses a keep-alive socket the server just
//! closed (a POST can't be safely retried).
//!
//! There are no MCP sessions: the server mints no `Mcp-Session-Id` and
//! ignores one if sent (the spec makes them optional, and its 2026 revision
//! drops them). GET (the server-to-client event stream) and DELETE (ending
//! a session) get 405, which clients take as "not offered".

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::{MESSAGE_MAX, ToolCall, respond};

/// URL path of the endpoint; `/mcp/<window>` routes calls to a window.
pub const PATH: &str = "/mcp";
/// Time a client has to send its request line and headers.
pub(crate) const HEAD_TIMEOUT: Duration = Duration::from_secs(5);
/// Time an authenticated client has to send its body.
pub(crate) const BODY_TIMEOUT: Duration = Duration::from_secs(30);
/// Request line plus headers.
pub(crate) const HEAD_MAX: u64 = 16 << 10;
/// Unread input discarded before closing (see [`write_response`]).
const DRAIN_MAX: u64 = 1 << 20;

/// A socket whose reads fail once a deadline passes, however slowly the
/// bytes trickle in (a per-read timeout alone restarts on every byte).
struct Deadline {
    stream: TcpStream,
    until: Instant,
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

struct Response {
    status: u16,
    body: Option<Vec<u8>>,
    extra: &'static str,
}

impl Response {
    fn empty(status: u16) -> Self {
        Self {
            status,
            body: None,
            extra: "",
        }
    }
    fn json(status: u16, v: &Value) -> Self {
        Self {
            status,
            body: Some(serde_json::to_vec(v).unwrap_or_default()),
            extra: "",
        }
    }
    /// A JSON-RPC error with no id, for messages that can't be answered.
    fn rpc_error(status: u16, code: i64, message: &str) -> Self {
        Self::json(
            status,
            &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": code, "message": message } }),
        )
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Content Too Large",
        _ => "Error",
    }
}

/// Serve one request on a new connection, then close it.
pub(crate) fn serve(
    stream: TcpStream,
    token: &str,
    tx: &async_channel::Sender<ToolCall>,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let mut reader = BufReader::new(Deadline {
        stream: stream.try_clone()?,
        until: Instant::now() + HEAD_TIMEOUT,
    });
    let resp = match handle(&mut reader, &stream, token, tx) {
        Ok(r) => r,
        // Nothing sensible to say to a client that stalls or hangs up.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    write_response(&stream, &resp)
}

fn write_response(mut stream: &TcpStream, r: &Response) -> io::Result<()> {
    let mut out = format!("HTTP/1.1 {} {}\r\n", r.status, reason(r.status));
    if r.body.is_some() {
        out.push_str("Content-Type: application/json\r\n");
    }
    let len = r.body.as_ref().map_or(0, Vec::len);
    out.push_str(&format!(
        "Content-Length: {len}\r\nConnection: close\r\n{}\r\n",
        r.extra
    ));
    let mut bytes = out.into_bytes();
    if let Some(b) = &r.body {
        bytes.extend_from_slice(b);
    }
    stream.write_all(&bytes)?;
    stream.flush()?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    // Closing with unread input resets the connection, which can destroy
    // the response before the client reads it (a refused request's body).
    // Drain a little first.
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    let _ = io::copy(&mut stream.take(DRAIN_MAX), &mut io::sink());
    Ok(())
}

/// Read one line of the head, counting it against [`HEAD_MAX`].
fn head_line(r: &mut impl BufRead, used: &mut u64) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let n = r.take(HEAD_MAX - *used).read_until(b'\n', &mut line)?;
    *used += n as u64;
    if line.last() != Some(&b'\n') {
        return Ok(None); // Over the limit, or the client hung up.
    }
    Ok(Some(String::from_utf8_lossy(&line).trim_end().to_string()))
}

fn handle(
    reader: &mut BufReader<Deadline>,
    stream: &TcpStream,
    token: &str,
    tx: &async_channel::Sender<ToolCall>,
) -> io::Result<Response> {
    let mut used = 0;
    let Some(request_line) = head_line(reader, &mut used)? else {
        return Ok(Response::empty(400));
    };
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Ok(Response::empty(400));
    };
    if !version.starts_with("HTTP/1.") {
        return Ok(Response::empty(400));
    }
    let mut auth = None;
    let mut origin = None;
    let mut length = None;
    let mut chunked = false;
    let mut expect_continue = false;
    loop {
        let Some(line) = head_line(reader, &mut used)? else {
            return Ok(Response::empty(400));
        };
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Ok(Response::empty(400));
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "authorization" => auth = Some(value.to_string()),
            "origin" => origin = Some(value.to_string()),
            "content-length" => match value.parse::<u64>() {
                Ok(n) => length = Some(n),
                Err(_) => return Ok(Response::empty(400)),
            },
            "transfer-encoding" => chunked = !value.eq_ignore_ascii_case("identity"),
            "expect" => expect_continue = value.eq_ignore_ascii_case("100-continue"),
            _ => {}
        }
    }

    // Anything on this machine can connect, and a web page can make a
    // browser post here (DNS rebinding): ask for the token before reading
    // a body, and turn away pages from other origins.
    let path = target.split('?').next().unwrap_or("");
    // `/mcp`, `/mcp/<window>` or `/mcp/<window>/<chat id>`.
    let (window, chat) = match path.strip_prefix(PATH) {
        Some("") | Some("/") => (None, None),
        Some(rest) => {
            let mut parts = rest.trim_start_matches('/').splitn(2, '/');
            let window = parts.next().and_then(|w| w.parse::<u64>().ok());
            let chat = parts.next().map(str::to_string);
            let chat_ok = chat.as_deref().is_none_or(|c| {
                !c.is_empty()
                    && c.len() <= 64
                    && c.chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
            });
            match window {
                Some(w) if chat_ok => (Some(w), chat),
                _ => return Ok(Response::empty(404)),
            }
        }
        None => return Ok(Response::empty(404)),
    };
    if origin.is_some_and(|o| !local_origin(&o)) {
        return Ok(Response::rpc_error(403, -32600, "origin not allowed"));
    }
    let authorized = auth
        .as_deref()
        .and_then(|a| a.strip_prefix("Bearer "))
        .is_some_and(|t| same(t.trim().as_bytes(), token.as_bytes()));
    if !authorized {
        return Ok(Response {
            extra: "WWW-Authenticate: Bearer\r\n",
            ..Response::empty(401)
        });
    }
    if method != "POST" {
        return Ok(Response {
            extra: "Allow: POST\r\n",
            ..Response::empty(405)
        });
    }
    if chunked {
        return Ok(Response::empty(411));
    }
    let Some(length) = length else {
        return Ok(Response::empty(411));
    };
    if length > MESSAGE_MAX {
        return Ok(Response::rpc_error(
            413,
            -32600,
            "message over the size limit",
        ));
    }
    if expect_continue {
        (&*stream).write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    reader.get_mut().until = Instant::now() + BODY_TIMEOUT;
    let mut body = Vec::with_capacity(length as usize);
    reader.take(length).read_to_end(&mut body)?;
    if body.len() as u64 != length {
        return Ok(Response::empty(400)); // Hung up mid-body.
    }

    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        return Ok(Response::rpc_error(400, -32700, "parse error"));
    };
    // Batches were in the 2025-03-26 revision only; answering them is cheap.
    let reply = match msg {
        Value::Array(msgs) => {
            let out: Vec<Value> = msgs
                .iter()
                .filter_map(|m| respond(m, tx, window, chat.as_deref()))
                .collect();
            (!out.is_empty()).then_some(Value::Array(out))
        }
        msg => respond(&msg, tx, window, chat.as_deref()),
    };
    Ok(match reply {
        Some(v) => Response::json(200, &v),
        // A notification or a response to us: nothing to send back.
        None => Response::empty(202),
    })
}

/// A browser origin on this machine (`http://127.0.0.1:…`, `http://localhost:…`).
fn local_origin(origin: &str) -> bool {
    let host = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .unwrap_or("");
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// Compare without leaking where the first difference is.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
