//! Running a provider CLI as a child process with line-delimited JSON on
//! stdin/stdout. Provider adapters supply a line parser; this module owns the
//! threads, the stderr tail and the exit event.

use std::{
    collections::VecDeque,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{ChildStdin, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use sai_host::Tree;

use async_channel::Sender;

use crate::event::ChatEvent;

/// Shared, thread-safe handle for writing JSON lines to the child's stdin.
#[derive(Clone)]
pub struct Writer(Arc<Mutex<Option<Box<dyn Write + Send>>>>);

impl Writer {
    fn new(stdin: Option<ChildStdin>) -> Self {
        Writer(Arc::new(Mutex::new(
            stdin.map(|s| Box::new(s) as Box<dyn Write + Send>),
        )))
    }

    /// A writer with no process behind it (tests, finished sessions).
    pub fn closed() -> Self {
        Writer(Arc::new(Mutex::new(None)))
    }

    /// A writer that keeps what's written, for tests that check the exact
    /// lines a provider sends.
    #[cfg(test)]
    pub(crate) fn capture() -> (Self, Arc<Mutex<Vec<u8>>>) {
        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let buf = Arc::new(Mutex::new(Vec::new()));
        let w = Writer(Arc::new(Mutex::new(Some(Box::new(Sink(buf.clone()))))));
        (w, buf)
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
    /// The CLI and whatever it starts (MCP servers, tool shells).
    tree: Arc<Tree>,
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
        let tree = Arc::new(Tree::spawn(&mut cmd, true)?);
        let (stdin, stdout, stderr) = tree.with_child(|c| {
            (
                c.stdin.take(),
                c.stdout.take().expect("piped stdout"),
                c.stderr.take().expect("piped stderr"),
            )
        });
        let writer = Writer::new(stdin);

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
            let tree = tree.clone();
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
                    let mut ui_gone = false;
                    loop {
                        match read_line_capped(&mut reader, &mut buf, MAX_LINE) {
                            Ok(Line::Eof) | Err(_) => break,
                            Ok(Line::Skipped(n)) => {
                                out.push(ChatEvent::Notice {
                                    text: format!(
                                        "Skipped a {} MB line from the provider (over the {} MB limit)",
                                        n >> 20,
                                        MAX_LINE >> 20
                                    ),
                                });
                            }
                            Ok(Line::Read) => {
                                if let Some(f) = tap.as_mut() {
                                    let _ = f.write_all(&buf);
                                }
                                let line = String::from_utf8_lossy(&buf);
                                let line = line.trim();
                                if !line.is_empty() {
                                    parser.line(line, &mut out, &writer);
                                }
                            }
                        }
                        if out.drain(..).any(|ev| events.send_blocking(ev).is_err()) {
                            // The UI side is gone: stop the CLI, but still reap it.
                            ui_gone = true;
                            tree.kill();
                            break;
                        }
                    }
                    writer.close();
                    // Polls rather than blocking in wait(), so Stop on the UI
                    // thread never waits for this thread.
                    let code = tree.wait(Duration::from_millis(50)).code();
                    let _ = stderr_thread.join();
                    if ui_gone {
                        return;
                    }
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
        Ok(Self { tree, writer })
    }

    /// Stop the CLI and everything it started. Never blocks on the reader.
    pub fn kill(&self) {
        self.tree.kill();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.writer.close();
        self.kill();
    }
}

/// What [`read_line_capped`] found.
#[derive(Debug, PartialEq)]
enum Line {
    /// A line (with its newline, if any) is in the buffer.
    Read,
    /// A line longer than the cap was discarded; this many bytes.
    Skipped(usize),
    Eof,
}

/// Read one `\n`-terminated line into `buf` (cleared first). A line longer
/// than `max` is discarded in buffer-sized chunks, so it never takes more
/// memory than `max` plus the reader's buffer.
fn read_line_capped(r: &mut impl BufRead, buf: &mut Vec<u8>, max: usize) -> io::Result<Line> {
    buf.clear();
    let n = r.by_ref().take(max as u64).read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(Line::Eof);
    }
    if buf.last() == Some(&b'\n') || buf.len() < max {
        return Ok(Line::Read);
    }
    // Over the cap: drop what we have and skip to the end of the line.
    let mut skipped = buf.len();
    buf.clear();
    buf.shrink_to(1 << 16);
    loop {
        let chunk = match r.fill_buf() {
            Ok(c) => c,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            return Ok(Line::Skipped(skipped));
        }
        match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => {
                r.consume(i + 1);
                return Ok(Line::Skipped(skipped + i + 1));
            }
            None => {
                let len = chunk.len();
                r.consume(len);
                skipped += len;
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_lines_are_skipped_in_chunks() {
        let mut input = Vec::new();
        input.extend_from_slice(b"short\n");
        input.extend(std::iter::repeat_n(b'x', 1000));
        input.extend_from_slice(b"\nafter\nlast");
        // A small reader buffer, so the skip takes many chunks.
        let mut r = BufReader::with_capacity(16, &input[..]);
        let mut buf = Vec::new();
        let max = 64;
        assert_eq!(read_line_capped(&mut r, &mut buf, max).unwrap(), Line::Read);
        assert_eq!(buf, b"short\n");
        assert_eq!(
            read_line_capped(&mut r, &mut buf, max).unwrap(),
            Line::Skipped(1001)
        );
        assert!(buf.capacity() <= 1 << 16);
        assert_eq!(read_line_capped(&mut r, &mut buf, max).unwrap(), Line::Read);
        assert_eq!(buf, b"after\n");
        assert_eq!(read_line_capped(&mut r, &mut buf, max).unwrap(), Line::Read);
        assert_eq!(buf, b"last");
        assert_eq!(read_line_capped(&mut r, &mut buf, max).unwrap(), Line::Eof);
    }

    #[test]
    fn oversized_last_line_without_newline() {
        let input = [b'y'; 200];
        let mut r = BufReader::with_capacity(16, &input[..]);
        let mut buf = Vec::new();
        assert_eq!(
            read_line_capped(&mut r, &mut buf, 64).unwrap(),
            Line::Skipped(200)
        );
        assert_eq!(read_line_capped(&mut r, &mut buf, 64).unwrap(), Line::Eof);
    }

    struct Echo;
    impl LineParser for Echo {
        fn line(&mut self, line: &str, out: &mut Vec<ChatEvent>, _: &Writer) {
            out.push(ChatEvent::Notice { text: line.into() });
        }
    }

    /// A CLI that closes stdout but keeps running mustn't make kill() wait.
    #[cfg(unix)]
    #[test]
    fn kill_does_not_wait_for_the_reader() {
        let (tx, rx) = async_channel::unbounded();
        let p = Process::spawn(
            Path::new("sh"),
            &["-c".into(), "echo hi; exec >&-; sleep 30".into()],
            &std::env::temp_dir(),
            &[],
            Echo,
            tx,
        )
        .unwrap();
        match rx.recv_blocking().unwrap() {
            ChatEvent::Notice { text } => assert_eq!(text, "hi"),
            ev => panic!("{ev:?}"),
        }
        // Give the reader time to see EOF and start waiting.
        std::thread::sleep(Duration::from_millis(200));
        let t = std::time::Instant::now();
        p.kill();
        assert!(t.elapsed() < Duration::from_secs(1));
        match rx.recv_blocking().unwrap() {
            ChatEvent::Exited { code, .. } => assert_eq!(code, None),
            ev => panic!("{ev:?}"),
        }
    }
}
