//! Runs requests on the helper's computer. Everything runs as the user who
//! started the helper; nothing is elevated.

use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::proto::{Hello, Op};

pub const DEFAULT_TIMEOUT_S: u64 = 60;
pub const MAX_TIMEOUT_S: u64 = 600;
/// Per stream (stdout, stderr).
pub const OUTPUT_CAP: usize = 100 * 1024;
/// Per `read_file` call.
pub const READ_CAP: u64 = 256 * 1024;
pub const LIST_CAP: usize = 2000;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Run one request.
pub fn execute(op: &Op) -> Result<Value, String> {
    execute_cancellable(op, &AtomicBool::new(false))
}

/// Like [`execute`], but a running command is killed (with its children) as
/// soon as `cancel` becomes true.
pub fn execute_cancellable(op: &Op, cancel: &AtomicBool) -> Result<Value, String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("the session ended".into());
    }
    match op {
        Op::Run {
            command,
            cwd,
            timeout_s,
        } => {
            let secs = timeout_s
                .unwrap_or(DEFAULT_TIMEOUT_S)
                .clamp(1, MAX_TIMEOUT_S);
            let r = run_command_cancellable(
                command,
                cwd.as_deref(),
                Duration::from_secs(secs),
                OUTPUT_CAP,
                cancel,
            )?;
            Ok(json!({
                "exit_code": r.exit_code,
                "stdout": r.stdout,
                "stderr": r.stderr,
                "timed_out": r.timed_out,
            }))
        }
        Op::ReadFile {
            path,
            offset,
            max_bytes,
        } => read_file(
            path,
            offset.unwrap_or(0),
            max_bytes.unwrap_or(READ_CAP),
            READ_CAP,
        ),
        Op::WriteFile { path, content } => {
            let p = Path::new(path);
            if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            fs::File::create(p)
                .and_then(|mut f| f.write_all(content.as_bytes()))
                .map_err(|e| format!("{path}: {e}"))?;
            Ok(json!({ "bytes_written": content.len() }))
        }
        Op::ListDir { path } => list_dir(path, LIST_CAP),
        Op::SystemInfo {} => {
            let mut v = serde_json::to_value(hello()).unwrap_or_default();
            if let Some(m) = v.as_object_mut() {
                let s = |p: Option<std::path::PathBuf>| p.map(|p| p.display().to_string());
                m.insert("cwd".into(), json!(s(std::env::current_dir().ok())));
                m.insert(
                    "home".into(),
                    json!(
                        std::env::var("HOME")
                            .or_else(|_| std::env::var("USERPROFILE"))
                            .ok()
                    ),
                );
                m.insert(
                    "temp_dir".into(),
                    json!(std::env::temp_dir().display().to_string()),
                );
            }
            Ok(v)
        }
    }
}

pub struct RunOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    total: usize,
}

/// Drain a pipe, keeping only the first `cap` bytes. Draining past the cap
/// keeps the child from blocking on a full pipe.
fn drain(
    mut pipe: impl Read + Send + 'static,
    cap: usize,
) -> (Arc<Mutex<Capture>>, mpsc::Receiver<()>) {
    let buf = Arc::new(Mutex::new(Capture::default()));
    let (done_tx, done_rx) = mpsc::channel();
    let b = buf.clone();
    thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let mut c = b.lock().unwrap_or_else(|e| e.into_inner());
            c.total += n;
            let room = cap.saturating_sub(c.bytes.len());
            c.bytes.extend_from_slice(&chunk[..n.min(room)]);
        }
        let _ = done_tx.send(());
    });
    (buf, done_rx)
}

fn text_of(buf: &Mutex<Capture>, cap: usize) -> String {
    let c = buf.lock().unwrap_or_else(|e| e.into_inner());
    let mut s = String::from_utf8_lossy(&c.bytes).into_owned();
    if c.total > cap {
        s.push_str(&format!(
            "\n[output truncated: showing the first {} of {} bytes]",
            c.bytes.len(),
            c.total
        ));
    }
    s
}

/// Run a shell command, capping each output stream at `cap` bytes and
/// killing it (and its children) after `timeout`.
pub fn run_command(
    command: &str,
    cwd: Option<&str>,
    timeout: Duration,
    cap: usize,
) -> Result<RunOutput, String> {
    run_command_cancellable(command, cwd, timeout, cap, &AtomicBool::new(false))
}

/// [`run_command`] that also kills the process tree when `cancel` is set.
pub fn run_command_cancellable(
    command: &str,
    cwd: Option<&str>,
    timeout: Duration,
    cap: usize,
    cancel: &AtomicBool,
) -> Result<RunOutput, String> {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        // Output arrives as UTF-8 whatever the console code page is.
        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; {command}"
        );
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        use std::os::unix::process::CommandExt;
        let mut c = Command::new("sh");
        // Its own process group, so a timeout can kill the whole tree.
        c.args(["-c", command]).process_group(0);
        c
    };
    if let Some(dir) = cwd.filter(|d| !d.is_empty()) {
        if !Path::new(dir).is_dir() {
            return Err(format!("working directory not found: {dir}"));
        }
        cmd.current_dir(dir);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't start the shell: {e}"))?;
    let (out, out_done) = drain(child.stdout.take().ok_or("no stdout")?, cap);
    let (err, err_done) = drain(child.stderr.take().ok_or("no stderr")?, cap);

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if cancel.load(Ordering::SeqCst) => {
                kill_tree(&mut child);
                break child.wait().ok();
            }
            Ok(None) if start.elapsed() >= timeout => {
                timed_out = true;
                kill_tree(&mut child);
                break child.wait().ok();
            }
            Ok(None) => thread::sleep(Duration::from_millis(15)),
            Err(e) => return Err(format!("waiting for the command failed: {e}")),
        }
    };
    // Pipes close when the shell and its children exit. Something left
    // running in the background keeps them open; don't wait for it long.
    let grace = Instant::now() + Duration::from_secs(2);
    for done in [&out_done, &err_done] {
        let _ = done.recv_timeout(grace.saturating_duration_since(Instant::now()));
    }
    Ok(RunOutput {
        exit_code: status.and_then(|s| s.code()),
        stdout: text_of(&out, cap),
        stderr: text_of(&err, cap),
        timed_out,
    })
}

#[cfg(unix)]
fn kill_tree(child: &mut std::process::Child) {
    // SAFETY: plain syscall on the process group we created.
    unsafe {
        libc::killpg(child.id() as i32, libc::SIGKILL);
    }
    let _ = child.kill();
}

#[cfg(windows)]
fn kill_tree(child: &mut std::process::Child) {
    use std::os::windows::process::CommandExt;
    let _ = Command::new("taskkill")
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

/// Read up to `min(max_bytes, cap)` bytes from `offset`, as text.
pub fn read_file(path: &str, offset: u64, max_bytes: u64, cap: u64) -> Result<Value, String> {
    // Checked before opening: Windows won't open a folder as a file
    // ("Access is denied"), which would hide the hint.
    let folder = || format!("{path} is a folder; use list_dir");
    if fs::metadata(path).is_ok_and(|m| m.is_dir()) {
        return Err(folder());
    }
    let mut f = fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let meta = f.metadata().map_err(|e| format!("{path}: {e}"))?;
    if meta.is_dir() {
        return Err(folder());
    }
    let size = meta.len();
    let want = max_bytes.min(cap);
    f.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("{path}: {e}"))?;
    let mut buf = Vec::new();
    f.take(want)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{path}: {e}"))?;
    let end = offset + buf.len() as u64;
    Ok(json!({
        "content": String::from_utf8_lossy(&buf),
        "offset": offset,
        "bytes_read": buf.len(),
        "size": size,
        "truncated": end < size,
    }))
}

pub fn list_dir(path: &str, cap: usize) -> Result<Value, String> {
    let mut entries: Vec<(String, &'static str, u64)> = fs::read_dir(path)
        .map_err(|e| format!("{path}: {e}"))?
        .flatten()
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let ft = e.file_type().ok();
            let kind = match ft {
                Some(t) if t.is_symlink() => "symlink",
                Some(t) if t.is_dir() => "dir",
                _ => "file",
            };
            (name, kind, e.metadata().map(|m| m.len()).unwrap_or(0))
        })
        .collect();
    entries.sort_by(|a, b| {
        (a.1 != "dir", a.0.to_lowercase()).cmp(&(b.1 != "dir", b.0.to_lowercase()))
    });
    let truncated = entries.len() > cap;
    entries.truncate(cap);
    Ok(json!({
        "entries": entries
            .into_iter()
            .map(|(name, kind, size)| json!({ "name": name, "kind": kind, "size": size }))
            .collect::<Vec<_>>(),
        "truncated": truncated,
    }))
}

/// What the helper tells the other side about this computer.
pub fn hello() -> Hello {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();
    Hello {
        hostname: hostname(),
        user,
        os: std::env::consts::OS.to_string(),
        os_version: os_version(),
        arch: std::env::consts::ARCH.to_string(),
        shell: if cfg!(windows) { "powershell" } else { "sh" }.to_string(),
    }
}

fn hostname() -> String {
    // $HOSTNAME is a shell variable, usually not exported, so read the
    // system's own sources.
    let mut names = vec![std::env::var("COMPUTERNAME").unwrap_or_default()];
    for file in ["/proc/sys/kernel/hostname", "/etc/hostname"] {
        names.push(fs::read_to_string(file).unwrap_or_default());
    }
    names.push(cmd_out("hostname", &[]));
    names
        .into_iter()
        .map(|n| n.trim().to_string())
        .find(|n| !n.is_empty())
        .unwrap_or_default()
}

fn os_version() -> String {
    #[cfg(target_os = "macos")]
    return format!("macOS {}", cmd_out("sw_vers", &["-productVersion"]));
    #[cfg(windows)]
    return cmd_out("cmd", &["/C", "ver"]);
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let pretty = fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                    .map(|v| v.trim_matches('"').to_string())
            })
            .unwrap_or_else(|| "Linux".into());
        format!("{pretty} (kernel {})", cmd_out("uname", &["-r"]))
    }
}

fn cmd_out(program: &str, args: &[&str]) -> String {
    let mut c = Command::new(program);
    c.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c.output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("sai-remote-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn run_captures_output_and_exit_code() {
        let r = run_command("echo hi", None, Duration::from_secs(10), OUTPUT_CAP).unwrap();
        assert_eq!(r.exit_code, Some(0));
        assert_eq!(r.stdout.trim(), "hi");
        assert!(!r.timed_out);
        // Windows PowerShell 5.1 has no `1>&2`.
        let r = run_command(
            if cfg!(windows) {
                "[Console]::Error.WriteLine('oops'); exit 3"
            } else {
                "echo oops 1>&2; exit 3"
            },
            None,
            Duration::from_secs(10),
            OUTPUT_CAP,
        )
        .unwrap();
        assert_eq!(r.exit_code, Some(3));
        assert_eq!(r.stderr.trim(), "oops");
    }

    #[cfg(unix)]
    #[test]
    fn output_is_capped_per_stream() {
        let r = run_command(
            "head -c 5000 /dev/zero | tr '\\0' a; head -c 300 /dev/zero | tr '\\0' b >&2",
            None,
            Duration::from_secs(10),
            1000,
        )
        .unwrap();
        assert!(r.stdout.starts_with(&"a".repeat(1000)));
        assert!(
            r.stdout
                .contains("[output truncated: showing the first 1000 of 5000 bytes]")
        );
        // The other stream is under the cap and untouched.
        assert_eq!(r.stderr, "b".repeat(300));
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills_the_whole_tree() {
        let t = Instant::now();
        let r = run_command(
            "sleep 30 & sleep 30",
            None,
            Duration::from_millis(300),
            OUTPUT_CAP,
        )
        .unwrap();
        assert!(r.timed_out);
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[cfg(unix)]
    #[test]
    fn cancel_kills_the_whole_tree() {
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            c.store(true, Ordering::SeqCst);
        });
        let t = Instant::now();
        let r = run_command_cancellable(
            "sleep 30 & sleep 30",
            None,
            Duration::from_secs(60),
            OUTPUT_CAP,
            &cancel,
        )
        .unwrap();
        assert!(!r.timed_out);
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[test]
    fn cwd_is_used_and_checked() {
        let d = tmp("cwd");
        let r = run_command(
            if cfg!(windows) {
                "(Get-Location).Path"
            } else {
                "pwd"
            },
            Some(d.to_str().unwrap()),
            Duration::from_secs(10),
            OUTPUT_CAP,
        )
        .unwrap();
        assert!(
            r.stdout
                .trim()
                .ends_with(d.file_name().unwrap().to_str().unwrap())
        );
        assert!(run_command("echo", Some("/no/such/dir"), Duration::from_secs(1), 10).is_err());
    }

    #[test]
    fn reads_are_capped_and_resumable() {
        let d = tmp("read");
        let p = d.join("f.txt");
        fs::write(&p, "0123456789").unwrap();
        let p = p.to_str().unwrap();
        let v = read_file(p, 0, 100, 4).unwrap();
        assert_eq!(v["content"], "0123");
        assert_eq!(v["truncated"], true);
        assert_eq!(v["size"], 10);
        let v = read_file(p, 4, 100, 100).unwrap();
        assert_eq!(v["content"], "456789");
        assert_eq!(v["truncated"], false);
        let v = read_file(p, 2, 3, 100).unwrap();
        assert_eq!(v["content"], "234");
        assert!(
            read_file(d.to_str().unwrap(), 0, 1, 1)
                .unwrap_err()
                .contains("list_dir")
        );
        assert!(read_file("/no/such/file", 0, 1, 1).is_err());
        // The public default cap.
        let big = d.join("big");
        fs::write(&big, vec![b'x'; READ_CAP as usize + 10]).unwrap();
        let v = execute(&Op::ReadFile {
            path: big.display().to_string(),
            offset: None,
            max_bytes: Some(u64::MAX),
        })
        .unwrap();
        assert_eq!(v["bytes_read"], READ_CAP);
        assert_eq!(v["truncated"], true);
    }

    #[test]
    fn write_and_list() {
        let d = tmp("wl");
        let f = d.join("sub").join("a.txt");
        execute(&Op::WriteFile {
            path: f.display().to_string(),
            content: "héllo".into(),
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "héllo");
        let v = list_dir(d.to_str().unwrap(), 10).unwrap();
        assert_eq!(v["entries"][0]["name"], "sub");
        assert_eq!(v["entries"][0]["kind"], "dir");
        let v = list_dir(d.join("sub").to_str().unwrap(), 10).unwrap();
        assert_eq!(v["entries"][0]["size"], 6);
        fs::write(d.join("sub").join("b.txt"), "").unwrap();
        let v = list_dir(d.join("sub").to_str().unwrap(), 1).unwrap();
        assert_eq!(v["truncated"], true);
    }

    #[test]
    fn system_info_has_the_basics() {
        let v = execute(&Op::SystemInfo {}).unwrap();
        assert_eq!(v["os"], std::env::consts::OS);
        assert!(v["arch"].as_str().is_some_and(|a| !a.is_empty()));
        assert!(!hello().hostname.is_empty(), "hostname empty");
    }
}
