//! Linux desktop integration for the AppImage and the tarball.
//!
//! Wayland compositors pick a window's icon by matching its app id
//! ([`APP_ID`]) to an installed `.desktop` file; there's no way to hand
//! them the icon directly that GPUI supports. Packages install one, but an
//! AppImage or an unpacked tarball doesn't, so the window shows a generic
//! icon. On first run those copies install `sai-rs.desktop` and the hicolor
//! icons into the user's data dir, unless an entry already exists. Entries
//! this module wrote are marked, and kept pointing at the running copy.
//! Never inside a Flatpak, and never for debug builds.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// The window app id outside a Flatpak, and the desktop file's name.
pub const APP_ID: &str = "sai-rs";

/// Marks entries written here (so ours get updated, the user's are left alone).
const MARKER: &str = "X-SaiRs-Installed-By=sai-rs";

const ICONS: &[(&str, &[u8])] = &[
    ("48x48", include_bytes!("../../../assets/icons/icon_48.png")),
    ("64x64", include_bytes!("../../../assets/icons/icon_64.png")),
    (
        "128x128",
        include_bytes!("../../../assets/icons/icon_128.png"),
    ),
    (
        "256x256",
        include_bytes!("../../../assets/icons/icon_256.png"),
    ),
    (
        "512x512",
        include_bytes!("../../../assets/icons/icon_512.png"),
    ),
];
const SVG: &[u8] = include_bytes!("../../../assets/logo.svg");

/// The icon GPUI sets on X11 windows (`_NET_WM_ICON`), which covers
/// X11 sessions without any desktop entry. Wayland ignores it.
pub fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    static ICON: std::sync::LazyLock<Option<std::sync::Arc<image::RgbaImage>>> =
        std::sync::LazyLock::new(|| {
            image::load_from_memory_with_format(ICONS[2].1, image::ImageFormat::Png)
                .ok()
                .map(|i| std::sync::Arc::new(i.into_rgba8()))
        });
    ICON.clone()
}

/// Install the desktop entry and icons in the background if this copy
/// needs them. Cheap to call on every start.
pub fn ensure_installed() {
    if cfg!(debug_assertions) || sai_host::flatpak() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("desktop-entry".into())
        .spawn(|| {
            if let Err(e) = install() {
                eprintln!("sai-rs: desktop entry: {e}");
            }
        });
}

fn install() -> io::Result<()> {
    let Some(exec) = launcher()? else {
        return Ok(());
    };
    let data = dirs_data_home().ok_or_else(|| io::Error::other("no data dir"))?;
    if install_into(&data, &exec, installed_elsewhere)? {
        // Menus and docks pick the new entry up on their own; this only
        // speeds it up where the tool exists.
        let _ = sai_host::command("update-desktop-database", &[])
            .arg(data.join("applications"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    Ok(())
}

/// Install into the data dir `data` for `exec`. True when the entry was
/// written.
fn install_into(data: &Path, exec: &Path, elsewhere: impl FnOnce() -> bool) -> io::Result<bool> {
    let entry_path = data.join("applications").join(format!("{APP_ID}.desktop"));
    match fs::read_to_string(&entry_path) {
        // The user's own (or a package's): leave it alone.
        Ok(text) if !text.contains(MARKER) => return Ok(false),
        Ok(text) if text == entry(exec) => {
            install_icons(data)?;
            return Ok(false);
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if elsewhere() || integrated(data, exec) {
                return Ok(false);
            }
        }
        Err(e) => return Err(e),
    }
    install_icons(data)?;
    sai_settings::write_atomic(&entry_path, entry(exec).as_bytes())?;
    Ok(true)
}

/// Whether an AppImage integrator (Gear Lever, AppImageLauncher…) already
/// made an entry for `exec` under its own name: one more would show the
/// app twice in menus.
fn integrated(data: &Path, exec: &Path) -> bool {
    let exec = exec.to_string_lossy();
    let Ok(entries) = fs::read_dir(data.join("applications")) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.path().extension().is_some_and(|x| x == "desktop")
            && fs::read_to_string(e.path()).is_ok_and(|t| {
                t.lines()
                    .any(|l| l.starts_with("Exec=") && l.contains(exec.as_ref()))
            })
    })
}

/// What the entry should run: the AppImage file, or the unpacked binary.
/// None for copies a package manager owns (under /usr or /opt, or a .mount_
/// of an AppImage we can't place), which come with their own entry.
fn launcher() -> io::Result<Option<PathBuf>> {
    let install = match sai_github::update::current_install() {
        Ok(i) => i,
        Err(_) => return Ok(None),
    };
    let exe = match install {
        sai_github::update::Install::AppImage(image) => return Ok(Some(image)),
        sai_github::update::Install::Exe(exe) => exe,
        sai_github::update::Install::MacBundle(_) => return Ok(None),
    };
    let managed = ["/usr/", "/opt/", "/nix/", "/snap/", "/gnu/"]
        .iter()
        .any(|p| exe.starts_with(p))
        || exe.to_string_lossy().contains("/.mount_");
    Ok((!managed).then_some(exe))
}

/// `$XDG_DATA_HOME`, or `~/.local/share`.
fn dirs_data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")))
}

/// Whether a system-wide `sai-rs.desktop` exists (a distro package).
fn installed_elsewhere() -> bool {
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.split(':').filter(|d| !d.is_empty()).any(|d| {
        Path::new(d)
            .join("applications")
            .join(format!("{APP_ID}.desktop"))
            .exists()
    })
}

fn install_icons(data: &Path) -> io::Result<()> {
    let hicolor = data.join("icons/hicolor");
    for (size, png) in ICONS {
        let path = hicolor
            .join(size)
            .join("apps")
            .join(format!("{APP_ID}.png"));
        if fs::read(&path).ok().as_deref() != Some(png) {
            sai_settings::write_atomic(&path, png)?;
        }
    }
    let svg = hicolor.join("scalable/apps").join(format!("{APP_ID}.svg"));
    if fs::read(&svg).ok().as_deref() != Some(SVG) {
        sai_settings::write_atomic(&svg, SVG)?;
    }
    Ok(())
}

/// The desktop entry for `exec` (mirrors packaging/linux/sai-rs.desktop).
fn entry(exec: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=sai-rs\n\
         GenericName=Code Editor\n\
         Comment=Chat-first code editor\n\
         Exec={} %F\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         Categories=Development;IDE;TextEditor;\n\
         StartupWMClass={APP_ID}\n\
         MimeType=inode/directory;text/plain;\n\
         {MARKER}\n",
        quote_exec(exec)
    )
}

/// Quote a path for an `Exec=` line (desktop entry spec: double quotes,
/// with `"`, `` ` ``, `$` and `\` escaped; `%` doubled).
pub(crate) fn quote_exec(path: &Path) -> String {
    let mut out = String::from("\"");
    for c in path.to_string_lossy().chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    // The entry file format escapes backslashes once more.
    out.replace('\\', "\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_is_quoted() {
        assert_eq!(
            quote_exec(Path::new("/home/u/sai-rs")),
            "\"/home/u/sai-rs\""
        );
        assert_eq!(
            quote_exec(Path::new("/home/u/My Apps/100%/sai$rs")),
            "\"/home/u/My Apps/100%%/sai\\\\$rs\""
        );
    }

    #[test]
    fn entry_matches_the_packaged_one() {
        let packaged = include_str!("../../../packaging/linux/sai-rs.desktop");
        let ours = entry(Path::new("/x/sai-rs"));
        let keys = |t: &str| -> Vec<String> {
            t.lines()
                .filter(|l| !l.starts_with("Exec=") && !l.starts_with("X-SaiRs"))
                .map(str::to_string)
                .collect()
        };
        assert_eq!(keys(&ours), keys(packaged));
        assert!(ours.contains("Exec=\"/x/sai-rs\" %F\n"));
    }

    #[test]
    fn installs_once_and_respects_the_users_entry() {
        let data = std::env::temp_dir().join(format!("sai-desktop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let entry_path = data.join("applications/sai-rs.desktop");
        // A system-wide entry exists: nothing to do.
        assert!(!install_into(&data, Path::new("/a/sai-rs"), || true).unwrap());
        assert!(!entry_path.exists());
        // Integrated by an AppImage manager under another name.
        let other = data.join("applications/appimagekit_1-sai-rs.desktop");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&other, "[Desktop Entry]\nExec=/a/sai-rs %U\n").unwrap();
        assert!(!install_into(&data, Path::new("/a/sai-rs"), || false).unwrap());
        fs::remove_file(&other).unwrap();
        // First run.
        assert!(install_into(&data, Path::new("/a/sai-rs"), || false).unwrap());
        assert!(data.join("icons/hicolor/256x256/apps/sai-rs.png").exists());
        assert!(data.join("icons/hicolor/scalable/apps/sai-rs.svg").exists());
        assert!(
            fs::read_to_string(&entry_path)
                .unwrap()
                .contains("Exec=\"/a/sai-rs\" %F")
        );
        // Same copy again: unchanged.
        assert!(!install_into(&data, Path::new("/a/sai-rs"), || false).unwrap());
        // The AppImage moved: ours follows it.
        assert!(install_into(&data, Path::new("/b/sai-rs.AppImage"), || false).unwrap());
        assert!(
            fs::read_to_string(&entry_path)
                .unwrap()
                .contains("/b/sai-rs.AppImage")
        );
        // The user's own entry is never touched.
        fs::write(&entry_path, "[Desktop Entry]\nExec=mine\n").unwrap();
        assert!(!install_into(&data, Path::new("/c/sai-rs"), || false).unwrap());
        assert_eq!(
            fs::read_to_string(&entry_path).unwrap(),
            "[Desktop Entry]\nExec=mine\n"
        );
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn window_icon_decodes() {
        let icon = window_icon().unwrap();
        assert_eq!((icon.width(), icon.height()), (128, 128));
    }
}
