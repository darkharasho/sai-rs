//! Running a provider CLI as a child process with line-delimited JSON on
//! stdin/stdout. Provider adapters supply a line parser; this module owns the
//! threads, the stderr tail and the exit event.

use std::{
    collections::VecDeque,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
};

use async_channel::Sender;

use crate::event::ChatEvent;

/// Shared, thread-safe handle for writing JSON lines to the child's stdin.
#[derive(Clone)]
pub struct Writer(Arc<Mutex<Option<ChildStdin>>>);

impl Writer {
    /// A writer with no process behind it (tests, finished sessions).
    pub fn closed() -> Self {
        Writer(Arc::new(Mutex::new(None)))
    }

    pub fn write_json(&self, value: &serde_json::Value) -> io::Result<()> {
        let mut line = serde_json::to_vec(value).map_err(io::Error::other)?;
        line.push(b'\n');
        let mut guard = self.0.lock().unwrap();
        let stdin = guard
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "provider stdin closed"))?;
        stdin.write_all(&line)?;
        stdin.flush()
    }

    /// Close stdin (signals EOF to CLIs that read until end of input).
    pub fn close(&self) {
        self.0.lock().unwrap().take();
    }
}

/// Turns one stdout line into events. May write back (e.g. JSON-RPC replies).
pub trait LineParser: Send + 'static {
    fn line(&mut self, line: &str, out: &mut Vec<ChatEvent>, writer: &Writer);

    /// The process ended. By default this reports [`ChatEvent::Exited`];
    /// one-shot CLIs override it to turn exits into turn results.
    fn finish(&mut self, code: Option<i32>, stderr_tail: String, out: &mut Vec<ChatEvent>) {
        out.push(ChatEvent::Exited { code, stderr_tail });
    }
}

pub struct Process {
    child: Arc<Mutex<Child>>,
    pub writer: Writer,
}

const STDERR_TAIL_LINES: usize = 40;
/// Lines longer than this are dropped rather than buffered without bound.
const MAX_LINE: usize = 64 << 20;

impl Process {
    pub fn spawn(
        program: &Path,
        args: &[OsString],
        cwd: &Path,
        env: &[(&str, &str)],
        parser: impl LineParser,
        events: Sender<ChatEvent>,
    ) -> io::Result<Self> {
        let mut cmd = sai_host::command(program, env);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let writer = Writer(Arc::new(Mutex::new(child.stdin.take())));
        let child = Arc::new(Mutex::new(child));

        let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
        let stderr_thread = {
            let tail = tail.clone();
            thread::Builder::new()
                .name("provider-stderr".into())
                .spawn(move || {
                    for line in BufReader::new(stderr).lines() {
                        let Ok(line) = line else { break };
                        let mut t = tail.lock().unwrap();
                        if t.len() == STDERR_TAIL_LINES {
                            t.pop_front();
                        }
                        t.push_back(line);
                    }
                })?
        };

        {
            let writer = writer.clone();
            let child = child.clone();
            thread::Builder::new()
                .name("provider-stdout".into())
                .spawn(move || {
                    let mut parser = parser;
                    // SAI_RS_PROVIDER_LOG=<file> appends every raw line, for debugging.
                    let mut tap = std::env::var_os("SAI_RS_PROVIDER_LOG").and_then(|p| {
                        std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(p)
                            .ok()
                    });
                    let mut reader = BufReader::with_capacity(1 << 16, stdout);
                    let mut buf = Vec::new();
                    let mut out = Vec::new();
                    loop {
                        buf.clear();
                        match (&mut reader)
                            .take(MAX_LINE as u64)
                            .read_until(b'\n', &mut buf)
                        {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        if buf.last() != Some(&b'\n') && buf.len() >= MAX_LINE {
                            // Skip the rest of an oversized line.
                            let mut sink = Vec::new();
                            let _ = reader.read_until(b'\n', &mut sink);
                            continue;
                        }
                        if let Some(f) = tap.as_mut() {
                            let _ = f.write_all(&buf);
                        }
                        let line = String::from_utf8_lossy(&buf);
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        parser.line(line, &mut out, &writer);
                        for ev in out.drain(..) {
                            if events.send_blocking(ev).is_err() {
                                return; // UI side is gone.
                            }
                        }
                    }
                    writer.close();
                    let code = child.lock().unwrap().wait().ok().and_then(|s| s.code());
                    let _ = stderr_thread.join();
                    let stderr_tail = tail
                        .lock()
                        .unwrap()
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n");
                    parser.finish(code, stderr_tail, &mut out);
                    for ev in out.drain(..) {
                        let _ = events.send_blocking(ev);
                    }
                })?;
        }
        Ok(Self { child, writer })
    }

    pub fn kill(&self) {
        sai_host::terminate(&mut self.child.lock().unwrap());
    }

    /// Send SIGINT on Unix (CLIs treat it as "stop this turn"); kill elsewhere.
    pub fn interrupt_signal(&self) {
        #[cfg(unix)]
        {
            let pid = self.child.lock().unwrap().id();
            let _ = Command::new("kill")
                .arg("-INT")
                .arg(pid.to_string())
                .status();
        }
        #[cfg(not(unix))]
        self.kill();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.writer.close();
        self.kill();
    }
}

/// Find a provider binary on PATH, plus common install spots PATH may miss
/// when the app is launched from a desktop entry.
pub fn find_binary(name: &str) -> Option<std::path::PathBuf> {
    if let Some(p) = sai_host::find_on_host(name) {
        return Some(p);
    }
    if let Ok(p) = which::which(name) {
        return Some(p);
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let home = Path::new(&home);
    let exe = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let candidates = [
        home.join(".local/bin").join(&exe),
        home.join(".claude/local").join(&exe),
        home.join(".npm-global/bin").join(&exe),
        home.join(".bun/bin").join(&exe),
        home.join(".cargo/bin").join(&exe),
        std::path::PathBuf::from("/opt/homebrew/bin").join(&exe),
        std::path::PathBuf::from("/usr/local/bin").join(&exe),
        std::path::PathBuf::from("/home/linuxbrew/.linuxbrew/bin").join(&exe),
    ];
    candidates.into_iter().find(|p| p.is_file())
}
