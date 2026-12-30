//! Peer chats as subagents. A chat an agent here starts (or follows up)
//! on another computer is watched in the background; when its turn ends,
//! its commits come back as a local branch and the asking chat gets a
//! message with the peer's final report, the way a background subagent's
//! result arrives. No polling for the asking agent.
//!
//! Code goes both ways as git bundles over the link: the asking side's
//! base commit (with whatever it hadn't pushed) out with the job, the
//! peer's commits back. Nothing touches the repository's remote.
//!
//! Watches are kept in `<link dir>/peer-watches.json`, so they carry on
//! after a restart here.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use base64::Engine;
use sai_chat::Item;
use sai_link::proto::{features, ops};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::client::{START, client, clip, desktops, fetch, find};

/// How often a watched chat is looked at.
const EVERY: Duration = if cfg!(test) {
    Duration::from_millis(40)
} else {
    Duration::from_secs(5)
};
/// A computer silent this long shows as out of reach.
const OFFLINE_AFTER: Duration = Duration::from_secs(20);
/// A computer gone this long ends the watch.
const GIVE_UP: Duration = Duration::from_secs(24 * 3600);
/// Largest bundle sent with a job.
const BUNDLE_MAX: usize = 48 << 20;
/// Longest report put into the asking chat.
const REPORT_MAX: usize = 12_000;

/// A peer chat being watched for the chat that asked for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Watch {
    pub machine: String,
    pub chat_id: String,
    /// The chat here that gets the result.
    pub asking_chat: String,
    /// Its project (where the peer's commits are fetched to).
    pub root: PathBuf,
    /// Transcript index the current turn's items start at.
    pub from: u64,
    /// What was asked, in a line (for its row in the UI).
    #[serde(default)]
    pub task: String,
    /// When, in seconds since the Unix epoch; 0 when unknown.
    #[serde(default)]
    pub started: u64,
}

/// The first line of a prompt with something in it, for [`Watch::task`].
pub fn task_line(prompt: &str) -> String {
    prompt
        .lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}

/// What a watched chat is doing.
#[derive(Clone, Debug, PartialEq)]
pub enum JobState {
    /// Not looked at yet.
    Starting,
    /// Its project or worktree is being made ready.
    Preparing(String),
    Working(String),
    /// Its owner has to answer an approval or a question there.
    NeedsOwner(String),
    /// The computer hasn't answered for a while.
    Offline,
}

/// A running watch, as the UI shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub watch: Watch,
    pub state: JobState,
}

static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());
static CHANGED: OnceLock<async_channel::Sender<()>> = OnceLock::new();

/// The jobs running now, oldest first.
pub fn jobs() -> Vec<Job> {
    lock(&JOBS).clone()
}

/// Gets a signal whenever [`jobs`] changes. Set once at start.
pub fn set_changed(tx: async_channel::Sender<()>) {
    let _ = CHANGED.set(tx);
}

fn changed() {
    if let Some(tx) = CHANGED.get() {
        // A full channel already has a signal waiting.
        let _ = tx.try_send(());
    }
}

/// Note what `w` is doing, unless something else watches that chat now.
fn set_state(w: &Watch, generation: u64, state: JobState) {
    {
        let mut all = lock(&JOBS);
        if !current(w, generation) {
            return;
        }
        let Some(j) = all.iter_mut().find(|j| j.watch.key() == w.key()) else {
            return;
        };
        if j.state == state {
            return;
        }
        j.state = state;
    }
    changed();
}

impl Watch {
    fn key(&self) -> (String, String) {
        (self.machine.clone(), self.chat_id.clone())
    }
}

/// A message for a chat here, handed to the UI thread.
pub struct Delivery {
    pub chat_id: String,
    pub project: PathBuf,
    pub text: String,
}

static NOTIFIER: OnceLock<async_channel::Sender<Delivery>> = OnceLock::new();

/// Where deliveries go (the app's UI loop). Set once at start.
pub fn set_notifier(tx: async_channel::Sender<Delivery>) {
    let _ = NOTIFIER.set(tx);
}

fn deliver(w: &Watch, text: String) {
    if let Some(tx) = NOTIFIER.get() {
        let _ = tx.send_blocking(Delivery {
            chat_id: w.asking_chat.clone(),
            project: w.root.clone(),
            text,
        });
    }
}

/// The running watches' generations: arming again replaces a watch.
fn running() -> &'static Mutex<HashMap<(String, String), u64>> {
    static R: OnceLock<Mutex<HashMap<(String, String), u64>>> = OnceLock::new();
    R.get_or_init(Mutex::default)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn file(dir: &Path) -> PathBuf {
    dir.join("peer-watches.json")
}

/// Serializes the watch file.
static FILE: Mutex<()> = Mutex::new(());

fn load(dir: &Path) -> Vec<Watch> {
    std::fs::read(file(dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn store(dir: &Path, all: &[Watch]) {
    let r = if all.is_empty() {
        match std::fs::remove_file(file(dir)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    } else {
        serde_json::to_vec_pretty(all)
            .map_err(std::io::Error::other)
            .and_then(|b| sai_settings::write_atomic(&file(dir), &b))
    };
    if let Err(e) = r {
        eprintln!("sai-rs: peer watches: {e}");
    }
}

/// Watch `w` (replacing any watch of the same peer chat).
pub fn arm(dir: &Path, w: Watch) {
    {
        let _g = lock(&FILE);
        let mut all = load(dir);
        all.retain(|x| x.key() != w.key());
        all.push(w.clone());
        store(dir, &all);
    }
    spawn(dir.to_path_buf(), w);
}

/// Stop watching a peer chat.
pub fn disarm(dir: &Path, machine: &str, chat_id: &str) {
    let key = (machine.to_string(), chat_id.to_string());
    {
        // Same order as `set_state`: jobs, then generations.
        let mut jobs = lock(&JOBS);
        lock(running()).remove(&key);
        jobs.retain(|j| j.watch.key() != key);
    }
    changed();
    let _g = lock(&FILE);
    let mut all = load(dir);
    all.retain(|x| x.key() != key);
    store(dir, &all);
}

/// The user stopped a job from its row. `reachable` is false when its
/// computer is out of reach: then it's only let go of here. The asking
/// chat is told either way, so its agent doesn't wait for a result.
pub fn stop(dir: &Path, w: &Watch, reachable: bool) -> Result<(), String> {
    // Let go first: the watcher would report the stopped turn as finished.
    disarm(dir, &w.machine, &w.chat_id);
    if reachable && let Err(e) = super::client::interrupt(dir, &w.machine, &w.chat_id) {
        arm(dir, w.clone());
        return Err(e);
    }
    let how = if reachable {
        "The user stopped"
    } else {
        "The computer is out of reach and the user stopped waiting for"
    };
    deliver(
        w,
        format!(
            "[sai-rs] {how} the chat on {} (chat_id {}). No result is coming; what it did so far is still on that computer. Don't start it again unless they ask.",
            w.machine, w.chat_id
        ),
    );
    Ok(())
}

/// Pick up the watches the last run left.
pub fn restart(dir: &Path) {
    for w in load(dir) {
        spawn(dir.to_path_buf(), w);
    }
}

/// Never reused, so a watch let go of and armed again can't be mistaken
/// for the old one by its thread.
static NEXT: AtomicU64 = AtomicU64::new(1);

fn spawn(dir: PathBuf, w: Watch) {
    let generation = {
        let mut jobs = lock(&JOBS);
        let g = NEXT.fetch_add(1, Ordering::Relaxed);
        lock(running()).insert(w.key(), g);
        let job = Job {
            watch: w.clone(),
            state: JobState::Starting,
        };
        match jobs.iter_mut().find(|j| j.watch.key() == w.key()) {
            Some(j) => *j = job,
            None => jobs.push(job),
        }
        g
    };
    changed();
    let _ = std::thread::Builder::new()
        .name("peer-watch".into())
        .spawn(move || run(&dir, w, generation));
}

fn current(w: &Watch, generation: u64) -> bool {
    lock(running()).get(&w.key()) == Some(&generation)
}

fn done(dir: &Path, w: &Watch, generation: u64) {
    if current(w, generation) {
        disarm(dir, &w.machine, &w.chat_id);
    }
}

fn run(dir: &Path, w: Watch, generation: u64) {
    let mut told_waiting = false;
    let mut last_seen = Instant::now();
    loop {
        std::thread::sleep(EVERY);
        if !current(&w, generation) {
            return;
        }
        let all = desktops(dir);
        let Ok(p) = find(&all, &w.machine) else {
            done(dir, &w, generation);
            return;
        };
        let snap = client(dir, p).and_then(|c| fetch(&c, &w.chat_id, w.from).map(|s| (c, s)));
        let (c, snap) = match snap {
            Ok(x) => x,
            Err(e) if e.contains("unknown chat") => {
                deliver(
                    &w,
                    format!(
                        "[sai-rs] The chat on {} (chat_id {}) is gone: {e}.",
                        w.machine, w.chat_id
                    ),
                );
                done(dir, &w, generation);
                return;
            }
            Err(_) => {
                if last_seen.elapsed() > GIVE_UP {
                    done(dir, &w, generation);
                    return;
                }
                if last_seen.elapsed() > OFFLINE_AFTER {
                    set_state(&w, generation, JobState::Offline);
                }
                continue;
            }
        };
        last_seen = Instant::now();
        if let Some(e) = &snap.error {
            deliver(
                &w,
                format!(
                    "[sai-rs] The chat on {} (chat_id {}) couldn't start: {e}",
                    w.machine, w.chat_id
                ),
            );
            done(dir, &w, generation);
            return;
        }
        if let Some(stage) = snap.preparing {
            set_state(&w, generation, JobState::Preparing(stage));
            continue;
        }
        if let Some(needs) = &snap.needs {
            set_state(
                &w,
                generation,
                JobState::NeedsOwner(match needs.as_str() {
                    "question" => "an answer".into(),
                    n => n.to_string(),
                }),
            );
            if !told_waiting {
                told_waiting = true;
                deliver(&w, waiting_text(&w, needs, &snap.items));
            }
            continue;
        }
        if snap.busy {
            told_waiting = false;
            let doing =
                crate::chat_view::activity(snap.items.last()).unwrap_or_else(|| "Working…".into());
            set_state(&w, generation, JobState::Working(doing));
            continue;
        }
        if !current(&w, generation) {
            return;
        }
        let commits = take_commits(&c, &w);
        if !current(&w, generation) {
            // Stopped or replaced while its commits came over.
            return;
        }
        deliver(&w, done_text(&w, &snap.items, &commits, snap.interrupted));
        done(dir, &w, generation);
        return;
    }
}

fn waiting_text(w: &Watch, needs: &str, items: &[Item]) -> String {
    let what = items.iter().rev().find_map(|i| match i {
        Item::Approval {
            title,
            state: sai_chat::ApprovalState::Pending,
            ..
        } => Some(title.clone()),
        Item::Question {
            questions,
            answers: None,
            ..
        } => Some(
            questions
                .iter()
                .map(|q| q.question.as_str())
                .collect::<Vec<_>>()
                .join(" / "),
        ),
        _ => None,
    });
    format!(
        "[sai-rs] The chat on {} (chat_id {}) is waiting for its owner to answer an {needs}{}. They answer it on that computer or a paired phone, not you; you'll get another message when it finishes.",
        w.machine,
        w.chat_id,
        what.map(|t| format!(": {t}")).unwrap_or_default()
    )
}

fn done_text(w: &Watch, items: &[Item], commits: &str, interrupted: bool) -> String {
    let report = items
        .iter()
        .rev()
        .find_map(|i| match i {
            Item::Assistant(t) if !t.trim().is_empty() => Some(t.trim().to_string()),
            _ => None,
        })
        .map(|t| clip(&t, REPORT_MAX))
        .unwrap_or_else(|| "(it ended its turn without a reply)".into());
    let errors: Vec<&str> = items
        .iter()
        .filter_map(|i| match i {
            Item::Error(e) => Some(e.as_str()),
            _ => None,
        })
        .collect();
    let (how, what) = if interrupted {
        (
            "was cut off: sai-rs restarted there, and it isn't carrying on. The job isn't finished",
            "The last it said",
        )
    } else {
        ("finished its turn", "Its report")
    };
    let mut out = format!(
        "[sai-rs] The chat on {} (chat_id {}) {how}.\n\n{what}:\n\n{report}\n",
        w.machine, w.chat_id
    );
    if !errors.is_empty() {
        out.push_str(&format!("\nErrors in that turn: {}\n", errors.join(" | ")));
    }
    out.push_str(&format!("\n{commits}\n"));
    out.push_str(&format!(
        "\nFollow up with peer_chat_send {{\"machine\": \"{}\", \"chat_id\": \"{}\", \"message\": …}} (you'll hear back the same way); peer_chat_read shows its whole transcript.",
        w.machine, w.chat_id
    ));
    out
}

/// A branch-name-safe form of a machine name.
fn slug(name: &str) -> String {
    let s: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "peer".into() } else { s }
}

/// The local branch a peer chat's commits come back to.
pub fn local_branch(machine: &str, chat_id: &str) -> String {
    format!(
        "peer/{}/{}",
        slug(machine),
        chat_id.chars().take(8).collect::<String>()
    )
}

/// Fetch the peer chat's commits into [`local_branch`]; a line saying
/// what came back.
fn take_commits(c: &sai_link::LinkClient, w: &Watch) -> String {
    if !c
        .host_info()
        .features
        .iter()
        .any(|f| f == features::AGENT_BUNDLE)
    {
        return "Its changes stay on that computer (it runs an older sai-rs); peer_diff brings them as a patch.".into();
    }
    let r = match c.request(ops::AGENT_BUNDLE, json!({ "chat_id": w.chat_id }), START) {
        Ok(r) => r,
        Err(e) if e.contains("no worktree") || e.contains("isn't a git repository") => {
            return "It worked outside git, so there are no commits to bring back.".into();
        }
        Err(e) => {
            return format!("Couldn't bring its commits back: {e}. peer_diff may still work.");
        }
    };
    let n = r.get("commits").and_then(Value::as_u64).unwrap_or(0);
    if n == 0 {
        return "It made no changes (no commits).".into();
    }
    match fetch_back(&w.root, &w.machine, &w.chat_id, &r) {
        Ok(branch) => {
            let base = r.get("base").and_then(Value::as_str).unwrap_or("");
            let files: Vec<&str> = r
                .get("files")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let shown = files
                .iter()
                .take(20)
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            let more = files.len().saturating_sub(20);
            format!(
                "Its {n} commit(s) are in the local branch `{branch}` (on top of {}). Files: {shown}{}. Review with `git log --stat {}..{branch}`, then merge or cherry-pick what you want.",
                &base[..base.len().min(10)],
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                },
                &base[..base.len().min(10)],
            )
        }
        Err(e) => format!("Couldn't bring its commits back: {e}. peer_diff may still work."),
    }
}

fn fetch_back(root: &Path, machine: &str, chat_id: &str, r: &Value) -> Result<String, String> {
    let repo = sai_git::repo_root(root).ok_or("this project isn't a git repository")?;
    let bytes = r
        .get("bundle")
        .and_then(Value::as_str)
        .ok_or("no bundle came")
        .and_then(|b| {
            base64::engine::general_purpose::STANDARD
                .decode(b)
                .map_err(|_| "a bad bundle came")
        })?;
    let src = r
        .get("ref")
        .and_then(Value::as_str)
        .filter(|s| s.starts_with("refs/sai/"))
        .ok_or("no bundle ref came")?;
    let branch = local_branch(machine, chat_id);
    let file = std::env::temp_dir().join(format!(
        "sai-back-{}-{}.bundle",
        chat_id.chars().take(8).collect::<String>(),
        std::process::id()
    ));
    std::fs::write(&file, &bytes).map_err(|e| e.to_string())?;
    let got = sai_git::bundle_fetch(&repo, &file, src, &format!("refs/heads/{branch}"));
    let _ = std::fs::remove_file(&file);
    got.map_err(|e| e.to_string())?;
    Ok(branch)
}

/// The `base` for `agent.start`: commit `rev` of the project at `root`,
/// with a bundle of what its origin doesn't have yet. Also a note when the
/// working tree has uncommitted changes (they don't go).
pub fn outgoing_base(root: &Path, rev: &str) -> Result<(Value, Option<String>), String> {
    let repo = sai_git::repo_root(root).ok_or("this project isn't a git repository")?;
    let sha = sai_git::commit_of(&repo, rev).ok_or_else(|| format!("no commit {rev} here"))?;
    let dirty = sai_git::command(&repo)
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
        .is_ok_and(|o| !o.stdout.is_empty());
    let note = dirty.then(|| {
        "This project has uncommitted changes here; they didn't go with the job (only commits do).".to_string()
    });
    let unpushed = sai_git::count_commits(&repo, &[&sha, "--not", "--remotes=origin"]).unwrap_or(0);
    if unpushed == 0 {
        return Ok((json!({ "sha": sha }), note));
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let out_ref = format!("refs/sai/out/{id}");
    sai_git::update_ref(&repo, &out_ref, &sha).map_err(|e| e.to_string())?;
    let file = std::env::temp_dir().join(format!("sai-job-{id}.bundle"));
    let made = sai_git::bundle_create(&repo, &file, &out_ref, &["--remotes=origin"]);
    sai_git::delete_ref(&repo, &out_ref);
    made.map_err(|e| format!("couldn't bundle the unpushed commits: {e}"))?;
    let bytes = std::fs::read(&file).map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&file);
    let bytes = bytes?;
    if bytes.len() > BUNDLE_MAX {
        return Err(format!(
            "the {unpushed} unpushed commit(s) come to {} MiB, over {} MiB; push them first",
            bytes.len() >> 20,
            BUNDLE_MAX >> 20
        ));
    }
    Ok((
        json!({
            "sha": sha,
            "ref": out_ref,
            "bundle": base64::engine::general_purpose::STANDARD.encode(bytes),
        }),
        note,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names_are_safe() {
        assert_eq!(
            local_branch("TITAN", "039e360e-3220"),
            "peer/titan/039e360e"
        );
        assert_eq!(local_branch("My Mac!", "abc"), "peer/my-mac/abc");
        assert_eq!(slug("??"), "peer");
    }

    #[test]
    fn watches_persist_and_disarm() {
        let dir = tempfile::tempdir().unwrap();
        let w = Watch {
            machine: "venus".into(),
            chat_id: "c1".into(),
            asking_chat: "a1".into(),
            root: "/p".into(),
            from: 0,
            task: "build it".into(),
            started: 7,
        };
        {
            let _g = lock(&FILE);
            store(dir.path(), std::slice::from_ref(&w));
        }
        assert_eq!(load(dir.path()), vec![w.clone()]);
        disarm(dir.path(), "venus", "c1");
        assert!(load(dir.path()).is_empty());
        assert!(!file(dir.path()).exists());
    }

    #[test]
    fn watches_from_older_versions_load() {
        let w: Watch = serde_json::from_str(
            r#"{"machine":"v","chat_id":"c","asking_chat":"a","root":"/p","from":3}"#,
        )
        .unwrap();
        assert_eq!((w.task.as_str(), w.started), ("", 0));
    }

    #[test]
    fn tasks_are_the_first_line_with_text() {
        assert_eq!(task_line("\n\n## Run the tests\nand more"), "Run the tests");
        assert_eq!(task_line("  \n"), "");
    }

    #[test]
    fn done_text_carries_the_last_reply() {
        let w = Watch {
            machine: "venus".into(),
            chat_id: "c1".into(),
            asking_chat: "a1".into(),
            root: "/p".into(),
            from: 0,
            task: "build it".into(),
            started: 7,
        };
        let items = vec![
            Item::User("go".into()),
            Item::Assistant("working".into()),
            Item::Assistant("All done: tests pass.".into()),
        ];
        let t = done_text(&w, &items, "It made no changes (no commits).", true);
        assert!(t.contains("isn't finished"), "{t}");
        assert!(!t.contains("finished its turn"));
        let t = done_text(&w, &items, "It made no changes (no commits).", false);
        assert!(t.contains("finished its turn"));
        assert!(t.contains("All done: tests pass."));
        assert!(!t.contains("working\n"));
        assert!(t.contains("peer_chat_send"));
        // As people see it.
        let m = sai_chat::peer::parse(&t).unwrap();
        assert_eq!((m.machine, m.says), ("venus", "Finished"));
        assert_eq!(
            m.body,
            "All done: tests pass.\n\nIt made no changes (no commits)."
        );
        let t = done_text(&w, &items, "No commits.", true);
        let m = sai_chat::peer::parse(&t).unwrap();
        assert_eq!(m.says, "Cut off by a restart");
        assert_eq!(m.body, "All done: tests pass.\n\nNo commits.");
        let t = waiting_text(
            &w,
            "approval",
            &[Item::Approval {
                id: "1".into(),
                title: "Run: rm x".into(),
                detail: String::new(),
                state: sai_chat::ApprovalState::Pending,
            }],
        );
        let m = sai_chat::peer::parse(&t).unwrap();
        assert_eq!((m.says, m.body), ("Waiting for you there", "Run: rm x"));
    }
}
