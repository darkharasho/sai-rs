//! Running the user's own programs. Inside a Flatpak sandbox the provider
//! CLIs, git and the login shell live outside it, so commands go through
//! `flatpak-spawn --host`. Everywhere else this is a plain `Command`.

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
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
///
/// The program doesn't inherit what this process changed in its own
/// environment (see [`set_child_env`]), and on Windows it gets no console
/// window (see [`no_window`]).
pub fn command(program: impl AsRef<OsStr>, env: &[(&str, &str)]) -> Command {
    if flatpak() {
        let (program, args) = wrap(program.as_ref(), env);
        let mut cmd = Command::new(program);
        cmd.args(args);
        return cmd;
    }
    let mut cmd = Command::new(program);
    restore_env(&mut cmd, child_env());
    cmd.envs(env.iter().copied());
    no_window(&mut cmd);
    cmd
}

/// On Windows, start `cmd` without a console window. The app has none of
/// its own to share, so a console program would otherwise flash one up.
/// Does nothing elsewhere.
pub fn no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// The program and leading args that run `program` on the host, for APIs
/// that take those separately (the terminal's pty). Outside a sandbox this
/// is `program` itself with no args, or `env` restoring what this process
/// changed in its own environment (see [`set_child_env`]); `env` is then
/// the caller's to set.
pub fn wrap(
    program: &OsStr,
    env: &[(&str, &str)],
) -> (std::ffi::OsString, Vec<std::ffi::OsString>) {
    if !flatpak() {
        let mut args = env_prefix(child_env());
        if args.is_empty() {
            return (program.to_owned(), Vec::new());
        }
        args.push(program.to_owned());
        return ("env".into(), args);
    }
    let mut args: Vec<std::ffi::OsString> = vec!["--host".into(), "--watch-bus".into()];
    args.extend(env.iter().map(|(k, v)| format!("--env={k}={v}").into()));
    args.push(program.to_owned());
    ("flatpak-spawn".into(), args)
}

/// A variable this process changed for itself, with its value before
/// (None: it was unset).
pub type EnvChange = (String, Option<OsString>);

/// The [`EnvChange`]s made at startup (set once by [`set_child_env`]).
static CHILD_ENV: std::sync::OnceLock<Vec<EnvChange>> = std::sync::OnceLock::new();

/// Record the variables this process changed for itself at startup (e.g.
/// `GDK_SCALE` for its own GTK) with their original values, so programs it
/// starts get the originals back instead of inheriting the changes. Call
/// once, early in `main`.
pub fn set_child_env(changes: Vec<EnvChange>) {
    let _ = CHILD_ENV.set(changes);
}

/// The changes recorded by [`set_child_env`].
pub fn child_env() -> &'static [EnvChange] {
    CHILD_ENV.get().map_or(&[], Vec::as_slice)
}

/// Give `cmd` the original values of the variables in `changes`.
pub fn restore_env(cmd: &mut Command, changes: &[EnvChange]) {
    for (name, original) in changes {
        match original {
            Some(v) => cmd.env(name, v),
            None => cmd.env_remove(name),
        };
    }
}

/// `env` arguments that restore `changes` before running a program:
/// `-u NAME` for unset ones, `NAME=value` for the rest.
fn env_prefix(changes: &[EnvChange]) -> Vec<OsString> {
    let mut args = Vec::new();
    for (name, original) in changes {
        match original {
            Some(v) => {
                let mut kv = OsString::from(format!("{name}="));
                kv.push(v);
                args.push(kv);
            }
            None => args.extend([OsString::from("-u"), OsString::from(name)]),
        }
    }
    args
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

    fn changes() -> Vec<EnvChange> {
        vec![
            ("GDK_SCALE".into(), None),
            ("GDK_BACKEND".into(), Some("wayland".into())),
        ]
    }

    #[test]
    fn restore_env_on_command() {
        let mut cmd = Command::new("true");
        cmd.env("GDK_SCALE", "2");
        restore_env(&mut cmd, &changes());
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("GDK_SCALE"), None)), "{envs:?}");
        assert!(
            envs.contains(&(OsStr::new("GDK_BACKEND"), Some(OsStr::new("wayland")))),
            "{envs:?}"
        );
    }

    #[test]
    fn env_prefix_args() {
        assert!(env_prefix(&[]).is_empty());
        assert_eq!(
            env_prefix(&changes()),
            ["-u", "GDK_SCALE", "GDK_BACKEND=wayland"].map(OsString::from)
        );
    }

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
