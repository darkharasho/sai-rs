//! Per-project session: open files, the active tab, the chat and the panel
//! layout, restored when the project opens again. Stored as JSON in the
//! data dir, one file per project root.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Session {
    /// Files open in editor tabs, in tab order.
    pub files: Vec<PathBuf>,
    /// Index into `files` of the tab that was showing.
    pub active: Option<usize>,
    /// The chat that was open (its id in the chat log dir).
    pub chat: Option<String>,
    pub sidebar_visible: Option<bool>,
    /// "chats", "files", "git", "search" or "terminal".
    pub sidebar: Option<String>,
    pub sidebar_width: Option<f32>,
    pub chat_share: Option<f32>,
    pub right_visible: Option<bool>,
    /// The workspace's other folders, after the project root.
    pub folders: Vec<PathBuf>,
}

/// Stable per-project key: `<safe-name>-<016x hash>`.
pub fn project_key(root: &Path) -> String {
    let mut h = DefaultHasher::new();
    root.hash(&mut h);
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{safe}-{:016x}", h.finish())
}

/// Where open workspaces, recents and sessions are kept. Tests that show a
/// window mustn't write over the user's.
pub fn state_dir() -> PathBuf {
    if cfg!(test) {
        std::env::temp_dir().join("sai-rs-test")
    } else {
        sai_settings::data_dir()
    }
}

fn path_for(root: &Path) -> PathBuf {
    state_dir()
        .join("sessions")
        .join(format!("{}.json", project_key(root)))
}

pub fn load(root: &Path) -> Option<Session> {
    serde_json::from_slice(&std::fs::read(path_for(root)).ok()?).ok()
}

pub fn save(root: &Path, s: &Session) {
    let path = path_for(root);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_vec_pretty(s) {
        let _ = sai_settings::write_atomic(&path, &json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_projects_get_distinct_files() {
        let a = path_for(Path::new("/home/u/a/app"));
        let b = path_for(Path::new("/home/u/b/app"));
        assert_ne!(a, b);
        assert!(a.file_name().unwrap().to_string_lossy().starts_with("app-"));
    }

    #[test]
    fn old_files_still_parse() {
        let s: Session = serde_json::from_str(r#"{"files":["/x/y.rs"]}"#).unwrap();
        assert_eq!(s.files, vec![PathBuf::from("/x/y.rs")]);
        assert_eq!(s.active, None);
    }
}
