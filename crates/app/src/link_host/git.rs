//! Git over link (docs/link-protocol.md, the `git.*` ops and the
//! `git/<root>` topic): a project's repository status, diffs, staging,
//! commits, branches, pull and push.
//!
//! Everything acts on the repository that holds an open project's root,
//! through the `git` CLI as the desktop's git panel runs it (host-aware
//! spawning, no prompts: `GIT_TERMINAL_PROMPT=0`, SSH in batch mode, stdin
//! closed). Paths are relative to the project root and must stay inside
//! it ([`files`] rules); the status only lists files inside it.
//!
//! A followed repository is looked at every [`POLL`], as the git panel
//! does, and after every op a device runs there; a fresh snapshot goes
//! out when the status changed. Ops run off the UI thread and stop after
//! [`SHORT`] (reading) or [`LONG`] (changing the repository) with "git
//! didn't finish"; a changing op while another runs in the same project
//! fails with "git is busy". Paths are literal (no pathspec magic).
//! Errors carry git's own message cut to its first useful line
//! ([`summary`]).

use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, atomic::AtomicBool, mpsc},
    time::Duration,
};

use gpui::{App, Task};
use sai_git::{Change, LineKind};
use sai_link::{EventSink, proto::ops};
use serde_json::{Value, json};

use super::{Reply, Shared, Topic, files, register, str_arg};
use crate::git_panel::{POLL, summary};

/// How long one git command that changes the repository may run before
/// it's stopped.
const LONG: Duration = Duration::from_secs(120);
/// The same for reading ones (`git.diff`, `git.branches`).
const SHORT: Duration = Duration::from_secs(30);
const BUSY: &str = "git is busy";
const DIDNT_FINISH: &str = "git didn't finish";
const OUTSIDE: &str = "outside project";
/// Most files a status snapshot lists.
const FILES_MAX: usize = 2000;
/// Most diff lines one `git.diff` returns.
const DIFF_LINES_MAX: usize = 5000;
/// Longest diff line, in chars.
const LINE_MAX: usize = 2000;
/// Most paths one `git.stage` or `git.unstage` takes.
const PATHS_MAX: usize = 1000;
/// Longest commit message, in bytes.
const MESSAGE_MAX: usize = 64 * 1024;

type SubReply = mpsc::Sender<Result<u64, String>>;
type Busy = Arc<Mutex<HashSet<PathBuf>>>;

/// Repositories devices follow or work in.
#[derive(Default)]
pub(super) struct Gits {
    /// Followed projects, by canonical root.
    watches: HashMap<PathBuf, Watch>,
    /// Project roots with an op that changes the repository running:
    /// one at a time (two would race on git's index lock).
    busy: Busy,
}

/// A project root's turn to change its repository, given back on drop.
struct Turn {
    busy: Busy,
    root: PathBuf,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut b = self.busy.lock().unwrap_or_else(|p| p.into_inner());
        b.remove(&self.root);
    }
}

/// `root`'s turn, unless an op is running there already.
fn claim(busy: &Busy, root: &Path) -> Option<Turn> {
    let mut b = busy.lock().unwrap_or_else(|p| p.into_inner());
    b.insert(root.to_path_buf()).then(|| Turn {
        busy: busy.clone(),
        root: root.to_path_buf(),
    })
}

/// A followed repository: the status its subscribers have.
struct Watch {
    last: Value,
    /// A status is being worked out; `again`: work out another after it.
    running: bool,
    again: bool,
    _poll: Task<()>,
}

/// How long git commands may run, in tests.
#[cfg(test)]
pub(super) struct TestTimeout(pub(super) Duration);

#[cfg(test)]
impl gpui::Global for TestTimeout {}

fn limit(cx: &App) -> Duration {
    #[cfg(test)]
    if let Some(t) = cx.try_global::<TestTimeout>() {
        return t.0;
    }
    let _ = cx;
    LONG
}

// ---- Git ----

fn change(c: &Change) -> &'static str {
    match c {
        Change::Modified => "modified",
        Change::Added => "added",
        Change::Deleted => "deleted",
        Change::Renamed => "renamed",
        Change::Untracked => "untracked",
        Change::Conflicted => "conflicted",
        Change::TypeChange => "typechange",
    }
}

/// An io error from running git, for the device.
fn failed(e: io::Error) -> String {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::Interrupted => DIDNT_FINISH.into(),
        _ => summary(&e.to_string()),
    }
}

/// Run `git args` in `root` with `stdin` fed in, stopped after `limit`.
fn run_git(
    root: &Path,
    args: &[&str],
    stdin: Option<Vec<u8>>,
    limit: Duration,
) -> Result<std::process::Output, String> {
    let mut cmd = sai_git::command(root);
    cmd.args(args);
    sai_git::output_limited(cmd, stdin, limit, &AtomicBool::new(false)).map_err(failed)
}

/// What a failed git run says: the first useful line of its stderr.
fn complaint(out: &std::process::Output) -> String {
    let err = String::from_utf8_lossy(&out.stderr);
    if err.trim().is_empty() {
        format!("git exited with {}", out.status)
    } else {
        summary(&err)
    }
}

/// Run `git args` in `root`, stopped after `limit`. Its stdout, or the
/// first useful line of its stderr.
fn git(root: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
    let out = run_git(root, args, None, limit)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(complaint(&out))
    }
}

fn first_line(out: &str) -> String {
    out.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

/// The status of the repository holding project `root`, as the topic
/// sends it: paths relative to `root`, files outside it left out.
fn status(root: &Path) -> Value {
    let Some(top) = sai_git::repo_root(root) else {
        return json!({ "repo": false });
    };
    let top = dunce::canonicalize(&top).unwrap_or(top);
    let Ok(inner) = root.strip_prefix(&top) else {
        return json!({ "repo": false });
    };
    let mut prefix = inner.to_string_lossy().replace('\\', "/");
    if !prefix.is_empty() {
        prefix.push('/');
    }
    let s = match sai_git::status(root) {
        Ok(s) => s,
        Err(e) => return json!({ "repo": true, "error": summary(&e.to_string()) }),
    };
    let inside: Vec<_> = s
        .files
        .iter()
        .filter_map(|f| f.path.strip_prefix(&prefix).map(|p| (p, f)))
        .collect();
    let files: Vec<Value> = inside
        .iter()
        .take(FILES_MAX)
        .map(|(p, f)| {
            json!({
                "path": p,
                "staged": f.staged.as_ref().map(change),
                "unstaged": f.unstaged.as_ref().map(change),
            })
        })
        .collect();
    let mut v = json!({
        "repo": true,
        "branch": s.branch,
        "upstream": s.upstream,
        "ahead": s.ahead,
        "behind": s.behind,
        "files": files,
    });
    if inside.len() > FILES_MAX {
        v["truncated"] = json!(true);
    }
    v
}

/// `p`, a path a device named relative to project `root`, if it stays
/// inside it. Git acts on a path itself (a symlink is not followed), so
/// its folder is what must resolve inside the root.
fn rel_path(root: &Path, p: &str) -> Result<String, String> {
    if p.is_empty() || p.contains('\0') {
        return Err("missing or bad argument: paths".into());
    }
    // Pathspec magic (`:(top)`, `:/`) is off (literal pathspecs), but a
    // path like that is never a project file a device means.
    if p.starts_with(':') {
        return Err(OUTSIDE.into());
    }
    let rel = Path::new(p);
    if !rel
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(OUTSIDE.into());
    }
    let parts: PathBuf = rel
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .collect();
    if parts.as_os_str().is_empty() {
        // `.`: the whole project.
        return Ok(".".into());
    }
    let full = root.join(&parts);
    let parent = full.parent().unwrap_or(root);
    let parent = dunce::canonicalize(parent).unwrap_or_else(|_| files::resolve_missing(parent));
    if !parent.starts_with(root) {
        return Err(OUTSIDE.into());
    }
    Ok(parts.to_string_lossy().replace('\\', "/"))
}

fn paths_arg(root: &Path, args: &Value) -> Result<Vec<String>, String> {
    let bad = || "missing or bad argument: paths".to_string();
    let list = args
        .get("paths")
        .and_then(Value::as_array)
        .ok_or_else(bad)?;
    if list.is_empty() || list.len() > PATHS_MAX {
        return Err(bad());
    }
    list.iter()
        .map(|p| rel_path(root, p.as_str().ok_or_else(bad)?))
        .collect()
}

fn diff(root: &Path, path: &str, staged: bool, limit: Duration) -> Result<Value, String> {
    let path = rel_path(root, path)?;
    if path == "." || root.join(&path).is_dir() {
        return Err(format!("not a file: {path}"));
    }
    let untracked = !staged
        && git(
            root,
            &["ls-files", "--others", "--exclude-standard", "--", &path],
            limit,
        )
        .is_ok_and(|o| !o.trim().is_empty());
    let out = if untracked {
        // Exits 1 when the files differ: the normal case.
        let out = run_git(
            root,
            &["diff", "--no-color", "--no-index", "--", "/dev/null", &path],
            None,
            limit,
        )?;
        if !matches!(out.status.code(), Some(0 | 1)) {
            return Err(complaint(&out));
        }
        out
    } else {
        let mut args = vec!["diff", "--no-color", "--no-ext-diff", "-U3"];
        if staged {
            args.push("--cached");
        }
        args.extend(["--", &path]);
        let out = run_git(root, &args, None, limit)?;
        if !out.status.success() {
            return Err(complaint(&out));
        }
        out
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut left = DIFF_LINES_MAX;
    let mut truncated = false;
    let hunks: Vec<Value> = sai_git::parse_diff(&text)
        .into_iter()
        .map_while(|h| {
            if left == 0 {
                truncated = true;
                return None;
            }
            if h.lines.len() > left {
                truncated = true;
            }
            let lines: Vec<Value> = h
                .lines
                .iter()
                .take(left)
                .map(|l| {
                    let text: String = if l.text.chars().nth(LINE_MAX).is_some() {
                        truncated = true;
                        l.text.chars().take(LINE_MAX).collect()
                    } else {
                        l.text.clone()
                    };
                    json!({
                        "kind": match l.kind {
                            LineKind::Context => "context",
                            LineKind::Added => "added",
                            LineKind::Removed => "removed",
                        },
                        "old": l.old_no,
                        "new": l.new_no,
                        "text": text,
                    })
                })
                .collect();
            left -= lines.len();
            Some(json!({ "header": h.header, "lines": lines }))
        })
        .collect();
    let mut v = json!({ "hunks": hunks });
    if hunks_empty(&v) && text.lines().any(|l| l.starts_with("Binary files ")) {
        v["binary"] = json!(true);
    }
    if truncated {
        v["truncated"] = json!(true);
    }
    Ok(v)
}

fn hunks_empty(v: &Value) -> bool {
    v["hunks"].as_array().is_none_or(Vec::is_empty)
}

fn branches(root: &Path, limit: Duration) -> Result<Value, String> {
    let out = git(
        root,
        &[
            "branch",
            "--format=%(refname:short)",
            "--sort=-committerdate",
        ],
        limit,
    )?;
    let branches: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    // Fails on a detached HEAD: no current branch.
    let current = git(root, &["symbolic-ref", "--short", "-q", "HEAD"], limit)
        .ok()
        .map(|b| b.trim().to_string());
    Ok(json!({ "current": current, "branches": branches }))
}

fn unstage(root: &Path, paths: &[String], limit: Duration) -> Result<(), String> {
    let has_head = git(root, &["rev-parse", "--verify", "--quiet", "HEAD"], limit).is_ok();
    let mut args: Vec<&str> = if has_head {
        vec!["restore", "--staged", "--"]
    } else {
        // Nothing committed yet: there is no HEAD to restore from.
        vec!["rm", "--cached", "-r", "-q", "--"]
    };
    args.extend(paths.iter().map(String::as_str));
    git(root, &args, limit).map(drop)
}

fn branch_arg(args: &Value) -> Result<String, String> {
    let b = str_arg(args, "branch")?;
    if b.is_empty() || b.starts_with('-') || b.contains('\0') || b.len() > 255 {
        return Err("missing or bad argument: branch".into());
    }
    Ok(b)
}

fn message_arg(args: &Value) -> Result<String, String> {
    let m = str_arg(args, "message")?;
    if m.trim().is_empty() {
        return Err("empty commit message".into());
    }
    if m.len() > MESSAGE_MAX || m.contains('\0') {
        return Err("missing or bad argument: message".into());
    }
    Ok(m)
}

// ---- Requests ----

pub(super) fn request(st: &Shared, op: &str, args: &Value, reply: Reply, cx: &mut App) {
    if let Err(e) = dispatch(st, op, args, reply.clone(), cx) {
        let _ = reply.send(Err(e));
    }
}

fn dispatch(st: &Shared, op: &str, args: &Value, reply: Reply, cx: &mut App) -> Result<(), String> {
    match op {
        ops::GIT_DIFF => {
            let path = str_arg(args, "path")?;
            let staged = match args.get("staged") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err("missing or bad argument: staged".into()),
            };
            run(st, args, reply, cx, false, move |root, _| {
                diff(root, &path, staged, SHORT)
            })
        }
        ops::GIT_STAGE | ops::GIT_UNSTAGE => {
            let a = args.clone();
            let stage = op == ops::GIT_STAGE;
            run(st, args, reply, cx, true, move |root, limit| {
                let paths = paths_arg(root, &a)?;
                if stage {
                    let mut args = vec!["add", "--"];
                    args.extend(paths.iter().map(String::as_str));
                    git(root, &args, limit)?;
                } else {
                    unstage(root, &paths, limit)?;
                }
                Ok(json!({}))
            })
        }
        ops::GIT_COMMIT => {
            let message = message_arg(args)?;
            run(st, args, reply, cx, true, move |root, limit| {
                // On stdin: the message as is, whatever it starts with.
                let out = run_git(
                    root,
                    &["commit", "-F", "-"],
                    Some(message.into_bytes()),
                    limit,
                )?;
                if !out.status.success() {
                    return Err(complaint(&out));
                }
                let out = String::from_utf8_lossy(&out.stdout);
                Ok(json!({ "output": first_line(&out) }))
            })
        }
        ops::GIT_BRANCHES => run(st, args, reply, cx, false, |root, _| branches(root, SHORT)),
        ops::GIT_SWITCH => {
            let branch = branch_arg(args)?;
            run(st, args, reply, cx, true, move |root, limit| {
                // Only local branches: no tracking branch made from a
                // remote's name by surprise.
                git(root, &["switch", "--no-guess", &branch], limit)?;
                Ok(json!({}))
            })
        }
        ops::GIT_PULL | ops::GIT_PUSH => {
            let push = op == ops::GIT_PUSH;
            run(st, args, reply, cx, true, move |root, limit| {
                let never = AtomicBool::new(false);
                let out = if push {
                    sai_git::push_within(root, limit, &never)
                } else {
                    sai_git::pull_within(root, limit, &never)
                }
                .map_err(failed)?;
                Ok(json!({ "output": first_line(&out) }))
            })
        }
        _ => Err(format!("unknown op: {op}")),
    }
}

/// Check `args.root` and run `op` in it off the UI thread, then answer.
/// `writes`: it changes the repository, so it fails with [`BUSY`] while
/// another such op runs there, and the followers get the new status.
fn run(
    st: &Shared,
    args: &Value,
    reply: Reply,
    cx: &mut App,
    writes: bool,
    op: impl FnOnce(&Path, Duration) -> Result<Value, String> + Send + 'static,
) -> Result<(), String> {
    let root = PathBuf::from(str_arg(args, "root")?);
    let roots = files::roots(cx);
    let limit = limit(cx);
    let busy = st.borrow().gits.busy.clone();
    let task = cx.background_executor().spawn(async move {
        let root = files::project_of(&roots, &root)?;
        // A second op while one runs fails at once instead of tying up a
        // thread waiting.
        let turn = if writes {
            Some(claim(&busy, &root).ok_or(BUSY)?)
        } else {
            None
        };
        let r = op(&root, limit);
        drop(turn);
        Ok::<_, String>((root, r))
    });
    let weak = Rc::downgrade(st);
    cx.spawn(async move |cx| match task.await {
        Ok((root, r)) => {
            let _ = reply.send(r);
            if writes {
                cx.update(|cx| {
                    if let Some(st) = weak.upgrade() {
                        refresh(&st, &root, cx);
                    }
                });
            }
        }
        Err(e) => {
            let _ = reply.send(Err(e));
        }
    })
    .detach();
    Ok(())
}

// ---- Subscriptions ----

pub(super) fn subscribe(st: &Shared, root: &str, sink: EventSink, reply: SubReply, cx: &mut App) {
    let root = PathBuf::from(root);
    let roots = files::roots(cx);
    let task = cx.background_executor().spawn(async move {
        let root = files::project_of(&roots, &root)?;
        let v = status(&root);
        Ok::<_, String>((root, v))
    });
    let st = st.clone();
    cx.spawn(async move |cx| match task.await {
        Ok((root, v)) => cx.update(|cx| {
            sink.snapshot(v.clone());
            watch(&st, &root, v, cx);
            register(&st, Topic::Git(root), sink, reply, cx);
        }),
        Err(e) => {
            let _ = reply.send(Err(e));
        }
    })
    .detach();
}

/// Follow `root`'s repository, which has status `v` now.
fn watch(st: &Shared, root: &Path, v: Value, cx: &mut App) {
    let known = st.borrow().gits.watches.contains_key(root);
    if known {
        let changed = {
            let mut s = st.borrow_mut();
            let w = s.gits.watches.get_mut(root).expect("checked");
            let changed = w.last != v;
            w.last = v.clone();
            changed
        };
        if changed {
            send(st, root, &v);
        }
        return;
    }
    let (weak, key) = (Rc::downgrade(st), root.to_path_buf());
    let poll = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            let go = cx.update(|cx| {
                let Some(st) = weak.upgrade() else {
                    return false;
                };
                if !st.borrow().gits.watches.contains_key(&key) {
                    return false;
                }
                refresh(&st, &key, cx);
                true
            });
            if !go {
                break;
            }
        }
    });
    st.borrow_mut().gits.watches.insert(
        root.to_path_buf(),
        Watch {
            last: v,
            running: false,
            again: false,
            _poll: poll,
        },
    );
}

/// Look at `root`'s repository again; its followers get the status if
/// it changed.
fn refresh(st: &Shared, root: &Path, cx: &mut App) {
    {
        let mut s = st.borrow_mut();
        let Some(w) = s.gits.watches.get_mut(root) else {
            return;
        };
        if w.running {
            w.again = true;
            return;
        }
        w.running = true;
    }
    let dir = root.to_path_buf();
    let task = cx.background_executor().spawn(async move { status(&dir) });
    let (weak, root) = (Rc::downgrade(st), root.to_path_buf());
    cx.spawn(async move |cx| {
        let v = task.await;
        cx.update(|cx| {
            let Some(st) = weak.upgrade() else {
                return;
            };
            let (changed, again) = {
                let mut s = st.borrow_mut();
                let Some(w) = s.gits.watches.get_mut(&root) else {
                    return;
                };
                w.running = false;
                let changed = w.last != v;
                if changed {
                    w.last = v.clone();
                }
                (changed, std::mem::take(&mut w.again))
            };
            if changed {
                send(&st, &root, &v);
            }
            if again {
                refresh(&st, &root, cx);
            }
        });
    })
    .detach();
}

fn send(st: &Shared, root: &Path, v: &Value) {
    let sinks: Vec<EventSink> = st
        .borrow()
        .subs
        .values()
        .filter(|s| matches!(&s.topic, Topic::Git(r) if r == root))
        .map(|s| s.sink.clone())
        .collect();
    for sink in sinks {
        sink.snapshot(v.clone());
    }
}

pub(super) fn unsubscribed(st: &Shared, root: &Path) {
    let followed = st
        .borrow()
        .subs
        .values()
        .any(|s| matches!(&s.topic, Topic::Git(r) if r == root));
    if !followed {
        let w = st.borrow_mut().gits.watches.remove(root);
        drop(w);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use gpui::TestAppContext;
    use sai_link::{ClientEvent, proto::topics};
    use serde_json::{Value, json};

    use super::super::tests::{Fx, T, call, setup, snapshot};
    use super::*;

    /// Run `git` in `dir` the way a user would, for setting up.
    fn sh_git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Make the project a repository with `a.txt` committed on `main`,
    /// untouched by the user's own git config (signing, hooks).
    fn repo(fx: &Fx) {
        repo_at(&fx.root);
    }

    fn repo_at(d: &Path) {
        sh_git(d, &["init", "-q", "-b", "main"]);
        for (k, v) in [
            ("user.name", "t"),
            ("user.email", "t@example.com"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
            ("core.hooksPath", ".git/hooks"),
        ] {
            sh_git(d, &["config", k, v]);
        }
        std::fs::write(d.join("a.txt"), "one\n").unwrap();
        sh_git(d, &["add", "a.txt"]);
        sh_git(d, &["commit", "-qm", "init"]);
    }

    fn root(fx: &Fx) -> String {
        fx.root.to_string_lossy().into_owned()
    }

    /// The next snapshot, moving the app's clock on so the watch looks.
    fn next_snapshot(cx: &mut TestAppContext, rx: &async_channel::Receiver<ClientEvent>) -> Value {
        let end = Instant::now() + T;
        loop {
            cx.run_until_parked();
            match rx.try_recv() {
                Ok(ClientEvent::Snapshot(v)) => return v,
                Ok(other) => panic!("wanted a snapshot, got {other:?}"),
                Err(_) => {}
            }
            assert!(Instant::now() < end, "timed out");
            cx.executor().advance_clock(Duration::from_millis(500));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn file<'a>(snap: &'a Value, path: &str) -> &'a Value {
        snap["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == path)
            .unwrap_or_else(|| panic!("{path} not in {snap}"))
    }

    #[gpui::test]
    fn status_snapshot_and_change(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let rx = fx.client.subscribe(&topics::git(&root(&fx)), Value::Null);
        assert_eq!(snapshot(cx, &rx), json!({ "repo": false }));

        repo(&fx);
        let snap = next_snapshot(cx, &rx);
        assert_eq!(snap["repo"], true);
        assert_eq!(snap["branch"], "main");
        assert_eq!(snap["files"], json!([]));

        std::fs::create_dir_all(fx.root.join("src")).unwrap();
        std::fs::write(fx.root.join("src/b.rs"), "b\n").unwrap();
        std::fs::write(fx.root.join("a.txt"), "two\n").unwrap();
        let snap = next_snapshot(cx, &rx);
        assert_eq!(
            file(&snap, "src/b.rs"),
            &json!({"path": "src/b.rs", "staged": null, "unstaged": "untracked"})
        );
        assert_eq!(file(&snap, "a.txt")["unstaged"], "modified");

        // Outside any project: refused.
        let out = fx.client.subscribe(&topics::git("/"), Value::Null);
        match super::super::tests::next(cx, &out) {
            ClientEvent::Lost => {}
            other => panic!("wanted a refusal, got {other:?}"),
        }
        fx.stop(cx);
    }

    #[gpui::test]
    fn diff_hunks(cx: &mut TestAppContext) {
        let fx = setup(cx);
        repo(&fx);
        std::fs::write(fx.root.join("a.txt"), "two\n").unwrap();
        let d = call(
            cx,
            &fx,
            ops::GIT_DIFF,
            json!({"root": root(&fx), "path": "a.txt", "staged": false}),
        )
        .unwrap();
        let lines = &d["hunks"][0]["lines"];
        assert_eq!(
            lines,
            &json!([
                {"kind": "removed", "old": 1, "new": null, "text": "one"},
                {"kind": "added", "old": null, "new": 1, "text": "two"},
            ])
        );
        assert!(d["hunks"][0]["header"].as_str().unwrap().starts_with("@@ "));
        let staged = call(
            cx,
            &fx,
            ops::GIT_DIFF,
            json!({"root": root(&fx), "path": "a.txt", "staged": true}),
        )
        .unwrap();
        assert_eq!(staged["hunks"], json!([]));

        // An untracked file diffs as all added.
        std::fs::write(fx.root.join("new.txt"), "x\ny\n").unwrap();
        let d = call(
            cx,
            &fx,
            ops::GIT_DIFF,
            json!({"root": root(&fx), "path": "new.txt"}),
        )
        .unwrap();
        let kinds: Vec<&Value> = d["hunks"][0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| &l["kind"])
            .collect();
        assert_eq!(kinds, vec!["added", "added"]);

        for bad in ["../x", "/etc/passwd"] {
            let e = call(
                cx,
                &fx,
                ops::GIT_DIFF,
                json!({"root": root(&fx), "path": bad}),
            )
            .unwrap_err();
            assert_eq!(e, "outside project", "{bad}");
        }
        let e = call(
            cx,
            &fx,
            ops::GIT_DIFF,
            json!({"root": "/", "path": "a.txt"}),
        )
        .unwrap_err();
        assert_eq!(e, "outside project");

        // Files only.
        std::fs::create_dir_all(fx.root.join("sub")).unwrap();
        std::fs::write(fx.root.join("sub/s.txt"), "s\n").unwrap();
        for dir in [".", "sub"] {
            let e = call(
                cx,
                &fx,
                ops::GIT_DIFF,
                json!({"root": root(&fx), "path": dir}),
            );
            assert_eq!(e, Err(format!("not a file: {dir}")));
        }
        // A very long line is cut, and says so.
        std::fs::write(fx.root.join("long.txt"), "x".repeat(3000) + "\n").unwrap();
        let d = call(
            cx,
            &fx,
            ops::GIT_DIFF,
            json!({"root": root(&fx), "path": "long.txt"}),
        )
        .unwrap();
        let text = d["hunks"][0]["lines"][0]["text"].as_str().unwrap();
        assert_eq!(text.chars().count(), LINE_MAX);
        assert_eq!(d["truncated"], true);
        fx.stop(cx);
    }

    #[gpui::test]
    fn stage_commit_roundtrip(cx: &mut TestAppContext) {
        let fx = setup(cx);
        repo(&fx);
        std::fs::write(fx.root.join("a.txt"), "two\n").unwrap();
        let rx = fx.client.subscribe(&topics::git(&root(&fx)), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(
            file(&snap, "a.txt"),
            &json!({"path": "a.txt", "staged": null, "unstaged": "modified"})
        );

        let r = json!({"root": root(&fx), "paths": ["a.txt"]});
        assert_eq!(call(cx, &fx, ops::GIT_STAGE, r.clone()).unwrap(), json!({}));
        // The op's own refresh: no waiting for the poll.
        let snap = snapshot(cx, &rx);
        assert_eq!(
            file(&snap, "a.txt"),
            &json!({"path": "a.txt", "staged": "modified", "unstaged": null})
        );
        call(cx, &fx, ops::GIT_UNSTAGE, r.clone()).unwrap();
        assert_eq!(file(&snapshot(cx, &rx), "a.txt")["staged"], Value::Null);
        call(cx, &fx, ops::GIT_STAGE, r).unwrap();
        snapshot(cx, &rx);

        let e = call(
            cx,
            &fx,
            ops::GIT_COMMIT,
            json!({"root": root(&fx), "message": "  "}),
        )
        .unwrap_err();
        assert_eq!(e, "empty commit message");
        let out = call(
            cx,
            &fx,
            ops::GIT_COMMIT,
            json!({"root": root(&fx), "message": "edit a"}),
        )
        .unwrap();
        assert!(out["output"].as_str().unwrap().contains("edit a"), "{out}");
        assert_eq!(snapshot(cx, &rx)["files"], json!([]));
        assert_eq!(
            sh_git(&fx.root, &["log", "-1", "--format=%s"]).trim(),
            "edit a"
        );
        // The message goes in as is: a leading dash, several lines.
        std::fs::write(fx.root.join("a.txt"), "three\n").unwrap();
        call(
            cx,
            &fx,
            ops::GIT_STAGE,
            json!({"root": root(&fx), "paths": ["a.txt"]}),
        )
        .unwrap();
        snapshot(cx, &rx);
        let message = "-n dash first\n\nbody line";
        call(
            cx,
            &fx,
            ops::GIT_COMMIT,
            json!({"root": root(&fx), "message": message}),
        )
        .unwrap();
        snapshot(cx, &rx);
        assert_eq!(
            sh_git(&fx.root, &["log", "-1", "--format=%B"]).trim(),
            message
        );

        let e = call(
            cx,
            &fx,
            ops::GIT_STAGE,
            json!({"root": root(&fx), "paths": ["../../etc/passwd"]}),
        )
        .unwrap_err();
        assert_eq!(e, "outside project");

        // `.` is the whole project.
        std::fs::write(fx.root.join("n.txt"), "n\n").unwrap();
        call(
            cx,
            &fx,
            ops::GIT_STAGE,
            json!({"root": root(&fx), "paths": ["."]}),
        )
        .unwrap();
        assert_eq!(file(&snapshot(cx, &rx), "n.txt")["staged"], "added");
        fx.stop(cx);
    }

    #[gpui::test]
    fn switch_branch(cx: &mut TestAppContext) {
        let fx = setup(cx);
        repo(&fx);
        sh_git(&fx.root, &["branch", "feature"]);
        let rx = fx.client.subscribe(&topics::git(&root(&fx)), Value::Null);
        assert_eq!(snapshot(cx, &rx)["branch"], "main");
        let b = call(cx, &fx, ops::GIT_BRANCHES, json!({"root": root(&fx)})).unwrap();
        assert_eq!(b["current"], "main");
        let mut names: Vec<&str> = b["branches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, vec!["feature", "main"]);

        call(
            cx,
            &fx,
            ops::GIT_SWITCH,
            json!({"root": root(&fx), "branch": "feature"}),
        )
        .unwrap();
        assert_eq!(snapshot(cx, &rx)["branch"], "feature");

        let e = call(
            cx,
            &fx,
            ops::GIT_SWITCH,
            json!({"root": root(&fx), "branch": "nope"}),
        )
        .unwrap_err();
        assert!(e.contains("nope") && !e.contains('\n'), "{e}");
        // A name only a remote has makes no tracking branch.
        let other = fx.root.with_file_name("other");
        sh_git(
            fx.root.parent().unwrap(),
            &["clone", "-q", &root(&fx), "other"],
        );
        sh_git(&other, &["branch", "remote-only"]);
        sh_git(
            &fx.root,
            &["remote", "add", "origin", &other.to_string_lossy()],
        );
        sh_git(&fx.root, &["fetch", "-q", "origin"]);
        let e = call(
            cx,
            &fx,
            ops::GIT_SWITCH,
            json!({"root": root(&fx), "branch": "remote-only"}),
        );
        assert!(e.is_err(), "{e:?}");
        let e = call(
            cx,
            &fx,
            ops::GIT_SWITCH,
            json!({"root": root(&fx), "branch": "--orphan"}),
        )
        .unwrap_err();
        assert_eq!(e, "missing or bad argument: branch");
        fx.stop(cx);
    }

    #[gpui::test]
    fn git_push_error_reaches_phone(cx: &mut TestAppContext) {
        let fx = setup(cx);
        repo(&fx);
        let e = call(cx, &fx, ops::GIT_PUSH, json!({"root": root(&fx)})).unwrap_err();
        assert_eq!(e, "No configured push destination.");
        let e = call(cx, &fx, ops::GIT_PULL, json!({"root": root(&fx)})).unwrap_err();
        assert!(!e.is_empty() && !e.contains('\n'), "{e}");
        fx.stop(cx);
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn long_op_stops_with_didnt_finish(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt;
        let fx = setup(cx);
        repo(&fx);
        let hook = fx.root.join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        // The hook starts a child of its own: it must not outlive the stop.
        std::fs::write(&hook, "#!/bin/sh\nsleep 30 &\necho $! > hookpid\nwait\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(fx.root.join("a.txt"), "two\n").unwrap();
        sh_git(&fx.root, &["add", "a.txt"]);
        cx.update(|cx| cx.set_global(TestTimeout(Duration::from_millis(300))));
        let start = Instant::now();
        let e = call(
            cx,
            &fx,
            ops::GIT_COMMIT,
            json!({"root": root(&fx), "message": "slow"}),
        )
        .unwrap_err();
        assert_eq!(e, "git didn't finish");
        assert!(start.elapsed() < Duration::from_secs(4));
        // Stopped gently, with its group: no lock left, no hook child.
        assert!(!fx.root.join(".git/index.lock").exists());
        let pid = std::fs::read_to_string(fx.root.join("hookpid")).unwrap();
        let pid = pid.trim();
        let alive = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .is_ok_and(|s| s.split(' ').nth(2) != Some("Z"))
        };
        let end = Instant::now() + Duration::from_secs(3);
        while alive() {
            assert!(Instant::now() < end, "hook child {pid} outlived git");
            std::thread::sleep(Duration::from_millis(20));
        }
        cx.update(|cx| cx.set_global(TestTimeout(LONG)));
        std::fs::write(fx.root.join("b.txt"), "b\n").unwrap();
        call(
            cx,
            &fx,
            ops::GIT_STAGE,
            json!({"root": root(&fx), "paths": ["b.txt"]}),
        )
        .unwrap();
        fx.stop(cx);
    }

    /// `ev_git_snapshot` and `res_git_diff` are what this code writes.
    #[gpui::test]
    fn git_fixtures_are_desktop_output(cx: &mut TestAppContext) {
        let fixture = |name: &str| -> Value {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../link/fixtures/v1");
            let text = std::fs::read_to_string(dir.join(name)).unwrap();
            serde_json::from_str::<Value>(&text).unwrap()["data"].clone()
        };
        let fx = setup(cx);
        repo(&fx);
        let d = &fx.root;
        std::fs::write(d.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        sh_git(d, &["commit", "-qam", "three lines"]);
        std::fs::write(d.join("a.txt"), "one\n2\nthree\n").unwrap();
        std::fs::write(d.join("c.txt"), "c\n").unwrap();
        sh_git(d, &["add", "c.txt"]);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/b.rs"), "b\n").unwrap();
        assert_eq!(status(d), fixture("ev_git_snapshot.json"));
        assert_eq!(
            diff(d, "a.txt", false, SHORT).unwrap(),
            fixture("res_git_diff.json")
        );
        fx.stop(cx);
    }

    /// Pathspec magic can't reach the repository outside the project.
    #[gpui::test]
    fn pathspec_magic_stays_inside(cx: &mut TestAppContext) {
        let fx = setup(cx);
        // The repository is the project root's parent folder.
        let top = fx.root.parent().unwrap().to_path_buf();
        std::fs::write(
            top.join(".gitignore"),
            "/*\n!/app/\n!/a.txt\n!/secret.txt\n",
        )
        .unwrap();
        repo_at(&top);
        std::fs::write(top.join("secret.txt"), "s\n").unwrap();
        std::fs::write(fx.root.join("a[1].txt"), "x\n").unwrap();
        std::fs::write(fx.root.join("a1.txt"), "y\n").unwrap();
        let rx = fx.client.subscribe(&topics::git(&root(&fx)), Value::Null);
        let snap = snapshot(cx, &rx);
        let paths: Vec<&str> = snap["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec!["a1.txt", "a[1].txt"], "{snap}");
        for bad in [":(top)secret.txt", ":/x", ":/secret.txt"] {
            for op in [ops::GIT_STAGE, ops::GIT_UNSTAGE] {
                let e = call(cx, &fx, op, json!({"root": root(&fx), "paths": [bad]}));
                assert_eq!(e, Err("outside project".into()), "{op} {bad}");
            }
            let e = call(
                cx,
                &fx,
                ops::GIT_DIFF,
                json!({"root": root(&fx), "path": bad}),
            );
            assert_eq!(e, Err("outside project".into()), "{bad}");
        }
        // A file name with glob characters is just that file.
        call(
            cx,
            &fx,
            ops::GIT_STAGE,
            json!({"root": root(&fx), "paths": ["a[1].txt"]}),
        )
        .unwrap();
        let snap = snapshot(cx, &rx);
        assert_eq!(file(&snap, "a[1].txt")["staged"], "added");
        assert_eq!(file(&snap, "a1.txt")["staged"], Value::Null);
        assert!(
            !sh_git(&top, &["diff", "--cached", "--name-only"]).contains("secret"),
            "secret staged"
        );
        fx.stop(cx);
    }

    #[test]
    fn one_change_at_a_time() {
        let busy = Busy::default();
        let root = Path::new("/p");
        let turn = claim(&busy, root).unwrap();
        assert!(claim(&busy, root).is_none());
        assert!(claim(&busy, Path::new("/q")).is_some());
        drop(turn);
        assert!(claim(&busy, root).is_some());
    }

    #[gpui::test]
    fn features_include_git(cx: &mut TestAppContext) {
        let fx = setup(cx);
        assert!(fx.client.wait_connected(T));
        let features = fx.client.host_info().features;
        assert!(features.iter().any(|f| f == "git"), "{features:?}");
        fx.stop(cx);
    }
}
