//! Archived and deleted chats. A chat's log never changes for either: an
//! archived one has a `<chat id>.archive` file beside it, and a deleted one
//! moves with its other files to `deleted/<chat id>/`, kept for
//! [`KEEP_DELETED`] so it can be restored.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::log::{self, ChatSummary, now_secs};

/// How long a deleted chat can be restored.
pub const KEEP_DELETED: Duration = Duration::from_secs(30 * 24 * 3600);

/// What the user last said about a chat's place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Archived,
    /// Taken out of the archive at this time (Unix seconds): it counts as
    /// activity, so it isn't archived again right away for being old.
    Kept(u64),
}

fn mark_path(dir: &Path, chat_id: &str) -> PathBuf {
    dir.join(format!("{chat_id}.archive"))
}

pub fn read(dir: &Path, chat_id: &str) -> Option<Mark> {
    let text = fs::read_to_string(mark_path(dir, chat_id)).ok()?;
    match text.trim().split_once(' ') {
        Some(("kept", at)) => at.parse().ok().map(Mark::Kept),
        _ => (text.trim() == "archived").then_some(Mark::Archived),
    }
}

/// Archive the chat, or take it out of the archive.
pub fn set(dir: &Path, chat_id: &str, archived: bool) -> io::Result<()> {
    let text = if archived {
        "archived".to_string()
    } else {
        format!("kept {}", now_secs())
    };
    sai_settings::write_atomic(&mark_path(dir, chat_id), text.as_bytes())
}

/// The chat is in use again: it leaves the archive. True if it was there.
pub fn revive(dir: &Path, chat_id: &str) -> bool {
    read(dir, chat_id) == Some(Mark::Archived) && fs::remove_file(mark_path(dir, chat_id)).is_ok()
}

impl ChatSummary {
    /// Whether the chat belongs in the archive: put there by the user, or
    /// untouched for `auto_days` days (0: never) and not pinned.
    pub fn archived(&self, auto_days: u16, now: SystemTime) -> bool {
        if self.mark == Some(Mark::Archived) {
            return true;
        }
        let limit = Duration::from_secs(u64::from(auto_days) * 24 * 3600);
        auto_days > 0
            && !self.pinned
            && now
                .duration_since(self.active())
                .is_ok_and(|idle| idle > limit)
    }

    /// The chat's last activity; coming out of the archive counts.
    pub fn active(&self) -> SystemTime {
        match self.mark {
            Some(Mark::Kept(at)) => self.modified.max(UNIX_EPOCH + Duration::from_secs(at)),
            _ => self.modified,
        }
    }
}

fn deleted_dir(dir: &Path) -> PathBuf {
    dir.join("deleted")
}

/// Move every file of the chat from `from` to `to`, the log last; all of
/// them stay when one can't be moved.
fn move_files(from: &Path, to: &Path, chat_id: &str) -> io::Result<()> {
    let prefix = format!("{chat_id}.");
    let mut names: Vec<_> = fs::read_dir(from)?
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .filter(|n| n.to_string_lossy().starts_with(&prefix))
        .collect();
    let log = format!("{chat_id}.jsonl");
    if chat_id.is_empty() || !names.iter().any(|n| *n == *log) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such chat"));
    }
    names.sort_by_key(|n| *n == *log);
    fs::create_dir_all(to)?;
    for (i, n) in names.iter().enumerate() {
        if let Err(e) = fs::rename(from.join(n), to.join(n)) {
            for n in &names[..i] {
                let _ = fs::rename(to.join(n), from.join(n));
            }
            return Err(e);
        }
    }
    Ok(())
}

/// Delete a chat no one has open. It can be restored for [`KEEP_DELETED`].
pub fn delete(dir: &Path, chat_id: &str) -> io::Result<()> {
    let to = deleted_dir(dir).join(chat_id);
    fs::create_dir_all(&to)?;
    fs::write(to.join("deleted-at"), now_secs().to_string())?;
    move_files(dir, &to, chat_id).inspect_err(|_| {
        let _ = fs::remove_file(to.join("deleted-at"));
        let _ = fs::remove_dir(&to);
    })
}

/// Bring a deleted chat back to the list.
pub fn restore(dir: &Path, chat_id: &str) -> io::Result<()> {
    let from = deleted_dir(dir).join(chat_id);
    move_files(&from, dir, chat_id)?;
    let _ = fs::remove_dir_all(&from);
    set(dir, chat_id, false)
}

/// The deleted chats that can still be restored, last deleted first.
pub fn deleted(dir: &Path) -> Vec<ChatSummary> {
    let mut out: Vec<(u64, ChatSummary)> = deleted_entries(dir)
        .into_iter()
        .flat_map(|(at, d)| log::list(&d).into_iter().map(move |c| (at, c)))
        .collect();
    out.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    out.into_iter().map(|(_, c)| c).collect()
}

/// (deleted at, its folder) of each deleted chat.
fn deleted_entries(dir: &Path) -> Vec<(u64, PathBuf)> {
    let Ok(rd) = fs::read_dir(deleted_dir(dir)) else {
        return Vec::new();
    };
    rd.filter_map(Result::ok)
        .filter_map(|e| {
            let d = e.path();
            let at = fs::read_to_string(d.join("deleted-at")).ok()?;
            Some((at.trim().parse().ok()?, d))
        })
        .collect()
}

/// Remove for good the chats deleted more than [`KEEP_DELETED`] ago.
pub fn purge(dir: &Path, now: u64) {
    for (at, d) in deleted_entries(dir) {
        if now.saturating_sub(at) > KEEP_DELETED.as_secs()
            && let Err(e) = fs::remove_dir_all(&d)
        {
            eprintln!("sai-rs: can't purge {}: {e}", d.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        event::ChatEvent,
        log::{ChatLog, Header},
    };

    fn chat(dir: &Path, id: &str) {
        let header = Header {
            chat_id: id.into(),
            provider: "claude".into(),
            project: "/p".into(),
            created: 1,
            origin: None,
            approvals: None,
            model: None,
        };
        let mut log = ChatLog::create(dir, &header).unwrap();
        log.record(&ChatEvent::User { text: "hi".into() }).unwrap();
        crate::title::write(dir, id, "Say hi").unwrap();
    }

    #[test]
    fn archives_by_hand_and_by_age() {
        let d = tempfile::tempdir().unwrap();
        chat(d.path(), "a");
        let get = || log::list(d.path()).remove(0);
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 3600);
        assert!(!get().archived(0, now + day * 900), "off");
        assert!(!get().archived(7, now + day * 6));
        assert!(get().archived(7, now + day * 8));
        crate::standing::pin(d.path(), "a", true).unwrap();
        assert!(!get().archived(7, now + day * 8));
        crate::standing::pin(d.path(), "a", false).unwrap();
        set(d.path(), "a", true).unwrap();
        assert!(get().archived(0, now));
        // Out of the archive counts as activity, however old the chat is.
        set(d.path(), "a", false).unwrap();
        let mut old = get();
        old.modified = now - day * 100;
        assert!(!old.archived(7, now));
        assert!(old.archived(7, now + day * 8));
        assert!(!revive(d.path(), "a"), "wasn't archived");
        set(d.path(), "a", true).unwrap();
        assert!(revive(d.path(), "a"));
        assert!(!get().archived(0, now));
    }

    #[test]
    fn deleted_chats_come_back_until_purged() {
        let d = tempfile::tempdir().unwrap();
        chat(d.path(), "a");
        chat(d.path(), "ab");
        set(d.path(), "a", true).unwrap();
        delete(d.path(), "a").unwrap();
        let ids = |v: Vec<ChatSummary>| -> Vec<String> {
            v.into_iter().map(|c| c.header.chat_id).collect()
        };
        assert_eq!(ids(log::list(d.path())), ["ab"]);
        assert_eq!(ids(deleted(d.path())), ["a"]);
        assert_eq!(deleted(d.path())[0].title, "Say hi");
        purge(d.path(), now_secs());
        restore(d.path(), "a").unwrap();
        assert_eq!(log::list(d.path()).len(), 2);
        assert!(deleted(d.path()).is_empty());
        assert!(matches!(read(d.path(), "a"), Some(Mark::Kept(_))));
        delete(d.path(), "a").unwrap();
        purge(d.path(), now_secs() + KEEP_DELETED.as_secs() + 5);
        assert!(deleted(d.path()).is_empty());
        assert!(restore(d.path(), "a").is_err());
        assert!(delete(d.path(), "nope").is_err());
        assert!(delete(d.path(), "").is_err());
        assert_eq!(ids(log::list(d.path())), ["ab"]);
    }
}
