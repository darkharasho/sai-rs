//! Jobs other computers' agents gave this one that are still being set up
//! (cloned, their worktree made), kept in `<link dir>/agent-starts/` until
//! their chat exists. A restart in the middle starts them over, under the
//! chat id the asking computer already has.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How often a job's setup is started before it's given up: one that takes
/// sai-rs down must not do it forever.
pub(super) const TRIES: u32 = 3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Start {
    pub id: String,
    /// The computer that asked (its public key).
    pub peer: [u8; 32],
    /// What it asked for (`agent.start`'s arguments).
    pub args: Value,
    pub tries: u32,
    /// The project was cloned for this job.
    #[serde(default)]
    pub fresh: bool,
}

fn dir(link: &Path) -> PathBuf {
    link.join("agent-starts")
}

fn file(link: &Path, id: &str) -> PathBuf {
    dir(link).join(format!("{id}.json"))
}

pub(super) fn save(link: &Path, s: &Start) {
    // Private: it holds the prompt, and maybe unpushed commits.
    let r = serde_json::to_vec(s)
        .map_err(std::io::Error::other)
        .and_then(|b| sai_settings::write_private(&file(link, &s.id), &b));
    if let Err(e) = r {
        eprintln!("sai-rs: couldn't keep a job from another computer: {e}");
    }
}

pub(super) fn forget(link: &Path, id: &str) {
    let _ = std::fs::remove_file(file(link, id));
}

/// The jobs the last run left; unreadable ones are dropped.
pub(super) fn left(link: &Path) -> Vec<Start> {
    let Ok(all) = std::fs::read_dir(dir(link)) else {
        return Vec::new();
    };
    all.flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| {
            let s = std::fs::read(e.path())
                .ok()
                .and_then(|b| serde_json::from_slice::<Start>(&b).ok());
            if s.is_none() {
                let _ = std::fs::remove_file(e.path());
            }
            s
        })
        .collect()
}
