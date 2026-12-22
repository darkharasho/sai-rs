//! The app protocol: JSON text frames that travel through the relay, plus the
//! `relay.*` frames the relay itself sends.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Something the agent asks the helper to do.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Run {
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_s: Option<u64>,
    },
    ReadFile {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u64>,
    },
    WriteFile {
        path: String,
        content: String,
    },
    ListDir {
        path: String,
    },
    SystemInfo {},
}

impl Op {
    /// One line for the friend's activity log.
    pub fn summary(&self) -> String {
        let s = match self {
            Op::Run { command, cwd, .. } => match cwd {
                Some(d) => format!("Run in {d}: {command}"),
                None => format!("Run: {command}"),
            },
            Op::ReadFile { path, .. } => format!("Read file {path}"),
            Op::WriteFile { path, content } => {
                format!("Write file {path} ({} bytes)", content.len())
            }
            Op::ListDir { path } => format!("List folder {path}"),
            Op::SystemInfo {} => "Get system info".to_string(),
        };
        let one_line = s.replace(['\r', '\n'], " ");
        match one_line.char_indices().nth(300) {
            Some((i, _)) => format!("{}…", &one_line[..i]),
            None => one_line,
        }
    }
}

/// Facts about the helper's computer, sent once the friend clicks Allow.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct Hello {
    pub hostname: String,
    pub user: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub shell: String,
}

/// Every frame on the wire, discriminated by `t`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t")]
pub enum Frame {
    /// helper → tech after consent.
    #[serde(rename = "hello")]
    Hello(Hello),
    /// helper → tech if the friend said no.
    #[serde(rename = "denied")]
    Denied,
    /// tech → helper.
    #[serde(rename = "req")]
    Req {
        id: u64,
        #[serde(flatten)]
        op: Op,
    },
    /// helper → tech.
    #[serde(rename = "res")]
    Res {
        id: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Either side, before closing.
    #[serde(rename = "bye")]
    Bye {
        #[serde(default)]
        reason: String,
    },
    /// relay → helper: your pairing code.
    #[serde(rename = "relay.code")]
    RelayCode {
        code: String,
        #[serde(default)]
        expires_in: u64,
    },
    /// relay → helper: the other side connected.
    #[serde(rename = "relay.peer_joined")]
    PeerJoined,
    /// relay → either: the other side is gone.
    #[serde(rename = "relay.peer_left")]
    PeerLeft,
}

impl Frame {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn parse(text: &str) -> Option<Frame> {
        serde_json::from_str(text).ok()
    }

    pub fn ok(id: u64, output: Value) -> Frame {
        Frame::Res {
            id,
            ok: true,
            output: Some(output),
            error: None,
        }
    }

    pub fn fail(id: u64, error: impl Into<String>) -> Frame {
        Frame::Res {
            id,
            ok: false,
            output: None,
            error: Some(error.into()),
        }
    }
}

/// The error text a declined request gets.
pub const DECLINED: &str = "the user declined this request";

/// A result as text, for the agent (and the friend's log).
pub fn render(op: &Op, out: &Value) -> String {
    let s = |k: &str| out.get(k).and_then(Value::as_str).unwrap_or("");
    let n = |k: &str| out.get(k).and_then(Value::as_u64);
    match op {
        Op::Run { .. } => {
            let mut t = String::new();
            if out.get("timed_out").and_then(Value::as_bool) == Some(true) {
                t.push_str("timed out and was killed\n");
            } else {
                match out.get("exit_code").and_then(Value::as_i64) {
                    Some(c) => t.push_str(&format!("exit code: {c}\n")),
                    None => t.push_str("exit code: none (ended by a signal)\n"),
                }
            }
            for (label, key) in [("stdout", "stdout"), ("stderr", "stderr")] {
                if !s(key).is_empty() {
                    t.push_str(&format!(
                        "--- {label} ---\n{}\n",
                        s(key).trim_end_matches('\n')
                    ));
                }
            }
            t.trim_end().to_string()
        }
        Op::ReadFile { path, .. } => {
            let (offset, read, size) = (
                n("offset").unwrap_or(0),
                n("bytes_read").unwrap_or(0),
                n("size").unwrap_or(0),
            );
            let mut head = format!("{path}: bytes {offset}..{} of {size}", offset + read);
            if out.get("truncated").and_then(Value::as_bool) == Some(true) {
                head.push_str(&format!(
                    " (more follows: call again with offset {})",
                    offset + read
                ));
            }
            format!("{head}\n{}", s("content"))
        }
        Op::WriteFile { path, .. } => {
            format!("wrote {} bytes to {path}", n("bytes_written").unwrap_or(0))
        }
        Op::ListDir { path } => {
            let mut t = format!("{path}:\n");
            for e in out
                .get("entries")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let name = e.get("name").and_then(Value::as_str).unwrap_or("");
                match e.get("kind").and_then(Value::as_str).unwrap_or("") {
                    "dir" => t.push_str(&format!("{name}/\n")),
                    "symlink" => t.push_str(&format!("{name}@\n")),
                    _ => t.push_str(&format!(
                        "{name}  ({} bytes)\n",
                        e.get("size").and_then(Value::as_u64).unwrap_or(0)
                    )),
                }
            }
            if out.get("truncated").and_then(Value::as_bool) == Some(true) {
                t.push_str("[list truncated]\n");
            }
            t.trim_end().to_string()
        }
        Op::SystemInfo {} => serde_json::to_string_pretty(out).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wire_format() {
        let f = Frame::Req {
            id: 3,
            op: Op::Run {
                command: "ls".into(),
                cwd: None,
                timeout_s: Some(5),
            },
        };
        let v: Value = serde_json::from_str(&f.to_json()).unwrap();
        assert_eq!(
            v,
            json!({"t":"req","id":3,"op":"run","command":"ls","timeout_s":5})
        );
        assert_eq!(Frame::parse(&f.to_json()), Some(f));

        let f = Frame::parse(r#"{"t":"req","id":9,"op":"system_info"}"#).unwrap();
        assert_eq!(
            f,
            Frame::Req {
                id: 9,
                op: Op::SystemInfo {}
            }
        );
        let f = Frame::parse(r#"{"t":"req","id":1,"op":"read_file","path":"/x"}"#).unwrap();
        assert!(matches!(
            f,
            Frame::Req {
                op: Op::ReadFile { offset: None, .. },
                ..
            }
        ));

        assert_eq!(Frame::parse(r#"{"t":"denied"}"#), Some(Frame::Denied));
        assert_eq!(
            Frame::parse(r#"{"t":"relay.code","code":"482913557","expires_in":900}"#),
            Some(Frame::RelayCode {
                code: "482913557".into(),
                expires_in: 900
            })
        );
        assert_eq!(
            Frame::parse(r#"{"t":"relay.peer_left"}"#),
            Some(Frame::PeerLeft)
        );
        assert_eq!(
            Frame::parse(r#"{"t":"bye"}"#),
            Some(Frame::Bye {
                reason: String::new()
            })
        );
        assert_eq!(Frame::parse("nonsense"), None);
        assert_eq!(Frame::parse(r#"{"t":"who"}"#), None);
    }
}
