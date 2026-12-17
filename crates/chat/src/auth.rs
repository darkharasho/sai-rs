//! Provider sign-in. Each CLI owns its own OAuth login and stores its own
//! credentials, so sai-rs runs the CLI's login command, opens the URL it
//! prints, and checks the CLI's status afterwards. It never sees a token.
//!
//! Checked against claude 2.1 (`auth login|logout|status --json`),
//! codex 0.172 (`login`, `login status`, `logout`) and agy 1.5
//! (`login`, `login --status`, `logout`).

use std::{
    io::{self, BufRead, BufReader, Write},
    process::{ChildStdin, Command, Stdio},
    sync::Arc,
    time::Duration,
};

use sai_host::Tree;

use async_channel::Sender;

use crate::{process::find_binary, providers::ProviderKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthStatus {
    /// The CLI isn't installed.
    Missing,
    SignedOut,
    /// Signed in. `method` is how, when the CLI says (e.g. "claude.ai").
    SignedIn {
        method: Option<String>,
    },
    /// The status check itself failed.
    Unknown(String),
}

impl AuthStatus {
    pub fn signed_in(&self) -> bool {
        matches!(self, Self::SignedIn { .. })
    }
}

pub(crate) fn command(kind: ProviderKind) -> io::Result<Command> {
    let program = find_binary(kind.binary()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("`{}` isn't installed", kind.binary()),
        )
    })?;
    let mut cmd = sai_host::command(program, &[]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(cmd)
}

/// Ask the CLI whether it's signed in. Blocks for as long as the CLI takes.
pub fn status(kind: ProviderKind) -> AuthStatus {
    let mut cmd = match command(kind) {
        Ok(c) => c,
        Err(_) => return AuthStatus::Missing,
    };
    match kind {
        ProviderKind::Claude => cmd.args(["auth", "status", "--json"]),
        ProviderKind::Codex => cmd.args(["login", "status"]),
        ProviderKind::Antigravity => cmd.args(["login", "--status"]),
    };
    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) => return AuthStatus::Unknown(e.to_string()),
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    parse_status(kind, out.status.success(), &stdout, &stderr)
}

fn parse_status(kind: ProviderKind, ok: bool, stdout: &str, stderr: &str) -> AuthStatus {
    match kind {
        ProviderKind::Claude => {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
                return AuthStatus::Unknown(first_line(stderr, stdout));
            };
            if v.get("loggedIn").and_then(|b| b.as_bool()) == Some(true) {
                let method = v
                    .get("authMethod")
                    .and_then(|m| m.as_str())
                    .map(str::to_string);
                AuthStatus::SignedIn { method }
            } else {
                AuthStatus::SignedOut
            }
        }
        ProviderKind::Codex => {
            // "Logged in using ChatGPT" / "Logged in using an API key" / "Not logged in"
            let text = format!("{stdout}\n{stderr}");
            if let Some(rest) = text
                .lines()
                .find_map(|l| l.trim().strip_prefix("Logged in using "))
            {
                AuthStatus::SignedIn {
                    method: Some(rest.trim().to_string()),
                }
            } else if text.contains("Not logged in") || !ok {
                AuthStatus::SignedOut
            } else {
                AuthStatus::Unknown(first_line(stderr, stdout))
            }
        }
        ProviderKind::Antigravity => {
            if ok {
                AuthStatus::SignedIn { method: None }
            } else {
                AuthStatus::SignedOut
            }
        }
    }
}

fn first_line(a: &str, b: &str) -> String {
    a.lines()
        .chain(b.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no output")
        .to_string()
}

/// What a running login reports.
#[derive(Clone, Debug)]
pub enum LoginEvent {
    /// The sign-in URL the CLI printed (it also tries to open it itself).
    Url(String),
    /// Something the CLI said worth showing (e.g. "Invalid code").
    Output(String),
    /// The CLI exited. `Ok` means it reported success.
    Done(Result<(), String>),
}

/// A running `<cli> login`. Dropping it cancels the login.
pub struct Login {
    child: Arc<Tree>,
    stdin: Option<ChildStdin>,
}

impl Login {
    pub fn start(kind: ProviderKind, events: Sender<LoginEvent>) -> io::Result<Self> {
        let mut cmd = command(kind)?;
        match kind {
            ProviderKind::Claude => cmd.args(["auth", "login"]),
            ProviderKind::Codex => cmd.arg("login"),
            // agy's own localhost callback rejects a redirect meant for an
            // earlier run ("Invalid or missing state parameter"); its
            // no-browser mode lands on a hosted page with a code to paste.
            ProviderKind::Antigravity => cmd.args(["login", "--no-browser"]),
        };
        // Claude and agy read a pasted code from stdin when the browser can't
        // redirect back to it.
        cmd.stdin(Stdio::piped());
        // Not as a group: the CLI may cold-start the user's browser, which
        // must outlive the login.
        let child = Arc::new(Tree::spawn(&mut cmd, false)?);
        let (stdin, stdout, stderr) = child.with_child(|c| {
            (
                c.stdin.take(),
                c.stdout.take().expect("piped stdout"),
                c.stderr.take().expect("piped stderr"),
            )
        });

        // Both streams feed one scanner; the URL can come on either.
        let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
        for stream in [
            Box::new(stdout) as Box<dyn io::Read + Send>,
            Box::new(stderr),
        ] {
            let tx = line_tx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        drop(line_tx);
        let waiter = child.clone();
        std::thread::spawn(move || {
            let mut sent_url = false;
            let mut last = String::new();
            for line in line_rx {
                if !sent_url && let Some(url) = find_url(&line) {
                    sent_url = true;
                    let _ = events.send_blocking(LoginEvent::Url(url));
                }
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    last = trimmed.to_string();
                    if let Some(msg) = notable(trimmed) {
                        let _ = events.send_blocking(LoginEvent::Output(msg));
                    }
                }
            }
            // Streams closed: the CLI is exiting.
            // Polls, so cancel() on the UI thread never waits for this.
            let code = waiter.wait(Duration::from_millis(100));
            let result = match code {
                s if s.success() => Ok(()),
                _ if last.is_empty() => Err("sign-in didn't finish".into()),
                _ => Err(notable(&last).unwrap_or(last)),
            };
            let _ = events.send_blocking(LoginEvent::Done(result));
        });
        Ok(Self { child, stdin })
    }

    /// Hand the CLI a code copied from the browser (Claude's manual flow).
    pub fn submit_code(&mut self, code: &str) -> io::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::other("login has no input"))?;
        writeln!(stdin, "{}", code.trim())?;
        stdin.flush()
    }

    pub fn cancel(&self) {
        self.child.kill();
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A CLI line worth surfacing: errors about a pasted code and the like,
/// not the banner text or the URL.
fn notable(line: &str) -> Option<String> {
    // Claude prints its paste prompt and the reply on one line.
    let line = line.rsplit("> ").next().unwrap_or(line).trim();
    let lower = line.to_lowercase();
    let interesting = ["invalid", "failed", "error", "wasn't accepted", "expired"];
    (!line.contains("https://") && interesting.iter().any(|w| lower.contains(w)))
        .then(|| line.to_string())
}

fn find_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let url: String = line[start..]
        .chars()
        .take_while(|c| !c.is_whitespace())
        .collect();
    Some(url.trim_end_matches(['.', ',', ')', '"', '\'']).to_string())
}

/// Sign the CLI out. Blocks.
pub fn sign_out(kind: ProviderKind) -> io::Result<()> {
    let mut cmd = command(kind)?;
    match kind {
        ProviderKind::Claude => cmd.args(["auth", "logout"]),
        ProviderKind::Codex => cmd.arg("logout"),
        ProviderKind::Antigravity => cmd.arg("logout"),
    };
    let out = cmd.output()?;
    if out.status.success() {
        Ok(())
    } else {
        let msg = first_line(
            &String::from_utf8_lossy(&out.stderr),
            &String::from_utf8_lossy(&out.stdout),
        );
        Err(io::Error::other(msg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_status() {
        let signed_in =
            r#"{"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty"}"#;
        assert_eq!(
            parse_status(ProviderKind::Claude, true, signed_in, ""),
            AuthStatus::SignedIn {
                method: Some("claude.ai".into())
            }
        );
        let signed_out = r#"{"loggedIn": false, "authMethod": "none"}"#;
        assert_eq!(
            parse_status(ProviderKind::Claude, false, signed_out, ""),
            AuthStatus::SignedOut
        );
    }

    #[test]
    fn codex_status() {
        assert_eq!(
            parse_status(ProviderKind::Codex, true, "Logged in using ChatGPT\n", ""),
            AuthStatus::SignedIn {
                method: Some("ChatGPT".into())
            }
        );
        assert_eq!(
            parse_status(ProviderKind::Codex, false, "Not logged in\n", ""),
            AuthStatus::SignedOut
        );
    }

    #[test]
    fn agy_status() {
        assert!(parse_status(ProviderKind::Antigravity, true, "", "").signed_in());
        assert_eq!(
            parse_status(ProviderKind::Antigravity, false, "", "Error: not signed in"),
            AuthStatus::SignedOut
        );
    }

    #[test]
    fn notable_lines() {
        assert_eq!(
            notable("Paste code here if prompted > Invalid code. Please make sure the full code was copied.").as_deref(),
            Some("Invalid code. Please make sure the full code was copied.")
        );
        assert_eq!(notable("Opening browser to sign in…"), None);
        assert_eq!(notable("Waiting for sign-in to complete..."), None);
    }

    #[test]
    fn urls() {
        assert_eq!(
            find_url("If the browser didn't open, visit: https://claude.com/x?a=1&b=2").as_deref(),
            Some("https://claude.com/x?a=1&b=2")
        );
        assert_eq!(
            find_url("  https://accounts.google.com/o?x=y").as_deref(),
            Some("https://accounts.google.com/o?x=y")
        );
        assert_eq!(
            find_url("Starting local login server on http://localhost:1455."),
            None
        );
    }
}
