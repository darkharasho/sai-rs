//! Crash reports and the log file.
//!
//! A panic writes a report (version, OS, thread, message, backtrace) to
//! `<data dir>/crash/`; the next launch points at it. Reports hold nothing
//! from the environment, and the home directory is shown as `~`.
//!
//! stderr also goes to `<data dir>/logs/sai-rs.log` (rotated at start, and
//! capped per run), since a copy started from Finder, a .desktop file or
//! Explorer has nowhere to show it. On Unix it's teed, so a terminal still
//! sees everything; on Windows it's only redirected when there's no console.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Reports kept; older ones are deleted.
const KEEP_REPORTS: usize = 10;
/// The log is rotated at start once it's this big.
const LOG_ROTATE: u64 = 1 << 20;
/// At most this much is logged per run (stderr itself still gets it all).
#[cfg(unix)]
const LOG_CAP: u64 = 8 << 20;

fn crash_dir() -> PathBuf {
    sai_settings::data_dir().join("crash")
}

fn log_dir() -> PathBuf {
    sai_settings::data_dir().join("logs")
}

/// Install the panic hook and start logging stderr. Call first thing in `main`.
pub fn init() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        let _ = write_report(info);
        // A panic on the main thread ends the process next: give the tee
        // a moment to pass the message on.
        #[cfg(unix)]
        drain_tee();
    }));
    if let Err(e) = start_log() {
        eprintln!("sai-rs: log file: {e}");
    }
}

fn write_report(info: &std::panic::PanicHookInfo<'_>) -> io::Result<PathBuf> {
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".into());
    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_default();
    let thread = std::thread::current()
        .name()
        .unwrap_or("(unnamed)")
        .to_string();
    // Release builds are stripped, so the symbolic backtrace is mostly
    // `<unknown>`; the raw frames (module + offset) resolve against the
    // release's debug file (see docs/RELEASING.md).
    let mut backtrace = std::backtrace::Backtrace::force_capture().to_string();
    if let Some(frames) = raw_frames() {
        backtrace.push_str("\nframes (module+offset):\n");
        backtrace.push_str(&frames);
    }
    let report = report_text(&message, &location, &thread, &backtrace, &homes());

    let dir = crash_dir();
    fs::create_dir_all(&dir)?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // Several threads can panic in the same second.
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("crash-{secs}-{}-{n}.txt", std::process::id()));
    fs::write(&path, report)?;
    eprintln!("sai-rs: crash report written to {}", path.display());
    prune(&dir);
    Ok(path)
}

/// The current stack as `module+0xoffset` lines, one per frame, offsets
/// relative to each module's load address (what `addr2line -e` takes for a
/// PIE binary, with the debug file).
#[cfg(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
fn raw_frames() -> Option<String> {
    use std::fmt::Write;
    let mut ips = [std::ptr::null_mut::<libc::c_void>(); 128];
    // SAFETY: backtrace(3) fills at most `len` slots of our buffer.
    let n = unsafe { libc::backtrace(ips.as_mut_ptr(), ips.len() as _) };
    let mut out = String::new();
    for &ip in &ips[..n.max(0) as usize] {
        // SAFETY: dladdr(3) only reads the address; `info` is plain data.
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        let found = unsafe { libc::dladdr(ip, &mut info) } != 0;
        let module = (found && !info.dli_fname.is_null())
            // SAFETY: dladdr returns a NUL-terminated path that lives as
            // long as the module is loaded.
            .then(|| unsafe { std::ffi::CStr::from_ptr(info.dli_fname) })
            .map(|p| {
                let p = p.to_string_lossy();
                p.rsplit('/').next().unwrap_or(&p).to_string()
            })
            .unwrap_or_else(|| "?".into());
        let offset = (ip as usize).wrapping_sub(info.dli_fbase as usize);
        let _ = writeln!(out, "  {module}+{offset:#x}");
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(not(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
fn raw_frames() -> Option<String> {
    None
}

/// The home directory as written, and as resolved (they differ when it's
/// behind a symlink, e.g. /home → /var/home).
fn homes() -> Vec<String> {
    let Some(h) = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .filter(|h| h.len() > 1)
    else {
        return Vec::new();
    };
    let real = fs::canonicalize(&h)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|r| *r != h);
    // The longer first, so it isn't half-replaced by the shorter.
    let mut all: Vec<String> = real.into_iter().chain([h]).collect();
    all.sort_by_key(|h| std::cmp::Reverse(h.len()));
    all
}

/// The report. `home` is replaced by `~` everywhere, so the user's name
/// (usually part of it) doesn't end up in a report they share.
fn report_text(
    message: &str,
    location: &str,
    thread: &str,
    backtrace: &str,
    homes: &[String],
) -> String {
    let text = format!(
        "sai-rs {version} crashed\n\
         os: {os} {arch}\n\
         thread: {thread}\n\
         at: {location}\n\
         message: {message}\n\
         \n\
         backtrace:\n{backtrace}\n",
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
    );
    homes.iter().fold(text, |t, h| t.replace(h.as_str(), "~"))
}

/// Keep the newest [`KEEP_REPORTS`] reports.
fn prune(dir: &Path) {
    let mut reports = reports(dir);
    if reports.len() > KEEP_REPORTS {
        reports.sort_by_key(|(_, t)| *t);
        for (p, _) in &reports[..reports.len() - KEEP_REPORTS] {
            let _ = fs::remove_file(p);
        }
    }
}

fn reports(dir: &Path) -> Vec<(PathBuf, SystemTime)> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with("crash-") && n.ends_with(".txt")
        })
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .collect()
}

/// A notice about crash reports written since the last launch looked, if
/// any. Marks them seen.
pub fn unseen_report_notice() -> Option<String> {
    let dir = crash_dir();
    let marker = dir.join(".seen");
    let seen = fs::metadata(&marker).and_then(|m| m.modified()).ok();
    let newest = reports(&dir)
        .into_iter()
        .filter(|(_, t)| seen.is_none_or(|s| *t > s))
        .max_by_key(|(_, t)| *t)?;
    let _ = fs::write(&marker, b"");
    Some(format!(
        "sai-rs crashed last time. The report is at {}",
        newest.0.display()
    ))
}

/// Rotate the log and send stderr to it.
fn start_log() -> io::Result<()> {
    let dir = log_dir();
    fs::create_dir_all(&dir)?;
    let path = dir.join("sai-rs.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() > LOG_ROTATE) {
        let _ = fs::rename(&path, dir.join("sai-rs.log.1"));
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    writeln!(
        file,
        "--- sai-rs {} started (unix time {secs}, pid {})",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    )?;
    redirect_stderr(file)
}

/// The tee pipe's read end (-1 until [`redirect_stderr`] runs).
#[cfg(unix)]
static TEE_READ: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Wait (briefly) until the tee thread has copied what's in the pipe.
#[cfg(unix)]
fn drain_tee() {
    let fd = TEE_READ.load(std::sync::atomic::Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    for _ in 0..100 {
        let mut pending: libc::c_int = 0;
        // SAFETY: FIONREAD on the pipe's read end, which lives for the process.
        let ok = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut pending) } == 0;
        if !ok || pending == 0 {
            // Let the thread finish the write it's in.
            std::thread::sleep(std::time::Duration::from_millis(20));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Tee fd 2 through a pipe: a thread copies everything to the original
/// stderr and, up to [`LOG_CAP`], to the log. Covers GTK and WebKit
/// messages too, not just eprintln!.
#[cfg(unix)]
fn redirect_stderr(mut log: fs::File) -> io::Result<()> {
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let mut fds = [0; 2];
    // SAFETY: pipe(2) fills two fds we then own; dup/dup2 on valid fds.
    let (read, original) = unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let read = OwnedFd::from_raw_fd(fds[0]);
        let write = OwnedFd::from_raw_fd(fds[1]);
        // Children don't need the pipe's ends; fd 2 itself is inherited.
        libc::fcntl(fds[0], libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(fds[1], libc::F_SETFD, libc::FD_CLOEXEC);
        let original = libc::fcntl(2, libc::F_DUPFD_CLOEXEC, 3);
        if original < 0 {
            return Err(io::Error::last_os_error());
        }
        let original = fs::File::from(OwnedFd::from_raw_fd(original));
        if libc::dup2(write.as_raw_fd(), 2) < 0 {
            return Err(io::Error::last_os_error());
        }
        TEE_READ.store(read.as_raw_fd(), std::sync::atomic::Ordering::Relaxed);
        (fs::File::from(read), original)
    };
    let mut original = original;
    std::thread::Builder::new()
        .name("stderr-log".into())
        .spawn(move || {
            let mut read = read;
            let mut buf = [0u8; 8192];
            let mut logged = 0u64;
            loop {
                let n = match read.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                let _ = original.write_all(&buf[..n]);
                if logged < LOG_CAP {
                    logged += n as u64;
                    let _ = log.write_all(&buf[..n]);
                    if logged >= LOG_CAP {
                        let _ = log.write_all(b"\n--- log capped for this run\n");
                    }
                }
            }
        })?;
    Ok(())
}

/// Without a console (a GUI-subsystem exe started from Explorer) stderr is
/// invalid; point it at the log. With one, leave it alone.
#[cfg(windows)]
fn redirect_stderr(log: fs::File) -> io::Result<()> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, SetStdHandle};
    // SAFETY: Get/SetStdHandle with a handle we hand over for good.
    unsafe {
        let current = GetStdHandle(STD_ERROR_HANDLE);
        if !current.is_null() && current as isize != -1 {
            return Ok(());
        }
        let handle = log.into_raw_handle();
        if SetStdHandle(STD_ERROR_HANDLE, handle as _) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn redirect_stderr(_log: fs::File) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_hides_home_and_has_no_environment() {
        let r = report_text(
            "can't open /home/alice/secret.txt",
            "crates/app/src/x.rs:1:2",
            "main",
            "   0: sai_app::x\n             at /var/home/alice/src/x.rs:1",
            &["/var/home/alice".into(), "/home/alice".into()],
        );
        assert!(!r.contains("alice"), "{r}");
        assert!(r.contains("~/secret.txt"));
        assert!(r.contains(env!("CARGO_PKG_VERSION")));
        assert!(r.contains(std::env::consts::OS));
        // Only what was passed in: nothing from the environment.
        assert_eq!(r.lines().count(), 9, "{r}");
    }

    #[test]
    fn prune_keeps_the_newest() {
        let dir = std::env::temp_dir().join(format!("sai-crash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for i in 0..KEEP_REPORTS + 3 {
            let p = dir.join(format!("crash-{i}-1-0.txt"));
            fs::write(&p, "x").unwrap();
            let t = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + i as u64);
            fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        prune(&dir);
        let mut left: Vec<_> = reports(&dir)
            .into_iter()
            .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left.len(), KEEP_REPORTS);
        assert!(!left.contains(&"crash-0-1-0.txt".to_string()));
        assert!(left.contains(&format!("crash-{}-1-0.txt", KEEP_REPORTS + 2)));
        let _ = fs::remove_dir_all(&dir);
    }
}
