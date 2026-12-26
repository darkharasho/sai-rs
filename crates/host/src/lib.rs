//! Running the user's own programs. Inside a Flatpak sandbox the provider
//! CLIs, git and the login shell live outside it, so commands go through
//! `flatpak-spawn --host`. Everywhere else this is a plain `Command`.

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{LazyLock, Mutex},
    time::Duration,
};

/// The Flatpak app id.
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
    let mut cmd = match cfg!(windows).then(|| shim_target(Path::new(&program))) {
        Some(Some((program, args))) => {
            let mut cmd = Command::new(program);
            cmd.args(args);
            cmd
        }
        _ => Command::new(program),
    };
    restore_env(&mut cmd, child_env());
    cmd.envs(env.iter().copied());
    no_window(&mut cmd);
    cmd
}

/// What an npm `.cmd` shim runs: the program and its leading args. Windows
/// refuses to pass a batch file an argument with a line break (the system
/// prompt and title prompt have them), so the shim has to be skipped.
/// `None` if `program` isn't a shim this can read.
fn shim_target(program: &Path) -> Option<(PathBuf, Vec<OsString>)> {
    let ext = program.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("cmd") && !ext.eq_ignore_ascii_case("bat") {
        return None;
    }
    let dir = program.parent()?;
    let text = std::fs::read_to_string(program).ok()?;
    // The line that runs it ends in `"%dp0%\path\to\target" %*`.
    let target = text.lines().find_map(|line| {
        let quoted = line.trim_end().strip_suffix("%*")?.trim_end();
        let (_, path) = quoted.strip_suffix('"')?.rsplit_once('"')?;
        path.strip_prefix("%dp0%")
            .or_else(|| path.strip_prefix("%~dp0"))
    })?;
    let mut path = dir.to_path_buf();
    path.extend(target.split(['\\', '/']).filter(|p| !p.is_empty()));
    if !path.is_file() {
        return None;
    }
    match path.extension()?.to_str()? {
        "exe" => Some((path, Vec::new())),
        "js" | "cjs" | "mjs" => {
            let own = dir.join("node.exe");
            let node = if own.is_file() { own } else { "node".into() };
            Some((node, vec![path.into()]))
        }
        _ => None,
    }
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

/// A running child process, and optionally everything it starts.
///
/// With `group`, the child leads a process group of its own on Unix and
/// runs in a Job Object on Windows, so [`Tree::kill`] also stops the MCP
/// servers and tool shells it started, and those are cleaned up when it
/// exits by itself. Without `group` only the child is signalled (a login
/// CLI may cold-start the user's browser, which must survive it).
///
/// The [`Child`] is only locked briefly: [`Tree::wait`] polls instead of
/// blocking in `wait()`, so [`Tree::kill`] never waits on a reader thread.
/// The child is reaped by `wait`, or by `kill` once it has exited.
pub struct Tree {
    child: Mutex<Child>,
    exited: Mutex<Option<ExitStatus>>,
    group: bool,
    /// What the child leaves running in its group is killed when it
    /// exits (and, on Windows, when the Tree goes). Off for a child whose
    /// helpers must outlive a normal exit (git's credential cache).
    reap: bool,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

impl Tree {
    /// Start `cmd` (made with [`command`]).
    pub fn spawn(cmd: &mut Command, group: bool) -> io::Result<Self> {
        Self::spawn_with(cmd, group, true)
    }

    /// Start `cmd` in a group of its own whose members are left alone
    /// when it exits normally: only [`Tree::stop`] or [`Tree::kill`] (a
    /// timeout, a cancel) take the group down. For git, whose daemons
    /// (credential-cache, fsmonitor) must survive a successful run.
    pub fn spawn_keeping(cmd: &mut Command) -> io::Result<Self> {
        Self::spawn_with(cmd, true, false)
    }

    fn spawn_with(cmd: &mut Command, group: bool, reap: bool) -> io::Result<Self> {
        // In a Flatpak the child is flatpak-spawn; it forwards SIGTERM to
        // the host process and can't be grouped with it.
        let group = group && !flatpak();
        #[cfg(unix)]
        if group {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let child = cmd.spawn()?;
        #[cfg(windows)]
        let job = if group {
            job::attach(&child, reap)
        } else {
            None
        };
        Ok(Self {
            child: Mutex::new(child),
            exited: Mutex::new(None),
            group,
            reap,
            #[cfg(windows)]
            job,
        })
    }

    /// The child's id.
    pub fn id(&self) -> u32 {
        self.lock().id()
    }

    /// Use the [`Child`] briefly, e.g. to take its pipes. Don't block in it.
    pub fn with_child<R>(&self, f: impl FnOnce(&mut Child) -> R) -> R {
        f(&mut self.lock())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Child> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reap the child if it has exited. Holds the lock only for `try_wait`.
    pub fn try_wait(&self) -> Option<ExitStatus> {
        let mut exited = self.exited.lock().unwrap_or_else(|e| e.into_inner());
        if exited.is_none() {
            let mut child = self.lock();
            if let Ok(Some(status)) = child.try_wait() {
                *exited = Some(status);
                // What it left running goes with it. Its group id can't be
                // reused while any member is alive, so this can't hit others.
                if self.reap {
                    self.kill_group(child.id());
                }
            }
        }
        *exited
    }

    /// Wait for the child to exit, checking every `poll`.
    pub fn wait(&self, poll: Duration) -> ExitStatus {
        loop {
            if let Some(status) = self.try_wait() {
                return status;
            }
            std::thread::sleep(poll);
        }
    }

    /// Stop the child (and its group). SIGKILL can't be forwarded by
    /// flatpak-spawn and would orphan the host process, so sandboxed
    /// children get SIGTERM, which it passes on. Does nothing once the
    /// child has been reaped.
    pub fn kill(&self) {
        let exited = self.exited.lock().unwrap_or_else(|e| e.into_inner());
        if exited.is_some() {
            return;
        }
        let mut child = self.lock();
        // Not reaped yet, so its pid (and group id) is still ours.
        if self.group {
            self.kill_group(child.id());
            #[cfg(windows)]
            if self.job.is_none() {
                let _ = child.kill();
            }
            return;
        }
        #[cfg(unix)]
        if flatpak() {
            // SAFETY: kill(2) on our unreaped child's pid.
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            return;
        }
        let _ = child.kill();
    }

    /// Stop the child and its group gently: SIGTERM to the group (so git,
    /// say, removes its lock files and its hooks end too), then SIGKILL
    /// to the whole group after `grace`, or as soon as the child has
    /// exited, whatever the mode ([`Tree::spawn_keeping`] included).
    /// Windows has no gentle stop: the Job (or the child) is terminated.
    pub fn stop(&self, grace: Duration) {
        if self.try_wait().is_some() {
            return;
        }
        #[cfg(unix)]
        {
            let pid = {
                let exited = self.exited.lock().unwrap_or_else(|e| e.into_inner());
                if exited.is_some() {
                    return;
                }
                let child = self.lock();
                // Not reaped yet, so its pid (and group id) is still ours.
                // SAFETY: kill(2)/killpg(2) on our unreaped child.
                unsafe {
                    if self.group {
                        libc::killpg(child.id() as libc::pid_t, libc::SIGTERM);
                    } else {
                        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
                    }
                }
                child.id()
            };
            let end = std::time::Instant::now() + grace;
            while std::time::Instant::now() < end {
                if self.try_wait().is_some() {
                    // The rest of the group: its id can't be reused while
                    // any member is alive.
                    self.kill_group(pid);
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        #[cfg(not(unix))]
        let _ = grace;
        self.kill();
    }

    /// Kill the group led by `pid` (the child's id). Callers hold the
    /// child lock.
    fn kill_group(&self, pid: u32) {
        if !self.group {
            return;
        }
        #[cfg(unix)]
        // SAFETY: killpg(2) on the group this child leads.
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
        #[cfg(not(unix))]
        let _ = pid;
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job::terminate(job);
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
        // Reap it so it doesn't linger as a zombie: a killed child exits
        // almost at once, so wait briefly. Closing the Job handle
        // (Windows) kills what's left in it.
        for _ in 0..50 {
            if self.try_wait().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;

    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    /// Put `child` in a new Job Object; with `kill_on_close` everything in
    /// it is killed when the last handle closes (also when sai-rs itself
    /// dies). Processes the child starts join the job. None if Windows
    /// refuses.
    pub(super) fn attach(child: &Child, kill_on_close: bool) -> Option<OwnedHandle> {
        // SAFETY: plain Win32 calls; the job handle is owned right away
        // and closed on every path, the process handle is borrowed from
        // the live `Child`.
        unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                return None;
            }
            let job = OwnedHandle::from_raw_handle(raw as _);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            if kill_on_close {
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            }
            let ok = SetInformationJobObject(
                job.as_raw_handle() as _,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                return None;
            }
            if AssignProcessToJobObject(job.as_raw_handle() as _, child.as_raw_handle() as _) == 0 {
                return None;
            }
            Some(job)
        }
    }

    pub(super) fn terminate(job: &OwnedHandle) {
        // SAFETY: a job handle we own.
        unsafe {
            TerminateJobObject(job.as_raw_handle() as _, 1);
        }
    }
}

/// How long a host lookup may take (a login shell reads the user's
/// profile, which can be slow or hang).
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);
/// A miss is retried after this long (the user may install the CLI).
const MISS_TTL: Duration = Duration::from_secs(30);

type LookupCache = HashMap<String, (Option<PathBuf>, std::time::Instant)>;
static LOOKUPS: LazyLock<Mutex<LookupCache>> = LazyLock::new(Default::default);

/// Stop a plain child started with [`command`] (no process tree; see
/// [`Tree`] for providers). SIGKILL can't be forwarded by flatpak-spawn and
/// would orphan the host process, so sandboxed children get SIGTERM.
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
/// `None` outside a sandbox: use `which` there. Hits are cached for good,
/// misses for a short while; a lookup gives up after a few seconds. Call
/// [`prefetch_on_host`] at startup so the UI thread finds hits cached.
pub fn find_on_host(name: &str) -> Option<PathBuf> {
    if !flatpak()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        return None;
    }
    if let Some((hit, at)) = LOOKUPS.lock().ok()?.get(name)
        && (hit.is_some() || at.elapsed() < MISS_TTL)
    {
        return hit.clone();
    }
    let found = lookup_on_host(name);
    if let Ok(mut c) = LOOKUPS.lock() {
        c.insert(name.to_string(), (found.clone(), std::time::Instant::now()));
    }
    found
}

/// Look up `names` on a background thread, so later [`find_on_host`]
/// calls are cache hits. Does nothing outside a sandbox.
pub fn prefetch_on_host(names: &'static [&'static str]) {
    if !flatpak() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("host-lookup".into())
        .spawn(move || {
            for name in names {
                find_on_host(name);
            }
        });
}

fn lookup_on_host(name: &str) -> Option<PathBuf> {
    let mut child = Command::new("flatpak-spawn")
        .args(["--host", "sh", "-lc", &format!("command -v {name}")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < LOOKUP_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                // flatpak-spawn passes SIGTERM on to the host shell.
                #[cfg(unix)]
                // SAFETY: kill(2) on our unreaped child.
                unsafe {
                    libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
                }
                #[cfg(not(unix))]
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut out = String::new();
    io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    let path = out.trim();
    path.starts_with('/').then(|| PathBuf::from(path))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn changes() -> Vec<EnvChange> {
        vec![
            ("GDK_SCALE".into(), None),
            ("GDK_BACKEND".into(), Some("wayland".into())),
        ]
    }

    fn shim(name: &str, target: &str, line: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("sai-shim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("node_modules").join("pkg").join(target);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "").unwrap();
        let cmd = dir.join("tool.cmd");
        std::fs::write(&cmd, format!("@ECHO off\r\nSETLOCAL\r\n{line}\r\n")).unwrap();
        (cmd, target)
    }

    #[test]
    fn npm_shims_are_skipped() {
        let (cmd, exe) = shim(
            "exe",
            "tool.exe",
            r#""%dp0%\node_modules\pkg\tool.exe"   %*"#,
        );
        assert_eq!(shim_target(&cmd), Some((exe.clone(), vec![])));
        assert_eq!(shim_target(&exe), None);

        let (cmd, js) = shim(
            "js",
            "tool.js",
            r#"endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "%_prog%"  "%dp0%\node_modules\pkg\tool.js" %*"#,
        );
        assert_eq!(
            shim_target(&cmd),
            Some(("node".into(), vec![js.clone().into()]))
        );
        let node = cmd.with_file_name("node.exe");
        std::fs::write(&node, "").unwrap();
        assert_eq!(shim_target(&cmd), Some((node, vec![js.into()])));

        std::fs::write(&cmd, "@echo hello %*\r\n").unwrap();
        assert_eq!(shim_target(&cmd), None);
        for name in ["exe", "js"] {
            let dir = std::env::temp_dir().join(format!("sai-shim-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A batch file can't be given a line break; what it runs can.
    #[cfg(windows)]
    #[test]
    fn a_shim_takes_an_argument_with_line_breaks() {
        let (cmd, exe) = shim(
            "run",
            "tool.exe",
            r#""%dp0%\node_modules\pkg\tool.exe"   %*"#,
        );
        std::fs::copy(r"C:\Windows\System32\where.exe", &exe).unwrap();
        let arg = "one\n\ntwo";
        assert!(Command::new(&cmd).arg(arg).output().is_err());
        assert!(command(&cmd, &[]).arg(arg).output().is_ok());
        let _ = std::fs::remove_dir_all(cmd.parent().unwrap());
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
    }

    /// Whether `pid` is gone (or a zombie waiting for init to reap it).
    #[cfg(unix)]
    fn gone(pid: u32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            // "pid (comm) S ...": the state follows the last ')'.
            Ok(stat) => stat
                .rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z')),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kill_takes_the_grandchildren() {
        use std::io::BufRead;
        if flatpak() {
            return;
        }
        let mut cmd = command("sh", &[]);
        cmd.args(["-c", "sleep 300 & echo $!; sleep 300"])
            .stdout(Stdio::piped());
        let tree = Tree::spawn(&mut cmd, true).unwrap();
        let child_pid = tree.id();
        let out = tree.with_child(|c| c.stdout.take().unwrap());
        let mut line = String::new();
        std::io::BufReader::new(out).read_line(&mut line).unwrap();
        let grandchild: u32 = line.trim().parse().unwrap();
        assert!(!gone(grandchild));
        tree.kill();
        let status = tree.wait(Duration::from_millis(10));
        assert!(!status.success());
        // The child is reaped by wait(); the grandchild dies with the group.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !(gone(child_pid) && gone(grandchild)) {
            assert!(std::time::Instant::now() < deadline, "grandchild survived");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exit_cleans_up_the_group() {
        if flatpak() {
            return;
        }
        // The child leaves a grandchild behind and exits.
        let dir = std::env::temp_dir().join(format!("sai-host-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let pidfile = dir.join("pid");
        let mut cmd = command("sh", &[]);
        cmd.arg("-c")
            .arg(format!("sleep 300 & echo $! > {}", pidfile.display()));
        let tree = Tree::spawn(&mut cmd, true).unwrap();
        assert!(tree.wait(Duration::from_millis(10)).success());
        let grandchild: u32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !gone(grandchild) {
            assert!(std::time::Instant::now() < deadline, "grandchild survived");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn kill_without_group_leaves_grandchildren_and_reaps() {
        if flatpak() {
            return;
        }
        let mut cmd = command("sh", &[]);
        cmd.args(["-c", "sleep 300"]);
        let tree = Tree::spawn(&mut cmd, false).unwrap();
        let pid = tree.id();
        tree.kill();
        tree.wait(Duration::from_millis(10));
        tree.kill(); // No-op once reaped.
        assert!(gone(pid));
    }
}
