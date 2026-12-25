//! Per-chat git worktrees: create, remove, summarize work and merge back.

use std::{collections::BTreeMap, io, path::Path};

use crate::{checked, diff_text, git_env, run};

fn p(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other("path is not valid UTF-8"))
}

/// Full sha of `HEAD`.
pub fn head(repo: &Path) -> io::Result<String> {
    Ok(checked(run(repo, &["rev-parse", "HEAD"])?)?
        .trim()
        .to_string())
}

/// `dir` relative to its repo's top level (empty at the root), as git
/// reports it, so it survives symlinked paths.
pub fn repo_prefix(dir: &Path) -> Option<std::path::PathBuf> {
    let out = checked(run(dir, &["rev-parse", "--show-prefix"]).ok()?).ok()?;
    Some(std::path::PathBuf::from(out.trim()))
}

fn branch_exists(repo: &Path, branch: &str) -> io::Result<bool> {
    let r = format!("refs/heads/{branch}");
    Ok(run(repo, &["show-ref", "--verify", "--quiet", &r])?
        .status
        .success())
}

/// Check out `branch` in a new worktree at `path`. An existing branch is
/// reused as is (never reset); a missing one is created from `HEAD`.
pub fn worktree_add(repo: &Path, path: &Path, branch: &str) -> io::Result<()> {
    let _ = run(repo, &["worktree", "prune"])?;
    let path = p(path)?;
    let out = if branch_exists(repo, branch)? {
        run(repo, &["worktree", "add", path, branch])?
    } else {
        run(repo, &["worktree", "add", "-b", branch, path, "HEAD"])?
    };
    checked(out).map(|_| ())
}

/// Check out a new `branch` made at commit `base` in a new worktree at
/// `path`. An existing branch is reused as is.
pub fn worktree_add_at(repo: &Path, path: &Path, branch: &str, base: &str) -> io::Result<()> {
    let _ = run(repo, &["worktree", "prune"])?;
    let path = p(path)?;
    let out = if branch_exists(repo, branch)? {
        run(repo, &["worktree", "add", path, branch])?
    } else {
        run(repo, &["worktree", "add", "-b", branch, path, base])?
    };
    checked(out).map(|_| ())
}

/// The full sha `rev` names, if it names a commit here.
pub fn commit_of(repo: &Path, rev: &str) -> Option<String> {
    let spec = format!("{rev}^{{commit}}");
    let out = run(repo, &["rev-parse", "--verify", "--quiet", &spec]).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// How many commits `range` (`a..b`, or `b --not …` args) holds.
pub fn count_commits(repo: &Path, range: &[&str]) -> io::Result<usize> {
    let mut args = vec!["rev-list", "--count"];
    args.extend_from_slice(range);
    Ok(checked(run(repo, &args)?)?.trim().parse().unwrap_or(0))
}

/// Write a bundle of `tip` (a ref name) to `out`, leaving out what
/// `exclude` (revs, or `--remotes=origin`) already holds. Errors when that
/// leaves nothing to send.
pub fn bundle_create(repo: &Path, out: &Path, tip: &str, exclude: &[&str]) -> io::Result<()> {
    let out = p(out)?;
    let mut args = vec!["bundle", "create", "--quiet", out, tip];
    if !exclude.is_empty() {
        args.push("--not");
        args.extend_from_slice(exclude);
    }
    checked(run(repo, &args)?).map(|_| ())
}

/// Fetch `src` (a ref in the bundle at `file`) into the local ref `dst`
/// (forced).
pub fn bundle_fetch(repo: &Path, file: &Path, src: &str, dst: &str) -> io::Result<()> {
    let spec = format!("+{src}:{dst}");
    checked(run(repo, &["fetch", "--quiet", p(file)?, &spec])?).map(|_| ())
}

/// Point `name` (a full ref) at `rev`.
pub fn update_ref(repo: &Path, name: &str, rev: &str) -> io::Result<()> {
    checked(run(repo, &["update-ref", name, rev])?).map(|_| ())
}

/// Remove the ref `name`, if it's there.
pub fn delete_ref(repo: &Path, name: &str) {
    let _ = run(repo, &["update-ref", "-d", name]);
}

/// Remove a worktree (even with changes). Ok if it is already gone.
pub fn worktree_remove(repo: &Path, path: &Path) -> io::Result<()> {
    if path.exists() {
        checked(run(repo, &["worktree", "remove", "--force", p(path)?])?)?;
    }
    checked(run(repo, &["worktree", "prune"])?).map(|_| ())
}

/// Lock a worktree so `git worktree remove --force` and `prune` leave it be.
pub fn worktree_lock(repo: &Path, path: &Path, reason: &str) -> io::Result<()> {
    checked(run(
        repo,
        &["worktree", "lock", "--reason", reason, p(path)?],
    )?)
    .map(|_| ())
}

/// Unlock a worktree. Ok if it isn't locked.
pub fn worktree_unlock(repo: &Path, path: &Path) -> io::Result<()> {
    if worktree_lock_reason(repo, path).is_none() {
        return Ok(());
    }
    checked(run(repo, &["worktree", "unlock", p(path)?])?).map(|_| ())
}

fn same_path(a: &Path, b: &Path) -> bool {
    // A deleted worktree folder can't be canonicalized; resolve its parent.
    fn canon(p: &Path) -> Option<std::path::PathBuf> {
        dunce::canonicalize(p)
            .ok()
            .or_else(|| Some(dunce::canonicalize(p.parent()?).ok()?.join(p.file_name()?)))
    }
    a == b || matches!((canon(a), canon(b)), (Some(x), Some(y)) if x == y)
}

/// Why the worktree at `path` is locked (empty if no reason was given),
/// or None when it isn't locked (or git can't tell).
pub fn worktree_lock_reason(repo: &Path, path: &Path) -> Option<String> {
    let out = checked(run(repo, &["worktree", "list", "--porcelain"]).ok()?).ok()?;
    for block in out.split("\n\n") {
        let mut lines = block.lines();
        let Some(wt) = lines.next().and_then(|l| l.strip_prefix("worktree ")) else {
            continue;
        };
        if !same_path(Path::new(wt), path) {
            continue;
        }
        return lines.find_map(|l| {
            if l == "locked" {
                Some(String::new())
            } else {
                l.strip_prefix("locked ").map(str::to_string)
            }
        });
    }
    None
}

/// Ignored entries under `dir` (`ls-files --others --ignored --directory`):
/// paths relative to `dir`, directories ending in `/`.
pub fn ignored_entries(dir: &Path) -> io::Result<Vec<String>> {
    let out = checked(run(
        dir,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
    )?)?;
    Ok(out
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect())
}

/// The repository's shared git dir (the main `.git`, even from a worktree).
pub fn common_dir(dir: &Path) -> io::Result<std::path::PathBuf> {
    let out = checked(run(dir, &["rev-parse", "--git-common-dir"])?)?;
    let common = std::path::PathBuf::from(out.trim());
    Ok(if common.is_absolute() {
        common
    } else {
        dir.join(common)
    })
}

/// Delete a branch even if unmerged. Ok if it doesn't exist.
pub fn branch_delete(repo: &Path, branch: &str) -> io::Result<()> {
    if !branch_exists(repo, branch)? {
        return Ok(());
    }
    checked(run(repo, &["branch", "-D", branch])?).map(|_| ())
}

/// The checked-out branch of `dir`, or None when detached.
pub fn current_branch(dir: &Path) -> Option<String> {
    let out = checked(run(dir, &["branch", "--show-current"]).ok()?).ok()?;
    let b = out.trim();
    (!b.is_empty()).then(|| b.to_string())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkSummary {
    /// Merge base of the worktree and main.
    pub base: String,
    pub files: Vec<String>,
    pub added: u32,
    pub removed: u32,
}

impl WorkSummary {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// Everything the worktree has done since it forked from `main_head`:
/// commits, uncommitted edits and untracked files together.
pub fn work_since(worktree: &Path, main_head: &str) -> io::Result<WorkSummary> {
    let base = checked(run(worktree, &["merge-base", "HEAD", main_head])?)?
        .trim()
        .to_string();
    let mut files: BTreeMap<String, ()> = BTreeMap::new();
    let (mut added, mut removed) = (0u32, 0u32);
    let num = checked(run(
        worktree,
        &["diff", "--numstat", "--no-renames", "-z", &base],
    )?)?;
    // -z: "<added>\t<removed>\t<path>\0" per file.
    for rec in num.split('\0').filter(|r| !r.is_empty()) {
        let mut it = rec.splitn(3, '\t');
        let (a, r, f) = (it.next(), it.next(), it.next());
        if let (Some(a), Some(r), Some(f)) = (a, r, f) {
            added = added.saturating_add(a.parse::<u32>().unwrap_or(0));
            removed = removed.saturating_add(r.parse::<u32>().unwrap_or(0));
            files.insert(f.to_string(), ());
        }
    }
    let un = checked(run(
        worktree,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?)?;
    for f in un.split('\0').filter(|f| !f.is_empty()) {
        let lines = std::fs::read(worktree.join(f))
            .map(|b| b.iter().filter(|&&c| c == b'\n').count() as u32)
            .unwrap_or(0);
        added = added.saturating_add(lines);
        files.insert(f.to_string(), ());
    }
    Ok(WorkSummary {
        base,
        files: files.into_keys().collect(),
        added,
        removed,
    })
}

/// One patch of everything the worktree has done since it forked from
/// `main_head`: commits, uncommitted edits and untracked files together,
/// ready for `git apply` (binary files included). The worktree's own index
/// is left alone: a throwaway index collects the files.
pub fn patch_since(worktree: &Path, main_head: &str) -> io::Result<String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = checked(run(worktree, &["merge-base", "HEAD", main_head])?)?
        .trim()
        .to_string();
    let index = std::env::temp_dir().join(format!(
        "sai-patch-index-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let idx = p(&index)?.to_string();
    let git = |args: &[&str]| -> io::Result<String> {
        checked(
            git_env(worktree, &[("GIT_INDEX_FILE", idx.as_str())])
                .args(args)
                .output()?,
        )
    };
    let r = git(&["read-tree", "HEAD"])
        .and_then(|_| git(&["add", "-A"]))
        .and_then(|_| {
            git(&[
                "diff",
                "--cached",
                "--binary",
                "--no-color",
                "--no-ext-diff",
                &base,
            ])
        });
    let _ = std::fs::remove_file(&index);
    r
}

/// Diff of one file against `base`, falling back to an untracked-file diff.
pub fn diff_against(worktree: &Path, base: &str, rel: &str) -> io::Result<String> {
    let d = checked(run(
        worktree,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "-U3",
            base,
            "--",
            rel,
        ],
    )?)?;
    if !d.is_empty() {
        return Ok(d);
    }
    let un = checked(run(
        worktree,
        &["ls-files", "--others", "--exclude-standard", "--", rel],
    )?)?;
    if un.trim().is_empty() {
        return Ok(d);
    }
    diff_text(worktree, rel, false, true)
}

/// Commit everything in the worktree. Returns whether a commit was made.
pub fn commit_all(worktree: &Path, message: &str) -> io::Result<bool> {
    checked(run(worktree, &["add", "-A"])?)?;
    if run(worktree, &["diff", "--cached", "--quiet"])?
        .status
        .success()
    {
        return Ok(false);
    }
    checked(run(worktree, &["commit", "-q", "-m", message])?)?;
    Ok(true)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged,
    /// Conflicting changes; the merge was aborted and `repo` is untouched.
    Conflict(String),
    /// Git refused to start the merge (e.g. dirty main); nothing changed.
    Refused(String),
}

/// Merge `branch` into the checked-out branch of `repo` with a merge commit.
pub fn merge_into(repo: &Path, branch: &str, message: &str) -> io::Result<MergeOutcome> {
    // A merge the user already has in progress is theirs: never touch it.
    if run(repo, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])?
        .status
        .success()
    {
        return Ok(MergeOutcome::Refused(
            "a merge is already in progress in the main checkout".into(),
        ));
    }
    // Merging into a detached HEAD would leave the chat's commits reachable
    // from nothing once its branch is deleted.
    if !run(repo, &["symbolic-ref", "-q", "HEAD"])?.status.success() {
        return Ok(MergeOutcome::Refused(
            "the main checkout isn't on a branch".into(),
        ));
    }
    for name in [
        "rebase-merge",
        "rebase-apply",
        "REVERT_HEAD",
        "CHERRY_PICK_HEAD",
    ] {
        let at = checked(run(repo, &["rev-parse", "--git-path", name])?)?;
        let at = std::path::PathBuf::from(at.trim());
        let at = if at.is_absolute() { at } else { repo.join(at) };
        if at.exists() {
            return Ok(MergeOutcome::Refused(
                "a rebase, revert or cherry-pick is in progress in the main checkout".into(),
            ));
        }
    }
    let out = run(repo, &["merge", "--no-ff", "-m", message, branch])?;
    if out.status.success() {
        return Ok(MergeOutcome::Merged);
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if run(repo, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])?
        .status
        .success()
    {
        checked(run(repo, &["merge", "--abort"])?)?;
        let text = if stdout.is_empty() {
            stderr
        } else {
            format!("{stdout}\n{stderr}").trim().to_string()
        };
        return Ok(MergeOutcome::Conflict(text));
    }
    Ok(MergeOutcome::Refused(if stderr.is_empty() {
        stdout
    } else {
        stderr
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU32, Ordering},
    };

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn ok(dir: &Path, args: &[&str]) {
        assert!(run(dir, args).unwrap().status.success(), "{args:?}");
    }

    /// (guard, repo, worktree path) with `a.txt = "one\n"` committed on main.
    fn repo() -> (TempDir, PathBuf, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "sai-git-wt-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        ok(&repo, &["init", "-q", "-b", "main"]);
        // Windows runners default to autocrlf; keep checkouts byte-exact.
        ok(&repo, &["config", "core.autocrlf", "false"]);
        ok(&repo, &["config", "user.email", "t@example.com"]);
        ok(&repo, &["config", "user.name", "t"]);
        ok(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        ok(&repo, &["add", "a.txt"]);
        ok(&repo, &["commit", "-q", "-m", "init"]);
        let wt = root.join("wt");
        (TempDir(root), repo, wt)
    }

    #[test]
    fn prefix_is_relative_to_toplevel() {
        let (_g, repo, _wt) = repo();
        std::fs::create_dir_all(repo.join("sub/deep")).unwrap();
        assert_eq!(repo_prefix(&repo), Some(std::path::PathBuf::new()));
        assert_eq!(
            repo_prefix(&repo.join("sub/deep")),
            Some(std::path::PathBuf::from("sub/deep"))
        );
    }

    #[test]
    fn add_creates_branch_from_head() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "one\n");
        assert_eq!(current_branch(&wt), Some("sai/abc".into()));
    }

    #[test]
    fn add_reuses_existing_branch() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        std::fs::write(wt.join("b.txt"), "b\n").unwrap();
        assert!(commit_all(&wt, "b").unwrap());
        let before = head(&wt).unwrap();
        worktree_remove(&repo, &wt).unwrap();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        assert!(wt.join("b.txt").exists());
        assert_eq!(head(&wt).unwrap(), before);
    }

    #[test]
    fn remove_and_delete_are_idempotent() {
        let (_g, repo, wt) = repo();
        worktree_remove(&repo, &wt).unwrap();
        branch_delete(&repo, "sai/nope").unwrap();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        worktree_remove(&repo, &wt).unwrap();
        branch_delete(&repo, "sai/abc").unwrap();
        branch_delete(&repo, "sai/abc").unwrap();
    }

    #[test]
    fn work_since_counts_commits_edits_and_untracked() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        assert!(work_since(&wt, &head(&repo).unwrap()).unwrap().is_empty());
        std::fs::write(wt.join("c.txt"), "1\n2\n").unwrap();
        assert!(commit_all(&wt, "c").unwrap());
        std::fs::write(wt.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(wt.join("new.txt"), "x\ny\nz\n").unwrap();
        let s = work_since(&wt, &head(&repo).unwrap()).unwrap();
        assert_eq!(s.files, ["a.txt", "c.txt", "new.txt"]);
        assert_eq!((s.added, s.removed), (6, 0));
        let d = diff_against(&wt, &s.base, "new.txt").unwrap();
        assert!(d.contains("+x"), "{d}");
        let d = diff_against(&wt, &s.base, "c.txt").unwrap();
        assert!(d.contains("+2"), "{d}");
    }

    #[test]
    fn work_since_ignores_main_moving_on() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        std::fs::write(repo.join("z.txt"), "z\n").unwrap();
        ok(&repo, &["add", "z.txt"]);
        ok(&repo, &["commit", "-q", "-m", "z"]);
        assert!(work_since(&wt, &head(&repo).unwrap()).unwrap().is_empty());
    }

    #[test]
    fn merge_brings_work_into_main() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        std::fs::write(wt.join("a.txt"), "edited\n").unwrap();
        assert!(commit_all(&wt, "m").unwrap());
        assert!(!commit_all(&wt, "again").unwrap());
        assert_eq!(
            merge_into(&repo, "sai/abc", "Merge chat").unwrap(),
            MergeOutcome::Merged
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "edited\n"
        );
    }

    #[test]
    fn merge_conflict_aborts_cleanly() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        std::fs::write(wt.join("a.txt"), "theirs\n").unwrap();
        assert!(commit_all(&wt, "t").unwrap());
        std::fs::write(repo.join("a.txt"), "ours\n").unwrap();
        ok(&repo, &["commit", "-q", "-am", "o"]);
        let before = head(&repo).unwrap();
        assert!(matches!(
            merge_into(&repo, "sai/abc", "Merge chat").unwrap(),
            MergeOutcome::Conflict(_)
        ));
        assert_eq!(head(&repo).unwrap(), before);
        assert!(
            checked(run(&repo, &["status", "--porcelain"]).unwrap())
                .unwrap()
                .is_empty()
        );
        assert!(
            !run(&repo, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])
                .unwrap()
                .status
                .success()
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "ours\n"
        );
    }

    #[test]
    fn merge_refused_when_main_dirty() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        std::fs::write(wt.join("a.txt"), "theirs\n").unwrap();
        assert!(commit_all(&wt, "t").unwrap());
        std::fs::write(repo.join("a.txt"), "dirty\n").unwrap();
        let before = head(&repo).unwrap();
        assert!(matches!(
            merge_into(&repo, "sai/abc", "Merge chat").unwrap(),
            MergeOutcome::Refused(_)
        ));
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "dirty\n"
        );
        assert_eq!(head(&repo).unwrap(), before);
    }

    #[test]
    fn merge_refused_when_merge_in_progress() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        std::fs::write(wt.join("a.txt"), "theirs\n").unwrap();
        assert!(commit_all(&wt, "t").unwrap());
        ok(&repo, &["branch", "other", "main"]);
        ok(&repo, &["switch", "-q", "other"]);
        std::fs::write(repo.join("a.txt"), "other\n").unwrap();
        ok(&repo, &["commit", "-q", "-am", "o"]);
        ok(&repo, &["switch", "-q", "main"]);
        std::fs::write(repo.join("a.txt"), "main\n").unwrap();
        ok(&repo, &["commit", "-q", "-am", "m"]);
        // User's own conflicted merge, partly resolved by hand.
        assert!(!run(&repo, &["merge", "other"]).unwrap().status.success());
        std::fs::write(repo.join("a.txt"), "resolving\n").unwrap();
        assert!(matches!(
            merge_into(&repo, "sai/abc", "Merge chat").unwrap(),
            MergeOutcome::Refused(_)
        ));
        assert!(
            run(&repo, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])
                .unwrap()
                .status
                .success()
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "resolving\n"
        );
    }

    #[test]
    fn merge_refused_when_main_detached() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        std::fs::write(wt.join("a.txt"), "theirs\n").unwrap();
        assert!(commit_all(&wt, "t").unwrap());
        ok(&repo, &["switch", "-q", "--detach", "main"]);
        let before = head(&repo).unwrap();
        assert!(matches!(
            merge_into(&repo, "sai/abc", "Merge chat").unwrap(),
            MergeOutcome::Refused(_)
        ));
        assert_eq!(head(&repo).unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "one\n"
        );
    }

    #[test]
    fn merge_refused_when_rebase_or_pick_in_progress() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        std::fs::write(wt.join("a.txt"), "theirs\n").unwrap();
        assert!(commit_all(&wt, "t").unwrap());
        let before = head(&repo).unwrap();
        for marker in ["rebase-merge", "rebase-apply"] {
            let m = repo.join(".git").join(marker);
            std::fs::create_dir_all(&m).unwrap();
            assert!(matches!(
                merge_into(&repo, "sai/abc", "Merge chat").unwrap(),
                MergeOutcome::Refused(_)
            ));
            std::fs::remove_dir_all(&m).unwrap();
        }
        for marker in ["REVERT_HEAD", "CHERRY_PICK_HEAD"] {
            let m = repo.join(".git").join(marker);
            std::fs::write(&m, format!("{before}\n")).unwrap();
            assert!(matches!(
                merge_into(&repo, "sai/abc", "Merge chat").unwrap(),
                MergeOutcome::Refused(_)
            ));
            std::fs::remove_file(&m).unwrap();
        }
        assert_eq!(head(&repo).unwrap(), before);
        assert_eq!(
            merge_into(&repo, "sai/abc", "Merge chat").unwrap(),
            MergeOutcome::Merged
        );
    }

    #[test]
    fn lock_unlock_and_reason() {
        let (_g, repo, wt) = repo();
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        assert_eq!(worktree_lock_reason(&repo, &wt), None);
        worktree_unlock(&repo, &wt).unwrap();
        worktree_lock(&repo, &wt, "sai-rs 42").unwrap();
        assert_eq!(
            worktree_lock_reason(&repo, &wt).as_deref(),
            Some("sai-rs 42")
        );
        // Readable from inside the worktree too.
        assert_eq!(worktree_lock_reason(&wt, &wt).as_deref(), Some("sai-rs 42"));
        // A locked worktree survives a plain forced remove.
        assert!(worktree_remove(&repo, &wt).is_err());
        assert!(wt.exists());
        worktree_unlock(&repo, &wt).unwrap();
        assert_eq!(worktree_lock_reason(&repo, &wt), None);
        worktree_remove(&repo, &wt).unwrap();
        assert!(!wt.exists());
    }

    #[test]
    fn ignored_entries_and_common_dir() {
        let (_g, repo, wt) = repo();
        std::fs::write(repo.join(".gitignore"), ".env\nnode_modules/\n").unwrap();
        ok(&repo, &["add", ".gitignore"]);
        ok(&repo, &["commit", "-q", "-m", "ignore"]);
        std::fs::write(repo.join(".env"), "K=1").unwrap();
        std::fs::create_dir_all(repo.join("node_modules/p")).unwrap();
        std::fs::write(repo.join("node_modules/p/i.js"), "x").unwrap();
        let mut e = ignored_entries(&repo).unwrap();
        e.sort();
        assert_eq!(e, [".env", "node_modules/"]);
        worktree_add(&repo, &wt, "sai/abc").unwrap();
        let canon = |p: PathBuf| dunce::canonicalize(p).unwrap();
        assert_eq!(canon(common_dir(&wt).unwrap()), canon(repo.join(".git")));
        assert_eq!(canon(common_dir(&repo).unwrap()), canon(repo.join(".git")));
    }

    #[test]
    fn patch_since_carries_commits_edits_and_new_files() {
        let (_g, repo, wt) = repo();
        let main = head(&repo).unwrap();
        worktree_add(&repo, &wt, "sai/patch").unwrap();
        std::fs::write(wt.join("a.txt"), "two\n").unwrap();
        ok(&wt, &["commit", "-q", "-am", "two"]);
        std::fs::write(wt.join("a.txt"), "three\n").unwrap();
        std::fs::write(wt.join("new.txt"), "fresh\n").unwrap();
        let patch = patch_since(&wt, &main).unwrap();
        assert!(patch.contains("+three"), "{patch}");
        assert!(
            patch.contains("new.txt") && patch.contains("+fresh"),
            "{patch}"
        );
        // The worktree's own index is untouched: new.txt is still untracked.
        let st = checked(run(&wt, &["status", "--porcelain"]).unwrap()).unwrap();
        assert!(st.contains("?? new.txt"), "{st}");
        // And it applies to main.
        let file = repo.join("p.diff");
        std::fs::write(&file, &patch).unwrap();
        ok(&repo, &["apply", file.to_str().unwrap()]);
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "three\n"
        );
    }

    #[test]
    fn bundles_carry_only_new_commits_between_clones() {
        let (_g, repo, wt) = repo();
        // A second clone, standing in for the other machine.
        let other = wt.with_file_name("other");
        ok(
            repo.parent().unwrap(),
            &[
                "clone",
                "-q",
                repo.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        ok(&other, &["config", "core.autocrlf", "false"]);
        ok(&other, &["config", "user.email", "t@example.com"]);
        ok(&other, &["config", "user.name", "t"]);
        ok(&other, &["config", "commit.gpgsign", "false"]);
        // A commit only `repo` has.
        std::fs::write(repo.join("b.txt"), "two\n").unwrap();
        ok(&repo, &["add", "b.txt"]);
        ok(&repo, &["commit", "-q", "-m", "local only"]);
        let tip = head(&repo).unwrap();
        update_ref(&repo, "refs/sai/out/t", &tip).unwrap();
        let file = repo.with_file_name("b.bundle");
        // Everything `other` has (its origin's main) stays out.
        let base = commit_of(&other, "HEAD").unwrap();
        assert_eq!(
            count_commits(&repo, &["refs/sai/out/t", "--not", &base]).unwrap(),
            1
        );
        bundle_create(&repo, &file, "refs/sai/out/t", &[&base]).unwrap();
        bundle_fetch(&other, &file, "refs/sai/out/t", "refs/sai/base/t").unwrap();
        assert_eq!(
            commit_of(&other, "refs/sai/base/t").as_deref(),
            Some(tip.as_str())
        );
        // And a worktree there starts from it.
        let owt = other.with_file_name("other-wt");
        worktree_add_at(&other, &owt, "sai/peer", "refs/sai/base/t").unwrap();
        assert_eq!(std::fs::read_to_string(owt.join("b.txt")).unwrap(), "two\n");
        // Nothing new: no bundle.
        assert!(bundle_create(&repo, &file, "refs/sai/out/t", &[&tip]).is_err());
        delete_ref(&repo, "refs/sai/out/t");
        assert_eq!(commit_of(&repo, "refs/sai/out/t"), None);
    }
}
