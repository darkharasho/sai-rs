//! Append-only, crash-safe chat log: one JSON event per line in
//! `<data dir>/sai-rs/chats/<chat id>.jsonl`.
//!
//! The first line is a header with the provider, project and creation time.
//! Streamed deltas are coalesced into their final text before writing, so a
//! log is small and a transcript rebuilt from it matches what was shown. Each
//! write is flushed; a crash loses at most the text still streaming.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{event::ChatEvent, transcript::Transcript};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Header {
    pub chat_id: String,
    pub provider: String,
    pub project: PathBuf,
    /// Seconds since the Unix epoch.
    pub created: u64,
    /// Device or machine name of a chat started remotely (sai link).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The approval mode and model a paired computer's agent asked for, so
    /// the chat keeps them when it's opened again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

pub fn chats_dir() -> PathBuf {
    sai_settings::data_dir().join("chats")
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A log line: the event, and when it happened (Unix seconds; missing in
/// logs from before 0.8.11). Older versions skip the extra field.
#[derive(Serialize)]
struct Line<'a> {
    #[serde(flatten)]
    ev: &'a ChatEvent,
    at: u64,
}

#[derive(Deserialize)]
struct At {
    at: Option<u64>,
}

pub struct ChatLog {
    file: File,
    /// When the pending text last grew.
    pending_at: u64,
    pending_text: String,
    pending_thinking: String,
}

impl ChatLog {
    pub fn create(dir: &Path, header: &Header) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let path = dir.join(format!("{}.jsonl", header.chat_id));
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        let meta = file.metadata()?;
        if meta.len() == 0 {
            writeln!(
                file,
                "{}",
                serde_json::to_string(header).map_err(io::Error::other)?
            )?;
            file.flush()?;
        }
        Ok(Self {
            file,
            pending_at: 0,
            pending_text: String::new(),
            pending_thinking: String::new(),
        })
    }

    /// Reopen an existing log to continue a chat.
    pub fn append_to(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new().append(true).open(path)?;
        Ok(Self {
            file,
            pending_at: 0,
            pending_text: String::new(),
            pending_thinking: String::new(),
        })
    }

    pub fn record(&mut self, ev: &ChatEvent) -> io::Result<()> {
        match ev {
            ChatEvent::TextDelta { text } => {
                self.flush_thinking()?;
                self.pending_at = now_secs();
                self.pending_text.push_str(text);
                Ok(())
            }
            ChatEvent::ThinkingDelta { text } => {
                self.flush_text()?;
                self.pending_at = now_secs();
                self.pending_thinking.push_str(text);
                Ok(())
            }
            // Subagent activity is for follow mode only, and model choices
            // for the error on screen.
            ChatEvent::ToolOutputDelta { .. }
            | ChatEvent::Subagent { .. }
            | ChatEvent::ModelChoices { .. } => Ok(()),
            ChatEvent::Text { .. } => {
                // The final text supersedes streamed deltas.
                self.pending_text.clear();
                self.flush_thinking()?;
                self.write(ev)
            }
            ChatEvent::Thinking { .. } => {
                self.pending_thinking.clear();
                self.flush_text()?;
                self.write(ev)
            }
            _ => {
                self.flush_text()?;
                self.flush_thinking()?;
                self.write(ev)
            }
        }
    }

    fn flush_text(&mut self) -> io::Result<()> {
        if self.pending_text.is_empty() {
            return Ok(());
        }
        let text = std::mem::take(&mut self.pending_text);
        self.write_at(&ChatEvent::Text { text }, self.pending_at)
    }

    fn flush_thinking(&mut self) -> io::Result<()> {
        if self.pending_thinking.is_empty() {
            return Ok(());
        }
        let text = std::mem::take(&mut self.pending_thinking);
        self.write_at(&ChatEvent::Thinking { text }, self.pending_at)
    }

    fn write(&mut self, ev: &ChatEvent) -> io::Result<()> {
        self.write_at(ev, now_secs())
    }

    fn write_at(&mut self, ev: &ChatEvent, at: u64) -> io::Result<()> {
        let line = serde_json::to_string(&Line { ev, at }).map_err(io::Error::other)?;
        writeln!(self.file, "{line}")?;
        self.file.flush()
    }

    /// Write out any streamed text still buffered (e.g. before closing).
    pub fn finish(&mut self) -> io::Result<()> {
        self.flush_text()?;
        self.flush_thinking()?;
        self.file.sync_data()
    }
}

impl Drop for ChatLog {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// A saved chat: its header and rebuilt transcript. Lines that don't parse
/// (e.g. a torn last line after a crash) are skipped.
pub fn load(path: &Path) -> io::Result<(Header, Transcript)> {
    let reader = BufReader::new(File::open(path)?);
    let mut lines = reader.lines();
    let header: Header = match lines.next() {
        Some(line) => serde_json::from_str(&line?).map_err(io::Error::other)?,
        None => return Err(io::Error::new(io::ErrorKind::InvalidData, "empty chat log")),
    };
    let mut t = Transcript::default();
    for line in lines {
        let Ok(line) = line else { break };
        if let Ok(ev) = serde_json::from_str::<ChatEvent>(&line) {
            let at = serde_json::from_str::<At>(&line).ok().and_then(|a| a.at);
            t.apply_at(&ev, at);
        }
    }
    // A chat reloaded from disk is never mid-turn or running anything, and
    // no agent is left to take an answer to an open card.
    t.busy = false;
    t.background.clear();
    t.expire_pending();
    t.settle_injected();
    Ok((header, t))
}

pub struct ChatSummary {
    pub path: PathBuf,
    pub header: Header,
    pub title: String,
    pub modified: SystemTime,
    /// Archived, or taken out of the archive (see [`crate::archive`]).
    pub mark: Option<crate::archive::Mark>,
    /// Kept at the top of the list (see [`crate::standing`]).
    pub pinned: bool,
}

/// Saved chats, newest first. Reads only headers and the first user line.
pub fn list(dir: &Path) -> Vec<ChatSummary> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<ChatSummary> = rd
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| {
            let path = e.path();
            let modified = e.metadata().and_then(|m| m.modified()).ok()?;
            let mut lines = BufReader::new(File::open(&path).ok()?).lines();
            let header: Header = serde_json::from_str(&lines.next()?.ok()?).ok()?;
            let mark = crate::archive::read(dir, &header.chat_id);
            let pinned = crate::standing::pinned(dir, &header.chat_id);
            if let Some(title) = crate::title::read(dir, &header.chat_id) {
                return Some(ChatSummary {
                    path,
                    header,
                    title,
                    modified,
                    mark,
                    pinned,
                });
            }
            let title = lines
                .take(200)
                .map_while(Result::ok)
                .find_map(|l| match serde_json::from_str::<ChatEvent>(&l) {
                    Ok(ChatEvent::User { text }) => Some(title_of(&text)),
                    _ => None,
                })
                .unwrap_or_else(|| "(empty chat)".to_string());
            Some(ChatSummary {
                path,
                header,
                title,
                modified,
                mark,
                pinned,
            })
        })
        .collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.modified));
    out
}

/// A chat's fallback title: its first message's first line, or the
/// first attachment's name when the message was only attachments.
pub fn title_of(text: &str) -> String {
    let (body, atts) = crate::attachments::split(crate::peer::body(text));
    let line = body.lines().find(|l| !l.trim().is_empty());
    match (line, atts.first()) {
        (Some(l), _) => l.chars().take(80).collect(),
        (None, Some(a)) => a.name(),
        (None, None) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Item;

    #[test]
    fn roundtrip_coalesces_deltas() {
        let dir = std::env::temp_dir().join(format!("sai-chatlog-{}", std::process::id()));
        let header = Header {
            chat_id: "c1".into(),
            provider: "claude".into(),
            project: "/p".into(),
            created: 1,
            origin: None,
            approvals: None,
            model: None,
        };
        {
            let mut log = ChatLog::create(&dir, &header).unwrap();
            log.record(&ChatEvent::User {
                text: "hello\nmore".into(),
            })
            .unwrap();
            log.record(&ChatEvent::TextDelta { text: "Hi ".into() })
                .unwrap();
            log.record(&ChatEvent::TextDelta {
                text: "there".into(),
            })
            .unwrap();
            log.record(&ChatEvent::TurnDone {
                usage: None,
                stop_reason: None,
            })
            .unwrap();
            log.record(&ChatEvent::TextDelta {
                text: "unfinished".into(),
            })
            .unwrap();
        }
        let text = fs::read_to_string(dir.join("c1.jsonl")).unwrap();
        assert_eq!(text.lines().count(), 5, "{text}");
        let (h, t) = load(&dir.join("c1.jsonl")).unwrap();
        assert_eq!(h, header);
        assert_eq!(t.items[1], Item::Assistant("Hi there".into()));
        assert_eq!(t.items[2], Item::Assistant("unfinished".into()));
        // Each message comes back with its time.
        let now = now_secs();
        for ix in 0..3 {
            assert!(
                t.sent_at(ix)
                    .is_some_and(|at| (now - 60..=now).contains(&at))
            );
        }
        let chats = list(&dir);
        assert_eq!(chats[0].title, "hello");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn torn_last_line_is_skipped() {
        let dir = std::env::temp_dir().join(format!("sai-chatlog-torn-{}", std::process::id()));
        let header = Header {
            chat_id: "c2".into(),
            provider: "codex".into(),
            project: "/p".into(),
            created: 1,
            origin: None,
            approvals: None,
            model: None,
        };
        drop(ChatLog::create(&dir, &header).unwrap());
        let path = dir.join("c2.jsonl");
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, r#"{{"kind":"user","text":"ok"}}"#).unwrap();
        write!(f, r#"{{"kind":"text","te"#).unwrap();
        drop(f);
        let (_, t) = load(&path).unwrap();
        assert_eq!(t.items, vec![Item::User("ok".into())]);
        assert_eq!(t.sent_at(0), None, "a log from before times");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn header_without_origin_still_loads() {
        let old = r#"{"chat_id":"c1","provider":"claude","project":"/p","created":7}"#;
        let h: Header = serde_json::from_str(old).unwrap();
        assert_eq!(h.origin, None);
        // And None is not written back out.
        assert!(!serde_json::to_string(&h).unwrap().contains("origin"));
        let h2: Header = serde_json::from_str(
            r#"{"chat_id":"c1","provider":"claude","project":"/p","created":7,"origin":"Pixel"}"#,
        )
        .unwrap();
        assert_eq!(h2.origin.as_deref(), Some("Pixel"));
    }

    fn test_header(id: &str) -> Header {
        Header {
            chat_id: id.into(),
            provider: "claude".into(),
            project: "/p".into(),
            created: 1,
            origin: None,
            approvals: None,
            model: None,
        }
    }

    #[test]
    fn worktree_event_survives_reload() {
        let dir = std::env::temp_dir().join(format!("sai-chatlog-wt-{}", std::process::id()));
        {
            let mut log = ChatLog::create(&dir, &test_header("w1")).unwrap();
            log.record(&ChatEvent::User { text: "hi".into() }).unwrap();
            log.record(&ChatEvent::Worktree {
                path: "/w/1".into(),
                branch: "sai/1".into(),
            })
            .unwrap();
            log.record(&ChatEvent::Worktree {
                path: "/w/2".into(),
                branch: "sai/1".into(),
            })
            .unwrap();
        }
        let (_, t) = load(&dir.join("w1.jsonl")).unwrap();
        assert_eq!(
            t.worktree,
            Some(crate::WorktreeRef {
                path: "/w/2".into(),
                branch: "sai/1".into()
            })
        );
        assert_eq!(t.items.len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn attachments_survive_reload() {
        use crate::attachments::{self, Attachment};
        let dir = std::env::temp_dir().join(format!("sai-chatlog-att-{}", std::process::id()));
        // Absolute on every OS (`/tmp/x` isn't on Windows).
        let atts = vec![
            Attachment::new(dir.join("pasted-1.png")),
            Attachment::new(dir.join("notes.md")),
        ];
        {
            let mut log = ChatLog::create(&dir, &test_header("a1")).unwrap();
            log.record(&ChatEvent::User {
                text: attachments::compose("", &atts),
            })
            .unwrap();
        }
        // Same line shape as before attachments existed, and the time.
        let raw = fs::read_to_string(dir.join("a1.jsonl")).unwrap();
        let line = raw.lines().nth(1).unwrap();
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(v.as_object().unwrap().len(), 3, "{line}");
        let (_, t) = load(&dir.join("a1.jsonl")).unwrap();
        let Item::User(text) = &t.items[0] else {
            panic!("{:?}", t.items)
        };
        assert_eq!(attachments::split(text), (String::new(), atts));
        assert_eq!(list(&dir)[0].title, "pasted-1.png");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_logs_have_no_worktree() {
        let dir = std::env::temp_dir().join(format!("sai-chatlog-nowt-{}", std::process::id()));
        {
            let mut log = ChatLog::create(&dir, &test_header("w2")).unwrap();
            log.record(&ChatEvent::User { text: "hi".into() }).unwrap();
        }
        let (_, t) = load(&dir.join("w2.jsonl")).unwrap();
        assert_eq!(t.worktree, None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn injected_messages_survive_reload_where_they_landed() {
        let dir = std::env::temp_dir().join(format!("sai-log-{}", uuid::Uuid::new_v4()));
        let path = dir.join("i.jsonl");
        {
            let mut log = ChatLog::create(&dir, &test_header("i")).unwrap();
            for ev in [
                ChatEvent::User { text: "go".into() },
                ChatEvent::Injected { text: "a".into() },
                ChatEvent::Injected { text: "b".into() },
                ChatEvent::Text { text: "ran".into() },
                ChatEvent::InjectDelivered { text: "a".into() },
                ChatEvent::Text { text: "ok".into() },
            ] {
                log.record(&ev).unwrap();
            }
        }
        let (_, t) = load(&path).unwrap();
        let users: Vec<&Item> = t
            .items
            .iter()
            .filter(|i| matches!(i, Item::User(_)))
            .collect();
        assert_eq!(users.len(), 3, "the one never seen taken in shows too");
        assert_eq!(t.items[2], Item::User("a".into()));
        assert_eq!(t.items.last(), Some(&Item::User("b".into())));
        assert!(t.injected.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_expires_open_cards() {
        let dir = std::env::temp_dir().join(format!("sai-chatlog-exp-{}", std::process::id()));
        {
            let mut log = ChatLog::create(&dir, &test_header("e1")).unwrap();
            log.record(&ChatEvent::User { text: "hi".into() }).unwrap();
            log.record(&ChatEvent::Approval {
                id: "a".into(),
                title: "Allow?".into(),
                detail: String::new(),
                tool: "Bash".into(),
            })
            .unwrap();
        }
        let (_, t) = load(&dir.join("e1.jsonl")).unwrap();
        assert!(!t.waiting_on_user());
        assert!(matches!(
            t.items[1],
            Item::Approval {
                state: crate::ApprovalState::Expired,
                ..
            }
        ));
        fs::remove_dir_all(dir).unwrap();
    }
}
