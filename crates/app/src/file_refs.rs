//! Finds the file a reference in a chat means: agents write paths from the
//! project's root, from a subfolder, or just the file's name.

use std::path::{Path, PathBuf};

use sai_chat::{Item, Transcript};

use crate::{chat_worktree, file_tree};

/// More matches than this aren't worth choosing from.
const MAX_FOUND: usize = 200;

/// The file at `path` as written: absolute, in the home folder, or inside
/// one of `bases` (tried in order).
pub fn direct(path: &str, bases: &[&Path]) -> Option<PathBuf> {
    let path = path.strip_prefix("./").unwrap_or(path);
    if let Some(rest) = path.strip_prefix("~/") {
        return Some(std::env::home_dir()?.join(rest)).filter(|p| p.is_file());
    }
    // An absolute path replaces the base it's joined to.
    bases.iter().map(|b| b.join(path)).find(|p| p.is_file())
}

/// The file the chat's agent last read or edited whose path ends in `path`.
pub fn touched(path: &str, t: &Transcript) -> Option<PathBuf> {
    let path = path.strip_prefix("./").unwrap_or(path);
    t.items
        .iter()
        .rev()
        .filter_map(|i| match i {
            Item::Tool { name, input, .. } => tool_file(name, input),
            _ => None,
        })
        .map(|(p, _)| Path::new(p))
        .find(|p| p.is_absolute() && p.ends_with(path) && p.is_file())
        .map(Path::to_path_buf)
}

/// The file a tool call reads or edits, and the line it starts at.
pub fn tool_file<'a>(name: &str, input: &'a serde_json::Value) -> Option<(&'a str, Option<u64>)> {
    if !matches!(
        name,
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit"
    ) {
        return None;
    }
    let path = ["file_path", "path", "notebook_path"]
        .iter()
        .find_map(|k| input.get(k)?.as_str())?;
    Some((path, input.get("offset").and_then(|v| v.as_u64())))
}

/// Look through `folders` for files whose path ends in `path`: the matches
/// in the first folder with any, each with a label. Walks the disk.
pub fn search(path: &str, folders: &[PathBuf]) -> Vec<(PathBuf, String)> {
    // A chat's worktree that's gone since: the same file in the project.
    let worktrees = chat_worktree::worktrees_root();
    let in_worktree = Path::new(path).strip_prefix(&worktrees).ok().map(|rel| {
        // <project key>/<chat id>/<path in the project>
        rel.components().skip(2).collect::<PathBuf>()
    });
    let want =
        in_worktree.unwrap_or_else(|| PathBuf::from(path.strip_prefix("./").unwrap_or(path)));
    if want.as_os_str().is_empty() || want.is_absolute() {
        return Vec::new();
    }
    for f in folders {
        // Written from the repository's root, the chat being in a subfolder.
        if let Some(p) = sai_git::repo_root(f)
            .map(|r| r.join(&want))
            .filter(|p| p.is_file())
        {
            return vec![(p, want.to_string_lossy().into_owned())];
        }
        let found: Vec<(PathBuf, String)> = file_tree::project_files(f)
            .into_iter()
            .filter(|rel| rel.ends_with(&want))
            .take(MAX_FOUND)
            .map(|rel| (f.join(&rel), rel.to_string_lossy().into_owned()))
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(d.path()).unwrap();
        for f in ["src/a.rs", "src/ui/mod.rs", "src/db/mod.rs", "top.md"] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        (d, root)
    }

    #[test]
    fn direct_paths() {
        let (_d, root) = tree();
        let src = root.join("src");
        let abs = root.join("top.md");
        assert_eq!(direct("./a.rs", &[&root, &src]), Some(src.join("a.rs")));
        assert_eq!(direct(abs.to_str().unwrap(), &[&src]), Some(abs));
        assert_eq!(direct("src", &[&root]), None, "a folder");
        assert_eq!(direct("nope.rs", &[&root]), None);
    }

    #[test]
    fn searches_by_the_paths_end() {
        let (_d, root) = tree();
        let dirs = [root.clone()];
        let labels = |p: &str| -> Vec<String> {
            let mut v: Vec<String> = search(p, &dirs)
                .into_iter()
                .map(|(_, l)| l.replace('\\', "/"))
                .collect();
            v.sort();
            v
        };
        assert_eq!(labels("a.rs"), ["src/a.rs"]);
        assert_eq!(labels("ui/mod.rs"), ["src/ui/mod.rs"]);
        assert_eq!(labels("mod.rs"), ["src/db/mod.rs", "src/ui/mod.rs"]);
        assert!(labels("od.rs").is_empty(), "whole names only");
        // A path into a removed chat worktree means the project's file.
        let gone = chat_worktree::worktrees_root().join("key/chat/src/a.rs");
        assert_eq!(labels(gone.to_str().unwrap()), ["src/a.rs"]);
    }

    #[test]
    fn prefers_what_the_agent_touched() {
        let (_d, root) = tree();
        let mut t = Transcript::default();
        let ui = root.join("src/ui/mod.rs");
        t.items.push(Item::Tool {
            id: "1".into(),
            name: "Edit".into(),
            input: json!({ "file_path": ui }),
            output: String::new(),
            status: sai_chat::ToolStatus::Done,
        });
        assert_eq!(touched("mod.rs", &t), Some(ui));
        assert_eq!(touched("a.rs", &t), None);
        let read = json!({"file_path": "/x/a.rs", "offset": 40});
        assert_eq!(tool_file("Read", &read), Some(("/x/a.rs", Some(40))));
        assert_eq!(tool_file("Bash", &read), None);
    }
}
