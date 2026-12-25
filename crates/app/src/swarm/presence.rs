//! What agents here are told about the user's paired computers
//! (`chat.swarm`), and what agents working for another computer are told.
//!
//! A background thread keeps a snapshot of the paired computers that are
//! online and accept agent chats from here (looked at every 90 s), so a
//! chat starting reads it without waiting on the network.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use super::client::{Probe, Project, candidate, desktops, probe_all};

const EVERY: Duration = Duration::from_secs(90);

static SEEN: Mutex<Vec<Probe>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Start keeping the snapshot (paired desktops in `dir`).
pub fn start(dir: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("peer-presence".into())
        .spawn(move || {
            loop {
                let probes = if desktops(&dir).is_empty() {
                    Vec::new()
                } else {
                    probe_all(&dir)
                };
                *lock(&SEEN) = probes;
                std::thread::sleep(EVERY);
            }
        });
}

/// What an agent working for another computer is told (its chat's origin
/// ends in ` · agent`).
pub const WORKER: &str = "You are working for an agent on another of the user's computers, through sai-rs. That agent reads only your final reply, so end your turn with a short report: what you did, what you found, and anything left undone. Work in this worktree. Don't set or change any git identity and never make up author details: commit with the identity git already has, or leave your changes uncommitted and sai-rs commits them. Don't push.";

/// The block telling an agent in `project` about the paired computers it
/// can hand work to, for `mode` (`prefer` or `suggest`). None when off or
/// when none is online and accepting.
pub fn block(mode: &str, project: &Path) -> Option<String> {
    if mode != "prefer" && mode != "suggest" {
        return None;
    }
    let seen = lock(&SEEN).clone();
    if seen.is_empty() {
        return None;
    }
    block_from(mode, &Project::of(Some(project)), &seen)
}

pub(super) fn block_from(mode: &str, proj: &Project, seen: &[Probe]) -> Option<String> {
    if mode != "prefer" && mode != "suggest" {
        return None;
    }
    let lines: Vec<String> = seen
        .iter()
        .map(|p| candidate(p, proj))
        .filter(|c| c.online && c.accepts && (c.has_project || c.can_clone))
        .map(|c| {
            let f = &c.facts;
            let mem = if f.memory_mb == 0 {
                String::new()
            } else {
                format!(", {} GB", (f.memory_mb + 512) / 1024)
            };
            format!(
                "- {}: {} {}, {} cores{mem}, {}; {}",
                c.name,
                f.os,
                f.arch,
                f.cpus,
                if f.providers.is_empty() {
                    "no agent CLI".to_string()
                } else {
                    f.providers.join("/")
                },
                if c.has_project {
                    "has this project"
                } else {
                    "would clone this project first"
                }
            )
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    let how = "Each peer job starts from this project's HEAD (commit first: uncommitted changes don't go), runs in its own worktree there, and its result arrives in this chat as a message with its final report; its commits land in a local branch peer/<machine>/<id> for you to review, then merge or cherry-pick. Don't poll for results. Prompts must stand alone: the peer sees nothing of this chat. Approvals there are the user's, on that machine.";
    let when = if mode == "prefer" {
        "Use them by default for subagent-sized work: implementing a task, reviewing a branch (pass it as `base`), running long builds or test suites, and anything that needs another OS. Dispatch with peer_chat_start, one call per independent piece so they run in parallel, instead of your built-in subagents; follow up with peer_chat_send. Keep built-in subagents for quick lookups and searches on this machine."
    } else {
        "When work would benefit (another OS, more power, or independent pieces to run in parallel), you can dispatch it with peer_chat_start instead of doing it here or with a built-in subagent; follow up with peer_chat_send."
    };
    Some(format!(
        "The user's other computers are paired with sai-rs and can take work from you like background subagents (tools: peer_list, peer_chat_start, peer_chat_send). Online now:\n{}\n{when} {how}",
        lines.join("\n")
    ))
}
