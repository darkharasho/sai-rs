//! Per-chat git worktree policy: where they live, how they're named,
//! what gets seeded into them, and when idle ones are pruned.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use sai_chat::WorktreeRef;
use sai_git::{
    branch_delete, current_branch, head, repo_prefix, repo_root, work_since, worktree_add,
    worktree_remove,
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
    sai_settings::data_dir().join("worktrees")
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
    format!("SAI/{}", chat_id.chars().take(4).collect::<String>().to_uppercase())
}

fn tab_tag_in(root: &Path, path: &Path) -> Option<String> {
    let mut parts = path.strip_prefix(root).ok()?.components();
    parts.next()?; // project key
    let id = parts.next()?.as_os_str().to_string_lossy().into_owned();
    Some(branch_label(&id))
}

/// Tab tag for a file inside a chat worktree, else `None`.
pub fn tab_tag(path: &Path) -> Option<String> {
    tab_tag_in(&worktrees_root(), path)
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
    let repo = repo_root(project)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not a git repository"))?;
    let path = at.map_or_else(|| worktree_path(&repo, chat_id), Path::to_path_buf);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let branch = branch_name(chat_id);
    worktree_add(&repo, &path, &branch)?;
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
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dst)
            .arg(src)
            .output()?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other("mklink failed"))
        }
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
    let Ok(rd) = std::fs::read_dir(src) else { return };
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
    let out = std::process::Command::new("git")
        .current_dir(main)
        .args(["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other("git ls-files failed"));
    }
    let mut linked: Vec<String> = Vec::new();
    for raw in out.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let entry = String::from_utf8_lossy(raw).into_owned();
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
    let out = std::process::Command::new("git")
        .current_dir(main)
        .args(["rev-parse", "--git-common-dir"])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other("git rev-parse failed"));
    }
    let common = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let common = if common.is_absolute() { common } else { main.join(common) };
    let file = common.join("info").join("exclude");
    let existing = std::fs::read_to_string(&file).unwrap_or_default();
    let have: HashSet<&str> = existing.lines().map(str::trim).collect();
    let new: Vec<&String> = lines.iter().filter(|l| !have.contains(l.as_str())).collect();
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
fn unlink_links(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let path = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        let name = e.file_name();
        let name = name.to_string_lossy();
        let linkish = meta.file_type().is_symlink() || is_junction(&path, &meta);
        if linkish {
            if LINK_DIRS.contains(&name.as_ref()) || name == "bundle" {
                #[cfg(windows)]
                let _ = std::fs::remove_dir(&path);
                #[cfg(not(windows))]
                let _ = std::fs::remove_file(&path);
            }
        } else if meta.is_dir() && name != ".git" {
            unlink_links(&path);
        }
    }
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
/// removal can never walk into the main checkout.
pub fn remove_worktree(repo: &Path, path: &Path) -> io::Result<()> {
    unlink_links(path);
    worktree_remove(repo, path)
}

fn prune_idle_in(root: &Path, project: &Path, keep: &HashSet<String>) -> usize {
    let Some(repo) = repo_root(project) else { return 0 };
    let Ok(main_head) = head(&repo) else { return 0 };
    let Ok(rd) = std::fs::read_dir(root.join(project_key(&repo))) else { return 0 };
    let mut removed = 0;
    for e in rd.flatten() {
        let dir = e.path();
        if !dir.is_dir() || keep.contains(e.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        match work_since(&dir, &main_head) {
            Ok(w) if w.is_empty() => {}
            _ => continue,
        }
        // Only ever delete the chat's own branch, never one the agent switched to.
        let own = branch_name(e.file_name().to_string_lossy().as_ref());
        let branch = current_branch(&dir).filter(|b| *b == own);
        if remove_worktree(&repo, &dir).is_err() {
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
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sai-wt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    fn repo(name: &str) -> PathBuf {
        let d = tmp(name);
        git(&d, &["init", "-q", "-b", "main"]);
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
        let key = p.parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert!(key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        assert_eq!(p, worktree_path_in(root, repo, "id"));
        assert!(worktree_path("/x".as_ref(), "id").starts_with(worktrees_root()));
    }

    #[test]
    fn tab_tag_only_under_worktrees() {
        let root = Path::new("/data/worktrees");
        let repo = Path::new("/home/u/app");
        let p = worktree_path_in(root, repo, "3f2a1b9c").join("src/x.rs");
        assert_eq!(tab_tag_in(root, &p), Some("SAI/3F2A".to_string()));
        assert_eq!(tab_tag_in(root, Path::new("/tmp/x.rs")), None);
        assert_eq!(tab_tag_in(root, root), None);
    }

    #[test]
    fn plan_rules() {
        let dir = tmp("plan");
        let ex = WorktreeRef { path: dir.clone(), branch: "sai/x".into() };
        let missing = WorktreeRef { path: dir.join("gone"), branch: "sai/x".into() };
        assert_eq!(plan(true, None, false), Plan::Create(None));
        assert_eq!(plan(true, None, true), Plan::MainRoot);
        assert_eq!(plan(false, None, false), Plan::MainRoot);
        assert_eq!(plan(false, Some(&ex), true), Plan::Use(dir.clone()));
        assert_eq!(plan(false, Some(&missing), true), Plan::Create(Some(dir.join("gone"))));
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
        std::fs::write(r.join(".gitignore"), ".env\nnode_modules/\ntarget/\nbig.bin\n*.local.json\n.vscode/\n").unwrap();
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
        assert!(!std::fs::symlink_metadata(wt.join(".env")).unwrap().file_type().is_symlink());
        let m = std::fs::symlink_metadata(wt.join("node_modules")).unwrap();
        assert!(m.file_type().is_symlink());
        assert_eq!(std::fs::read_link(wt.join("node_modules")).unwrap(), r.join("node_modules"));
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
        std::fs::write(dirty.join("README"), "edited").unwrap();
        assert_eq!(prune_idle_in(&root, &r, &HashSet::new()), 1);
        assert!(!clean.exists());
        assert!(dirty.exists());
        let branches = Command::new("git").current_dir(&r).args(["branch", "--list", "sai/*"]).output().unwrap();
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
            vec![("CARGO_TARGET_DIR".to_string(), d.join("target").to_string_lossy().into_owned())]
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
        assert_eq!(prune_idle_in(&root, &r, &HashSet::new()), 1);
        assert!(!w.exists());
        let b = Command::new("git").current_dir(&r).args(["branch", "--list", "other"]).output().unwrap();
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
        assert!(sai_git::work_since(&wt, &head(&r).unwrap()).unwrap().is_empty());
        let st = Command::new("git").current_dir(&wt).args(["status", "--porcelain"]).output().unwrap();
        assert!(st.stdout.is_empty(), "{}", String::from_utf8_lossy(&st.stdout));
        let wt2 = tmp("excl-wt2").join("wt");
        prepare(&r, "e2", Some(&wt2)).unwrap();
        seed_local_files(&r, &wt).unwrap();
        let ex = std::fs::read_to_string(r.join(".git/info/exclude")).unwrap();
        assert_eq!(ex.lines().filter(|l| *l == "/node_modules").count(), 1);
        assert_eq!(ex.lines().filter(|l| *l == EXCLUDE_MARKER).count(), 1);
    }
}
