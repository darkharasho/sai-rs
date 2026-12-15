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
}

pub struct FileTree {
    pub root: PathBuf,
    expanded: HashSet<PathBuf>,
    cache: HashMap<PathBuf, (Instant, Vec<(PathBuf, bool)>)>,
}

fn list_dir(dir: &Path) -> Vec<(PathBuf, bool)> {
    let mut out: Vec<(PathBuf, bool)> = WalkBuilder::new(dir)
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
        .map(|e| {
            let is_dir = e.file_type().is_some_and(|t| t.is_dir());
            (e.into_path(), is_dir)
        })
        .collect();
    out.sort_by(|a, b| {
        b.1.cmp(&a.1).then_with(|| {
            let an = a.0.file_name().map(|n| n.to_string_lossy().to_lowercase());
            let bn = b.0.file_name().map(|n| n.to_string_lossy().to_lowercase());
            an.cmp(&bn)
        })
    });
    out
}

impl FileTree {
    pub fn new(root: PathBuf) -> Self {
        Self { root, expanded: HashSet::new(), cache: HashMap::new() }
    }

    fn children(&mut self, dir: &Path) -> Vec<(PathBuf, bool)> {
        let fresh = self.cache.get(dir).is_some_and(|(t, _)| t.elapsed() < STALE_AFTER);
        if !fresh {
            let list = list_dir(dir);
            self.cache.insert(dir.to_path_buf(), (Instant::now(), list));
        }
        self.cache[dir].1.clone()
    }

    pub fn toggle(&mut self, dir: &Path) {
        if !self.expanded.remove(dir) {
            self.expanded.insert(dir.to_path_buf());
            self.cache.remove(dir);
        }
    }

    /// Expand every ancestor of `path` so it's visible.
    pub fn reveal(&mut self, path: &Path) {
        let mut p = path.parent();
        while let Some(dir) = p {
            if !dir.starts_with(&self.root) {
                break;
            }
            if dir != self.root {
                self.expanded.insert(dir.to_path_buf());
            }
            p = dir.parent();
        }
    }

    /// Visible rows, depth-first.
    pub fn rows(&mut self) -> Vec<Row> {
        let mut out = Vec::new();
        let root = self.root.clone();
        self.push_rows(&root, 0, &mut out);
        out
    }

    fn push_rows(&mut self, dir: &Path, depth: usize, out: &mut Vec<Row>) {
        for (path, is_dir) in self.children(dir) {
            let expanded = is_dir && self.expanded.contains(&path);
            out.push(Row {
                name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                path: path.clone(),
                depth,
                is_dir,
                expanded,
            });
            if expanded {
                self.push_rows(&path, depth + 1, out);
            }
        }
    }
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
}
