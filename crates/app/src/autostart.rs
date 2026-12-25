//! Start sai-rs at login (`ui.launch_at_login`), with `--background` so it
//! comes up in the tray when `ui.tray` is on.
//!
//! - Linux: `$XDG_CONFIG_HOME/autostart/sai-rs.desktop` (the AppImage file
//!   or the binary; `flatpak run` inside a Flatpak).
//! - Windows: the `sai-rs` value under
//!   `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//! - macOS: `~/Library/LaunchAgents/io.github.darkharasho.SaiRs.plist`.
//!
//! Applied at start (so the entry follows a moved AppImage) and whenever
//! the setting changes. Debug builds never touch it.

use std::path::PathBuf;

use gpui::App;

use crate::app_settings::AppSettings;

/// The argument the login entry passes.
pub const BACKGROUND: &str = "--background";

/// Follow `ui.launch_at_login`.
pub fn init(cx: &mut App) {
    let mut last: Option<bool> = None;
    let mut apply = move |cx: &mut App| {
        let want = cx
            .try_global::<AppSettings>()
            .is_some_and(|s| s.file.settings.ui.launch_at_login);
        if last == Some(want) {
            return;
        }
        last = Some(want);
        if cfg!(debug_assertions) && std::env::var_os("SAI_RS_AUTOSTART_DEBUG").is_none() {
            return;
        }
        // Writes files or runs `reg`: off the UI thread.
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = set(want) {
                    eprintln!("sai-rs: start at login: {e}");
                }
            })
            .detach();
    };
    apply(cx);
    cx.observe_global::<AppSettings>(apply).detach();
}

#[cfg(target_os = "linux")]
fn entry_path() -> Option<PathBuf> {
    // Inside a Flatpak XDG_CONFIG_HOME is the app's own folder; the session
    // reads the user's real one (reachable through --filesystem=host).
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && !sai_host::flatpak());
    let config =
        xdg.or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join("autostart").join("sai-rs.desktop"))
}

/// The login entry's command line.
#[cfg(target_os = "linux")]
fn exec_line() -> std::io::Result<String> {
    if sai_host::flatpak() {
        return Ok(format!("flatpak run {} {BACKGROUND}", sai_host::APP_ID));
    }
    let exe = match sai_github::update::current_install()? {
        sai_github::update::Install::AppImage(p) | sai_github::update::Install::Exe(p) => p,
        sai_github::update::Install::MacBundle(p) => p,
    };
    Ok(format!(
        "{} {BACKGROUND}",
        crate::desktop_entry::quote_exec(&exe)
    ))
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_entry(exec: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=sai-rs\n\
         Comment=Start sai-rs at login\n\
         Exec={exec}\n\
         Icon=sai-rs\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n\
         X-SaiRs-Installed-By=sai-rs\n"
    )
}

#[cfg(target_os = "linux")]
fn set(on: bool) -> std::io::Result<()> {
    let path = entry_path().ok_or_else(|| std::io::Error::other("no config dir"))?;
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let text = linux_entry(&exec_line()?);
    if std::fs::read_to_string(&path).is_ok_and(|t| t == text) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    sai_settings::write_atomic(&path, text.as_bytes())
}

#[cfg(windows)]
fn set(on: bool) -> std::io::Result<()> {
    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    let mut cmd = std::process::Command::new("reg");
    sai_host::no_window(&mut cmd);
    if on {
        let exe = std::env::current_exe()?;
        let value = format!("\"{}\" {BACKGROUND}", exe.display());
        cmd.args([
            "add", KEY, "/v", "sai-rs", "/t", "REG_SZ", "/d", &value, "/f",
        ]);
    } else {
        cmd.args(["delete", KEY, "/v", "sai-rs", "/f"]);
    }
    let out = cmd.output()?;
    // Deleting a value that isn't there fails; that's fine.
    if out.status.success() || !on {
        Ok(())
    } else {
        Err(std::io::Error::other(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ))
    }
}

#[cfg(target_os = "macos")]
fn set(on: bool) -> std::io::Result<()> {
    let home = std::env::var_os("HOME").ok_or_else(|| std::io::Error::other("no HOME"))?;
    let path = PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join("io.github.darkharasho.SaiRs.plist");
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let exe = std::env::current_exe()?;
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let text = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>io.github.darkharasho.SaiRs</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>{BACKGROUND}</string></array>
  <key>RunAtLoad</key><true/>
</dict>
</plist>
"#,
        esc(&exe.to_string_lossy())
    );
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    sai_settings::write_atomic(&path, text.as_bytes())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn set(_on: bool) -> std::io::Result<()> {
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn linux_entry_starts_in_the_background() {
        let e = super::linux_entry("\"/home/u/sai-rs.AppImage\" --background");
        assert!(e.contains("Exec=\"/home/u/sai-rs.AppImage\" --background\n"));
        assert!(e.contains("X-GNOME-Autostart-enabled=true"));
    }
}
