//! How open a saved chat still is: whether the user is likely to come back
//! to it. The chat list groups chats by this instead of by which one ended
//! last.
//!
//! A chat cools after its last activity, slower the more the user wrote in
//! it. One that ended by asking something stays open longer.

use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::Deserialize;

use crate::{ChatEvent, WorktreeRef, peer, restart};

/// How long a chat with one message from the user stays open.
const COOL: Duration = Duration::from_secs(15 * 60);
/// The longest a chat stays open for its length alone.
const COOL_MAX: Duration = Duration::from_secs(48 * 3600);
/// How long one that waits on the user (a question, unmerged work) does.
pub const HOLD: Duration = Duration::from_secs(7 * 24 * 3600);

/// What a chat's log says about it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Standing {
    /// Messages the user wrote.
    pub wrote: u32,
    /// When the last of them went (missing in logs from before 0.8.11).
    pub last_wrote: Option<SystemTime>,
    /// The agent's last words ask the user something.
    pub asks: bool,
    pub worktree: Option<WorktreeRef>,
}

impl Standing {
    /// How long the chat stays open after its last activity.
    fn cools_in(&self) -> Duration {
        let n = self.wrote.clamp(1, 1000);
        let cool = (COOL * n * n).min(COOL_MAX);
        if self.asks { HOLD.max(cool) } else { cool }
    }

    /// Whether the user is likely to come back to the chat, `modified`
    /// being its last activity and `unmerged` whether its worktree holds
    /// work.
    pub fn open(&self, modified: SystemTime, unmerged: bool, now: SystemTime) -> bool {
        let stays = if unmerged { HOLD } else { self.cools_in() };
        now.duration_since(modified).map_or(true, |d| d < stays)
    }

    fn take(&mut self, ev: ChatEvent, at: Option<u64>) {
        match ev {
            ChatEvent::User { text } | ChatEvent::InjectDelivered { text } => {
                self.asks = false;
                if peer::parse(&text).is_some() || restart::says(&text).is_some() {
                    return;
                }
                self.wrote += 1;
                self.last_wrote = at.map(|s| UNIX_EPOCH + Duration::from_secs(s));
            }
            ChatEvent::Text { text } => self.asks = asks(&text),
            // It went on working after what it said.
            ChatEvent::ToolStart { .. } => self.asks = false,
            ChatEvent::Worktree { path, branch } => {
                self.worktree = Some(WorktreeRef { path, branch })
            }
            _ => {}
        }
    }
}

/// Whether the last paragraph of `text` asks something.
fn asks(text: &str) -> bool {
    let last = text.trim_end().rsplit("\n\n").next().unwrap_or("");
    last.char_indices().any(|(i, c)| {
        c == '?'
            && last[i + 1..]
                .chars()
                .next()
                .is_none_or(|n| n.is_whitespace() || matches!(n, '*' | '_' | ')' | '"' | '”'))
    })
}

#[derive(Default)]
struct Seen {
    /// How far the log was read.
    offset: u64,
    standing: Standing,
}

static SEEN: Mutex<Option<HashMap<PathBuf, Seen>>> = Mutex::new(None);

#[derive(Deserialize)]
struct At {
    at: Option<u64>,
}

/// The standing of the chat saved at `log`. Logs only grow, so each call
/// reads what was added since the last one.
pub fn read(log: &Path) -> io::Result<Standing> {
    let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    let s = seen
        .get_or_insert_default()
        .entry(log.to_path_buf())
        .or_default();
    s.advance(log)?;
    Ok(s.standing.clone())
}

impl Seen {
    fn advance(&mut self, log: &Path) -> io::Result<()> {
        let mut file = File::open(log)?;
        if file.metadata()?.len() < self.offset {
            // Another file under the same name.
            *self = Self::default();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut lines = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = lines.read_until(b'\n', &mut line)?;
            // One still being written is read next time.
            if n == 0 || line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.offset += n as u64;
            // Tool calls and their output are most of a log.
            if line.starts_with(b"{\"kind\":\"tool_start\"") {
                self.standing.asks = false;
            } else if !line.starts_with(b"{\"kind\":\"tool_")
                && let Ok(ev) = serde_json::from_slice::<ChatEvent>(&line)
            {
                let at = serde_json::from_slice::<At>(&line).ok().and_then(|a| a.at);
                self.standing.take(ev, at);
            }
        }
    }
}

/// Where a pinned chat is marked.
fn pin_path(dir: &Path, chat_id: &str) -> PathBuf {
    dir.join(format!("{chat_id}.pin"))
}

pub fn pinned(dir: &Path, chat_id: &str) -> bool {
    pin_path(dir, chat_id).exists()
}

/// Keep the chat at the top of the list, or let it go.
pub fn pin(dir: &Path, chat_id: &str, on: bool) -> io::Result<()> {
    let path = pin_path(dir, chat_id);
    if on {
        return std::fs::write(path, "");
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const HOUR: Duration = Duration::from_secs(3600);

    fn wrote(n: u32) -> Standing {
        Standing {
            wrote: n,
            ..Default::default()
        }
    }

    #[test]
    fn longer_chats_cool_slower() {
        let t = SystemTime::now();
        let open = |s: &Standing, d: Duration| s.open(t, false, t + d);
        assert!(open(&wrote(1), COOL / 2));
        assert!(!open(&wrote(1), COOL * 2));
        assert!(open(&wrote(5), HOUR * 6));
        assert!(!open(&wrote(5), HOUR * 7));
        assert!(open(&wrote(500), HOUR * 47));
        assert!(!open(&wrote(500), HOUR * 49));
        // Waiting on the user, for a question or work to merge.
        let asks = Standing {
            asks: true,
            ..wrote(1)
        };
        assert!(open(&asks, HOUR * 24 * 6));
        assert!(!open(&asks, HOUR * 24 * 8));
        assert!(wrote(1).open(t, true, t + HOUR * 24 * 6));
        // A clock set back.
        assert!(wrote(1).open(t + HOUR, false, t));
    }

    #[test]
    fn questions_are_told_from_urls() {
        assert!(asks("Done.\n\nWant me to **merge it?**"));
        assert!(asks("Should I? Say so."));
        assert!(!asks("Why did it fail?\n\nThe port was taken."));
        assert!(!asks("See https://x.dev/?q=1 for more."));
    }

    #[test]
    fn a_log_is_read_on_from_where_it_was() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.jsonl");
        let add = |s: &str| {
            let mut f = File::options().create(true).append(true).open(&p).unwrap();
            f.write_all(s.as_bytes()).unwrap();
        };
        add("{\"chat_id\":\"a\"}\n{\"kind\":\"user\",\"text\":\"hi\",\"at\":50}\n");
        add("{\"kind\":\"text\",\"text\":\"Which one?\",\"at\":51}\n{\"kind\":\"user\",\"te");
        let s = read(&p).unwrap();
        assert_eq!((s.wrote, s.asks), (1, true));
        assert_eq!(s.last_wrote, Some(UNIX_EPOCH + Duration::from_secs(50)));
        add("xt\":\"the first\",\"at\":60}\n");
        // Another computer's message isn't the user's.
        let news =
            serde_json::json!({"kind": "user", "text": peer::from_agent("titan", "go"), "at": 70});
        add(&format!("{news}\n"));
        let s = read(&p).unwrap();
        assert_eq!((s.wrote, s.asks), (2, false));
        assert_eq!(s.last_wrote, Some(UNIX_EPOCH + Duration::from_secs(60)));
    }

    #[test]
    fn pins() {
        let d = tempfile::tempdir().unwrap();
        assert!(!pinned(d.path(), "a"));
        pin(d.path(), "a", true).unwrap();
        assert!(pinned(d.path(), "a"));
        pin(d.path(), "a", false).unwrap();
        pin(d.path(), "a", false).unwrap();
        assert!(!pinned(d.path(), "a"));
    }
}
