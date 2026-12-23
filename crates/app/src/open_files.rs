//! Files and folders handed to sai-rs by the OS: on the command line (a
//! file manager runs `sai-rs %F` with several files) and, on macOS, through
//! the open-documents event Finder sends.

use std::path::{Path, PathBuf};

use gpui::App;

/// What the command line asks to open: a project folder, and files.
#[derive(Debug, Default, PartialEq)]
pub struct Targets {
    pub folder: Option<PathBuf>,
    pub files: Vec<PathBuf>,
}

/// Sort `args` into a folder (the first one named) and files. Flags and
/// paths that don't exist are skipped.
pub fn targets(args: &[String]) -> Targets {
    let mut t = Targets::default();
    for a in args.iter().filter(|a| !a.starts_with("--")) {
        let p = PathBuf::from(a);
        if p.is_dir() {
            if t.folder.is_none() {
                t.folder = Some(p);
            }
        } else if p.is_file() {
            t.files.push(p);
        }
    }
    t
}

/// The project folder for `targets`: the folder given, else the first
/// file's directory.
pub fn root(targets: &Targets, cwd: &Path) -> Option<PathBuf> {
    targets.folder.clone().or_else(|| {
        targets.files.first().map(|f| {
            f.parent()
                .filter(|d| !d.as_os_str().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| cwd.to_path_buf())
        })
    })
}

/// A `file://` URL as a path (percent-decoded). None for other schemes.
pub fn path_from_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // file://localhost/path and file:///path
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = rest
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let s = String::from_utf8(out).ok()?;
    #[cfg(windows)]
    let s = s.trim_start_matches('/').replace('/', "\\");
    Some(PathBuf::from(s))
}

/// Open what the OS asked for (macOS open-documents): folders in new
/// windows, files in the window in front (or a new one for their folder).
pub fn open_urls(urls: Vec<String>, cx: &mut App) {
    for path in urls.iter().filter_map(|u| path_from_url(u)) {
        if path.is_dir() {
            crate::workspace::open(path, |_, _, _| {}, cx).detach();
            continue;
        }
        open_file(path, cx);
    }
}

/// Open a file in the window in front (or a new one for its folder).
pub fn open_file(path: PathBuf, cx: &mut App) {
    let front = cx
        .active_window()
        .and_then(|w| w.downcast::<crate::host::Host>())
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find_map(|w| w.downcast::<crate::host::Host>())
        });
    let opened = front.is_some_and(|w| {
        w.update(cx, |host, window, cx| {
            host.active_shell()
                .clone()
                .update(cx, |shell, cx| shell.open_file(&path, window, cx));
            window.activate_window();
        })
        .is_ok()
    });
    if !opened {
        let root = path.parent().map(PathBuf::from).unwrap_or_default();
        crate::workspace::open(
            root,
            move |shell, window, cx| shell.open_file(&path, window, cx),
            cx,
        )
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_args() {
        let dir = std::env::temp_dir().join(format!("sai-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.rs");
        let b = dir.join("b.rs");
        std::fs::write(&a, "").unwrap();
        std::fs::write(&b, "").unwrap();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let t = targets(&[s(&a), "--bench".into(), s(&b), s(&dir.join("missing"))]);
        assert_eq!(t.folder, None);
        assert_eq!(t.files, vec![a.clone(), b.clone()]);
        assert_eq!(root(&t, Path::new("/cwd")), Some(dir.clone()));
        let t = targets(&[s(&dir), s(&a)]);
        assert_eq!(t.folder, Some(dir.clone()));
        assert_eq!(t.files, vec![a.clone()]);
        assert_eq!(root(&t, Path::new("/cwd")), Some(dir.clone()));
        let t = targets(&["rel.txt".into()]);
        assert_eq!(root(&t, Path::new("/cwd")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn file_urls() {
        assert_eq!(
            path_from_url("file:///Users/a/My%20Notes/x%25.md"),
            Some(PathBuf::from("/Users/a/My Notes/x%.md"))
        );
        assert_eq!(
            path_from_url("file://localhost/tmp/x"),
            Some(PathBuf::from("/tmp/x"))
        );
        assert_eq!(path_from_url("https://example.com/x"), None);
        assert_eq!(
            path_from_url("file:///bad%zz"),
            Some(PathBuf::from("/bad%zz"))
        );
    }
}
