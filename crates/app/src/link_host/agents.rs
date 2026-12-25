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
use sai_chat::{ApprovalMode, ChatEvent, ProviderKind};
use sai_link::{Peer, PeerKind, proto::ops};
use serde_json::{Value, json};

use super::{
    Reply, Shared, check_work, drop_if_unheld, find_chat, gather, hold_for_work, load_chat,
    mode_arg, needs_kind, pairings, str_arg,
};
use crate::{
    app_settings::AppSettings,
    chat_core::approval_mode,
    chat_worktree,
    project_model::{ProjectModel, Projects},
    swarm::{self, Effort},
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
        ops::PEER_INFO | ops::AGENT_START | ops::AGENT_READ | ops::AGENT_DIFF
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
    if !allowed(peer, cx) {
        let _ = reply.send(Err(refused(peer, cx)));
        return;
    }
    match op {
        ops::AGENT_START => agent_start(st, peer, args, reply, cx),
        ops::AGENT_READ => agent_read(st, args, reply, cx),
        ops::AGENT_DIFF => agent_diff(st, args, reply, cx),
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

fn peer_info(st: &Shared, peer: &Peer, reply: Reply, cx: &mut App) {
    let roots = known_roots(st, cx);
    let accepts = allowed(peer, cx);
    let busy = busy_chats(cx);
    let name = super::meta_name(cx);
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
            })));
        })
        .detach();
}

fn rank(m: ApprovalMode) -> u8 {
    match m {
        ApprovalMode::Ask => 0,
        ApprovalMode::AutoEdits => 1,
        ApprovalMode::Bypass => 2,
    }
}

/// The asking agent's wish, never looser than this desktop's default.
pub(super) fn capped_mode(asked: Option<ApprovalMode>, default: ApprovalMode) -> ApprovalMode {
    match asked {
        Some(a) if rank(a) < rank(default) => a,
        _ => default,
    }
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

fn agent_start(st: &Shared, peer: &Peer, args: Value, reply: Reply, cx: &mut App) {
    let prompt = match str_arg(&args, "prompt") {
        Ok(p) if !p.trim().is_empty() => p,
        _ => {
            let _ = reply.send(Err("missing or bad argument: prompt".into()));
            return;
        }
    };
    let settings = AppSettings::get(cx).chat.clone();
    let provider = match args.get("provider").and_then(Value::as_str) {
        Some(p) => match ProviderKind::from_id(p) {
            Some(k) => k,
            None => {
                let _ = reply.send(Err(format!("unknown provider: {p}")));
                return;
            }
        },
        None => ProviderKind::from_id(&settings.provider).unwrap_or(ProviderKind::Claude),
    };
    let asked = match args.get("approval_mode").and_then(Value::as_str) {
        Some(m) => match mode_arg(m) {
            Ok(m) => Some(m),
            Err(e) => {
                let _ = reply.send(Err(e));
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
    if repo.is_none() && name.is_none() {
        let _ = reply.send(Err("say which project: repo or name".into()));
        return;
    }
    let roots = known_roots(st, cx);
    let origin = format!("{} · agent", peer.name);
    let st = st.clone();
    cx.spawn(async move |cx| {
        let (r, n) = (repo.clone(), name.clone());
        let found = cx
            .background_executor()
            .spawn(async move {
                let root = find_project(&roots, r.as_deref(), n.as_deref())?;
                let canonical = dunce::canonicalize(&root).unwrap_or(root);
                let git = sai_git::repo_root(&canonical).is_some();
                Some((canonical, git))
            })
            .await;
        let Some((root, git)) = found else {
            let what = repo.or(name).unwrap_or_default();
            let _ = reply.send(Err(format!(
                "no project here matches {what}; open it in sai-rs on this computer first"
            )));
            return;
        };
        // Held by this lease while it's set up (a chat with no agent yet
        // would otherwise go at its first change), then by the work hold.
        let (model, id, lease) = cx.update(|cx| {
            let model = Projects::get_or_create(&root, cx);
            let id = model.update(cx, |m, cx| {
                let id = m.new_chat(provider, Some(origin), cx);
                if let Some(c) = m.core_mut(&id) {
                    c.approvals = Some(mode);
                    c.model = model_name;
                }
                id
            });
            let lease = model.read(cx).lease(&id);
            (model, id, lease)
        });
        let mut branch = None;
        if git {
            let (r, i) = (root.clone(), id.clone());
            let at = cx.update(|cx| worktree_at(&id, cx));
            let prepared = cx
                .background_executor()
                .spawn(async move { chat_worktree::prepare(&r, &i, at.as_deref()) })
                .await;
            match prepared {
                Ok(p) => {
                    branch = Some(p.branch.clone());
                    cx.update(|cx| {
                        model.update(cx, |m, cx| {
                            if let Some(c) = m.core_mut(&id) {
                                c.cwd = p.cwd.clone();
                            }
                            m.ensure_log(&id, cx);
                            m.push(
                                &id,
                                ChatEvent::Worktree {
                                    path: p.path,
                                    branch: p.branch,
                                },
                                cx,
                            );
                        })
                    });
                }
                Err(e) => {
                    // Never fall back to the owner's checkout.
                    drop(lease);
                    cx.update(|cx| drop_if_unheld(&model, &id, cx));
                    let _ = reply.send(Err(format!("couldn't make a worktree for the chat: {e}")));
                    return;
                }
            }
        }
        let sent = cx.update(|cx| {
            let r = model.update(cx, |m, cx| m.send(&id, prompt, None, cx));
            hold_for_work(&st, &model, &id, cx);
            drop(lease);
            check_work(&st, &id, cx);
            r
        });
        let _ = reply.send(sent.map(|()| {
            json!({
                "chat_id": id,
                "project": root,
                "branch": branch,
                "approval_mode": match mode {
                    ApprovalMode::Ask => "ask",
                    ApprovalMode::AutoEdits => "auto-edits",
                    ApprovalMode::Bypass => "bypass",
                },
            })
        }));
    })
    .detach();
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
    use crate::project_model::test_support::ScriptedSession;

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
        let path = fx._dir.path().join("settings.toml");
        std::fs::write(
            &path,
            format!("[chat]\napprovals = \"{approvals}\"\nauto_title = false\n"),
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
        let branch = r["branch"].as_str().unwrap().to_string();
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
        assert_eq!(items[0], json!({"kind": "user", "value": "add b.txt"}));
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
                let _ = tx.send(crate::swarm::client::call(&d, Some(&r), &n, &args));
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
        tx.try_send(ChatEvent::TextDelta { text: "hi!".into() })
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
}
