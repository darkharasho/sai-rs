//! Project file tree (lazy, respects .gitignore) and the file list for quick open.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use ignore::WalkBuilder;

/// Hidden from the tree even when not gitignored.
const ALWAYS_HIDDEN: &[&str] = &[".git", ".hg", ".svn", ".DS_Store"];
/// Directory listings are re-read after this long.
const STALE_AFTER: Duration = Duration::from_secs(3);
/// Cap for quick open so a huge tree can't stall the UI.
pub const MAX_PROJECT_FILES: usize = 100_000;

#[derive(Clone, Debug)]
pub struct Row {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
    /// A workspace folder's own row (only shown with several folders).
    pub folder: bool,
}

pub struct FileTree {
    pub root: PathBuf,
    /// The workspace's other folders, after `root`.
    pub folders: Vec<PathBuf>,
    expanded: HashSet<PathBuf>,
    /// Folder rows the user closed (folders start open).
    collapsed: HashSet<PathBuf>,
    cache: HashMap<PathBuf, (Instant, Vec<(PathBuf, bool)>)>,
}

/// A folder's entries as the tree shows them: gitignored and always-hidden
/// ones left out, folders first, then by name (ignoring case). Symlinks are
/// not followed (a link to a folder sorts with the files).
pub(crate) fn visible_entries(dir: &Path) -> Vec<ignore::DirEntry> {
    let mut out: Vec<ignore::DirEntry> = WalkBuilder::new(dir)
        .max_depth(Some(1))
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .parents(true)
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.depth() == 1)
        .filter(|e| !ALWAYS_HIDDEN.iter().any(|h| e.file_name() == *h))
        .collect();
    let is_dir = |e: &ignore::DirEntry| e.file_type().is_some_and(|t| t.is_dir());
    out.sort_by(|a, b| {
        is_dir(b).cmp(&is_dir(a)).then_with(|| {
            let an = a.file_name().to_string_lossy().to_lowercase();
            let bn = b.file_name().to_string_lossy().to_lowercase();
            an.cmp(&bn)
        })
    });
    out
}

fn list_dir(dir: &Path) -> Vec<(PathBuf, bool)> {
    visible_entries(dir)
        .into_iter()
        .map(|e| {
            let is_dir = e.file_type().is_some_and(|t| t.is_dir());
            (e.into_path(), is_dir)
        })
        .collect()
}

impl FileTree {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            folders: Vec::new(),
            expanded: HashSet::new(),
            collapsed: HashSet::new(),
            cache: HashMap::new(),
        }
    }

    /// Point the tree at another root (a chat's worktree), keeping open
    /// folders open by remapping them from the old root to the new one.
    pub fn set_root(&mut self, root: PathBuf) {
        if root == self.root {
            return;
        }
        let remap = |set: &HashSet<PathBuf>| remap_paths(set, &self.root, &root);
        self.expanded = remap(&self.expanded);
        self.collapsed = remap(&self.collapsed);
        self.cache.clear();
        self.root = root;
    }

    /// Every folder in the workspace, `root` first.
    pub fn all_folders(&self) -> Vec<PathBuf> {
        std::iter::once(self.root.clone())
            .chain(self.folders.iter().cloned())
            .collect()
    }

    fn multi(&self) -> bool {
        !self.folders.is_empty()
    }

    /// The workspace folder containing `path` (the deepest, if nested).
    pub fn folder_of(&self, path: &Path) -> Option<PathBuf> {
        self.all_folders()
            .into_iter()
            .filter(|f| path.starts_with(f))
            .max_by_key(|f| f.components().count())
    }

    fn children(&mut self, dir: &Path) -> Vec<(PathBuf, bool)> {
        let fresh = self
            .cache
            .get(dir)
            .is_some_and(|(t, _)| t.elapsed() < STALE_AFTER);
        if !fresh {
            let list = list_dir(dir);
            self.cache.insert(dir.to_path_buf(), (Instant::now(), list));
        }
        self.cache[dir].1.clone()
    }

    pub fn toggle(&mut self, dir: &Path) {
        if self.multi() && self.all_folders().iter().any(|f| f == dir) {
            if !self.collapsed.remove(dir) {
                self.collapsed.insert(dir.to_path_buf());
            }
            return;
        }
        if !self.expanded.remove(dir) {
            self.expanded.insert(dir.to_path_buf());
            self.cache.remove(dir);
        }
    }

    /// Expand every ancestor of `path` so it's visible.
    pub fn reveal(&mut self, path: &Path) {
        let Some(top) = self.folder_of(path) else {
            return;
        };
        self.collapsed.remove(&top);
        let mut p = path.parent();
        while let Some(dir) = p {
            if !dir.starts_with(&top) {
                break;
            }
            if dir != top {
                self.expanded.insert(dir.to_path_buf());
            }
            p = dir.parent();
        }
    }

    /// Visible rows, depth-first.
    pub fn rows(&mut self) -> Vec<Row> {
        let mut out = Vec::new();
        if !self.multi() {
            let root = self.root.clone();
            self.push_rows(&root, 0, &mut out);
            return out;
        }
        for f in self.all_folders() {
            let expanded = !self.collapsed.contains(&f);
            out.push(Row {
                name: folder_name(&f),
                path: f.clone(),
                depth: 0,
                is_dir: true,
                expanded,
                folder: true,
            });
            if expanded {
                self.push_rows(&f, 1, &mut out);
            }
        }
        out
    }

    fn push_rows(&mut self, dir: &Path, depth: usize, out: &mut Vec<Row>) {
        for (path, is_dir) in self.children(dir) {
            let expanded = is_dir && self.expanded.contains(&path);
            out.push(Row {
                name: path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                path: path.clone(),
                depth,
                is_dir,
                expanded,
                folder: false,
            });
            if expanded {
                self.push_rows(&path, depth + 1, out);
            }
        }
    }
}

/// `paths` with entries under `old` moved to the same place under `new`.
fn remap_paths(paths: &HashSet<PathBuf>, old: &Path, new: &Path) -> HashSet<PathBuf> {
    paths
        .iter()
        .map(|p| match p.strip_prefix(old) {
            Ok(rel) => new.join(rel),
            Err(_) => p.clone(),
        })
        .collect()
}

pub fn folder_name(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.to_string_lossy().into_owned())
}

/// Files in every workspace folder for quick open: (full path, label).
/// With several folders, labels start with the folder's name.
pub fn workspace_files(folders: &[PathBuf]) -> Vec<(PathBuf, String)> {
    let multi = folders.len() > 1;
    let mut out = Vec::new();
    for f in folders {
        let name = folder_name(f);
        for rel in project_files(f) {
            if out.len() >= MAX_PROJECT_FILES {
                return out;
            }
            let label = if multi {
                Path::new(&name).join(&rel)
            } else {
                rel.clone()
            }
            .to_string_lossy()
            .into_owned();
            out.push((f.join(rel), label));
        }
    }
    out
}

/// All files under `root` (gitignore-aware), relative paths, for quick open.
pub fn project_files(root: &Path) -> Vec<PathBuf> {
    WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(|e| !ALWAYS_HIDDEN.iter().any(|h| e.file_name() == *h))
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter_map(|e| e.path().strip_prefix(root).ok().map(Path::to_path_buf))
        .take(MAX_PROJECT_FILES)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respects_gitignore_and_sorts_dirs_first() {
        let dir = std::env::temp_dir().join(format!("sai-tree-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(dir.join("b.txt"), "").unwrap();
        std::fs::write(dir.join("src/a.rs"), "").unwrap();
        let mut t = FileTree::new(dir.clone());
        let names: Vec<String> = t.rows().into_iter().map(|r| r.name).collect();
        assert_eq!(names, vec!["src", ".gitignore", "b.txt"]);
        t.toggle(&dir.join("src"));
        let rows = t.rows();
        assert_eq!(rows[1].name, "a.rs");
        assert_eq!(rows[1].depth, 1);
        let files = project_files(&dir);
        assert!(files.contains(&PathBuf::from("src/a.rs")));
        assert!(!files.iter().any(|f| f.starts_with("target")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn set_root_remaps_open_folders() {
        let mut t = FileTree::new(PathBuf::from("/p"));
        t.expanded.insert(PathBuf::from("/p/src"));
        t.collapsed.insert(PathBuf::from("/p"));
        t.set_root(PathBuf::from("/wt/"));
        assert!(t.expanded.contains(Path::new("/wt/src")));
        assert!(t.collapsed.contains(Path::new("/wt")));
        assert!(t.cache.is_empty());
    }

    #[test]
    fn several_folders_show_as_roots() {
        let base = std::env::temp_dir().join(format!("sai-tree-multi-{}", std::process::id()));
        let (a, b) = (base.join("alpha"), base.join("beta"));
        std::fs::create_dir_all(a.join("src")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("src/x.rs"), "").unwrap();
        std::fs::write(b.join("y.txt"), "").unwrap();
        let mut t = FileTree::new(a.clone());
        t.folders.push(b.clone());
        let rows = t.rows();
        let names: Vec<(&str, usize, bool)> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.depth, r.folder))
            .collect();
        assert_eq!(
            names,
            vec![
                ("alpha", 0, true),
                ("src", 1, false),
                ("beta", 0, true),
                ("y.txt", 1, false)
            ]
        );
        t.toggle(&a);
        assert_eq!(t.rows().len(), 3);
        t.reveal(&a.join("src/x.rs"));
        assert!(t.rows().iter().any(|r| r.name == "x.rs" && r.depth == 2));
        let files = workspace_files(&t.all_folders());
        let label = |p: &str| Path::new(p).to_string_lossy().into_owned();
        assert!(files.contains(&(
            a.join("src").join("x.rs"),
            label(&format!("alpha{0}src{0}x.rs", std::path::MAIN_SEPARATOR))
        )));
        assert!(files.contains(&(
            b.join("y.txt"),
            label(&format!("beta{}y.txt", std::path::MAIN_SEPARATOR))
        )));
        std::fs::remove_dir_all(base).unwrap();
    }
}
