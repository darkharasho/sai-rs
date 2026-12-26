//! Per-chat git worktree policy: where they live, how they're named,
//! what gets seeded into them, and when idle ones are pruned.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use sai_chat::WorktreeRef;
use sai_git::{
    branch_delete, current_branch, head, repo_prefix, repo_root, work_since, worktree_add,
    worktree_lock, worktree_lock_reason, worktree_remove, worktree_unlock,
};

use crate::session::project_key;

/// Largest gitignored file copied into a new worktree.
const SEED_MAX_BYTES: u64 = 1 << 20;
/// Top-level dirs whose small ignored files are copied.
const COPY_DIRS: [&str; 3] = [".vscode", ".idea", "config"];
/// Dependency dirs linked instead of copied.
const LINK_DIRS: [&str; 3] = ["node_modules", ".venv", "venv"];

/// Root holding every chat worktree.
pub fn worktrees_root() -> PathBuf {
    sai_settings::data_local_dir().join("worktrees")
}

fn worktree_path_in(root: &Path, repo: &Path, chat_id: &str) -> PathBuf {
    root.join(project_key(repo)).join(chat_id)
}

/// Where a chat's worktree for `repo` lives (never inside the repo).
pub fn worktree_path(repo: &Path, chat_id: &str) -> PathBuf {
    worktree_path_in(&worktrees_root(), repo, chat_id)
}

/// Branch a chat works on: `sai/<first 8 chars of id>`.
pub fn branch_name(chat_id: &str) -> String {
    format!("sai/{}", chat_id.chars().take(8).collect::<String>())
}

/// Short display label: `SAI/<first 4 chars, uppercase>`.
pub fn branch_label(chat_id: &str) -> String {
    format!(
        "SAI/{}",
        chat_id.chars().take(4).collect::<String>().to_uppercase()
    )
}

/// `path` with symlinks resolved, even when it (or its tail) no longer
/// exists: the nearest existing ancestor is resolved and the rest appended.
pub fn canonical(path: &Path) -> Option<PathBuf> {
    if let Ok(p) = dunce::canonicalize(path) {
        return Some(p);
    }
    let mut tail = Vec::new();
    let mut at = path;
    loop {
        tail.push(at.file_name()?);
        at = at.parent()?;
        if let Ok(mut p) = dunce::canonicalize(at) {
            p.extend(tail.iter().rev());
            return Some(p);
        }
    }
}

/// A test for "is inside `dir`" that sees through symlinks (`/home` vs
/// `/var/home`). `dir` is resolved once.
pub fn under(dir: &Path) -> impl Fn(&Path) -> bool + use<> {
    let raw = dir.to_path_buf();
    let canon = canonical(dir);
    move |p: &Path| {
        p.starts_with(&raw)
            || canon
                .as_ref()
                .is_some_and(|c| canonical(p).is_some_and(|p| p.starts_with(c)))
    }
}

/// `path` is `dir` or inside it, symlinks seen through.
#[cfg(test)]
fn is_under(path: &Path, dir: &Path) -> bool {
    under(dir)(path)
}

/// A file of worktree `wt` at the same place in the main checkout `main`.
pub fn relocate(path: &Path, wt: &Path, main: &Path) -> Option<PathBuf> {
    let rel = match path.strip_prefix(wt) {
        Ok(r) => r.to_path_buf(),
        Err(_) => canonical(path)?
            .strip_prefix(canonical(wt)?)
            .ok()?
            .to_path_buf(),
    };
    Some(main.join(rel))
}

fn tab_tag_in(root: &Path, canon_root: Option<&Path>, path: &Path) -> Option<String> {
    let rel = match path.strip_prefix(root) {
        Ok(r) => r.to_path_buf(),
        Err(_) => canonical(path)?
            .strip_prefix(canon_root?)
            .ok()?
            .to_path_buf(),
    };
    let mut parts = rel.components();
    parts.next()?; // project key
    let id = parts.next()?.as_os_str().to_string_lossy().into_owned();
    Some(branch_label(&id))
}

/// [`worktrees_root`], and what it is with symlinks resolved.
fn roots() -> &'static (PathBuf, Option<PathBuf>) {
    static ROOT: std::sync::OnceLock<(PathBuf, Option<PathBuf>)> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let r = worktrees_root();
        let c = canonical(&r);
        (r, c)
    })
}

/// Tab tag for a file inside a chat worktree, else `None`.
pub fn tab_tag(path: &Path) -> Option<String> {
    let (root, canon) = roots();
    tab_tag_in(root, canon.as_deref(), path)
}

/// `title` (a shell's, which usually names its folder) with a chat
/// worktree's long path as its tag: `me@pc:~/…/<id>/src` is
/// `me@pc:SAI/3F2A/src`.
pub fn short_title(title: &str) -> String {
    static SHOWN: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let shown = SHOWN.get_or_init(|| {
        let (root, canon) = roots();
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let canon_home = home.as_deref().and_then(canonical);
        shown_as(
            [Some(root), canon.as_ref()].into_iter().flatten(),
            &[home, canon_home].into_iter().flatten().collect::<Vec<_>>(),
        )
    });
    short_title_in(shown, title)
}

/// How shells write `roots`: whole, or from `~`.
fn shown_as<'a>(roots: impl Iterator<Item = &'a PathBuf>, homes: &[PathBuf]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in roots {
        out.push(r.to_string_lossy().into_owned());
        for h in homes {
            if let Ok(rel) = r.strip_prefix(h) {
                out.push(Path::new("~").join(rel).to_string_lossy().into_owned());
            }
        }
    }
    // `/home/…` is also inside `/var/home/…`: the longer one has to win.
    out.sort_by_key(|r| std::cmp::Reverse(r.len()));
    out
}

fn short_title_in(roots: &[String], title: &str) -> String {
    let sep = std::path::is_separator;
    for root in roots {
        let Some(at) = title.find(root.as_str()) else {
            continue;
        };
        // `/<project key>/<chat id>`, then the rest.
        let Some(rest) = title[at + root.len()..].strip_prefix(sep) else {
            continue;
        };
        let Some((_, rest)) = rest.split_once(sep) else {
            continue;
        };
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(rest.len());
        if end > 0 {
            return format!(
                "{}{}{}",
                &title[..at],
                branch_label(&rest[..end]),
                &rest[end..]
            );
        }
    }
    title.to_string()
}

/// `project` mapped into `worktree` (same subfolder of the repo).
pub fn cwd_in(project: &Path, worktree: &Path) -> PathBuf {
    repo_prefix(project)
        .map(|rel| worktree.join(rel))
        .unwrap_or_else(|| worktree.to_path_buf())
}

/// A freshly created worktree.
pub struct Prepared {
    pub path: PathBuf,
    pub branch: String,
    pub cwd: PathBuf,
}

/// Create (and seed) the worktree for `chat_id`, at `at` or the default spot.
pub fn prepare(project: &Path, chat_id: &str, at: Option<&Path>) -> io::Result<Prepared> {
    prepare_from(project, chat_id, at, None)
}

/// [`prepare`], its branch made at commit `base` instead of `HEAD`.
pub fn prepare_from(
    project: &Path,
    chat_id: &str,
    at: Option<&Path>,
    base: Option<&str>,
) -> io::Result<Prepared> {
    let repo = repo_root(project)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not a git repository"))?;
    let path = at.map_or_else(|| worktree_path(&repo, chat_id), Path::to_path_buf);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let branch = branch_name(chat_id);
    // A folder deleted behind our back stays registered, and git won't
    // prune (or re-add) a locked entry: lift our own or a dead run's lock.
    if !path.exists() {
        match lock_state(&repo, &path) {
            Lock::Ours | Lock::Stale => worktree_unlock(&repo, &path)?,
            Lock::None => {}
            Lock::Held => {
                return Err(io::Error::other(
                    "its worktree folder is missing but locked by another sai-rs",
                ));
            }
        }
    }
    match base {
        Some(b) => sai_git::worktree_add_at(&repo, &path, &branch, b)?,
        None => worktree_add(&repo, &path, &branch)?,
    }
    let _ = claim(&path);
    let _ = seed_local_files(&repo, &path);
    let cwd = cwd_in(project, &path);
    Ok(Prepared { path, branch, cwd })
}

fn is_local_config_name(name: &str) -> bool {
    name.starts_with(".env") || name.contains(".local.")
}

fn link_dir(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)
    }
    #[cfg(windows)]
    {
        // A junction: unlike a symlink, it needs no admin or developer mode.
        junction::create(src, dst)
    }
}

fn copy_small(src: &Path, dst: &Path) -> io::Result<()> {
    if dst.exists() || std::fs::symlink_metadata(dst).is_ok() {
        return Ok(());
    }
    let meta = std::fs::symlink_metadata(src)?;
    if !meta.is_file() || meta.len() > SEED_MAX_BYTES {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dst).map(|_| ())
}

fn copy_tree(src: &Path, dst: &Path) {
    let Ok(rd) = std::fs::read_dir(src) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if name != ".git" && name != "target" {
                copy_tree(&e.path(), &dst.join(&name));
            }
        } else if ft.is_file() {
            let _ = copy_small(&e.path(), &dst.join(&name));
        }
    }
}

/// Copy small gitignored config files and link dependency dirs from `main`
/// into `wt`. Per-entry errors are ignored.
pub fn seed_local_files(main: &Path, wt: &Path) -> io::Result<()> {
    let mut linked: Vec<String> = Vec::new();
    for entry in sai_git::ignored_entries(main)? {
        let (rel, is_dir) = match entry.strip_suffix('/') {
            Some(d) => (d, true),
            None => (entry.as_str(), false),
        };
        let mut comps = rel.split('/');
        let first = comps.next().unwrap_or("");
        let last = rel.rsplit('/').next().unwrap_or("");
        if first == ".git" || first == "target" || rel.is_empty() {
            continue;
        }
        let (src, dst) = (main.join(rel), wt.join(rel));
        let in_copy_dir = COPY_DIRS.contains(&first) && (is_dir || rel.contains('/'));
        if is_dir {
            if LINK_DIRS.contains(&last) || rel == "vendor/bundle" {
                if std::fs::symlink_metadata(&dst).is_err() {
                    if let Some(parent) = dst.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if link_dir(&src, &dst).is_ok() {
                        linked.push(format!("/{rel}"));
                    }
                }
            } else if COPY_DIRS.contains(&first) {
                copy_tree(&src, &dst);
            }
        } else if !rel.contains('/') || in_copy_dir || is_local_config_name(last) {
            let _ = copy_small(&src, &dst);
        }
    }
    let _ = exclude_links(main, &linked);
    Ok(())
}

const EXCLUDE_MARKER: &str = "# sai-rs worktree links";

/// Add anchored `lines` to the repo's shared `info/exclude`, so a linked
/// dependency symlink (which `dir/` ignore rules don't match) isn't seen as
/// untracked work. Already-present lines are skipped.
fn exclude_links(main: &Path, lines: &[String]) -> io::Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let file = sai_git::common_dir(main)?.join("info").join("exclude");
    let existing = std::fs::read_to_string(&file).unwrap_or_default();
    let have: HashSet<&str> = existing.lines().map(str::trim).collect();
    let new: Vec<&String> = lines
        .iter()
        .filter(|l| !have.contains(l.as_str()))
        .collect();
    if new.is_empty() {
        return Ok(());
    }
    let mut add = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        add.push('\n');
    }
    if !have.contains(EXCLUDE_MARKER) {
        add.push_str(EXCLUDE_MARKER);
        add.push('\n');
    }
    for l in new {
        add.push_str(l);
        add.push('\n');
    }
    std::fs::create_dir_all(file.parent().unwrap())?;
    use std::io::Write;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)?
        .write_all(add.as_bytes())
}

/// Env vars for agents and terminals running in a worktree.
pub fn build_env(project: &Path) -> Vec<(String, String)> {
    if project.join("Cargo.toml").exists() {
        vec![(
            "CARGO_TARGET_DIR".to_string(),
            project.join("target").to_string_lossy().into_owned(),
        )]
    } else {
        Vec::new()
    }
}

/// What to do about a chat's working folder.
#[derive(Debug, PartialEq)]
pub enum Plan {
    Use(PathBuf),
    Create(Option<PathBuf>),
    MainRoot,
}

pub fn plan(enabled: bool, recorded: Option<&WorktreeRef>, has_user_messages: bool) -> Plan {
    match recorded {
        Some(w) if w.path.exists() => Plan::Use(w.path.clone()),
        Some(w) => Plan::Create(Some(w.path.clone())),
        None if has_user_messages || !enabled => Plan::MainRoot,
        None => Plan::Create(None),
    }
}

/// Unlink seeded dependency links under `dir` (never recursing into them).
/// Returns how many links couldn't be removed.
fn unlink_links(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut left = 0;
    for e in rd.flatten() {
        let path = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let name = e.file_name();
        let name = name.to_string_lossy();
        let linkish = meta.file_type().is_symlink() || is_junction(&path, &meta);
        if linkish {
            if LINK_DIRS.contains(&name.as_ref()) || name == "bundle" {
                #[cfg(windows)]
                let r = std::fs::remove_dir(&path);
                #[cfg(not(windows))]
                let r = std::fs::remove_file(&path);
                if r.is_err() && std::fs::symlink_metadata(&path).is_ok() {
                    left += 1;
                }
            }
        } else if meta.is_dir() && name != ".git" {
            left += unlink_links(&path);
        }
    }
    left
}

#[cfg(windows)]
fn is_junction(_path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
}

#[cfg(not(windows))]
fn is_junction(_path: &Path, _meta: &std::fs::Metadata) -> bool {
    false
}

/// Remove a chat worktree, unlinking seeded dependency links first so the
/// removal can never walk into the main checkout. Our own (or a stale)
/// lock is lifted first; a live lock held by someone else makes it fail.
pub fn remove_worktree(repo: &Path, path: &Path) -> io::Result<()> {
    claimed().remove(path);
    match lock_state(repo, path) {
        Lock::Ours | Lock::Stale => worktree_unlock(repo, path)?,
        Lock::None | Lock::Held => {}
    }
    remove_unlocked(repo, path)
}

/// Remove a worktree that isn't locked; a locked one is left untouched.
fn remove_unlocked(repo: &Path, path: &Path) -> io::Result<()> {
    if let Some(r) = worktree_lock_reason(repo, path) {
        return Err(io::Error::other(format!("the worktree is locked ({r})")));
    }
    if unlink_links(path) > 0 {
        return Err(io::Error::other(
            "a linked dependency folder couldn't be unlinked; remove it by hand first",
        ));
    }
    worktree_remove(repo, path)
}

/// Where each running sai-rs keeps a marker file it holds an OS lock on
/// for its whole life. Another run that can take the lock knows the owner
/// is gone. Unlike pids this works across Flatpak sandboxes (where every
/// instance is pid 2) and never mistakes a reused pid for a live owner.
fn runs_dir() -> PathBuf {
    if cfg!(test) {
        std::env::temp_dir().join("sai-rs-test-runs")
    } else {
        worktrees_root().join(".runs")
    }
}

/// This run's token (`<pid>-<start nanos>`), its marker created and
/// locked on first use.
fn run_token() -> &'static str {
    static RUN: std::sync::OnceLock<(String, Option<std::fs::File>)> = std::sync::OnceLock::new();
    &RUN.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let token = format!("{}-{nanos}", std::process::id());
        let dir = runs_dir();
        let file = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::File::create(dir.join(format!("{token}.lock"))))
            .ok()
            .filter(|f| f.lock().is_ok());
        (token, file)
    })
    .0
}

/// Lock reason marking a worktree in use by this run.
fn our_reason() -> String {
    format!("sai-rs {}", run_token())
}

/// Whether the run behind `token` is still going. A missing marker, or one
/// nobody holds, means it isn't; unsure answers say it is.
fn token_alive(token: &str) -> bool {
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_digit() || c == '-') {
        return true; // Not one of ours; leave it alone.
    }
    let path = runs_dir().join(format!("{token}.lock"));
    let Ok(file) = std::fs::File::open(&path) else {
        return path.exists();
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            let _ = std::fs::remove_file(&path);
            false
        }
        Err(_) => true,
    }
}

/// Who holds a worktree's lock.
#[derive(Debug, PartialEq)]
enum Lock {
    None,
    /// This run.
    Ours,
    /// Another live sai-rs, or anyone else.
    Held,
    /// A sai-rs that is no longer running.
    Stale,
}

fn classify(reason: Option<&str>, ours: &str, alive: impl Fn(&str) -> bool) -> Lock {
    let Some(r) = reason else { return Lock::None };
    if r == ours {
        return Lock::Ours;
    }
    match r.strip_prefix("sai-rs ") {
        Some(token) if !alive(token.trim()) => Lock::Stale,
        _ => Lock::Held,
    }
}

fn lock_state(repo: &Path, path: &Path) -> Lock {
    classify(
        worktree_lock_reason(repo, path).as_deref(),
        &our_reason(),
        token_alive,
    )
}

/// Mark the worktree at `dir` as in use by this process, so no other
/// prune (here or in another sai-rs) removes it. A stale lock is taken
/// over; a live one held by someone else is left alone.
pub fn claim(dir: &Path) -> io::Result<()> {
    let r = match lock_state(dir, dir) {
        Lock::Ours | Lock::Held => Ok(()),
        Lock::Stale => {
            worktree_unlock(dir, dir)?;
            worktree_lock(dir, dir, &our_reason())
        }
        Lock::None => worktree_lock(dir, dir, &our_reason()),
    };
    if r.is_ok() {
        claimed().insert(dir.to_path_buf());
    }
    r
}

/// Worktrees this process has claimed, so a send needn't ask git again.
fn claimed() -> std::sync::MutexGuard<'static, HashSet<PathBuf>> {
    static SET: std::sync::LazyLock<std::sync::Mutex<HashSet<PathBuf>>> =
        std::sync::LazyLock::new(Default::default);
    SET.lock().unwrap_or_else(|e| e.into_inner())
}

/// [`claim`] unless this process already did (cheap enough for every send).
pub fn claim_once(dir: &Path) -> io::Result<()> {
    if claimed().contains(dir) {
        return Ok(());
    }
    claim(dir)
}

/// Drop this process's lock on `dir`, if it holds one.
#[cfg(test)]
fn release(dir: &Path) -> io::Result<()> {
    claimed().remove(dir);
    if lock_state(dir, dir) == Lock::Ours {
        worktree_unlock(dir, dir)?;
    }
    Ok(())
}

fn prune_idle_in(root: &Path, project: &Path, keep: &HashSet<String>) -> usize {
    let Some(repo) = repo_root(project) else {
        return 0;
    };
    let Ok(main_head) = head(&repo) else { return 0 };
    let Ok(rd) = std::fs::read_dir(root.join(project_key(&repo))) else {
        return 0;
    };
    let mut removed = 0;
    for e in rd.flatten() {
        let dir = e.path();
        if !dir.is_dir() || keep.contains(e.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        // In use here or by another running sai-rs, or locked by the user.
        match lock_state(&repo, &dir) {
            Lock::None => {}
            Lock::Stale => {
                if worktree_unlock(&repo, &dir).is_err() {
                    continue;
                }
            }
            Lock::Ours | Lock::Held => continue,
        }
        match work_since(&dir, &main_head) {
            Ok(w) if w.is_empty() => {}
            _ => continue,
        }
        // A chat may have claimed it meanwhile: removal re-checks the lock
        // (and `worktree remove --force` refuses a locked worktree too).
        // Only ever delete the chat's own branch, never one the agent switched to.
        let own = branch_name(e.file_name().to_string_lossy().as_ref());
        let branch = current_branch(&dir).filter(|b| *b == own);
        if remove_unlocked(&repo, &dir).is_err() {
            continue;
        }
        if let Some(b) = branch {
            let _ = branch_delete(&repo, &b);
        }
        removed += 1;
    }
    removed
}

/// Remove worktrees of `project` not in `keep` that hold no work.
/// Returns how many were removed.
pub fn prune_idle(project: &Path, keep: &HashSet<String>) -> usize {
    prune_idle_in(&worktrees_root(), project, keep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sai-wt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        dunce::canonicalize(d).unwrap()
    }

    fn repo(name: &str) -> PathBuf {
        let d = tmp(name);
        git(&d, &["init", "-q", "-b", "main"]);
        git(&d, &["config", "core.autocrlf", "false"]);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/a.txt"), "a").unwrap();
        std::fs::write(d.join("README"), "r").unwrap();
        git(&d, &["add", "."]);
        git(&d, &["commit", "-qm", "init"]);
        d
    }

    #[test]
    fn names() {
        assert_eq!(branch_name("3f2a1b9c-aaaa"), "sai/3f2a1b9c");
        assert_eq!(branch_label("3f2a1b9c-aaaa"), "SAI/3F2A");
    }

    #[test]
    fn worktree_path_is_safe() {
        let root = Path::new("/data/worktrees");
        let repo = Path::new("/home/u/my app ü");
        let p = worktree_path_in(root, repo, "id");
        assert!(p.starts_with(root));
        assert_eq!(p.file_name().unwrap(), "id");
        let key = p
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            key.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        );
        assert_eq!(p, worktree_path_in(root, repo, "id"));
        assert!(worktree_path("/x".as_ref(), "id").starts_with(worktrees_root()));
    }

    #[test]
    fn tab_tag_only_under_worktrees() {
        let root = Path::new("/data/worktrees");
        let repo = Path::new("/home/u/app");
        let p = worktree_path_in(root, repo, "3f2a1b9c").join("src/x.rs");
        assert_eq!(tab_tag_in(root, None, &p), Some("SAI/3F2A".to_string()));
        assert_eq!(tab_tag_in(root, None, Path::new("/tmp/x.rs")), None);
        assert_eq!(tab_tag_in(root, None, root), None);
    }

    #[test]
    fn shell_titles_name_a_worktree_by_its_tag() {
        let roots = shown_as(
            [
                PathBuf::from("/home/u/data/worktrees"),
                PathBuf::from("/var/home/u/data/worktrees"),
            ]
            .iter(),
            &["/home/u".into(), "/var/home/u".into()],
        );
        let short = |t: &str| short_title_in(&roots, t);
        let id = "app-12f6/3f2a1b9c-3db2-4279";
        assert_eq!(
            short(&format!("/var/home/u/data/worktrees/{id}")),
            "SAI/3F2A"
        );
        #[cfg(unix)]
        assert_eq!(
            short(&format!("u@pc:~/data/worktrees/{id}/src/x")),
            "u@pc:SAI/3F2A/src/x"
        );
        assert_eq!(
            short(&format!("vim /home/u/data/worktrees/{id} (2)")),
            "vim SAI/3F2A (2)"
        );
        for same in ["u@pc:~/app", "~/data/worktrees", "~/data/worktrees/app", ""] {
            assert_eq!(short(same), same);
        }
    }

    /// (real dir, symlink to it) — like `/var/home` and `/home`.
    #[cfg(unix)]
    fn linked(name: &str) -> (PathBuf, PathBuf) {
        let real = tmp(name);
        let link = tmp(&format!("{name}-link")).join("via");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        (real, link)
    }

    #[cfg(unix)]
    #[test]
    fn under_sees_through_symlinks() {
        let (real, link) = linked("under");
        let wt = link.join("key/id");
        std::fs::create_dir_all(real.join("key/id/src")).unwrap();
        std::fs::write(real.join("key/id/src/x.rs"), "x").unwrap();
        assert!(is_under(&real.join("key/id/src/x.rs"), &wt));
        assert!(is_under(&wt.join("src/x.rs"), &real.join("key/id")));
        // Missing files (and a deleted worktree) still resolve.
        assert!(is_under(&real.join("key/id/new.rs"), &wt));
        assert!(is_under(
            &real.join("key/gone/a.rs"),
            &link.join("key/gone")
        ));
        assert!(!is_under(&real.join("key/other/x.rs"), &wt));
        assert!(!is_under(Path::new("/tmp/x.rs"), &wt));
        assert_eq!(
            canonical(&link.join("key/gone/a.rs")),
            Some(real.join("key/gone/a.rs"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn tab_tag_and_relocate_through_symlink() {
        let (real, link) = linked("tag");
        std::fs::create_dir_all(real.join("key/3f2a1b9c/src")).unwrap();
        let canon = canonical(&link);
        let file = real.join("key/3f2a1b9c/src/x.rs");
        assert_eq!(
            tab_tag_in(&link, canon.as_deref(), &file),
            Some("SAI/3F2A".into())
        );
        assert_eq!(
            tab_tag_in(&link, canon.as_deref(), Path::new("/tmp/x.rs")),
            None
        );
        let main = Path::new("/main");
        assert_eq!(
            relocate(&file, &link.join("key/3f2a1b9c"), main),
            Some(main.join("src/x.rs"))
        );
        assert_eq!(
            relocate(Path::new("/tmp/x.rs"), &link.join("key/3f2a1b9c"), main),
            None
        );
    }

    #[test]
    fn lock_classes() {
        let alive = |t: &str| t == "7-1";
        assert_eq!(classify(None, "sai-rs 1-1", alive), Lock::None);
        assert_eq!(
            classify(Some("sai-rs 1-1"), "sai-rs 1-1", alive),
            Lock::Ours
        );
        assert_eq!(
            classify(Some("sai-rs 7-1"), "sai-rs 1-1", alive),
            Lock::Held
        );
        assert_eq!(
            classify(Some("sai-rs 9-1"), "sai-rs 1-1", alive),
            Lock::Stale
        );
        assert_eq!(classify(Some(""), "sai-rs 1-1", alive), Lock::Held);
        assert_eq!(
            classify(Some("on usb drive"), "sai-rs 1-1", alive),
            Lock::Held
        );
    }

    #[test]
    fn run_tokens_tell_live_from_gone() {
        // This run holds its marker, even when asked through another handle.
        assert!(token_alive(run_token()));
        // A marker nobody holds (its run crashed) is stale and cleaned up.
        let dead = format!("{}-1", std::process::id());
        let marker = runs_dir().join(format!("{dead}.lock"));
        std::fs::write(&marker, "").unwrap();
        assert!(!token_alive(&dead));
        assert!(!marker.exists());
        // No marker at all: gone. Odd tokens: not ours to judge.
        assert!(!token_alive("123-456"));
        assert!(token_alive("../../etc/passwd"));
        assert!(token_alive(""));
    }

    /// A lock reason left by a run that is no longer going.
    fn dead_reason() -> String {
        "sai-rs 1-1".to_string()
    }

    #[test]
    fn prune_skips_worktree_in_use() {
        let r = repo("prune-lock");
        let root = tmp("prune-lock-root");
        let w = worktree_path_in(&root, &r, "l");
        prepare(&r, "l", Some(&w)).unwrap();
        // prepare claims it for this process.
        assert_eq!(worktree_lock_reason(&r, &w), Some(our_reason()));
        assert_eq!(prune_idle_in(&root, &r, &HashSet::new()), 0);
        assert!(w.exists());
        claim(&w).unwrap(); // idempotent
        release(&w).unwrap();
        assert_eq!(worktree_lock_reason(&r, &w), None);
        // Someone else's lock is respected too.
        worktree_lock(&r, &w, "kept on purpose").unwrap();
        assert_eq!(prune_idle_in(&root, &r, &HashSet::new()), 0);
        assert!(w.exists());
        release(&w).unwrap(); // not ours: left alone
        assert_eq!(
            worktree_lock_reason(&r, &w).as_deref(),
            Some("kept on purpose")
        );
        assert!(remove_worktree(&r, &w).is_err());
        assert!(w.exists());
    }

    #[test]
    fn prune_takes_over_stale_lock() {
        let r = repo("prune-stale");
        let root = tmp("prune-stale-root");
        let w = worktree_path_in(&root, &r, "s");
        prepare(&r, "s", Some(&w)).unwrap();
        worktree_unlock(&r, &w).unwrap();
        worktree_lock(&r, &w, &dead_reason()).unwrap();
        assert_eq!(prune_idle_in(&root, &r, &HashSet::new()), 1);
        assert!(!w.exists());
    }

    #[test]
    fn claim_takes_over_stale_lock_and_remove_unlocks_own() {
        let r = repo("claim-stale");
        let w = tmp("claim-stale-wt").join("wt");
        prepare(&r, "c", Some(&w)).unwrap();
        worktree_unlock(&r, &w).unwrap();
        worktree_lock(&r, &w, &dead_reason()).unwrap();
        claim(&w).unwrap();
        assert_eq!(worktree_lock_reason(&r, &w), Some(our_reason()));
        remove_worktree(&r, &w).unwrap();
        assert!(!w.exists());
    }

    #[test]
    fn recreates_a_deleted_locked_worktree() {
        let r = repo("recreate-locked");
        let w = tmp("recreate-locked-wt").join("wt");
        prepare(&r, "d", Some(&w)).unwrap();
        // Our lock, folder deleted behind our back.
        std::fs::remove_dir_all(&w).unwrap();
        prepare(&r, "d", Some(&w)).unwrap();
        assert!(w.join("sub/a.txt").exists());
        // A dead run's lock, folder deleted.
        worktree_unlock(&r, &w).unwrap();
        worktree_lock(&r, &w, &dead_reason()).unwrap();
        std::fs::remove_dir_all(&w).unwrap();
        prepare(&r, "d", Some(&w)).unwrap();
        assert_eq!(worktree_lock_reason(&r, &w), Some(our_reason()));
        // Someone else's live lock: refused, nothing forced.
        worktree_unlock(&r, &w).unwrap();
        worktree_lock(&r, &w, "kept on purpose").unwrap();
        std::fs::remove_dir_all(&w).unwrap();
        assert!(prepare(&r, "d", Some(&w)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn removal_stops_when_a_link_survives() {
        use std::os::unix::fs::PermissionsExt;
        let r = repo("survive");
        std::fs::write(r.join(".gitignore"), "node_modules/\n").unwrap();
        git(&r, &["add", ".gitignore"]);
        git(&r, &["commit", "-qm", "ignore"]);
        std::fs::create_dir_all(r.join("sub/node_modules/p")).unwrap();
        std::fs::write(r.join("sub/node_modules/p/i.js"), "x").unwrap();
        let w = tmp("survive-wt").join("wt");
        prepare(&r, "v", Some(&w)).unwrap();
        assert!(
            std::fs::symlink_metadata(w.join("sub/node_modules"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let sub = w.join("sub");
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
        let res = remove_worktree(&r, &w);
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(res.is_err());
        assert!(w.join("sub/node_modules").exists());
        assert!(r.join("sub/node_modules/p/i.js").exists());
        remove_worktree(&r, &w).unwrap();
        assert!(!w.exists());
        assert!(r.join("sub/node_modules/p/i.js").exists());
    }

    #[test]
    fn plan_rules() {
        let dir = tmp("plan");
        let ex = WorktreeRef {
            path: dir.clone(),
            branch: "sai/x".into(),
        };
        let missing = WorktreeRef {
            path: dir.join("gone"),
            branch: "sai/x".into(),
        };
        assert_eq!(plan(true, None, false), Plan::Create(None));
        assert_eq!(plan(true, None, true), Plan::MainRoot);
        assert_eq!(plan(false, None, false), Plan::MainRoot);
        assert_eq!(plan(false, Some(&ex), true), Plan::Use(dir.clone()));
        assert_eq!(
            plan(false, Some(&missing), true),
            Plan::Create(Some(dir.join("gone")))
        );
    }

    #[test]
    fn prepare_maps_subfolder() {
        let r = repo("sub");
        let wt = tmp("sub-wt").join("wt");
        let p = prepare(&r.join("sub"), "id", Some(&wt)).unwrap();
        assert_eq!(p.cwd, wt.join("sub"));
        assert_eq!(p.branch, "sai/id");
        assert!(p.cwd.join("a.txt").exists());
    }

    #[test]
    fn prepare_fails_outside_git() {
        let d = tmp("nogit");
        assert!(prepare(&d, "id", Some(&d.join("wt"))).is_err());
    }

    #[test]
    fn seeds_config_and_links_deps() {
        let r = repo("seed");
        std::fs::write(
            r.join(".gitignore"),
            ".env\nnode_modules/\ntarget/\nbig.bin\n*.local.json\n.vscode/\n",
        )
        .unwrap();
        git(&r, &["add", ".gitignore"]);
        git(&r, &["commit", "-qm", "ignore"]);
        std::fs::write(r.join(".env"), "K=1").unwrap();
        std::fs::create_dir_all(r.join("node_modules/p")).unwrap();
        std::fs::write(r.join("node_modules/p/i.js"), "x").unwrap();
        std::fs::create_dir_all(r.join("target")).unwrap();
        std::fs::write(r.join("target/x"), "x").unwrap();
        std::fs::write(r.join("big.bin"), vec![0u8; 2 << 20]).unwrap();
        std::fs::write(r.join("sub/app.local.json"), "{}").unwrap();
        std::fs::create_dir_all(r.join(".vscode")).unwrap();
        std::fs::write(r.join(".vscode/settings.json"), "{}").unwrap();
        let wt = tmp("seed-wt").join("wt");
        prepare(&r, "id", Some(&wt)).unwrap();
        assert_eq!(std::fs::read_to_string(wt.join(".env")).unwrap(), "K=1");
        assert!(
            !std::fs::symlink_metadata(wt.join(".env"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let m = std::fs::symlink_metadata(wt.join("node_modules")).unwrap();
        assert!(m.file_type().is_symlink());
        // Windows reads a junction back as a `\\?\` path.
        assert_eq!(
            dunce::simplified(&std::fs::read_link(wt.join("node_modules")).unwrap()),
            dunce::simplified(&r.join("node_modules"))
        );
        assert!(!wt.join("target").exists());
        assert!(!wt.join("big.bin").exists());
        assert!(wt.join("sub/app.local.json").exists());
        assert!(wt.join(".vscode/settings.json").exists());
    }

    #[test]
    fn prune_keeps_work() {
        let r = repo("prune");
        let root = tmp("prune-root");
        let clean = worktree_path_in(&root, &r, "clean");
        let dirty = worktree_path_in(&root, &r, "dirty");
        prepare(&r, "clean", Some(&clean)).unwrap();
        prepare(&r, "dirty", Some(&dirty)).unwrap();
        // Left over from an earlier run: no longer claimed.
        release(&clean).unwrap();
        release(&dirty).unwrap();
        std::fs::write(dirty.join("README"), "edited").unwrap();
        assert_eq!(prune_idle_in(&root, &r, &HashSet::new()), 1);
        assert!(!clean.exists());
        assert!(dirty.exists());
        let branches = Command::new("git")
            .current_dir(&r)
            .args(["branch", "--list", "sai/*"])
            .output()
            .unwrap();
        let b = String::from_utf8_lossy(&branches.stdout).into_owned();
        assert!(!b.contains("sai/clean") && b.contains("sai/dirty"), "{b}");
    }

    #[test]
    fn prune_skips_kept() {
        let r = repo("prune-keep");
        let root = tmp("prune-keep-root");
        let w = worktree_path_in(&root, &r, "k");
        prepare(&r, "k", Some(&w)).unwrap();
        let keep: HashSet<String> = ["k".to_string()].into();
        assert_eq!(prune_idle_in(&root, &r, &keep), 0);
        assert!(w.exists());
    }

    #[test]
    fn build_env_only_for_cargo() {
        let d = tmp("env");
        assert!(build_env(&d).is_empty());
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        assert_eq!(
            build_env(&d),
            vec![(
                "CARGO_TARGET_DIR".to_string(),
                d.join("target").to_string_lossy().into_owned()
            )]
        );
    }

    #[test]
    fn prune_never_deletes_foreign_branch() {
        let r = repo("prune-foreign");
        let root = tmp("prune-foreign-root");
        let w = worktree_path_in(&root, &r, "f");
        prepare(&r, "f", Some(&w)).unwrap();
        git(&r, &["branch", "other"]);
        git(&w, &["switch", "-q", "other"]);
        release(&w).unwrap();
        assert_eq!(prune_idle_in(&root, &r, &HashSet::new()), 1);
        assert!(!w.exists());
        let b = Command::new("git")
            .current_dir(&r)
            .args(["branch", "--list", "other"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&b.stdout).contains("other"));
    }

    #[cfg(unix)]
    #[test]
    fn prepare_through_symlink_keeps_subfolder() {
        let r = repo("symlink");
        let link = tmp("symlink-link").join("via");
        std::os::unix::fs::symlink(&r, &link).unwrap();
        let wt = tmp("symlink-wt").join("wt");
        let p = prepare(&link.join("sub"), "id", Some(&wt)).unwrap();
        assert_eq!(p.cwd, wt.join("sub"));
    }

    #[test]
    fn removal_never_touches_linked_deps() {
        let r = repo("unlink");
        std::fs::write(r.join(".gitignore"), "node_modules/\n").unwrap();
        git(&r, &["add", ".gitignore"]);
        git(&r, &["commit", "-qm", "ignore"]);
        std::fs::create_dir_all(r.join("node_modules/p")).unwrap();
        std::fs::write(r.join("node_modules/p/i.js"), "x").unwrap();
        let root = tmp("unlink-root");
        let w = worktree_path_in(&root, &r, "u");
        prepare(&r, "u", Some(&w)).unwrap();
        assert!(w.join("node_modules").exists());
        release(&w).unwrap();
        assert_eq!(prune_idle_in(&root, &r, &HashSet::new()), 1);
        assert!(!w.exists());
        assert!(r.join("node_modules/p/i.js").exists());
    }

    #[test]
    fn linked_deps_are_not_work_and_excludes_dedupe() {
        let r = repo("excl");
        std::fs::write(r.join(".gitignore"), "node_modules/\n").unwrap();
        git(&r, &["add", ".gitignore"]);
        git(&r, &["commit", "-qm", "ignore"]);
        std::fs::create_dir_all(r.join("node_modules/p")).unwrap();
        std::fs::write(r.join("node_modules/p/i.js"), "x").unwrap();
        let wt = tmp("excl-wt").join("wt");
        prepare(&r, "e", Some(&wt)).unwrap();
        assert!(
            sai_git::work_since(&wt, &head(&r).unwrap())
                .unwrap()
                .is_empty()
        );
        let st = Command::new("git")
            .current_dir(&wt)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(
            st.stdout.is_empty(),
            "{}",
            String::from_utf8_lossy(&st.stdout)
        );
        let wt2 = tmp("excl-wt2").join("wt");
        prepare(&r, "e2", Some(&wt2)).unwrap();
        seed_local_files(&r, &wt).unwrap();
        let ex = std::fs::read_to_string(r.join(".git/info/exclude")).unwrap();
        assert_eq!(ex.lines().filter(|l| *l == "/node_modules").count(), 1);
        assert_eq!(ex.lines().filter(|l| *l == EXCLUDE_MARKER).count(), 1);
    }
}
