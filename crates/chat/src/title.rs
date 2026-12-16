//! Short summarized chat titles, written by a one-shot CLI call after a
//! chat's first message and kept in `<chat id>.title` beside its log (the
//! log itself stays append-only).

use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use crate::process::find_binary;

/// A title call that takes longer than this is abandoned.
const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CHARS: usize = 60;

fn path(dir: &Path, chat_id: &str) -> PathBuf {
    dir.join(format!("{chat_id}.title"))
}

pub fn read(dir: &Path, chat_id: &str) -> Option<String> {
    let text = std::fs::read_to_string(path(dir, chat_id)).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

pub fn write(dir: &Path, chat_id: &str, title: &str) -> io::Result<()> {
    sai_settings::write_atomic(&path(dir, chat_id), title.as_bytes())
}

/// A model's reply cut down to a title: first line, no quotes, label or
/// trailing period, at most [`MAX_CHARS`].
pub fn clean(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.strip_prefix("Title:").unwrap_or(line);
    let line = line
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '*' | '#'))
        .trim_end_matches(['.', '!', ':'])
        .trim();
    let words: Vec<&str> = line.split_whitespace().collect();
    let mut out = words.join(" ");
    if out.chars().count() > MAX_CHARS {
        out = out
            .chars()
            .take(MAX_CHARS - 1)
            .collect::<String>()
            .trim_end()
            .to_string()
            + "…";
    }
    (!out.is_empty()).then_some(out)
}

fn prompt(first_message: &str) -> String {
    let msg: String = first_message.chars().take(2000).collect();
    format!(
        "Write a 3-6 word title for a coding chat that starts with the request below. \
         Name the topic, not the user's phrasing. Reply with only the title: no quotes \
         or final punctuation.\n\nRequest:\n{msg}"
    )
}

/// Ask a CLI for a title (blocking; run it off the UI thread). Uses Claude
/// Haiku when `claude` is installed, else `codex exec`. `None` on any
/// failure, so the caller keeps the first-line title.
pub fn generate(first_message: &str, cwd: &Path) -> Option<String> {
    let prompt = prompt(first_message);
    if let Some(claude) = find_binary("claude") {
        // Lean: no MCP servers, settings (hooks, plugins), tools or saved
        // session; a title takes ~1.5 s this way instead of a full startup.
        let mut cmd = sai_host::command(&claude, &[]);
        cmd.args(["-p", &prompt, "--model", "haiku", "--output-format", "text"])
            .args([
                "--strict-mcp-config",
                "--setting-sources",
                "",
                "--tools",
                "",
            ])
            .args(["--disable-slash-commands", "--no-session-persistence"]);
        return run(cmd, cwd).and_then(|out| clean(&out));
    }
    let codex = find_binary("codex")?;
    let out_file = std::env::temp_dir().join(format!("sai-rs-title-{}", uuid::Uuid::new_v4()));
    let mut cmd = sai_host::command(&codex, &[]);
    cmd.args(["exec", "--ephemeral", "--skip-git-repo-check", "-o"])
        .arg(&out_file)
        .arg(&prompt);
    run(cmd, cwd)?;
    let text = std::fs::read_to_string(&out_file).ok();
    let _ = std::fs::remove_file(&out_file);
    clean(&text?)
}

/// Run `cmd` to completion with a timeout; its stdout on success.
fn run(mut cmd: std::process::Command, cwd: &Path) -> Option<String> {
    let mut child = cmd
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Read on another thread so a chatty child can't fill the pipe and stall.
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        io::Read::read_to_string(&mut stdout, &mut s)
            .ok()
            .map(|_| s)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < TIMEOUT => {
                std::thread::sleep(Duration::from_millis(100))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let out = reader.join().ok()??;
    status.success().then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_strips_quotes_labels_and_punctuation() {
        assert_eq!(
            clean("\"Context Meter Overcount\"\n").as_deref(),
            Some("Context Meter Overcount")
        );
        assert_eq!(
            clean("\n  Title: Fix word   wrap.  \nmore").as_deref(),
            Some("Fix word wrap")
        );
        assert_eq!(
            clean("**Chat List Ordering**").as_deref(),
            Some("Chat List Ordering")
        );
        assert_eq!(clean("   \n "), None);
        let long = clean(&"word ".repeat(30)).unwrap();
        assert!(long.chars().count() <= MAX_CHARS && long.ends_with('…'));
    }

    #[test]
    fn read_back_what_was_written() {
        let dir = std::env::temp_dir().join(format!("sai-title-{}", std::process::id()));
        assert_eq!(read(&dir, "c1"), None);
        write(&dir, "c1", "Editor Settings").unwrap();
        assert_eq!(read(&dir, "c1").as_deref(), Some("Editor Settings"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
