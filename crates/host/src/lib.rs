//! Running the user's own programs. Inside a Flatpak sandbox the provider
//! CLIs, git and the login shell live outside it, so commands go through
//! `flatpak-spawn --host`. Everywhere else this is a plain `Command`.

use std::{
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{LazyLock, Mutex},
};

/// The Flatpak app id; also how the host starts `sai-rs mcp-bridge`.
pub const APP_ID: &str = "io.github.darkharasho.SaiRs";

/// Whether this process runs inside a Flatpak sandbox.
pub fn flatpak() -> bool {
    static FLATPAK: LazyLock<bool> = LazyLock::new(|| Path::new("/.flatpak-info").exists());
    *FLATPAK
}

/// A command for a host program. Give `env` here rather than with
/// `Command::env`: a sandboxed command has to forward it explicitly.
/// `current_dir` works as usual (flatpak-spawn passes its own cwd on).
pub fn command(program: impl AsRef<OsStr>, env: &[(&str, &str)]) -> Command {
    let (program, args) = wrap(program.as_ref(), env);
    let mut cmd = Command::new(program);
    cmd.args(args);
    if !flatpak() {
        cmd.envs(env.iter().copied());
    }
    cmd
}

/// The program and leading args that run `program` on the host, for APIs
/// that take those separately (the terminal's pty). Outside a sandbox this
/// is `program` itself with no args; `env` is then the caller's to set.
pub fn wrap(
    program: &OsStr,
    env: &[(&str, &str)],
) -> (std::ffi::OsString, Vec<std::ffi::OsString>) {
    if !flatpak() {
        return (program.to_owned(), Vec::new());
    }
    let mut args: Vec<std::ffi::OsString> = vec!["--host".into(), "--watch-bus".into()];
    args.extend(env.iter().map(|(k, v)| format!("--env={k}={v}").into()));
    args.push(program.to_owned());
    ("flatpak-spawn".into(), args)
}

/// Stop a child started with [`command`]. SIGKILL can't be forwarded by
/// flatpak-spawn and would orphan the host process, so sandboxed children
/// get SIGTERM, which it passes on.
pub fn terminate(child: &mut Child) {
    #[cfg(unix)]
    if flatpak() {
        // SAFETY: kill(2) with a pid we own; a stale pid only fails.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        return;
    }
    let _ = child.kill();
}

/// Find `name` on the host's PATH (a login shell's, so ~/.profile counts).
/// `None` outside a sandbox: use `which` there.
pub fn find_on_host(name: &str) -> Option<PathBuf> {
    if !flatpak()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        return None;
    }
    static CACHE: LazyLock<Mutex<HashMap<String, Option<PathBuf>>>> =
        LazyLock::new(Default::default);
    if let Some(hit) = CACHE.lock().ok()?.get(name) {
        return hit.clone();
    }
    let found = Command::new("flatpak-spawn")
        .args(["--host", "sh", "-lc", &format!("command -v {name}")])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with('/'))
        .map(PathBuf::from);
    if let Ok(mut c) = CACHE.lock() {
        c.insert(name.to_string(), found.clone());
    }
    found
}

/// The user's login shell on the host, from the passwd database.
pub fn host_shell() -> Option<String> {
    let user = std::env::var("USER").ok()?;
    let out = Command::new("flatpak-spawn")
        .args(["--host", "getent", "passwd", &user])
        .output()
        .ok()?;
    let line = String::from_utf8(out.stdout).ok()?;
    line.trim()
        .rsplit(':')
        .next()
        .filter(|s| s.starts_with('/'))
        .map(str::to_string)
}

/// How a provider on the host starts `sai-rs mcp-bridge`: (command, args
/// before `mcp-bridge`).
pub fn bridge_command(exe: &Path) -> (String, Vec<String>) {
    if flatpak() {
        (
            "flatpak".into(),
            vec!["run".into(), "--command=sai-rs".into(), APP_ID.into()],
        )
    } else {
        (exe.to_string_lossy().into_owned(), Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_outside_flatpak() {
        if flatpak() {
            return;
        }
        let (p, a) = wrap(OsStr::new("git"), &[("A", "1")]);
        assert_eq!(p, "git");
        assert!(a.is_empty());
        assert!(find_on_host("git").is_none());
        assert_eq!(bridge_command(Path::new("/x/sai-rs")).0, "/x/sai-rs");
    }
}
