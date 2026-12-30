//! `peer.info` and the `agent.*` ops: agents on paired desktops learn what
//! this machine is, start chats here, follow them and take their work back
//! as a patch (docs/superpowers/specs/2026-12-24-swarm-design.md).
//!
//! Only a paired **desktop** its owner allowed ("Its agents may start
//! chats here") gets past `peer.info`. Agent chats run in their own chat
//! worktree, never in the owner's checkout, and never with more autonomy
//! than this desktop's default approval mode. Approvals stay here.

use std::path::PathBuf;

use gpui::{App, Entity, Task};
use sai_chat::{ChatEvent, ProviderKind};
use sai_link::{Peer, PeerKind, proto::ops};
use serde_json::{Value, json};

use super::{
    Reply, Shared, check_work, drop_if_unheld, find_chat, gather, hold_for_work, load_chat,
    mode_arg, needs_kind, pairings,
    starts::{self, Start},
    str_arg,
};
use crate::{
    app_settings::AppSettings,
    chat_core::{approval_id, approval_mode, capped_mode},
    chat_worktree,
    project_model::{ProjectModel, Projects},
    resume::{self, Cut},
    swarm::{self, Effort},
    unattended::{self, Found},
};

/// Most transcript items one `agent.read` returns.
const READ_MAX: usize = 300;
/// Largest patch `agent.diff` returns.
const PATCH_MAX: usize = 4 << 20;
/// Most projects `peer.info` lists.
const PROJECTS_MAX: usize = 60;

pub(super) fn handles(op: &str) -> bool {
    matches!(
        op,
        ops::PEER_INFO
            | ops::PEER_UPDATE
            | ops::AGENT_START
            | ops::AGENT_READ
            | ops::AGENT_DIFF
            | ops::AGENT_BUNDLE
    )
}

/// Tests: where agent chats' worktrees go (instead of the data folder).
#[cfg(test)]
pub(super) struct WorktreesAt(pub PathBuf);
#[cfg(test)]
impl gpui::Global for WorktreesAt {}

fn worktree_at(id: &str, cx: &App) -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(w) = cx.try_global::<WorktreesAt>() {
        return Some(w.0.join(id));
    }
    let _ = (id, cx);
    None
}

/// The peer may start and follow agent chats here.
fn allowed(peer: &Peer, cx: &App) -> bool {
    peer.kind == PeerKind::Desktop
        && pairings(cx)
            .iter()
            .any(|p| p.public == peer.public && p.may_start_agent_chats)
}

fn refused(peer: &Peer, cx: &App) -> String {
    let me = super::meta_name(cx);
    format!(
        "{me} doesn't let agents from {} start chats there; its owner can allow it in Settings › Devices",
        peer.name
    )
}

pub(super) fn request(st: &Shared, peer: &Peer, op: &str, args: Value, reply: Reply, cx: &mut App) {
    if op == ops::PEER_INFO {
        return peer_info(st, peer, reply, cx);
    }
    if op == ops::PEER_UPDATE {
        return peer_update(peer, reply, cx);
    }
    if !allowed(peer, cx) {
        let _ = reply.send(Err(refused(peer, cx)));
        return;
    }
    match op {
        ops::AGENT_START => {
            let answer = Box::new(move |r| {
                let _ = reply.send(r);
            });
            agent_start(st, peer.public, &peer.name, args, None, answer, cx)
        }
        ops::AGENT_READ => agent_read(st, args, reply, cx),
        ops::AGENT_DIFF => agent_diff(st, args, reply, cx),
        ops::AGENT_BUNDLE => agent_bundle(st, peer, args, reply, cx),
        _ => {
            let _ = reply.send(Err(format!("unknown op: {op}")));
        }
    }
}

/// Open project roots, then recent ones, each once.
fn known_roots(st: &Shared, cx: &App) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = gather(cx).into_iter().map(|p| p.root).collect();
    let recent = (st.borrow().sources.recent)();
    for r in recent {
        if !roots.contains(&r) {
            roots.push(r);
        }
    }
    roots
}

/// Chats with a turn running, across every open project.
fn busy_chats(cx: &App) -> usize {
    Projects::list(cx)
        .into_iter()
        .map(|m| {
            let m = m.read(cx);
            m.chat_ids()
                .filter_map(|id| m.core(id))
                .filter(|c| c.transcript.busy)
                .count()
        })
        .sum()
}

/// Any paired computer may ask, with or without its agents allowed here:
/// all it can do is bring this one to the newest release.
fn peer_update(peer: &Peer, reply: Reply, cx: &mut App) {
    if peer.kind != PeerKind::Desktop {
        let _ = reply.send(Err("only a paired computer can ask for an update".into()));
        return;
    }
    let me = super::meta_name(cx);
    eprintln!("sai-rs: {} asked this computer to update", peer.name);
    unattended::asked(
        move |r| {
            let _ = reply.send(match r {
                Ok(Found::Current) => Ok(json!({"state": "current"})),
                Ok(Found::Installing(v)) => Ok(json!({"state": "installing", "version": v})),
                Err(why) => Err(format!("{me} can't update now: {why}")),
            });
        },
        cx,
    );
}

fn peer_info(st: &Shared, peer: &Peer, reply: Reply, cx: &mut App) {
    let roots = known_roots(st, cx);
    let accepts = allowed(peer, cx);
    let busy = busy_chats(cx);
    let name = super::meta_name(cx);
    let update_error = unattended::last_error(cx);
    cx.background_executor()
        .spawn(async move {
            let facts = swarm::facts();
            let projects: Vec<Value> = roots
                .into_iter()
                .filter(|r| r.is_dir())
                .take(PROJECTS_MAX)
                .map(|r| {
                    json!({
                        "root": r,
                        "name": r.file_name().map(|n| n.to_string_lossy().into_owned()),
                        "repo": swarm::repo_of(&r),
                    })
                })
                .collect();
            let _ = reply.send(Ok(json!({
                "name": name,
                "os": facts.os,
                "arch": facts.arch,
                "cpus": facts.cpus,
                "memory_mb": facts.memory_mb,
                "providers": facts.providers,
                "busy": busy,
                "accepts_agents": accepts,
                "projects": projects,
                "update_error": update_error,
            })));
        })
        .detach();
}

/// The project a job names: by repository when it gives one (a folder of
/// the same name that's another repository isn't it), else by folder name.
fn find_project(roots: &[PathBuf], repo: Option<&str>, name: Option<&str>) -> Option<PathBuf> {
    if let Some(repo) = repo {
        return roots
            .iter()
            .find(|r| swarm::repo_of(r).as_deref() == Some(repo))
            .cloned();
    }
    let name = name?.to_lowercase();
    roots
        .iter()
        .find(|r| {
            r.file_name()
                .is_some_and(|n| n.to_string_lossy().to_lowercase() == name)
        })
        .cloned()
}

/// An agent chat being set up: what it's doing, or why it failed.
pub(super) struct Prep {
    stage: String,
    error: Option<String>,
}

fn set_prep(st: &Shared, id: &str, stage: Option<String>, error: Option<String>) {
    let mut s = st.borrow_mut();
    match (stage, error) {
        (None, None) => {
            s.agent_prep.remove(id);
        }
        (stage, error) => {
            s.agent_prep.insert(
                id.to_string(),
                Prep {
                    stage: stage.unwrap_or_default(),
                    error,
                },
            );
        }
    }
    unattended::set_preparing(s.agent_prep.values().filter(|p| p.error.is_none()).count());
}

/// A URL this desktop may clone for an agent: https, ssh or scp-like
/// `user@host:path`, naming `repo`. No local paths, `file://` or `ext::`
/// transports, and nothing git could read as an option.
fn clone_url_ok(url: &str, repo: &str) -> bool {
    let shape = url.starts_with("https://")
        || url.starts_with("ssh://")
        || (!url.contains("://") && url.split_once(':').is_some_and(|(a, _)| a.contains('@')));
    #[cfg(test)]
    let shape = shape || std::path::Path::new(url).is_absolute();
    shape
        && !url.starts_with('-')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
        && (swarm::normalize_remote(url).as_deref() == Some(repo) || cfg!(test))
}

/// Where a fresh clone of `repo` goes under `base`: `<repo name>`, else
/// `<repo name>-<owner>`, else numbered. An existing clone of the same
/// repository there is reused (`true`).
fn clone_dest(base: &std::path::Path, repo: &str) -> (PathBuf, bool) {
    let mut parts = repo.rsplit('/');
    let name = parts.next().unwrap_or("project").to_string();
    let owner = parts.next().unwrap_or("repo").to_string();
    let mut tries = vec![name.clone(), format!("{name}-{owner}")];
    tries.extend((2..100).map(|n| format!("{name}-{n}")));
    for t in tries {
        let p = base.join(&t);
        if !p.exists() {
            return (p, false);
        }
        if swarm::repo_of(&p).as_deref() == Some(repo) {
            return (p, true);
        }
    }
    (
        base.join(format!("{name}-{}", uuid::Uuid::new_v4().simple())),
        false,
    )
}

/// `git clone` `url` into `dest` (made here), non-interactively. It's
/// cloned beside it first (named after job `id`), so a clone cut short is
/// never taken for the project.
fn clone_into(url: &str, dest: &std::path::Path, id: &str) -> Result<(), String> {
    let parent = dest.parent().ok_or("bad clone folder")?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("couldn't make {}: {e}", parent.display()))?;
    let prefix = format!(".sai-clone-{id}-");
    // What a restart cut short.
    for e in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    let part = parent.join(format!("{prefix}{}", std::process::id()));
    let mut cmd = sai_git::command(parent);
    // Never wait on a prompt nobody sees (host keys, passwords).
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    let dest_s = part.to_str().ok_or("clone folder isn't valid UTF-8")?;
    let out = cmd
        .args(["clone", "--quiet", "--", url, dest_s])
        .output()
        .map_err(|e| e.to_string())?;
    let r = if out.status.success() {
        std::fs::rename(&part, dest).map_err(|e| format!("couldn't make {}: {e}", dest.display()))
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    };
    if r.is_err() {
        let _ = std::fs::remove_dir_all(&part);
    }
    r
}

/// [`start_over`] ran.
struct StartedOver;
impl gpui::Global for StartedOver {}

/// Start over the jobs a restart cut short while they were being set up.
/// Once per run: later (link turned off and on) they may be underway here.
pub(super) fn start_over(st: &Shared, cx: &mut App) {
    if cx.has_global::<StartedOver>() {
        return;
    }
    cx.set_global(StartedOver);
    let link = super::link_dir(cx);
    for mut s in starts::left(&link) {
        // Its chat was made after all: that resumes like any other.
        let log = st
            .borrow()
            .sources
            .chats_dir
            .join(format!("{}.jsonl", s.id));
        if log.exists() {
            starts::forget(&link, &s.id);
            continue;
        }
        let id = s.id.clone();
        s.tries += 1;
        let peer = pairings(cx)
            .into_iter()
            .find(|p| p.public == s.peer && p.may_start_agent_chats);
        let no = match &peer {
            None => Some("its agents may no longer start chats here"),
            _ if s.tries > starts::TRIES => Some("sai-rs kept restarting while setting it up"),
            _ if !AppSettings::get(cx).chat.resume_after_restart => {
                Some("sai-rs restarted there while setting it up; send the job again")
            }
            _ => None,
        };
        if let Some(why) = no {
            starts::forget(&link, &id);
            set_prep(st, &id, None, Some(why.into()));
            continue;
        }
        let Some(peer) = peer else { continue };
        set_prep(st, &id, Some("starting over after a restart".into()), None);
        let (st2, link2, id2) = (st.clone(), link.clone(), id.clone());
        let answer = Box::new(move |r: Result<Value, String>| {
            if let Err(e) = r {
                starts::forget(&link2, &id2);
                set_prep(&st2, &id2, None, Some(e));
            }
        });
        let args = s.args.clone();
        agent_start(st, s.peer, &peer.name, args, Some(s), answer, cx);
    }
}

/// Remove the worktree and branch a cut-short setup of chat `id` left in
/// `repo`. No agent ever worked there: its chat doesn't exist.
fn clear_worktree(repo: &std::path::Path, id: &str, at: Option<&std::path::Path>) {
    let path = at.map_or_else(
        || chat_worktree::worktree_path(repo, id),
        std::path::Path::to_path_buf,
    );
    let _ = sai_git::worktree_unlock(repo, &path);
    if sai_git::worktree_remove(repo, &path).is_err() && path.exists() {
        // Not registered yet when it was cut short.
        let _ = std::fs::remove_dir_all(&path);
    }
    let _ = sai_git::branch_delete(repo, &chat_worktree::branch_name(id));
}

/// What a fresh clone's first message starts with.
const FRESH_CLONE: &str = "Note: this computer had no copy of this project, so sai-rs just cloned it for this task. Before the task, set the project up so it builds and its tests can run here: install the toolchains and dependencies it needs (check its README, CONTRIBUTING, lockfiles and CI config), and build it once. Say briefly what you installed. Then do the task:\n\n";

/// How `agent.start` gets its project.
enum Plan {
    /// A project this desktop has.
    Have(PathBuf),
    /// Clone `url` to the path (`true`: a clone is already there).
    Clone(String, PathBuf, bool),
}

type Answer = Box<dyn FnOnce(Result<Value, String>)>;

/// Set up a job from `peer` and start its chat. `again` is one a restart
/// cut short. `answer` hears the chat's id, or why there won't be one.
fn agent_start(
    st: &Shared,
    peer: [u8; 32],
    peer_name: &str,
    args: Value,
    again: Option<Start>,
    answer: Answer,
    cx: &mut App,
) {
    let prompt = match str_arg(&args, "prompt") {
        Ok(p) if !p.trim().is_empty() => p,
        _ => {
            answer(Err("missing or bad argument: prompt".into()));
            return;
        }
    };
    let all = AppSettings::get(cx);
    let settings = all.chat.clone();
    let clone_root = all.link.clone_root();
    let provider = match args.get("provider").and_then(Value::as_str) {
        Some(p) => match ProviderKind::from_id(p) {
            Some(k) => k,
            None => {
                answer(Err(format!("unknown provider: {p}")));
                return;
            }
        },
        None => ProviderKind::from_id(&settings.provider).unwrap_or(ProviderKind::Claude),
    };
    let asked = match args.get("approval_mode").and_then(Value::as_str) {
        Some(m) => match mode_arg(m) {
            Ok(m) => Some(m),
            Err(e) => {
                answer(Err(e));
                return;
            }
        },
        None => None,
    };
    let mode = capped_mode(asked, approval_mode(&settings.approvals));
    let effort = args
        .get("effort")
        .and_then(Value::as_str)
        .and_then(Effort::parse);
    let model_name = args
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.trim().is_empty())
        .map(str::to_string)
        .or_else(|| effort.and_then(|e| e.model(provider)).map(str::to_string));
    let repo = args
        .get("repo")
        .and_then(Value::as_str)
        .map(|r| swarm::normalize_remote(r).unwrap_or_else(|| r.to_lowercase()));
    let name = args.get("name").and_then(Value::as_str).map(str::to_string);
    let clone_url = args
        .get("clone_url")
        .and_then(Value::as_str)
        .map(|u| u.trim().to_string());
    let base = match Base::from_args(&args) {
        Ok(b) => b,
        Err(e) => {
            answer(Err(e));
            return;
        }
    };
    if repo.is_none() && name.is_none() {
        answer(Err("say which project: repo or name".into()));
        return;
    }
    if let (Some(u), Some(r)) = (&clone_url, &repo)
        && !clone_url_ok(u, r)
    {
        answer(Err(format!(
            "won't clone {u}: not an https or ssh URL of {r}"
        )));
        return;
    }
    let roots = known_roots(st, cx);
    let origin = format!("{peer_name} · agent");
    let sender = peer_name.to_string();
    let link = super::link_dir(cx);
    let st = st.clone();
    cx.spawn(async move |cx| {
        let (r, n, u) = (repo.clone(), name.clone(), clone_url.clone());
        let plan = cx
            .background_executor()
            .spawn(async move {
                if let Some(root) = find_project(&roots, r.as_deref(), n.as_deref()) {
                    return Some(Plan::Have(dunce::canonicalize(&root).unwrap_or(root)));
                }
                let (url, repo) = (u?, r?);
                let (dest, there) = clone_dest(&clone_root, &repo);
                Some(Plan::Clone(url, dest, there))
            })
            .await;
        let Some(plan) = plan else {
            let what = repo.clone().or(name).unwrap_or_default();
            answer(Err(format!(
                "no project here matches {what}, and no clone URL came with it; open it in sai-rs on this computer first"
            )));
            return;
        };
        // The agent hears its chat id now; cloning and the worktree can take
        // longer than a request may (`agent.read` says what's happening).
        let redo = again.is_some();
        let mut job = again.unwrap_or_else(|| Start {
            id: uuid::Uuid::new_v4().to_string(),
            peer,
            args,
            tries: 1,
            fresh: false,
        });
        let id = job.id.clone();
        let (root, cloning) = match &plan {
            Plan::Have(r) => (r.clone(), false),
            Plan::Clone(_, d, there) => (d.clone(), !there),
        };
        let stage = if cloning {
            format!("cloning {} into {}", repo.clone().unwrap_or_default(), root.display())
        } else {
            "making its worktree".to_string()
        };
        set_prep(&st, &id, Some(stage), None);
        answer(Ok(json!({
            "chat_id": id,
            "project": root,
            "preparing": true,
            "cloning": cloning,
            "approval_mode": approval_id(mode),
        })));
        let fail = |e: String| {
            starts::forget(&link, &id);
            set_prep(&st, &id, Some(String::new()), Some(e));
        };
        let keep = |job: &Start| {
            let (link, job) = (link.clone(), job.clone());
            cx.background_executor()
                .spawn(async move { starts::save(&link, &job) })
        };
        keep(&job).await;
        if let Plan::Clone(url, dest, false) = &plan {
            let (u, d, i) = (url.clone(), dest.clone(), id.clone());
            let r = cx
                .background_executor()
                .spawn(async move { clone_into(&u, &d, &i) })
                .await;
            if let Err(e) = r {
                return fail(format!("couldn't clone {url}: {e}"));
            }
            job.fresh = true;
            keep(&job).await;
        }
        if let Plan::Clone(_, dest, _) = &plan {
            let remember = st.borrow().sources.remember;
            remember(dest);
        }
        let root = dunce::canonicalize(&root).unwrap_or(root);
        let (r, i) = (root.clone(), id.clone());
        let at = cx.update(|cx| worktree_at(&id, cx));
        let prepared = cx
            .background_executor()
            .spawn(async move {
                let Some(repo) = sai_git::repo_root(&r) else {
                    return Ok(None);
                };
                if redo {
                    clear_worktree(&repo, &i, at.as_deref());
                }
                let from = match &base {
                    Some(b) => Some(b.take(&repo, &i).map_err(std::io::Error::other)?),
                    None => None,
                };
                chat_worktree::prepare_from(&r, &i, at.as_deref(), from.as_deref()).map(Some)
            })
            .await;
        let prepared = match prepared {
            Ok(p) => p,
            // Never fall back to the owner's checkout.
            Err(e) => return fail(format!("couldn't make a worktree for the chat: {e}")),
        };
        let prompt = if job.fresh {
            format!("{FRESH_CLONE}{prompt}")
        } else {
            prompt
        };
        let prompt = sai_chat::peer::from_agent(&sender, &prompt);
        let sent = cx.update(|cx| {
            let model = Projects::get_or_create(&root, cx);
            // Tests never start a real provider CLI, even in a project
            // made here (a fresh clone).
            #[cfg(test)]
            model.update(cx, |m, _| {
                if m.start_override.is_none() {
                    m.start_override = Some(Box::new(|| {
                        let (_tx, rx) = async_channel::unbounded();
                        std::mem::forget(_tx);
                        (
                            Box::new(crate::project_model::test_support::ScriptedSession::default())
                                as Box<dyn sai_chat::Session>,
                            rx,
                        )
                    }));
                }
            });
            model.update(cx, |m, cx| {
                m.new_chat_as(id.clone(), provider, Some(origin), cx);
                if let Some(c) = m.core_mut(&id) {
                    c.approvals = Some(mode);
                    c.model = model_name;
                }
            });
            // Held while it's set up (a chat with no agent yet would go at
            // its first change), then by the work hold.
            let lease = model.read(cx).lease(&id);
            model.update(cx, |m, cx| {
                m.ensure_log(&id, cx);
                if let Some(p) = prepared {
                    if let Some(c) = m.core_mut(&id) {
                        c.cwd = p.cwd.clone();
                    }
                    m.push(
                        &id,
                        ChatEvent::Worktree {
                            path: p.path,
                            branch: p.branch,
                        },
                        cx,
                    );
                }
            });
            let r = model.update(cx, |m, cx| m.send(&id, prompt, None, cx));
            hold_for_work(&st, &model, &id, cx);
            drop(lease);
            check_work(&st, &id, cx);
            r
        });
        match sent {
            Ok(()) => {
                starts::forget(&link, &id);
                set_prep(&st, &id, None, None)
            }
            Err(e) => fail(e),
        }
    })
    .detach();
}

/// The commit an agent chat starts from, as the asking desktop sent it:
/// its sha, and a bundle of the commits this desktop may lack (ones the
/// asking side hadn't pushed).
pub(super) struct Base {
    sha: String,
    bundle: Option<Vec<u8>>,
    /// The bundle's ref to fetch.
    bundle_ref: Option<String>,
}

/// Largest bundle either way.
const BUNDLE_MAX: usize = 48 << 20;

impl Base {
    fn from_args(args: &Value) -> Result<Option<Base>, String> {
        let Some(b) = args.get("base").filter(|b| !b.is_null()) else {
            return Ok(None);
        };
        let sha = b
            .get("sha")
            .and_then(Value::as_str)
            .filter(|s| s.len() >= 7 && s.len() <= 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
            .ok_or("bad base: sha")?
            .to_string();
        let bundle = match b.get("bundle").and_then(Value::as_str) {
            Some(text) => {
                use base64::Engine;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .map_err(|_| "bad base: bundle")?;
                if bytes.len() > BUNDLE_MAX {
                    return Err("bad base: bundle too large".into());
                }
                Some(bytes)
            }
            None => None,
        };
        let bundle_ref = b
            .get("ref")
            .and_then(Value::as_str)
            .filter(|r| r.starts_with("refs/sai/") && !r.contains(".."))
            .map(str::to_string);
        if bundle.is_some() && bundle_ref.is_none() {
            return Err("bad base: a bundle needs its ref".into());
        }
        Ok(Some(Base {
            sha,
            bundle,
            bundle_ref,
        }))
    }

    /// Make sure `repo` has the commit (from the bundle, else from its
    /// origin), and point `refs/sai/base/<chat>` at it: the worktree
    /// starts there and `agent.bundle` sends back only what came after.
    /// Returns that ref.
    fn take(&self, repo: &std::path::Path, chat: &str) -> Result<String, String> {
        let base_ref = format!("refs/sai/base/{chat}");
        let fetch_origin = || {
            let _ = sai_git::command(repo)
                .args(["fetch", "--quiet", "origin"])
                .output();
        };
        if sai_git::commit_of(repo, &self.sha).is_none() {
            match (&self.bundle, &self.bundle_ref) {
                (Some(bytes), Some(r)) => {
                    let file = std::env::temp_dir()
                        .join(format!("sai-base-{chat}-{}.bundle", std::process::id()));
                    std::fs::write(&file, bytes).map_err(|e| e.to_string())?;
                    let tmp = format!("refs/sai/in/{chat}");
                    let mut got = sai_git::bundle_fetch(repo, &file, r, &tmp);
                    if got.is_err() {
                        // Its prerequisites are newer than what's here.
                        fetch_origin();
                        got = sai_git::bundle_fetch(repo, &file, r, &tmp);
                    }
                    let _ = std::fs::remove_file(&file);
                    sai_git::delete_ref(repo, &tmp);
                    got.map_err(|e| format!("couldn't take the asking computer's commits: {e}"))?;
                }
                _ => fetch_origin(),
            }
        }
        if sai_git::commit_of(repo, &self.sha).is_none() {
            return Err(format!(
                "commit {} isn't on this computer or its origin",
                &self.sha[..self.sha.len().min(12)]
            ));
        }
        sai_git::update_ref(repo, &base_ref, &self.sha).map_err(|e| e.to_string())?;
        Ok(base_ref)
    }
}

/// Commit what the agent left uncommitted in its worktree, as `name`'s
/// work (with a stand-in identity when git has none set up here).
fn commit_leftovers(wt: &std::path::Path, name: &str) -> Result<(), String> {
    let run = |args: &[&str]| -> Result<std::process::Output, String> {
        sai_git::command(wt)
            .args(args)
            .output()
            .map_err(|e| e.to_string())
    };
    let st = run(&["status", "--porcelain"])?;
    if st.stdout.is_empty() {
        return Ok(());
    }
    run(&["add", "-A"])?;
    let msg = format!("sai: work from {name}");
    let has_id = run(&["config", "user.email"]).is_ok_and(|o| !o.stdout.is_empty());
    let out = if has_id {
        run(&["commit", "-q", "--no-verify", "-m", &msg])?
    } else {
        run(&[
            "-c",
            "user.name=sai-rs",
            "-c",
            "user.email=sai-rs@localhost",
            "commit",
            "-q",
            "--no-verify",
            "-m",
            &msg,
        ])?
    };
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// `agent.bundle`: the chat's commits since its base, as a bundle (what
/// it left uncommitted is committed first).
fn agent_bundle(st: &Shared, _peer: &Peer, args: Value, reply: Reply, cx: &mut App) {
    let id = match str_arg(&args, "chat_id") {
        Ok(id) => id,
        Err(e) => {
            let _ = reply.send(Err(e));
            return;
        }
    };
    let me = super::meta_name(cx);
    let load = chat_model(st, &id, cx);
    cx.spawn(async move |cx| {
        let found = match load.await {
            Err(e) => Err(e),
            Ok(model) => cx.update(|cx| {
                let r = model
                    .read(cx)
                    .core(&id)
                    .ok_or_else(|| "unknown chat".to_string())
                    .and_then(|c| {
                        c.transcript
                            .worktree
                            .clone()
                            .map(|w| (c.project.clone(), w))
                            .ok_or_else(|| "that chat has no worktree".to_string())
                    });
                drop_if_unheld(&model, &id, cx);
                r
            }),
        };
        let r = match found {
            Err(e) => Err(e),
            Ok((project, wt)) => {
                let id = id.clone();
                cx.background_executor()
                    .spawn(async move { bundle_back(&project, &wt.path, &wt.branch, &id, &me) })
                    .await
            }
        };
        let _ = reply.send(r);
    })
    .detach();
}

fn bundle_back(
    project: &std::path::Path,
    wt: &std::path::Path,
    branch: &str,
    chat: &str,
    me: &str,
) -> Result<Value, String> {
    use base64::Engine;
    let repo = sai_git::repo_root(project).ok_or("the project isn't a git repository")?;
    commit_leftovers(wt, me)?;
    let head = sai_git::commit_of(wt, "HEAD").ok_or("the worktree has no commit")?;
    let base = sai_git::commit_of(&repo, &format!("refs/sai/base/{chat}"))
        .or_else(|| {
            let main = sai_git::head(&repo).ok()?;
            let out = sai_git::command(wt)
                .args(["merge-base", "HEAD", &main])
                .output()
                .ok()?;
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        })
        .ok_or("can't tell where the chat's work started")?;
    let commits =
        sai_git::count_commits(&repo, &[&format!("{base}..{head}")]).map_err(|e| e.to_string())?;
    if commits == 0 {
        return Ok(json!({ "commits": 0, "branch": branch, "base": base, "head": head }));
    }
    let out_ref = format!("refs/sai/out/{chat}");
    sai_git::update_ref(&repo, &out_ref, &head).map_err(|e| e.to_string())?;
    let file = std::env::temp_dir().join(format!("sai-out-{chat}-{}.bundle", std::process::id()));
    let made = sai_git::bundle_create(&repo, &file, &out_ref, &[&base]);
    sai_git::delete_ref(&repo, &out_ref);
    made.map_err(|e| e.to_string())?;
    let bytes = std::fs::read(&file).map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&file);
    let bytes = bytes?;
    if bytes.len() > BUNDLE_MAX {
        return Err(format!(
            "the chat's commits come to {} MiB, over the {} MiB a bundle may be; push branch {branch} from here instead",
            bytes.len() >> 20,
            BUNDLE_MAX >> 20
        ));
    }
    let files = sai_git::command(&repo)
        .args(["diff", "--name-only", &base, &head])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(json!({
        "commits": commits,
        "branch": branch,
        "base": base,
        "head": head,
        "ref": out_ref,
        "files": files,
        "bundle": base64::engine::general_purpose::STANDARD.encode(bytes),
    }))
}

/// The model holding chat `id`, loaded from its log if need be.
fn chat_model(st: &Shared, id: &str, cx: &mut App) -> Task<Result<Entity<ProjectModel>, String>> {
    match find_chat(id, cx) {
        Some(m) => Task::ready(Ok(m)),
        None => load_chat(st, id, cx),
    }
}

fn agent_read(st: &Shared, args: Value, reply: Reply, cx: &mut App) {
    let id = match str_arg(&args, "chat_id") {
        Ok(id) => id,
        Err(e) => {
            let _ = reply.send(Err(e));
            return;
        }
    };
    let from = args.get("from").and_then(Value::as_u64).unwrap_or(0) as usize;
    let cut = resume::cut(&id, cx);
    let preparing = match st.borrow().agent_prep.get(&id) {
        Some(p) => Some((p.error.is_none().then(|| p.stage.clone()), p.error.clone())),
        // Its last turn looks finished until it works again.
        None if cut == Some(Cut::Resuming) => Some((
            Some("picking up where it left off after a restart".into()),
            None,
        )),
        None => None,
    };
    if let Some((stage, error)) = preparing {
        let _ = reply.send(Ok(json!({
            "busy": false,
            "working": false,
            "needs": null,
            "preparing": stage,
            "error": error,
            "items": [],
            "next": from,
            "total": from,
        })));
        return;
    }
    let load = chat_model(st, &id, cx);
    cx.spawn(async move |cx| {
        let r = match load.await {
            Err(e) => Err(e),
            Ok(model) => cx.update(|cx| {
                let r = {
                    let m = model.read(cx);
                    match m.core(&id) {
                        None => Err("unknown chat".to_string()),
                        Some(core) => {
                            let t = &core.transcript;
                            let start = from.min(t.items.len());
                            let end = (start + READ_MAX).min(t.items.len());
                            Ok(json!({
                                "busy": t.busy,
                                "working": t.working(),
                                "needs": t.waiting_on_user().then(|| needs_kind(Some(core))),
                                "preparing": null,
                                "error": null,
                                "interrupted": cut == Some(Cut::Stopped) && !t.busy,
                                "items": &t.items[start..end],
                                "next": end,
                                "total": t.items.len(),
                            }))
                        }
                    }
                };
                drop_if_unheld(&model, &id, cx);
                r
            }),
        };
        let _ = reply.send(r);
    })
    .detach();
}

fn agent_diff(st: &Shared, args: Value, reply: Reply, cx: &mut App) {
    let id = match str_arg(&args, "chat_id") {
        Ok(id) => id,
        Err(e) => {
            let _ = reply.send(Err(e));
            return;
        }
    };
    let load = chat_model(st, &id, cx);
    cx.spawn(async move |cx| {
        let found = match load.await {
            Err(e) => Err(e),
            Ok(model) => cx.update(|cx| {
                let r = model
                    .read(cx)
                    .core(&id)
                    .ok_or_else(|| "unknown chat".to_string())
                    .and_then(|c| {
                        c.transcript
                            .worktree
                            .clone()
                            .map(|w| (c.project.clone(), w))
                            .ok_or_else(|| "that chat has no worktree".to_string())
                    });
                drop_if_unheld(&model, &id, cx);
                r
            }),
        };
        let r = match found {
            Err(e) => Err(e),
            Ok((project, wt)) => {
                cx.background_executor()
                    .spawn(async move {
                        let repo = sai_git::repo_root(&project)
                            .ok_or_else(|| "the project isn't a git repository".to_string())?;
                        let main = sai_git::head(&repo).map_err(|e| e.to_string())?;
                        let mut patch =
                            sai_git::patch_since(&wt.path, &main).map_err(|e| e.to_string())?;
                        let truncated = patch.len() > PATCH_MAX;
                        if truncated {
                            let mut cut = PATCH_MAX;
                            while !patch.is_char_boundary(cut) {
                                cut -= 1;
                            }
                            patch.truncate(cut);
                        }
                        Ok(json!({
                            "patch": patch,
                            "branch": wt.branch,
                            "truncated": truncated,
                        }))
                    })
                    .await
            }
        };
        let _ = reply.send(r);
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use gpui::TestAppContext;
    use sai_link::{Identity, LinkClient, Pairing, PairingStore};

    use super::super::{
        LinkHandle,
        tests::{Fx, T, setup, until, wait},
    };
    use super::*;
    use crate::{project_model::test_support::ScriptedSession, swarm::watch::JobState};
    use gpui::AppContext as _;
    use sai_chat::ApprovalMode;

    #[test]
    fn approval_never_looser_than_the_desktops() {
        use ApprovalMode::*;
        assert_eq!(capped_mode(None, AutoEdits), AutoEdits);
        assert_eq!(capped_mode(Some(Bypass), Ask), Ask);
        assert_eq!(capped_mode(Some(Bypass), AutoEdits), AutoEdits);
        assert_eq!(capped_mode(Some(Ask), Bypass), Ask);
        assert_eq!(capped_mode(Some(Bypass), Bypass), Bypass);
    }

    /// Pair another desktop and connect it; `allow`: its agents may start
    /// chats here.
    fn desktop_peer(fx: &Fx, allow: bool, cx: &mut TestAppContext) -> Arc<LinkClient> {
        // Let the first device's `last_seen` save land before writing the
        // file here (see `Fx::pair_another`).
        let first = Identity::load_or_create(&fx.dev).unwrap().public;
        until(cx, |cx| {
            cx.update(|cx| {
                let s = cx.global::<LinkHandle>().0.as_ref().unwrap();
                s.pairings()
                    .iter()
                    .any(|p| p.public == first && p.last_seen.is_some())
            })
        });
        let dir = fx.desk.with_file_name("dev-titan");
        let me = Identity::load_or_create(&dir).unwrap();
        PairingStore::load(&fx.desk)
            .unwrap()
            .add(Pairing {
                name: "titan".into(),
                public: me.public,
                kind: PeerKind::Desktop,
                added: 1,
                last_seen: None,
                relay: None,
                lan_addr: None,
                may_open_workspaces: false,
                may_start_agent_chats: allow,
            })
            .unwrap();
        cx.update(|cx| {
            let s = cx.global::<LinkHandle>().0.as_ref().unwrap();
            s.reload_pairings().unwrap();
        });
        Arc::new(LinkClient::connect(dir, fx.desktop.clone()).unwrap())
    }

    fn ask(
        cx: &mut TestAppContext,
        c: &Arc<LinkClient>,
        op: &str,
        args: Value,
    ) -> Result<Value, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let (c, op) = (c.clone(), op.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(c.request(&op, args, T));
        });
        wait(cx, || rx.try_recv().ok())
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let ok = sai_git::command(dir)
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    fn settings(fx: &Fx, approvals: &str, cx: &mut TestAppContext) {
        settings_with(fx, approvals, "", cx);
    }

    fn settings_with(fx: &Fx, approvals: &str, extra: &str, cx: &mut TestAppContext) {
        let path = fx._dir.path().join("settings.toml");
        std::fs::write(
            &path,
            format!("[chat]\napprovals = \"{approvals}\"\nauto_title = false\n{extra}"),
        )
        .unwrap();
        cx.update(|cx| {
            cx.set_global(AppSettings {
                file: sai_settings::SettingsFile::load(path),
                keymap_errors: Vec::new(),
            })
        });
    }

    #[gpui::test]
    fn agents_need_the_owners_permission(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, "ask", cx);
        let titan = desktop_peer(&fx, false, cx);
        let info = ask(cx, &titan, ops::PEER_INFO, json!({})).unwrap();
        assert_eq!(info["accepts_agents"], json!(false));
        assert!(info["cpus"].as_u64().unwrap() >= 1);
        assert_eq!(info["name"], json!("workstation"));
        assert!(
            info["projects"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == json!("app")),
            "{info}"
        );
        let start = json!({"name": "app", "prompt": "hi"});
        let e = ask(cx, &titan, ops::AGENT_START, start.clone()).unwrap_err();
        assert!(e.contains("doesn't let agents from titan"), "{e}");
        // A phone isn't a desktop's agent, whatever its flags.
        let e = ask(cx, &fx.client, ops::AGENT_START, start).unwrap_err();
        assert!(e.contains("doesn't let agents"), "{e}");
        // The owner allows it.
        let key = Identity::load_or_create(&fx.desk.with_file_name("dev-titan"))
            .unwrap()
            .public;
        cx.update(|cx| super::super::set_agent_chats(cx, &key, true).unwrap());
        let info = ask(cx, &titan, ops::PEER_INFO, json!({})).unwrap();
        assert_eq!(info["accepts_agents"], json!(true));
        titan.close();
        fx.stop(cx);
    }

    #[gpui::test]
    fn a_paired_computer_asks_for_an_update(cx: &mut TestAppContext) {
        use crate::unattended::tests::setup as updates;
        let fx = setup(cx);
        // `auto` is off, and its agents aren't allowed here.
        settings(&fx, "ask", cx);
        let titan = desktop_peer(&fx, false, cx);
        let dir = fx._dir.path().to_path_buf();
        let log = cx.update(|cx| updates(&dir, None, true, cx));
        let e = ask(cx, &fx.client, ops::PEER_UPDATE, json!({})).unwrap_err();
        assert!(e.contains("only a paired computer"), "{e}");
        assert!(log.lock().unwrap().is_empty(), "a phone started nothing");
        let r = ask(cx, &titan, ops::PEER_UPDATE, json!({})).unwrap();
        assert_eq!(r, json!({"state": "current"}));

        let log = cx.update(|cx| updates(&dir, Some("99.0.0"), false, cx));
        unattended::set_preparing(1);
        let e = ask(cx, &titan, ops::PEER_UPDATE, json!({})).unwrap_err();
        assert!(e.contains("job from another computer"), "{e}");
        unattended::set_preparing(0);
        assert!(log.lock().unwrap().is_empty());

        let r = ask(cx, &titan, ops::PEER_UPDATE, json!({})).unwrap();
        assert_eq!(r, json!({"state": "installing", "version": "99.0.0"}));
        let e = ask(cx, &titan, ops::PEER_UPDATE, json!({})).unwrap_err();
        assert!(e.contains("already on its way"), "{e}");
        // Installing fails, and the asker can find out why.
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        let info = ask(cx, &titan, ops::PEER_INFO, json!({})).unwrap();
        assert_eq!(info["update_error"], json!("disk full"));
        titan.close();
        fx.stop(cx);
    }

    /// The other side: what Settings › Devices does with UPDATE.
    #[gpui::test]
    fn updating_a_paired_computer_hears_how_it_went(cx: &mut TestAppContext) {
        use crate::{swarm::client, unattended::tests::setup as updates};
        let fx = setup(cx);
        settings(&fx, "ask", cx);
        desktop_peer(&fx, false, cx).close();
        let me = fx.desk.with_file_name("dev-titan");
        let mut workstation = fx.desktop.clone();
        workstation.kind = PeerKind::Desktop;
        let public = workstation.public;
        PairingStore::load(&me).unwrap().add(workstation).unwrap();

        let dir = me.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(client::versions(&dir)));
        let runs = wait(cx, || rx.try_recv().ok());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].version, env!("CARGO_PKG_VERSION"));
        assert!(runs[0].updates);

        let data = fx._dir.path().to_path_buf();
        for (found, want) in [
            (None, Ok(None)),
            (Some("99.0.0"), Err("workstation: disk full".to_string())),
        ] {
            cx.update(|cx| updates(&data, found, false, cx));
            let dir = me.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || tx.send(client::update(&dir, &public, |_| {})));
            let mut got = None;
            until(cx, |cx| {
                cx.executor()
                    .advance_clock(std::time::Duration::from_secs(2));
                got = rx.try_recv().ok();
                got.is_some()
            });
            assert_eq!(got.unwrap(), want);
        }
        fx.stop(cx);
    }

    /// sai-rs restarted between taking a job and starting its chat: the
    /// job starts over under the same id, in a clean worktree, with the
    /// approvals and model it came with.
    #[gpui::test]
    fn a_job_cut_short_while_set_up_starts_over(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, "bypass", cx);
        git(&fx.root, &["init", "-q"]);
        // CI machines have no identity to commit as.
        git(&fx.root, &["config", "user.name", "t"]);
        git(&fx.root, &["config", "user.email", "t@example.com"]);
        git(&fx.root, &["config", "commit.gpgsign", "false"]);
        std::fs::write(fx.root.join("a.txt"), "a").unwrap();
        git(&fx.root, &["add", "."]);
        git(&fx.root, &["commit", "-qm", "init"]);
        let wts = fx.desk.with_file_name("worktrees");
        cx.update(|cx| cx.set_global(WorktreesAt(wts.clone())));
        desktop_peer(&fx, true, cx).close();
        let peer = Identity::load_or_create(&fx.desk.with_file_name("dev-titan"))
            .unwrap()
            .public;
        let id = "0f0f0f0f-job";
        let job = |id: &str, tries| Start {
            id: id.into(),
            peer,
            args: json!({"name": "app", "prompt": "go", "approval_mode": "ask", "model": "opus"}),
            tries,
            fresh: true,
        };
        // The next run gets a copy of the link folder: the first one's lock
        // can outlast its server while other tests start processes.
        let link = fx.desk.with_file_name("desk-again");
        std::fs::create_dir_all(&link).unwrap();
        std::fs::copy(fx.desk.join("pairings.json"), link.join("pairings.json")).unwrap();
        starts::save(&link, &job(id, 1));
        starts::save(&link, &job("gave-up", starts::TRIES));
        // What the first try got to.
        chat_worktree::prepare(&fx.root, id, Some(&wts.join(id))).unwrap();
        std::fs::write(wts.join(id).join("half.txt"), "x").unwrap();

        fx.client.close();
        cx.update(|cx| {
            drop(cx.remove_global::<LinkHandle>());
            cx.remove_global::<StartedOver>();
            super::super::start_for_test(cx, link.clone());
        });
        let model = fx.model.clone();
        until(cx, |cx| model.read_with(cx, |m, _| m.core(id).is_some()));
        cx.run_until_parked();
        let log = model.read_with(cx, |m, _| {
            let c = m.core(id).unwrap();
            assert_eq!(c.approvals, Some(ApprovalMode::Ask));
            assert_eq!(c.model.as_deref(), Some("opus"));
            assert_eq!(c.cwd, wts.join(id));
            assert!(
                matches!(&c.transcript.items[..], [.., sai_chat::Item::User(t)]
                if sai_chat::peer::body(t).starts_with("Note: this computer had no copy") && t.ends_with("go"))
            );
            c.log_path.clone().unwrap()
        });
        assert!(wts.join(id).join("a.txt").exists());
        assert!(!wts.join(id).join("half.txt").exists(), "a clean worktree");
        assert!(starts::left(&link).is_empty(), "nothing left to do");

        // Opened again from its log, it keeps what it was asked for.
        let again = cx.new(|_| ProjectModel::new(fx.root.clone()));
        let open = again.update(cx, |m, cx| m.open_chat(&log, cx));
        cx.run_until_parked();
        assert_eq!(cx.foreground_executor().block_test(open).unwrap(), id);
        again.read_with(cx, |m, _| {
            let c = m.core(id).unwrap();
            assert_eq!(c.approvals, Some(ApprovalMode::Ask));
            assert_eq!(c.model.as_deref(), Some("opus"));
        });
    }

    #[gpui::test]
    fn agent_chat_runs_in_a_worktree_and_comes_back_as_a_patch(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, "auto-edits", cx);
        git(&fx.root, &["init", "-q", "-b", "main"]);
        git(&fx.root, &["config", "user.email", "t@example.com"]);
        git(&fx.root, &["config", "user.name", "t"]);
        git(&fx.root, &["config", "commit.gpgsign", "false"]);
        git(&fx.root, &["config", "core.autocrlf", "false"]);
        std::fs::write(fx.root.join("a.txt"), "one\n").unwrap();
        git(&fx.root, &["add", "a.txt"]);
        git(&fx.root, &["commit", "-q", "-m", "init"]);
        let wts = fx.desk.with_file_name("worktrees");
        cx.update(|cx| cx.set_global(WorktreesAt(wts.clone())));
        let agent: Rc<RefCell<Option<async_channel::Sender<ChatEvent>>>> = Rc::default();
        let a = agent.clone();
        fx.model.update(cx, |m, _| {
            m.start_override = Some(Box::new(move || {
                let (tx, rx) = async_channel::unbounded();
                *a.borrow_mut() = Some(tx);
                (
                    Box::new(ScriptedSession::default()) as Box<dyn sai_chat::Session>,
                    rx,
                )
            }));
        });
        let titan = desktop_peer(&fx, true, cx);
        let r = ask(
            cx,
            &titan,
            ops::AGENT_START,
            json!({
                "name": "app",
                "prompt": "add b.txt",
                "provider": "claude",
                "effort": "high",
                "approval_mode": "bypass",
            }),
        )
        .unwrap();
        let id = r["chat_id"].as_str().unwrap().to_string();
        assert_eq!(r["approval_mode"], json!("auto-edits"), "capped: {r}");
        assert_eq!(r["preparing"], json!(true));
        assert_eq!(r["cloning"], json!(false));
        // The worktree is made after the answer; then the chat starts.
        until(cx, |cx| {
            fx.model
                .read_with(cx, |m, _| m.core(&id).is_some_and(|c| c.transcript.busy))
        });
        let branch = chat_worktree::branch_name(&id);
        let wt = wts.join(&id);
        fx.model.read_with(cx, |m, _| {
            let c = m.core(&id).expect("held while it works");
            assert_eq!(c.approvals, Some(ApprovalMode::AutoEdits));
            assert_eq!(c.model.as_deref(), Some("opus"));
            assert_eq!(c.origin.as_deref(), Some("titan · agent"));
            assert_eq!(c.cwd, wt);
            assert_eq!(c.transcript.worktree.as_ref().unwrap().branch, branch);
            assert!(c.transcript.busy);
        });
        // The agent works in its worktree, never in the owner's checkout.
        std::fs::write(wt.join("b.txt"), "made by titan\n").unwrap();
        let tx = agent.borrow().clone().unwrap();
        tx.try_send(ChatEvent::TextDelta {
            text: "Added b.txt.".into(),
        })
        .unwrap();
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!fx.root.join("b.txt").exists());
        let read = ask(cx, &titan, ops::AGENT_READ, json!({"chat_id": id})).unwrap();
        assert_eq!(read["busy"], json!(false), "{read}");
        assert_eq!(read["needs"], Value::Null);
        let items = read["items"].as_array().unwrap();
        assert_eq!(
            items[0],
            json!({"kind": "user", "value": sai_chat::peer::from_agent("titan", "add b.txt")})
        );
        assert!(
            items.iter().any(|i| i["value"] == json!("Added b.txt.")),
            "{read}"
        );
        let next = read["next"].as_u64().unwrap();
        let later = ask(
            cx,
            &titan,
            ops::AGENT_READ,
            json!({"chat_id": id, "from": next}),
        )
        .unwrap();
        assert_eq!(later["items"], json!([]));
        let diff = ask(cx, &titan, ops::AGENT_DIFF, json!({"chat_id": id})).unwrap();
        let patch = diff["patch"].as_str().unwrap();
        assert!(
            patch.contains("b.txt") && patch.contains("+made by titan"),
            "{patch}"
        );
        assert_eq!(diff["branch"], json!(branch));
        assert_eq!(diff["truncated"], json!(false));
        titan.close();
        let root = fx.root.clone();
        fx.stop(cx);
        let _ = chat_worktree::remove_worktree(&root, &wt);
    }

    #[gpui::test]
    fn unknown_project_is_a_clear_error(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, "ask", cx);
        let titan = desktop_peer(&fx, true, cx);
        let e = ask(
            cx,
            &titan,
            ops::AGENT_START,
            json!({"repo": "github.com/x/elsewhere", "prompt": "hi"}),
        )
        .unwrap_err();
        assert!(
            e.contains("no project here matches github.com/x/elsewhere"),
            "{e}"
        );
        titan.close();
        fx.stop(cx);
    }

    /// The `peer_*` tools as an agent on titan uses them, against this
    /// desktop.
    #[gpui::test]
    fn peer_tools_end_to_end(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, "bypass", cx);
        let agent: Rc<RefCell<Option<async_channel::Sender<ChatEvent>>>> = Rc::default();
        let a = agent.clone();
        fx.model.update(cx, |m, _| {
            m.start_override = Some(Box::new(move || {
                let (tx, rx) = async_channel::unbounded();
                *a.borrow_mut() = Some(tx);
                (
                    Box::new(ScriptedSession::default()) as Box<dyn sai_chat::Session>,
                    rx,
                )
            }));
        });
        // titan's side: its link folder knows this desktop (mutual pairing).
        let titan = desktop_peer(&fx, true, cx);
        titan.close();
        let titan_dir = fx.desk.with_file_name("dev-titan");
        PairingStore::load(&titan_dir)
            .unwrap()
            .add(fx.desktop.clone())
            .unwrap();
        // titan's own clone of the project: same folder name, no remote.
        let titan_root = fx.desk.with_file_name("titan-src").join("app");
        std::fs::create_dir_all(&titan_root).unwrap();
        let tool = |cx: &mut TestAppContext, name: &str, args: Value| {
            let (tx, rx) = std::sync::mpsc::channel();
            let (d, r, n) = (titan_dir.clone(), titan_root.clone(), name.to_string());
            std::thread::spawn(move || {
                let _ = tx.send(crate::swarm::client::call(&d, Some(&r), None, &n, &args));
            });
            wait(cx, || rx.try_recv().ok())
        };
        let list = tool(cx, "peer_list", json!({}));
        assert!(!list.is_error, "{}", list.text);
        assert!(list.text.contains("- workstation: online"), "{}", list.text);
        assert!(
            list.text.contains("accepts agent chats from here"),
            "{}",
            list.text
        );
        assert!(list.text.contains("has this project at"), "{}", list.text);
        // No machine named: sai-rs picks the one that fits.
        let started = tool(
            cx,
            "peer_chat_start",
            json!({"prompt": "say hi", "os": std::env::consts::OS, "effort": "low"}),
        );
        assert!(!started.is_error, "{}", started.text);
        assert!(
            started.text.starts_with("Started on workstation"),
            "{}",
            started.text
        );
        let id = started
            .text
            .split("chat_id ")
            .nth(1)
            .unwrap()
            .split(|c: char| c == ',' || c == '.' || c.is_whitespace())
            .next()
            .unwrap()
            .to_string();
        fx.model.read_with(cx, |m, _| {
            assert_eq!(m.core(&id).unwrap().model.as_deref(), Some("haiku"));
        });
        let working = tool(
            cx,
            "peer_chat_read",
            json!({"machine": "workstation", "chat_id": id}),
        );
        assert!(working.text.starts_with("WORKING"), "{}", working.text);
        assert!(working.text.contains("> say hi"), "{}", working.text);
        let tx = agent.borrow().clone().unwrap();
        tx.try_send(ChatEvent::TextDelta { text: "hi".into() })
            .unwrap();
        cx.run_until_parked();
        // Read while the reply is still streaming…
        let partial = tool(
            cx,
            "peer_chat_read",
            json!({"machine": "workstation", "chat_id": id}),
        );
        assert!(partial.text.starts_with("WORKING"), "{}", partial.text);
        assert!(partial.text.ends_with("hi"), "{}", partial.text);
        // …and its end isn't lost: the reply is read again, whole.
        tx.try_send(ChatEvent::TextDelta { text: "!".into() })
            .unwrap();
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        let done = tool(
            cx,
            "peer_chat_read",
            json!({"machine": "workstation", "chat_id": id, "wait_s": 5}),
        );
        assert!(done.text.starts_with("DONE"), "{}", done.text);
        assert!(done.text.contains("hi!"), "{}", done.text);
        // Only what's new since the last read.
        assert!(!done.text.contains("> say hi"), "{}", done.text);
        // Not a git repo here: no worktree, so no patch.
        let diff = tool(
            cx,
            "peer_diff",
            json!({"machine": "workstation", "chat_id": id}),
        );
        assert!(
            diff.is_error && diff.text.contains("no worktree"),
            "{}",
            diff.text
        );
        let bad = tool(
            cx,
            "peer_chat_read",
            json!({"machine": "nope", "chat_id": id}),
        );
        assert!(
            bad.is_error && bad.text.contains("paired: workstation"),
            "{}",
            bad.text
        );
        fx.stop(cx);
    }

    #[test]
    fn clone_urls_are_checked() {
        // (Tests also accept absolute paths, for local origins.)
        let r = "github.com/darkharasho/sai-rs";
        assert!(clone_url_ok("https://github.com/darkharasho/sai-rs.git", r));
        assert!(clone_url_ok("git@github.com:darkharasho/sai-rs.git", r));
        assert!(clone_url_ok("ssh://git@github.com/darkharasho/sai-rs", r));
        assert!(!clone_url_ok("ext::sh -c touch% /tmp/x", r));
        assert!(!clone_url_ok("file:///etc", r));
        assert!(!clone_url_ok("-uhttps://x", r));
        assert!(!clone_url_ok("https://github.com/x/y z", r));
    }

    #[test]
    fn clone_dest_reuses_or_steps_aside() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        assert_eq!(
            clone_dest(base, "github.com/o/app"),
            (base.join("app"), false)
        );
        std::fs::create_dir_all(base.join("app")).unwrap();
        assert_eq!(
            clone_dest(base, "github.com/o/app"),
            (base.join("app-o"), false)
        );
    }

    /// A git repo at `dir` with one commit; returns `dir`.
    fn origin_repo(dir: &std::path::Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.email", "t@example.com"]);
        git(dir, &["config", "user.name", "t"]);
        git(dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("README.md"), "# demo\n").unwrap();
        git(dir, &["add", "README.md"]);
        git(dir, &["commit", "-q", "-m", "init"]);
        dir.to_path_buf()
    }

    #[gpui::test]
    fn a_missing_project_is_cloned_and_set_up_first(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let clones = fx.desk.with_file_name("clones");
        settings_with(
            &fx,
            "ask",
            &format!("[link]\nclone_dir = {:?}\n", clones.to_str().unwrap()),
            cx,
        );
        let origin = origin_repo(&fx.desk.with_file_name("origin/demo"));
        let wts = fx.desk.with_file_name("worktrees");
        cx.update(|cx| cx.set_global(WorktreesAt(wts.clone())));
        let titan = desktop_peer(&fx, true, cx);
        let r = ask(
            cx,
            &titan,
            ops::AGENT_START,
            json!({
                "repo": "github.com/someone/demo",
                "name": "demo",
                "clone_url": origin.to_str().unwrap(),
                "prompt": "run the tests",
            }),
        )
        .unwrap();
        assert_eq!(r["cloning"], json!(true), "{r}");
        let id = r["chat_id"].as_str().unwrap().to_string();
        let dest = clones.join("demo");
        assert_eq!(r["project"], json!(dest));
        // Scripted agents for whatever project the clone becomes.
        let end = std::time::Instant::now() + T;
        let model = loop {
            cx.run_until_parked();
            let found = cx.update(|cx| {
                Projects::list(cx)
                    .into_iter()
                    .find(|m| m.read(cx).core(&id).is_some())
            });
            if let Some(m) = found {
                break m;
            }
            assert!(std::time::Instant::now() < end, "the chat never started");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let read = ask(cx, &titan, ops::AGENT_READ, json!({"chat_id": id})).unwrap();
        assert_eq!(read["preparing"], Value::Null, "{read}");
        assert!(dest.join("README.md").exists(), "cloned");
        model.read_with(cx, |m, _| {
            let c = m.core(&id).unwrap();
            assert_eq!(c.cwd, wts.join(&id), "in a worktree of the clone");
            let first = c.transcript.items.iter().find_map(|i| match i {
                sai_chat::Item::User(t) => Some(t.clone()),
                _ => None,
            });
            let first = first.expect("the prompt went");
            assert!(
                sai_chat::peer::body(&first).starts_with("Note: this computer had no copy"),
                "{first}"
            );
            assert!(first.ends_with("run the tests"), "{first}");
        });
        titan.close();
        fx.stop(cx);
        let _ = chat_worktree::remove_worktree(&dest, &wts.join(&id));
    }

    #[gpui::test]
    fn a_failed_clone_is_reported(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let clones = fx.desk.with_file_name("clones");
        settings_with(
            &fx,
            "ask",
            &format!("[link]\nclone_dir = {:?}\n", clones.to_str().unwrap()),
            cx,
        );
        let titan = desktop_peer(&fx, true, cx);
        let gone = fx.desk.with_file_name("no-such-origin");
        let r = ask(
            cx,
            &titan,
            ops::AGENT_START,
            json!({
                "repo": "github.com/someone/demo",
                "clone_url": gone.to_str().unwrap(),
                "prompt": "hi",
            }),
        )
        .unwrap();
        let id = r["chat_id"].as_str().unwrap().to_string();
        let end = std::time::Instant::now() + T;
        let err = loop {
            let read = ask(cx, &titan, ops::AGENT_READ, json!({"chat_id": id})).unwrap();
            if let Some(e) = read["error"].as_str() {
                break e.to_string();
            }
            assert!(std::time::Instant::now() < end, "no error came: {read}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(err.contains("couldn't clone"), "{err}");
        assert!(!clones.join("demo").exists(), "no half clone left");
        titan.close();
        fx.stop(cx);
    }

    /// The subagent loop across machines: titan sends a job based on a
    /// commit it never pushed; the peer's worktree has it; what the peer's
    /// agent leaves comes back as a commit in a local branch, and the
    /// asking chat is told.
    #[gpui::test]
    fn peer_work_comes_back_as_a_branch_and_a_message(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, "bypass", cx);
        let base = fx.desk.parent().unwrap().to_path_buf();
        // A shared origin; this desktop's project and titan's are clones.
        let origin = origin_repo(&base.join("origin").join("app"));
        git(
            &base,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                fx.root.to_str().unwrap(),
            ],
        );
        let titan_root = base.join("titan-src").join("app");
        git(
            &base,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                titan_root.to_str().unwrap(),
            ],
        );
        for r in [&fx.root, &titan_root] {
            git(r, &["config", "core.autocrlf", "false"]);
            git(r, &["config", "user.email", "t@example.com"]);
            git(r, &["config", "user.name", "t"]);
            git(r, &["config", "commit.gpgsign", "false"]);
        }
        // The asking chat works in its own worktree, with a commit neither
        // origin nor the project's checkout has.
        let titan_wt = base.join("titan-wt");
        let wt_arg = titan_wt.to_str().unwrap();
        git(
            &titan_root,
            &["worktree", "add", "-q", "-b", "sai/asking", wt_arg],
        );
        std::fs::write(titan_wt.join("local.txt"), "only on titan\n").unwrap();
        git(&titan_wt, &["add", "local.txt"]);
        git(&titan_wt, &["commit", "-q", "-m", "unpushed"]);
        let wts = fx.desk.with_file_name("worktrees");
        cx.update(|cx| cx.set_global(WorktreesAt(wts.clone())));
        let agent: Rc<RefCell<Option<async_channel::Sender<ChatEvent>>>> = Rc::default();
        let a = agent.clone();
        fx.model.update(cx, |m, _| {
            m.start_override = Some(Box::new(move || {
                let (tx, rx) = async_channel::unbounded();
                *a.borrow_mut() = Some(tx);
                (
                    Box::new(ScriptedSession::default()) as Box<dyn sai_chat::Session>,
                    rx,
                )
            }));
        });
        let titan = desktop_peer(&fx, true, cx);
        titan.close();
        let titan_dir = fx.desk.with_file_name("dev-titan");
        PairingStore::load(&titan_dir)
            .unwrap()
            .add(fx.desktop.clone())
            .unwrap();
        let (ntx, nrx) = async_channel::unbounded();
        crate::swarm::watch::set_notifier(ntx);
        // Titan's agent hands the job over.
        let (tx, rx) = std::sync::mpsc::channel();
        let (d, r, w) = (titan_dir.clone(), titan_root.clone(), titan_wt.clone());
        std::thread::spawn(move || {
            let asking = crate::swarm::client::Asking {
                chat_id: "asking-chat",
                root: &r,
                cwd: &w,
            };
            let _ = tx.send(crate::swarm::client::call(
                &d,
                Some(&r),
                Some(&asking),
                "peer_chat_start",
                &json!({"prompt": "add c.txt", "machine": "workstation"}),
            ));
        });
        let started = wait(cx, || rx.try_recv().ok());
        assert!(!started.is_error, "{}", started.text);
        assert!(started.text.contains("like a subagent"), "{}", started.text);
        // The job's chat appears in this desktop's model for the project.
        until(cx, |cx| {
            fx.model.read_with(cx, |m, _| m.chat_ids().next().is_some())
        });
        let id = fx
            .model
            .read_with(cx, |m, _| m.chat_ids().next().map(str::to_string))
            .unwrap();
        until(cx, |cx| {
            fx.model
                .read_with(cx, |m, _| m.core(&id).is_some_and(|c| c.transcript.busy))
        });
        let wt = wts.join(&id);
        assert_eq!(
            std::fs::read_to_string(wt.join("local.txt")).unwrap(),
            "only on titan\n",
            "the peer started from titan's unpushed commit"
        );
        // Titan shows it as a running job (once it's looked again: it may
        // have last seen the worktree being made).
        let job = wait(cx, || {
            crate::swarm::watch::jobs()
                .into_iter()
                .find(|j| j.watch.chat_id == id && matches!(j.state, JobState::Working(_)))
        });
        assert_eq!(job.watch.asking_chat, "asking-chat");
        assert_eq!(job.watch.task, "add c.txt");
        // The peer's agent works, leaves its change uncommitted, and ends.
        std::fs::write(wt.join("c.txt"), "from the peer\n").unwrap();
        let tx = agent.borrow().clone().unwrap();
        tx.try_send(ChatEvent::TextDelta {
            text: "Added c.txt.".into(),
        })
        .unwrap();
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        let note = wait(cx, || nrx.try_recv().ok());
        assert_eq!(note.chat_id, "asking-chat");
        assert_eq!(note.project, titan_root);
        assert!(note.text.contains("finished its turn"), "{}", note.text);
        assert!(note.text.contains("Added c.txt."), "{}", note.text);
        wait(cx, || {
            let left = crate::swarm::watch::jobs();
            (!left.iter().any(|j| j.watch.chat_id == id)).then_some(())
        });
        let branch = crate::swarm::watch::local_branch("workstation", &id);
        assert!(note.text.contains(&branch), "{}", note.text);
        // The commit is in titan's repo, on that branch, on top of its own.
        let show = sai_git::command(&titan_root)
            .args(["show", &format!("{branch}:c.txt")])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&show.stdout), "from the peer\n");
        let log = sai_git::command(&titan_root)
            .args(["log", "--format=%s", &branch])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&log.stdout);
        assert!(log.lines().nth(1) == Some("unpushed"), "{log}");
        // A follow-up runs as a job too; stopping it from its row stops
        // the peer's turn and tells the asking chat.
        let (tx, rx) = std::sync::mpsc::channel();
        let (d, r, chat) = (titan_dir.clone(), titan_root.clone(), id.clone());
        std::thread::spawn(move || {
            let asking = crate::swarm::client::Asking {
                chat_id: "asking-chat",
                root: &r,
                cwd: &r,
            };
            let _ = tx.send(crate::swarm::client::call(
                &d,
                Some(&r),
                Some(&asking),
                "peer_chat_send",
                &json!({"machine": "workstation", "chat_id": chat, "message": "now d.txt"}),
            ));
        });
        let sent = wait(cx, || rx.try_recv().ok());
        assert!(!sent.is_error, "{}", sent.text);
        let job = wait(cx, || {
            crate::swarm::watch::jobs()
                .into_iter()
                .find(|j| j.watch.chat_id == id && matches!(j.state, JobState::Working(_)))
        });
        assert_eq!(job.watch.task, "now d.txt");
        // Both messages show there as titan's, not the user's.
        fx.model.read_with(cx, |m, _| {
            let items = &m.core(&id).unwrap().transcript.items;
            let from: Vec<_> = items
                .iter()
                .filter_map(|i| match i {
                    sai_chat::Item::User(t) => sai_chat::peer::parse(t),
                    _ => None,
                })
                .map(|p| (p.machine, p.body))
                .collect();
            assert_eq!(from, [("titan", "add c.txt"), ("titan", "now d.txt")]);
        });
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::swarm::watch::stop(&titan_dir, &job.watch, true));
        });
        assert_eq!(wait(cx, || rx.try_recv().ok()), Ok(()));
        let stopped = fx.model.read_with(cx, |m, _| {
            m.core(&id).is_some_and(|c| c.transcript.stop_requested)
        });
        assert!(stopped, "the peer's turn was interrupted");
        let note = wait(cx, || nrx.try_recv().ok());
        assert!(note.text.contains("The user stopped"), "{}", note.text);
        assert!(
            !crate::swarm::watch::jobs()
                .iter()
                .any(|j| j.watch.chat_id == id)
        );
        let root = fx.root.clone();
        fx.stop(cx);
        let _ = chat_worktree::remove_worktree(&root, &wt);
    }
}
