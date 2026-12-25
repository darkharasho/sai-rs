//! Git via the `git` CLI, so the user's credentials, hooks and config all
//! apply. Status uses porcelain v2; diffs are parsed from unified output.

use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

mod worktree;
pub use worktree::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
    TypeChange,
}

impl Change {
    pub fn letter(&self) -> &'static str {
        match self {
            Change::Modified => "M",
            Change::Added => "A",
            Change::Deleted => "D",
            Change::Renamed => "R",
            Change::Untracked => "U",
            Change::Conflicted => "!",
            Change::TypeChange => "T",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStatus {
    /// Path relative to the repo root.
    pub path: String,
    pub staged: Option<Change>,
    pub unstaged: Option<Change>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub files: Vec<FileStatus>,
}

pub(crate) fn git(dir: &Path) -> Command {
    git_env(dir, &[])
}

pub(crate) fn git_env(dir: &Path, extra: &[(&str, &str)]) -> Command {
    // Literal pathspecs: a path is a file name, never a glob or `:(top)`
    // magic that could reach outside the folder it is given in.
    let mut env = vec![
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("GIT_LITERAL_PATHSPECS", "1"),
    ];
    env.extend_from_slice(extra);
    let mut c = sai_host::command("git", &env);
    c.current_dir(dir).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

/// A `git` command in `dir`, set up like every other git call here (host
/// wrapper in a sandbox, no console window on Windows, no prompts).
pub fn command(dir: &Path) -> Command {
    git(dir)
}

pub(crate) fn run(dir: &Path, args: &[&str]) -> io::Result<Output> {
    git(dir).args(args).output()
}

pub(crate) fn checked(out: Output) -> io::Result<String> {
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(io::Error::other(if err.is_empty() {
            format!("git exited with {}", out.status)
        } else {
            err
        }))
    }
}

/// The repository root containing `dir`, if any.
pub fn repo_root(dir: &Path) -> Option<PathBuf> {
    let out = run(dir, &["rev-parse", "--show-toplevel"]).ok()?;
    out.status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

fn change(c: char) -> Option<Change> {
    Some(match c {
        'M' => Change::Modified,
        'A' => Change::Added,
        'D' => Change::Deleted,
        'R' | 'C' => Change::Renamed,
        'T' => Change::TypeChange,
        'U' => Change::Conflicted,
        _ => return None,
    })
}

pub fn parse_status(text: &str) -> Status {
    let mut s = Status::default();
    let mut entries = text.split('\0').peekable();
    while let Some(e) = entries.next() {
        if let Some(rest) = e.strip_prefix("# branch.head ") {
            s.branch = (rest != "(detached)").then(|| rest.to_string());
        } else if let Some(rest) = e.strip_prefix("# branch.upstream ") {
            s.upstream = Some(rest.to_string());
        } else if let Some(rest) = e.strip_prefix("# branch.ab ") {
            for part in rest.split(' ') {
                if let Some(n) = part.strip_prefix('+') {
                    s.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    s.behind = n.parse().unwrap_or(0);
                }
            }
        } else if let Some(rest) = e.strip_prefix("1 ") {
            // 1 XY sub mH mI mW hH hI path
            let mut f = rest.splitn(8, ' ');
            let xy: Vec<char> = f.next().unwrap_or("..").chars().collect();
            let path = f.nth(6).unwrap_or("").to_string();
            s.files.push(FileStatus {
                path,
                staged: change(xy[0]),
                unstaged: change(xy[1]),
            });
        } else if let Some(rest) = e.strip_prefix("2 ") {
            // 2 XY sub mH mI mW hH hI Xscore path \0 origPath
            let mut f = rest.splitn(9, ' ');
            let xy: Vec<char> = f.next().unwrap_or("..").chars().collect();
            let path = f.nth(7).unwrap_or("").to_string();
            entries.next(); // original path
            s.files.push(FileStatus {
                path,
                staged: change(xy[0]),
                unstaged: change(xy[1]),
            });
        } else if let Some(rest) = e.strip_prefix("u ") {
            let path = rest.splitn(10, ' ').nth(9).unwrap_or("").to_string();
            s.files.push(FileStatus {
                path,
                staged: None,
                unstaged: Some(Change::Conflicted),
            });
        } else if let Some(path) = e.strip_prefix("? ") {
            s.files.push(FileStatus {
                path: path.to_string(),
                staged: None,
                unstaged: Some(Change::Untracked),
            });
        }
    }
    s
}

pub fn status(root: &Path) -> io::Result<Status> {
    let out = checked(run(
        root,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
    )?)?;
    Ok(parse_status(&out))
}

pub fn stage(root: &Path, paths: &[&str]) -> io::Result<()> {
    let mut args = vec!["add", "--"];
    args.extend(paths);
    checked(run(root, &args)?).map(drop)
}

pub fn stage_all(root: &Path) -> io::Result<()> {
    checked(run(root, &["add", "-A"])?).map(drop)
}

pub fn unstage(root: &Path, paths: &[&str]) -> io::Result<()> {
    let mut args = vec!["restore", "--staged", "--"];
    args.extend(paths);
    checked(run(root, &args)?).map(drop)
}

/// Throw away unstaged changes (or delete an untracked file).
pub fn discard(root: &Path, path: &str, untracked: bool) -> io::Result<()> {
    if untracked {
        return std::fs::remove_file(root.join(path));
    }
    checked(run(root, &["restore", "--worktree", "--", path])?).map(drop)
}

pub fn commit(root: &Path, message: &str) -> io::Result<String> {
    checked(run(root, &["commit", "-m", message])?)
}

/// How long a push or pull may take before it's stopped.
pub const NETWORK_TIMEOUT: Duration = Duration::from_secs(180);

/// How long a stopped command gets to clean up (git removes its lock
/// files on SIGTERM) before it and its group are killed.
pub const STOP_GRACE: Duration = Duration::from_secs(2);

/// Run `cmd` to completion with `stdin` fed in, like `Command::output`,
/// but stop it when `cancel` is set or after `timeout`. Those come back
/// as `Interrupted` and `TimedOut` errors. The command runs in a process
/// group of its own (a Job on Windows), and stopping it stops the group
/// (hooks, ssh, credential helpers it started): SIGTERM, then SIGKILL
/// after [`STOP_GRACE`]. After a normal exit what it left running stays
/// (git's credential-cache and fsmonitor daemons).
pub fn output_limited(
    mut cmd: Command,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    cancel: &AtomicBool,
) -> io::Result<Output> {
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let tree = sai_host::Tree::spawn_keeping(&mut cmd)?;
    let (pin, pout, perr) = tree.with_child(|c| (c.stdin.take(), c.stdout.take(), c.stderr.take()));
    let feed = pin.zip(stdin).map(|(mut pipe, bytes)| {
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        })
    });
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = drain(pout.map(|p| Box::new(p) as _));
    let err = drain(perr.map(|p| Box::new(p) as _));
    let start = Instant::now();
    let status = loop {
        if let Some(status) = tree.try_wait() {
            break status;
        }
        let stop = if cancel.load(Ordering::Relaxed) {
            Some(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"))
        } else if start.elapsed() > timeout {
            Some(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("Timed out after {} s", timeout.as_secs()),
            ))
        } else {
            None
        };
        if let Some(e) = stop {
            tree.stop(STOP_GRACE);
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if let Some(f) = feed {
        let _ = f.join();
    }
    Ok(Output {
        status,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

/// A git command for talking to a remote: SSH may not prompt (a prompt
/// nobody can see would hang it), unless the user set up their own SSH
/// command.
fn network(root: &Path) -> Command {
    let custom = std::env::var_os("GIT_SSH_COMMAND").is_some()
        || std::env::var_os("GIT_SSH").is_some()
        || run(root, &["config", "--get", "core.sshCommand"])
            .is_ok_and(|o| o.status.success() && !o.stdout.trim_ascii().is_empty());
    if custom {
        git(root)
    } else {
        git_env(root, &[("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")])
    }
}

fn run_network(
    root: &Path,
    args: &[&str],
    timeout: Duration,
    cancel: &AtomicBool,
) -> io::Result<Output> {
    let mut cmd = network(root);
    cmd.args(args);
    output_limited(cmd, None, timeout, cancel)
}

pub fn push(root: &Path, cancel: &AtomicBool) -> io::Result<String> {
    push_within(root, NETWORK_TIMEOUT, cancel)
}

/// [`push`], stopped after `timeout` (a `TimedOut` error).
pub fn push_within(root: &Path, timeout: Duration, cancel: &AtomicBool) -> io::Result<String> {
    let start = Instant::now();
    let out = run_network(root, &["push"], timeout, cancel)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("has no upstream branch") {
            let left = timeout.saturating_sub(start.elapsed());
            return checked(run_network(
                root,
                &["push", "-u", "origin", "HEAD"],
                left,
                cancel,
            )?);
        }
    }
    checked(out).map(|s| if s.is_empty() { "Pushed".into() } else { s })
}

/// Split a one-file unified diff into its header (`diff --git`, `---`,
/// `+++` …) and each hunk's raw text, `@@` line included. Raw text keeps
/// markers like "\\ No newline at end of file" that a patch needs.
pub fn split_patch(diff: &str) -> (String, Vec<String>) {
    let mut header = String::new();
    let mut hunks: Vec<String> = Vec::new();
    for line in diff.split_inclusive('\n') {
        if line.starts_with("@@ ") {
            hunks.push(String::new());
        }
        match hunks.last_mut() {
            Some(h) => h.push_str(line),
            None => header.push_str(line),
        }
    }
    (header, hunks)
}

/// Apply a patch to the index only: stage it, or unstage it with `reverse`.
pub fn apply_to_index(root: &Path, patch: &str, reverse: bool) -> io::Result<()> {
    use std::io::Write;
    let mut args = vec!["apply", "--cached", "--whitespace=nowarn"];
    if reverse {
        args.push("--reverse");
    }
    args.push("-");
    let mut child = git(root)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(patch.as_bytes())?;
    checked(child.wait_with_output()?).map(|_| ())
}

/// Who last changed a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blame {
    pub author: String,
    /// Seconds since the Unix epoch.
    pub time: i64,
    pub summary: String,
    /// The line has edits that aren't committed yet.
    pub uncommitted: bool,
}

/// Blame one line (1-based) of `rel` as it reads in `contents` (the live
/// buffer, so unsaved edits don't shift line numbers).
pub fn blame_line(root: &Path, rel: &str, line: usize, contents: &str) -> io::Result<Blame> {
    use std::io::Write;
    let range = format!("{line},{line}");
    let mut child = git(root)
        .args([
            "blame",
            "--porcelain",
            "--contents",
            "-",
            "-L",
            &range,
            "--",
            rel,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let body = contents.to_string();
    // Write on a thread: git may fill stdout before it finishes reading.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(body.as_bytes());
    });
    let out = checked(child.wait_with_output()?)?;
    let _ = writer.join();
    parse_blame(&out).ok_or_else(|| io::Error::other("no blame for that line"))
}

fn parse_blame(porcelain: &str) -> Option<Blame> {
    let mut lines = porcelain.lines();
    let sha = lines.next()?.split(' ').next()?;
    let uncommitted = sha.chars().all(|c| c == '0');
    let (mut author, mut time, mut summary) = (String::new(), 0, String::new());
    for l in lines {
        if let Some(v) = l.strip_prefix("author ") {
            author = v.to_string();
        } else if let Some(v) = l.strip_prefix("author-time ") {
            time = v.parse().unwrap_or(0);
        } else if let Some(v) = l.strip_prefix("summary ") {
            summary = v.to_string();
        }
    }
    Some(Blame {
        author,
        time,
        summary,
        uncommitted,
    })
}

/// Local branch names, most recently committed first.
pub fn branches(root: &Path) -> io::Result<Vec<String>> {
    let out = checked(run(
        root,
        &[
            "branch",
            "--format=%(refname:short)",
            "--sort=-committerdate",
        ],
    )?)?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// Switch to a local branch. Git refuses if local changes would be lost.
pub fn switch(root: &Path, branch: &str) -> io::Result<String> {
    checked(run(root, &["switch", branch])?)
}

pub fn pull(root: &Path, cancel: &AtomicBool) -> io::Result<String> {
    pull_within(root, NETWORK_TIMEOUT, cancel)
}

/// [`pull`], stopped after `timeout` (a `TimedOut` error).
pub fn pull_within(root: &Path, timeout: Duration, cancel: &AtomicBool) -> io::Result<String> {
    checked(run_network(root, &["pull", "--ff-only"], timeout, cancel)?)
}

/// Unified diff for one file: staged (index vs HEAD) or working tree vs index.
/// Untracked files diff against /dev/null.
pub fn diff_text(root: &Path, path: &str, staged: bool, untracked: bool) -> io::Result<String> {
    if untracked {
        let out = run(
            root,
            &["diff", "--no-color", "--no-index", "--", "/dev/null", path],
        )?;
        // --no-index exits 1 when files differ; that's the normal case.
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let mut args = vec!["diff", "--no-color", "--no-ext-diff", "-U3"];
    if staged {
        args.push("--cached");
    }
    args.extend(["--", path]);
    checked(run(root, &args)?)
}

/// All staged changes, for commit-message generation.
pub fn staged_diff(root: &Path) -> io::Result<String> {
    checked(run(
        root,
        &[
            "diff",
            "--cached",
            "--no-color",
            "--no-ext-diff",
            "--stat",
            "-p",
            "-U2",
        ],
    )?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub header: String,
    pub lines: Vec<DiffLine>,
}

pub fn parse_diff(text: &str) -> Vec<Hunk> {
    let mut hunks: Vec<Hunk> = Vec::new();
    let (mut old_no, mut new_no) = (0u32, 0u32);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("@@ ") {
            // @@ -a,b +c,d @@ context
            let mut parts = rest.split(' ');
            let old = parts.next().unwrap_or("-0").trim_start_matches('-');
            let new = parts.next().unwrap_or("+0").trim_start_matches('+');
            old_no = old
                .split(',')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            new_no = new
                .split(',')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            hunks.push(Hunk {
                header: line.to_string(),
                lines: Vec::new(),
            });
            continue;
        }
        let Some(h) = hunks.last_mut() else { continue };
        let (kind, body) = match line.chars().next() {
            Some('+') => (LineKind::Added, &line[1..]),
            Some('-') => (LineKind::Removed, &line[1..]),
            Some(' ') => (LineKind::Context, &line[1..]),
            Some('\\') => continue, // "\ No newline at end of file"
            None => (LineKind::Context, ""),
            _ => continue,
        };
        let (o, n) = match kind {
            LineKind::Context => {
                old_no += 1;
                new_no += 1;
                (Some(old_no - 1), Some(new_no - 1))
            }
            LineKind::Added => {
                new_no += 1;
                (None, Some(new_no - 1))
            }
            LineKind::Removed => {
                old_no += 1;
                (Some(old_no - 1), None)
            }
        };
        h.lines.push(DiffLine {
            kind,
            old_no: o,
            new_no: n,
            text: body.to_string(),
        });
    }
    hunks
}

/// Pair lines for a side-by-side view: removals on the left line up with
/// additions on the right within each change block.
pub fn side_by_side(hunk: &Hunk) -> Vec<(Option<&DiffLine>, Option<&DiffLine>)> {
    let mut rows = Vec::new();
    let mut i = 0;
    let lines = &hunk.lines;
    while i < lines.len() {
        match lines[i].kind {
            LineKind::Context => {
                rows.push((Some(&lines[i]), Some(&lines[i])));
                i += 1;
            }
            _ => {
                let start = i;
                while i < lines.len() && lines[i].kind == LineKind::Removed {
                    i += 1;
                }
                let removed = &lines[start..i];
                let add_start = i;
                while i < lines.len() && lines[i].kind == LineKind::Added {
                    i += 1;
                }
                let added = &lines[add_start..i];
                for k in 0..removed.len().max(added.len()) {
                    rows.push((removed.get(k), added.get(k)));
                }
            }
        }
    }
    rows
}

/// The committed (HEAD) text of `file`, or `None` if it isn't tracked.
pub fn head_text(file: &Path) -> Option<String> {
    let dir = file.parent()?;
    let root = repo_root(dir)?;
    let real = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let real_root = std::fs::canonicalize(&root).unwrap_or(root.clone());
    let rel = real.strip_prefix(&real_root).ok()?;
    let rel = rel.to_string_lossy().replace('\\', "/");
    let out = run(&root, &["show", &format!("HEAD:{rel}")]).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// How a line differs from HEAD, for editor gutter marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineMark {
    Added,
    Modified,
    /// Lines were removed just above this one.
    DeletedAbove,
}

/// Marks for `new`'s lines against `old`: (line range in `new`, mark).
/// Deletions at the very end mark the last line.
pub fn line_marks(old: &str, new: &str) -> Vec<(std::ops::Range<usize>, LineMark)> {
    use similar::{DiffOp, TextDiff};
    let diff = TextDiff::configure()
        .algorithm(similar::Algorithm::Patience)
        .diff_lines(old, new);
    // Editor rows: a trailing newline leaves an empty last row.
    let new_lines = new.split('\n').count().max(1);
    let mut out = Vec::new();
    for op in diff.ops() {
        match *op {
            DiffOp::Equal { .. } => {}
            DiffOp::Insert {
                new_index, new_len, ..
            } => out.push((new_index..new_index + new_len, LineMark::Added)),
            DiffOp::Replace {
                new_index, new_len, ..
            } => out.push((new_index..new_index + new_len, LineMark::Modified)),
            DiffOp::Delete { new_index, .. } => {
                let at = new_index.min(new_lines - 1);
                out.push((at..at + 1, LineMark::DeletedAbove))
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2() {
        let text = "# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 aaa bbb src/a.rs\0\
1 A. N... 000000 100644 100644 000 ccc new.rs\0\
2 R. N... 100644 100644 100644 ddd eee R100 b.rs\0old_b.rs\0\
? untracked.txt\0";
        let s = parse_status(text);
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert_eq!((s.ahead, s.behind), (2, 1));
        assert_eq!(s.files.len(), 4);
        assert_eq!(
            s.files[0],
            FileStatus {
                path: "src/a.rs".into(),
                staged: None,
                unstaged: Some(Change::Modified)
            }
        );
        assert_eq!(s.files[1].staged, Some(Change::Added));
        assert_eq!(s.files[2].path, "b.rs");
        assert_eq!(s.files[3].unstaged, Some(Change::Untracked));
    }

    #[test]
    fn parses_unified_diff_and_pairs_lines() {
        let d = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@ fn\n a\n-b\n+B\n c\n";
        let h = parse_diff(d);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].lines.len(), 4);
        assert_eq!(
            h[0].lines[1],
            DiffLine {
                kind: LineKind::Removed,
                old_no: Some(2),
                new_no: None,
                text: "b".into()
            }
        );
        assert_eq!(h[0].lines[2].new_no, Some(2));
        let rows = side_by_side(&h[0]);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].0.unwrap().text, "b");
        assert_eq!(rows[1].1.unwrap().text, "B");
    }

    #[test]
    fn real_repo_roundtrip() {
        let dir = std::env::temp_dir().join(format!("sai-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ok = |args: &[&str]| assert!(run(&dir, args).unwrap().status.success(), "{args:?}");
        ok(&["init", "-q", "-b", "main"]);
        ok(&["config", "core.autocrlf", "false"]);
        ok(&["config", "user.email", "t@example.com"]);
        ok(&["config", "user.name", "t"]);
        std::fs::write(dir.join("f.txt"), "one\n").unwrap();
        let s = status(&dir).unwrap();
        assert_eq!(s.files[0].unstaged, Some(Change::Untracked));
        stage(&dir, &["f.txt"]).unwrap();
        commit(&dir, "init").unwrap();
        std::fs::write(dir.join("f.txt"), "two\n").unwrap();
        let d = diff_text(&dir, "f.txt", false, false).unwrap();
        let h = parse_diff(&d);
        assert_eq!(
            h[0].lines
                .iter()
                .filter(|l| l.kind == LineKind::Added)
                .count(),
            1
        );
        assert_eq!(
            dunce::canonicalize(repo_root(&dir).unwrap()).unwrap(),
            dunce::canonicalize(&dir).unwrap()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn marks() {
        use super::{LineMark::*, line_marks};
        let old = "a\nb\nc\nd\n";
        assert_eq!(line_marks(old, old), vec![]);
        assert_eq!(line_marks(old, "a\nB\nc\nd\n"), vec![(1..2, Modified)]);
        assert_eq!(line_marks(old, "a\nb\nnew\nc\nd\n"), vec![(2..3, Added)]);
        assert_eq!(line_marks(old, "a\nc\nd\n"), vec![(1..2, DeletedAbove)]);
        assert_eq!(line_marks(old, "a\nb\nc\n"), vec![(3..4, DeletedAbove)]);
    }

    #[test]
    fn stage_one_hunk() {
        use super::{apply_to_index, diff_text, split_patch, staged_diff};
        let dir = std::env::temp_dir().join(format!("sai-git-hunk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .current_dir(&dir)
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "core.autocrlf", "false"]);
        let lines: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
        std::fs::write(dir.join("f.txt"), lines.join("\n") + "\n").unwrap();
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "init",
        ]);
        let mut edited = lines.clone();
        edited[1] = "line 2 changed".into();
        edited[27] = "line 28 changed".into();
        std::fs::write(dir.join("f.txt"), edited.join("\n") + "\n").unwrap();

        let diff = diff_text(&dir, "f.txt", false, false).unwrap();
        let (header, hunks) = split_patch(&diff);
        assert!(header.contains("+++ b/f.txt"));
        assert_eq!(hunks.len(), 2);
        apply_to_index(&dir, &(header.clone() + &hunks[0]), false).unwrap();
        let staged = staged_diff(&dir).unwrap();
        assert!(staged.contains("+line 2 changed") && !staged.contains("line 28 changed"));
        // And back out again.
        let staged_file = diff_text(&dir, "f.txt", true, false).unwrap();
        let (h2, hunks2) = split_patch(&staged_file);
        apply_to_index(&dir, &(h2 + &hunks2[0]), true).unwrap();
        assert!(staged_diff(&dir).unwrap().trim().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blame_porcelain() {
        let text = "1234abcd 2 2 1\nauthor Someone\nauthor-mail <s@x>\nauthor-time 1700000000\nsummary Fix the thing\nfilename f\n\tline\n";
        let b = super::parse_blame(text).unwrap();
        assert_eq!(b.author, "Someone");
        assert_eq!(b.time, 1_700_000_000);
        assert_eq!(b.summary, "Fix the thing");
        assert!(!b.uncommitted);
        assert!(super::parse_blame("0000000000000000000000000000000000000000 1 1 1\nauthor External file (--contents)\n").unwrap().uncommitted);
    }

    /// A stopped command's children (a hook, ssh) stop with it.
    #[cfg(target_os = "linux")]
    #[test]
    fn stopping_ends_the_whole_group() {
        let dir = std::env::temp_dir().join(format!("sai-git-group-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("pid");
        let mut sh = Command::new("sh");
        sh.arg("-c")
            .arg("sleep 30 & echo $! > \"$1\"; wait")
            .arg("sh")
            .arg(&pidfile);
        let never = AtomicBool::new(false);
        let e = output_limited(sh, None, Duration::from_millis(300), &never).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        let pid = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .to_string();
        let gone = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|s| s.split(' ').nth(2) == Some("Z"))
                .unwrap_or(true)
        };
        let end = Instant::now() + Duration::from_secs(5);
        while !gone() {
            assert!(Instant::now() < end, "child {pid} outlived its group");
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a command leaves running after a normal exit stays (git's
    /// credential-cache daemon).
    #[cfg(target_os = "linux")]
    #[test]
    fn helpers_outlive_a_normal_exit() {
        let dir = std::env::temp_dir().join(format!("sai-git-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("pid");
        let mut sh = Command::new("sh");
        // The helper's output goes elsewhere, as a daemon's does, so the
        // pipes close when `sh` exits.
        sh.arg("-c")
            .arg("sleep 30 >/dev/null 2>&1 & echo $! > \"$1\"")
            .arg("sh")
            .arg(&pidfile);
        let never = AtomicBool::new(false);
        let out = output_limited(sh, None, Duration::from_secs(10), &never).unwrap();
        assert!(out.status.success());
        let pid = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .to_string();
        std::thread::sleep(Duration::from_millis(200));
        let alive = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|s| s.split(' ').nth(2) != Some("Z"));
        assert!(alive, "helper {pid} was killed after a normal exit");
        // Clean up the helper.
        let _ = Command::new("kill").arg(&pid).status();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn literal_pathspecs() {
        let dir = std::env::temp_dir().join(format!("sai-git-literal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ok = |args: &[&str]| assert!(run(&dir, args).unwrap().status.success(), "{args:?}");
        ok(&["init", "-q"]);
        std::fs::write(dir.join("a[1].txt"), "x").unwrap();
        std::fs::write(dir.join("a1.txt"), "y").unwrap();
        stage(&dir, &["a[1].txt"]).unwrap();
        let s = status(&dir).unwrap();
        let staged: Vec<&str> = s
            .files
            .iter()
            .filter(|f| f.staged.is_some())
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(staged, vec!["a[1].txt"]);
        // Magic is just a (missing) file name.
        assert!(stage(&dir, &[":/a1.txt"]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn limited_output_times_out_and_cancels() {
        let never = AtomicBool::new(false);
        let mut cat = Command::new("cat");
        cat.arg("-");
        let out =
            output_limited(cat, Some(b"abc".to_vec()), Duration::from_secs(5), &never).unwrap();
        assert_eq!(out.stdout, b"abc");
        let mut sleep = Command::new("sleep");
        sleep.arg("5");
        let e = output_limited(sleep, None, Duration::from_millis(100), &never).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        let stop = AtomicBool::new(true);
        let mut sleep = Command::new("sleep");
        sleep.arg("5");
        let e = output_limited(sleep, None, Duration::from_secs(5), &stop).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    }
}
