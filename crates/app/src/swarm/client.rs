//! The `peer_*` MCP tools: an agent here lists paired computers, starts
//! chats on them (named, or picked from what the job needs), reads them,
//! sends follow-ups, stops them and takes their work back as a patch.
//!
//! Everything here blocks (connecting, waiting for a turn), so the app runs
//! each call on its own thread. Connections are kept and reused.

use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use sai_bridge::ToolResult;
use sai_chat::{ApprovalState, Item, ToolStatus};
use sai_link::{
    LinkClient, Pairing, PairingStore, PeerKind,
    proto::{features, ops},
};
use serde_json::{Value, json};

use super::{Candidate, Effort, Facts, Needs, normalize_os, normalize_remote, origin_url, pick};

/// How long a quick request may take.
const QUICK: Duration = Duration::from_secs(15);
/// `agent.start` makes a worktree before it answers.
pub(super) const START: Duration = Duration::from_secs(90);
/// Longest `peer_chat_read` wait.
const WAIT_MAX: u64 = 600;
const POLL: Duration = Duration::from_secs(2);
/// Most text one read returns; the end is kept.
const TEXT_MAX: usize = 60_000;
/// Tool output shown per tool call in a read.
const TOOL_OUT: usize = 400;

/// Most read positions kept in `peer-cursors.json`.
const CURSORS_MAX: usize = 200;

/// Open connections to paired computers, and how far each chat was read.
#[derive(Default)]
struct Pool {
    clients: Mutex<HashMap<[u8; 32], Arc<LinkClient>>>,
    /// Serializes `peer-cursors.json` reads and writes.
    cursors: Mutex<()>,
}

/// How far a chat on `machine` was read, kept in the link folder so it
/// survives a restart (a resumed chat reads on from where it was).
fn cursor_get(dir: &Path, machine: &str, chat: &str) -> u64 {
    let _g = lock(&pool().cursors);
    read_cursors(dir)
        .into_iter()
        .find(|(m, c, _)| m == machine && c == chat)
        .map_or(0, |(_, _, n)| n)
}

fn cursor_set(dir: &Path, machine: &str, chat: &str, at: u64) {
    let _g = lock(&pool().cursors);
    let mut all = read_cursors(dir);
    all.retain(|(m, c, _)| !(m == machine && c == chat));
    // Newest first; the oldest fall off.
    all.insert(0, (machine.to_string(), chat.to_string(), at));
    all.truncate(CURSORS_MAX);
    if let Ok(b) = serde_json::to_vec(&all) {
        let _ = sai_settings::write_atomic(&dir.join("peer-cursors.json"), &b);
    }
}

fn read_cursors(dir: &Path) -> Vec<(String, String, u64)> {
    std::fs::read(dir.join("peer-cursors.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(Pool::default)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Paired computers (desktop pairings; the pairing is mutual).
pub(super) fn desktops(dir: &Path) -> Vec<Pairing> {
    PairingStore::load(dir)
        .map(|s| {
            s.list()
                .iter()
                .filter(|p| p.kind == PeerKind::Desktop)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn client(dir: &Path, p: &Pairing) -> Result<Arc<LinkClient>, String> {
    let cached = lock(&pool().clients).get(&p.public).cloned();
    if let Some(c) = cached {
        if c.is_refused() {
            c.retry();
        }
        if c.is_connected() || c.wait_connected(Duration::from_secs(3)) {
            return Ok(c);
        }
        return Err(format!("{} is offline", p.name));
    }
    let c = LinkClient::connect(dir.to_path_buf(), p.clone())
        .map(Arc::new)
        .map_err(|e| format!("{} is offline ({e})", p.name))?;
    lock(&pool().clients).insert(p.public, c.clone());
    Ok(c)
}

pub(super) fn find<'a>(all: &'a [Pairing], name: &str) -> Result<&'a Pairing, String> {
    let n = name.trim().to_lowercase();
    all.iter()
        .find(|p| p.name.to_lowercase() == n)
        .or_else(|| {
            all.iter()
                .find(|p| sai_link::DesktopId::of(&p.public).0.starts_with(&n) && n.len() >= 4)
        })
        .ok_or_else(|| {
            let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
            if names.is_empty() {
                "no computers are paired: pair one in Settings › Devices › Pair a computer".into()
            } else {
                format!(
                    "no paired computer is called {name}; paired: {}",
                    names.join(", ")
                )
            }
        })
}

/// What one computer said about itself, or why it couldn't.
#[derive(Clone)]
pub(super) struct Probe {
    pairing: Pairing,
    info: Result<Value, String>,
    /// It clones projects it doesn't have.
    clones: bool,
}

fn probe(dir: &Path, p: &Pairing) -> (Result<Value, String>, bool) {
    let c = match client(dir, p) {
        Ok(c) => c,
        Err(e) => return (Err(e), false),
    };
    let features = c.host_info().features;
    if !features.iter().any(|f| f == features::AGENTS) {
        return (
            Err(format!("{} runs an older sai-rs without swarm", p.name)),
            false,
        );
    }
    let clones = features.iter().any(|f| f == features::AGENT_CLONE);
    (c.request(ops::PEER_INFO, json!({}), QUICK), clones)
}

/// Ask every paired computer at once.
pub(super) fn probe_all(dir: &Path) -> Vec<Probe> {
    let handles: Vec<_> = desktops(dir)
        .into_iter()
        .map(|p| {
            let dir = dir.to_path_buf();
            std::thread::spawn(move || {
                let (info, clones) = probe(&dir, &p);
                Probe {
                    pairing: p,
                    info,
                    clones,
                }
            })
        })
        .collect();
    handles.into_iter().filter_map(|h| h.join().ok()).collect()
}

/// What a paired computer runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Runs {
    pub public: [u8; 32],
    pub version: String,
    /// It updates when asked ([`update`]).
    pub updates: bool,
}

/// The version on every paired computer that's online.
pub fn versions(dir: &Path) -> Vec<Runs> {
    let handles: Vec<_> = desktops(dir)
        .into_iter()
        .map(|p| {
            let dir = dir.to_path_buf();
            std::thread::spawn(move || {
                let info = client(&dir, &p).ok()?.host_info();
                Some(Runs {
                    public: p.public,
                    version: info.app_version,
                    updates: info.features.iter().any(|f| f == features::PEER_UPDATE),
                })
            })
        })
        .collect();
    handles
        .into_iter()
        .filter_map(|h| h.join().ok().flatten())
        .collect()
}

/// It looks for the release before it answers.
const ASK_UPDATE: Duration = Duration::from_secs(60);
/// Longest wait for a computer to come back on its new version.
const UPDATE_MAX: Duration = Duration::from_secs(15 * 60);

/// Ask a paired computer to update, and wait until it's back on the new
/// version, which is returned (`None`: it had the newest already).
/// `installing` hears the version once it's on its way in.
pub fn update(
    dir: &Path,
    public: &[u8; 32],
    installing: impl Fn(String),
) -> Result<Option<String>, String> {
    let all = desktops(dir);
    let p = all
        .iter()
        .find(|p| p.public == *public)
        .ok_or("it isn't paired any more")?;
    let c = client(dir, p)?;
    let before = c.host_info().app_version;
    let r = c.request(ops::PEER_UPDATE, json!({}), ASK_UPDATE)?;
    let Some(version) = r.get("version").and_then(Value::as_str) else {
        return Ok(None);
    };
    installing(version.to_string());
    let end = Instant::now() + UPDATE_MAX;
    let mut online = true;
    while Instant::now() < end {
        std::thread::sleep(POLL);
        // Gone while it restarts.
        let Ok(c) = client(dir, p) else {
            online = false;
            continue;
        };
        online = true;
        let now = c.host_info().app_version;
        if now != before {
            return Ok(Some(now));
        }
        if let Ok(info) = c.request(ops::PEER_INFO, json!({}), QUICK)
            && let Some(e) = info.get("update_error").and_then(Value::as_str)
        {
            return Err(format!("{}: {e}", p.name));
        }
    }
    Err(if online {
        format!(
            "{} has {version} but is busy; it restarts when it's done",
            p.name
        )
    } else {
        format!("{} went offline to update and isn't back", p.name)
    })
}

/// The project here, as other machines find it.
pub(super) struct Project {
    repo: Option<String>,
    name: Option<String>,
    /// `origin` as configured here: what a machine without the project
    /// clones (https or ssh only).
    clone_url: Option<String>,
}

impl Project {
    pub(super) fn of(root: Option<&Path>) -> Project {
        let url = root.and_then(origin_url);
        let repo = url.as_deref().and_then(normalize_remote);
        let clone_url = url.filter(|u| {
            repo.is_some()
                && (u.starts_with("https://")
                    || u.starts_with("ssh://")
                    || (!u.contains("://") && u.contains('@')))
        });
        Project {
            repo,
            name: root
                .and_then(|r| r.file_name())
                .map(|n| n.to_string_lossy().into_owned()),
            clone_url,
        }
    }

    /// Where `info`'s machine keeps it, if it has it.
    fn there(&self, info: &Value) -> Option<String> {
        let list = info.get("projects")?.as_array()?;
        let by = |key: &str, want: &str| {
            list.iter().find(|p| {
                p.get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|v| v.eq_ignore_ascii_case(want))
            })
        };
        let hit = match (&self.repo, &self.name) {
            (Some(r), _) => by("repo", r),
            (None, Some(n)) => by("name", n),
            _ => None,
        }?;
        hit.get("root").and_then(Value::as_str).map(str::to_string)
    }
}

pub(super) fn candidate(p: &Probe, project: &Project) -> Candidate {
    let info = p.info.as_ref().ok();
    let has_project = info.is_some_and(|i| project.there(i).is_some());
    let facts = info
        .and_then(|i| serde_json::from_value::<Facts>(i.clone()).ok())
        .unwrap_or_default();
    Candidate {
        name: p.pairing.name.clone(),
        online: info.is_some(),
        accepts: info
            .and_then(|i| i.get("accepts_agents"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        has_project,
        can_clone: !has_project && p.clones && project.clone_url.is_some(),
        busy: info
            .and_then(|i| i.get("busy"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32,
        facts,
    }
}

fn gb(mb: u64) -> String {
    if mb == 0 {
        "? GB".into()
    } else {
        format!("{} GB", (mb + 512) / 1024)
    }
}

fn describe(p: &Probe, project: &Project) -> String {
    let name = &p.pairing.name;
    match &p.info {
        Err(e) => format!("- {name}: {e}"),
        Ok(i) => {
            let c = candidate(p, project);
            let f = &c.facts;
            let here = match project.there(i) {
                Some(root) => format!("has this project at {root}"),
                None if c.can_clone => {
                    "no clone of this project yet (it clones and sets it up when given work)".into()
                }
                None => "no clone of this project".into(),
            };
            format!(
                "- {name}: online · {} {} · {} cores · {} · providers: {} · {} chat(s) working · {} · {}",
                f.os,
                f.arch,
                f.cpus,
                gb(f.memory_mb),
                if f.providers.is_empty() {
                    "none".into()
                } else {
                    f.providers.join(", ")
                },
                c.busy,
                if c.accepts {
                    "accepts agent chats from here"
                } else {
                    "doesn't accept agent chats from here (its owner can allow it in Settings › Devices)"
                },
                here
            )
        }
    }
}

fn arg<'a>(args: &'a Value, k: &str) -> Option<&'a str> {
    args.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

fn need<'a>(args: &'a Value, k: &str) -> Result<&'a str, String> {
    arg(args, k).ok_or_else(|| format!("missing `{k}`"))
}

/// The chat that called a tool, which hears back when peer work ends.
pub struct Asking<'a> {
    pub chat_id: &'a str,
    /// Its project.
    pub root: &'a Path,
    /// Where it works: its own worktree, or `root`.
    pub cwd: &'a Path,
}

/// The checkout a job starts from and a peer's change is applied to: the
/// chat's own (the project's may be on another commit).
fn checkout<'a>(root: Option<&'a Path>, asking: Option<&Asking<'a>>) -> Option<&'a Path> {
    asking.map(|a| a.cwd).filter(|p| p.is_dir()).or(root)
}

/// Run one `peer_*` tool. `dir` is the link folder (identity and
/// pairings); `root` the calling chat's project.
pub fn call(
    dir: &Path,
    root: Option<&Path>,
    asking: Option<&Asking>,
    name: &str,
    args: &Value,
) -> ToolResult {
    let r = match name {
        "peer_list" => list(dir, root),
        "peer_chat_start" => start(dir, root, asking, args),
        "peer_chat_read" => read(dir, args),
        "peer_chat_send" => send(dir, asking, args),
        "peer_chat_stop" => stop(dir, args),
        "peer_diff" => diff(dir, checkout(root, asking), args),
        _ => Err(format!("unknown tool: {name}")),
    };
    match r {
        Ok(t) => ToolResult::ok(t),
        Err(e) => ToolResult::err(e),
    }
}

fn list(dir: &Path, root: Option<&Path>) -> Result<String, String> {
    let project = Project::of(root);
    let probes = probe_all(dir);
    if probes.is_empty() {
        return Err(
            "no computers are paired: pair one in Settings › Devices › Pair a computer".into(),
        );
    }
    let mut out = String::from("Paired computers:\n");
    for p in &probes {
        out.push_str(&describe(p, &project));
        out.push('\n');
    }
    out.push_str(
        "\nStart work on one with peer_chat_start (give `machine`, or leave it out and give `os`/`effort`/`provider` to let sai-rs pick).",
    );
    Ok(out)
}

fn start(
    dir: &Path,
    root: Option<&Path>,
    asking: Option<&Asking>,
    args: &Value,
) -> Result<String, String> {
    let prompt = need(args, "prompt")?;
    let project = Project::of(root);
    if project.repo.is_none() && project.name.is_none() {
        return Err("this chat has no project to send".into());
    }
    let effort = match arg(args, "effort") {
        Some(e) => {
            Effort::parse(e).ok_or_else(|| format!("unknown effort: {e} (low, medium, high)"))?
        }
        None => Effort::Medium,
    };
    let all = desktops(dir);
    let target = match arg(args, "machine") {
        Some(m) => find(&all, m)?.clone(),
        None => {
            let probes = probe_all(dir);
            let cands: Vec<Candidate> = probes.iter().map(|p| candidate(p, &project)).collect();
            let needs = Needs {
                os: arg(args, "os").map(normalize_os),
                provider: arg(args, "provider").map(str::to_string),
                effort,
                min_memory_mb: args
                    .get("min_memory_gb")
                    .and_then(Value::as_f64)
                    .map(|g| (g * 1024.0) as u64),
            };
            let i = pick(&cands, &needs)?;
            probes[i].pairing.clone()
        }
    };
    let c = client(dir, &target)?;
    let mut req = json!({
        "prompt": prompt,
        "repo": project.repo,
        "name": project.name,
        "clone_url": project.clone_url,
        "effort": match effort {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
        },
    });
    for k in ["provider", "model", "approval_mode"] {
        if let Some(v) = arg(args, k) {
            req[k] = json!(v);
        }
    }
    // The commit to start from (default HEAD), with what origin lacks.
    let bundles = c
        .host_info()
        .features
        .iter()
        .any(|f| f == features::AGENT_BUNDLE);
    let mut note = None;
    if let (true, Some(from)) = (bundles, checkout(root, asking))
        && sai_git::repo_root(from).is_some()
    {
        let (base, n) = super::watch::outgoing_base(from, arg(args, "base").unwrap_or("HEAD"))?;
        req["base"] = base;
        note = n;
    }
    let r = c.request(ops::AGENT_START, req, START)?;
    let id = r.get("chat_id").and_then(Value::as_str).unwrap_or_default();
    let os = c.host_info().os;
    cursor_set(dir, &target.name, id, 0);
    let mut out = format!("Started on {} ({os}): chat_id {id}", target.name);
    if let Some(b) = r.get("branch").and_then(Value::as_str) {
        out.push_str(&format!(", in its own worktree on branch {b}"));
    }
    if r.get("cloning").and_then(Value::as_bool).unwrap_or(false) {
        out.push_str(
            ". It had no copy of this project, so it is cloning it now; its agent sets the project up (toolchains, dependencies, a first build) before the task",
        );
    } else if r.get("preparing").and_then(Value::as_bool).unwrap_or(false) {
        out.push_str(", in its own worktree (being made)");
    }
    if let Some(m) = r.get("approval_mode").and_then(Value::as_str) {
        out.push_str(&format!(", approvals: {m}"));
    }
    if let Some(a) = asking {
        super::watch::arm(
            dir,
            super::watch::Watch {
                machine: target.name.clone(),
                chat_id: id.to_string(),
                asking_chat: a.chat_id.to_string(),
                root: a.root.to_path_buf(),
                from: 0,
                task: super::watch::task_line(prompt),
                started: sai_chat::log::now_secs(),
            },
        );
        out.push_str(&format!(
            ".\nIt runs in the background like a subagent: when its turn ends you get a message in this chat with its final report, and its commits land in the local branch `{}`. Don't poll; carry on with other work.",
            super::watch::local_branch(&target.name, id)
        ));
    } else {
        out.push_str(&format!(
            ".\nFollow it with peer_chat_read {{\"machine\": \"{}\", \"chat_id\": \"{id}\", \"wait_s\": 300}}; when it's done, peer_diff brings its changes here.",
            target.name
        ));
    }
    if let Some(n) = note {
        out.push_str(&format!("\n{n}"));
    }
    Ok(out)
}

pub(super) fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let tail: String = s
        .chars()
        .rev()
        .take(n)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…{tail}")
}

/// Transcript items as text for the asking agent.
fn render(items: &[Item]) -> String {
    let mut out = String::new();
    for it in items {
        let line = match it {
            Item::User(t) => format!("> {}", sai_chat::peer::body(t)),
            Item::Assistant(t) => t.clone(),
            Item::Thinking(_) => continue,
            Item::Tool {
                name,
                output,
                status,
                ..
            } => {
                let out = output.trim();
                if out.is_empty() {
                    format!("[tool {name}: {status:?}]")
                } else {
                    format!("[tool {name}: {status:?}] {}", clip(out, TOOL_OUT))
                }
            }
            Item::Approval { title, state, .. } => match state {
                ApprovalState::Pending => format!("[waiting for approval: {title}]"),
                s => format!("[approval {title}: {s:?}]"),
            },
            Item::Question {
                questions, answers, ..
            } => {
                let q: Vec<&str> = questions.iter().map(|q| q.question.as_str()).collect();
                match answers {
                    None => format!("[question waiting: {}]", q.join(" / ")),
                    Some(a) => format!("[question: {} → {}]", q.join(" / "), a.join(" / ")),
                }
            }
            Item::Notice(t) => format!("[{t}]"),
            Item::Error(t) => format!("[error: {t}]"),
        };
        out.push_str(&line);
        out.push_str("\n\n");
    }
    out
}

/// A chat's items from `start` on, and what it's doing.
pub(super) struct Snap {
    pub(super) items: Vec<Item>,
    pub(super) total: u64,
    pub(super) busy: bool,
    pub(super) needs: Option<String>,
    pub(super) preparing: Option<String>,
    pub(super) error: Option<String>,
    /// Its computer restarted mid-turn and it isn't carrying on.
    pub(super) interrupted: bool,
}

/// Every item from `start`, page by page. A chat reloaded from its log can
/// have fewer items than were read before (`start` past the end): then the
/// last item is read again, so its final message isn't missed.
pub(super) fn fetch(c: &LinkClient, id: &str, start: u64) -> Result<Snap, String> {
    let mut from = start;
    let mut items = Vec::new();
    let mut rewound = false;
    loop {
        let r = c.request(
            ops::AGENT_READ,
            json!({ "chat_id": id, "from": from }),
            QUICK,
        )?;
        let total = r.get("total").and_then(Value::as_u64).unwrap_or(0);
        let text = |k: &str| r.get(k).and_then(Value::as_str).map(str::to_string);
        if text("preparing").is_none() && text("error").is_none() && from > total && !rewound {
            rewound = true;
            from = total.saturating_sub(1);
            continue;
        }
        let got: Vec<Item> = r
            .get("items")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        items.extend(got);
        let next = r.get("next").and_then(Value::as_u64).unwrap_or(total);
        if next < total && next > from {
            from = next;
            continue; // More pages.
        }
        return Ok(Snap {
            items,
            total,
            busy: r.get("busy").and_then(Value::as_bool).unwrap_or(false),
            needs: text("needs"),
            preparing: text("preparing"),
            error: text("error"),
            interrupted: r
                .get("interrupted")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
}

fn read(dir: &Path, args: &Value) -> Result<String, String> {
    let machine = need(args, "machine")?;
    let id = need(args, "chat_id")?;
    let wait = args
        .get("wait_s")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(WAIT_MAX);
    let all = desktops(dir);
    let p = find(&all, machine)?.clone();
    let c = client(dir, &p)?;
    let start = cursor_get(dir, &p.name, id);
    let end = Instant::now() + Duration::from_secs(wait);
    let snap = loop {
        let snap = fetch(&c, id, start)?;
        if let Some(e) = &snap.error {
            return Err(format!(
                "FAILED: the chat on {} couldn't start: {e}",
                p.name
            ));
        }
        let waiting = snap.busy || snap.preparing.is_some();
        if !waiting || snap.needs.is_some() || Instant::now() >= end {
            if let Some(stage) = &snap.preparing {
                return Ok(format!(
                    "PREPARING: {} is {stage}; the chat starts when that's done. Read again (with wait_s) to follow it.",
                    p.name
                ));
            }
            break snap;
        }
        std::thread::sleep(POLL);
    };
    // Mid-turn the last item may still change (a reply streaming, a tool
    // running): read it again next time.
    let open = snap.busy
        && matches!(
            snap.items.last(),
            Some(Item::Assistant(_) | Item::Thinking(_))
                | Some(Item::Tool {
                    status: ToolStatus::Running,
                    ..
                })
        );
    let next = if open {
        snap.total.saturating_sub(1)
    } else {
        snap.total
    };
    cursor_set(dir, &p.name, id, next);
    let (items, busy, needs) = (snap.items, snap.busy, snap.needs);
    let status = match (&needs, busy) {
        (Some(n), _) => format!(
            "WAITING: the chat on {} needs an {n}; its owner answers it there (on that desktop or a paired phone), not you.",
            p.name
        ),
        (None, true) => format!("WORKING: the chat on {} is still running.", p.name),
        (None, false) if snap.interrupted => format!(
            "INTERRUPTED: {} restarted while the chat was working, and it isn't carrying on. peer_chat_send it a message to continue.",
            p.name
        ),
        (None, false) => format!("DONE: the chat on {} finished its turn.", p.name),
    };
    let text = render(&items);
    let text = if text.trim().is_empty() {
        "(nothing new)".to_string()
    } else {
        clip(text.trim_end(), TEXT_MAX)
    };
    Ok(format!("{status}\n\n{text}"))
}

fn send(dir: &Path, asking: Option<&Asking>, args: &Value) -> Result<String, String> {
    let all = desktops(dir);
    let p = find(&all, need(args, "machine")?)?.clone();
    let id = need(args, "chat_id")?;
    let text = need(args, "message")?;
    let c = client(dir, &p)?;
    // Where this turn's items will start, for the report.
    let from = c
        .request(
            ops::AGENT_READ,
            json!({ "chat_id": id, "from": u64::MAX }),
            QUICK,
        )
        .ok()
        .and_then(|r| r.get("total").and_then(Value::as_u64))
        .unwrap_or(0);
    let r = c.request(
        ops::CHAT_SEND,
        // Shown there as this computer's, not its user's.
        json!({ "chat_id": id, "text": text, "agent": true }),
        QUICK,
    )?;
    let queued = r.get("queued").and_then(Value::as_bool).unwrap_or(false);
    let mut out = if queued {
        format!("Queued on {}: it goes once the running turn ends.", p.name)
    } else {
        format!("Sent to {}.", p.name)
    };
    if let Some(a) = asking {
        super::watch::arm(
            dir,
            super::watch::Watch {
                machine: p.name.clone(),
                chat_id: id.to_string(),
                asking_chat: a.chat_id.to_string(),
                root: a.root.to_path_buf(),
                from,
                task: super::watch::task_line(text),
                started: sai_chat::log::now_secs(),
            },
        );
        out.push_str(" You'll get a message here when it's done.");
    }
    Ok(out)
}

fn stop(dir: &Path, args: &Value) -> Result<String, String> {
    let all = desktops(dir);
    let p = find(&all, need(args, "machine")?)?.clone();
    let id = need(args, "chat_id")?;
    client(dir, &p)?.request(ops::CHAT_INTERRUPT, json!({ "chat_id": id }), QUICK)?;
    super::watch::disarm(dir, &p.name, id);
    Ok(format!("Stopped the running turn on {}.", p.name))
}

/// Stop the running turn of a peer chat.
pub(super) fn interrupt(dir: &Path, machine: &str, id: &str) -> Result<(), String> {
    let all = desktops(dir);
    let p = find(&all, machine)?;
    client(dir, p)?
        .request(ops::CHAT_INTERRUPT, json!({ "chat_id": id }), QUICK)
        .map(|_| ())
}

/// A peer chat's items from `start` on (for its transcript tab).
pub(super) fn snapshot(dir: &Path, machine: &str, id: &str, start: u64) -> Result<Snap, String> {
    let all = desktops(dir);
    let p = find(&all, machine)?;
    fetch(&*client(dir, p)?, id, start)
}

fn apply(root: &Path, patch: &str) -> Result<(), String> {
    let mut child = sai_git::command(root)
        .args(["apply", "--whitespace=nowarn", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut si) = child.stdin.take() {
        si.write_all(patch.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn diff(dir: &Path, root: Option<&Path>, args: &Value) -> Result<String, String> {
    let all = desktops(dir);
    let p = find(&all, need(args, "machine")?)?.clone();
    let id = need(args, "chat_id")?;
    let r = client(dir, &p)?.request(ops::AGENT_DIFF, json!({ "chat_id": id }), START)?;
    let patch = r.get("patch").and_then(Value::as_str).unwrap_or_default();
    let branch = r.get("branch").and_then(Value::as_str).unwrap_or("?");
    if patch.trim().is_empty() {
        return Ok(format!("No changes on {} yet (branch {branch}).", p.name));
    }
    if r.get("truncated").and_then(Value::as_bool).unwrap_or(false) {
        return Err(format!(
            "the change on {} is over 4 MiB, too big to bring back as a patch; push branch {branch} from there instead",
            p.name
        ));
    }
    let files = patch
        .lines()
        .filter(|l| l.starts_with("diff --git "))
        .count();
    if args.get("apply").and_then(Value::as_bool).unwrap_or(false) {
        let root: PathBuf = root
            .ok_or("this chat has no project to apply it to")?
            .into();
        apply(&root, patch).map_err(|e| format!("git apply failed: {e}"))?;
        return Ok(format!(
            "Applied {files} file(s) from {} (branch {branch}) to {} (uncommitted).",
            p.name,
            root.display()
        ));
    }
    Ok(format!(
        "{files} file(s) changed on {} (branch {branch}). Pass apply: true to apply it here, or apply it yourself.\n\n{patch}",
        p.name
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_found_by_repo_then_name() {
        let info = json!({ "projects": [
            { "root": "/a/one", "name": "one", "repo": "github.com/x/one" },
            { "root": "/a/two", "name": "Two", "repo": null },
        ]});
        let p = Project {
            repo: Some("github.com/x/one".into()),
            name: Some("zzz".into()),
            clone_url: None,
        };
        assert_eq!(p.there(&info).as_deref(), Some("/a/one"));
        let p = Project {
            repo: None,
            name: Some("two".into()),
            clone_url: None,
        };
        assert_eq!(p.there(&info).as_deref(), Some("/a/two"));
        // A repo that isn't there doesn't fall back to a same-named folder.
        let p = Project {
            repo: Some("github.com/x/two".into()),
            name: Some("two".into()),
            clone_url: None,
        };
        assert_eq!(p.there(&info), None);
    }

    #[test]
    fn render_reads_like_a_transcript() {
        let items = vec![
            Item::User("build it".into()),
            Item::Thinking("hmm".into()),
            Item::Assistant("Done.".into()),
            Item::Approval {
                id: "1".into(),
                title: "Run cargo".into(),
                detail: String::new(),
                state: ApprovalState::Pending,
            },
        ];
        let t = render(&items);
        assert!(t.contains("> build it"));
        assert!(!t.contains("hmm"));
        assert!(t.contains("Done."));
        assert!(t.contains("[waiting for approval: Run cargo]"));
    }

    #[test]
    fn clip_keeps_the_end() {
        assert_eq!(clip("abcdef", 3), "…def");
        assert_eq!(clip("abc", 3), "abc");
    }

    #[test]
    fn read_positions_survive_and_stay_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        assert_eq!(cursor_get(d, "venus", "c1"), 0);
        cursor_set(d, "venus", "c1", 12);
        cursor_set(d, "titan", "c1", 3);
        assert_eq!(cursor_get(d, "venus", "c1"), 12);
        assert_eq!(cursor_get(d, "titan", "c1"), 3);
        for i in 0..(CURSORS_MAX + 10) {
            cursor_set(d, "venus", &format!("x{i}"), 1);
        }
        assert_eq!(read_cursors(d).len(), CURSORS_MAX);
        assert_eq!(cursor_get(d, "venus", "c1"), 0, "the oldest fell off");
    }

    fn probe(name: &str, os: &str, accepts: bool, projects: serde_json::Value) -> Probe {
        Probe {
            pairing: Pairing {
                name: name.into(),
                public: [name.len() as u8; 32],
                kind: PeerKind::Desktop,
                added: 1,
                last_seen: None,
                relay: None,
                lan_addr: None,
                may_open_workspaces: false,
                may_start_agent_chats: false,
            },
            info: Ok(json!({
                "os": os, "arch": "x86_64", "cpus": 16, "memory_mb": 16384,
                "providers": ["claude"], "busy": 0, "accepts_agents": accepts,
                "projects": projects,
            })),
            clones: true,
        }
    }

    #[test]
    fn the_swarm_block_lists_who_can_take_work() {
        use super::super::presence::block_from;
        let proj = Project {
            repo: Some("github.com/x/app".into()),
            name: Some("app".into()),
            clone_url: Some("https://github.com/x/app.git".into()),
        };
        let has = json!([{ "root": "/src/app", "name": "app", "repo": "github.com/x/app" }]);
        let seen = vec![
            probe("venus", "linux", true, has),
            probe("titan", "windows", true, json!([])),
            probe("shut", "linux", false, json!([])),
        ];
        let b = block_from("prefer", &proj, &seen).unwrap();
        assert!(
            b.contains("- venus: linux x86_64, 16 cores, 16 GB, claude; has this project"),
            "{b}"
        );
        assert!(b.contains("- titan: windows x86_64"), "{b}");
        assert!(b.contains("would clone this project first"), "{b}");
        assert!(!b.contains("shut"), "doesn't accept agents: {b}");
        assert!(b.contains("Use them by default"), "{b}");
        let s = block_from("suggest", &proj, &seen).unwrap();
        assert!(
            s.contains("you can dispatch") && !s.contains("by default"),
            "{s}"
        );
        assert!(block_from("off", &proj, &seen).is_none());
        // Nobody who can take it: no block at all.
        assert!(block_from("prefer", &proj, &seen[2..]).is_none());
    }
}
