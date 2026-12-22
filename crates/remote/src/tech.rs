//! The agent's side: connect with the friend's code, send requests, read
//! results. All calls block, so call them from a worker thread, never a UI
//! thread.
//!
//! The module functions ([`connect`], [`request`], [`disconnect`],
//! [`status`]) drive one process-global session. [`TechSession`] is the same
//! thing as a value, for tests and for callers that want an explicit relay.

use std::{
    collections::HashMap,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, RecvTimeoutError, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::{
    net::{self, ConnectError, FRAME_MAX, Read},
    normalize_code,
    proto::{Frame, Hello, Op},
};

/// How long [`connect`] waits for the friend to click Allow.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a request may wait for the friend to approve it, on top of the
/// time the command itself may run.
const APPROVAL_WAIT: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Disconnected,
    /// Connected to the relay, waiting for the friend to allow.
    Connecting,
    Connected(Hello),
    /// Over; why. Stays until the next [`connect`].
    Ended(String),
}

impl Status {
    pub fn is_active(&self) -> bool {
        matches!(self, Status::Connecting | Status::Connected(_))
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Status::Disconnected => write!(f, "not connected"),
            Status::Connecting => write!(f, "waiting for the person to click Allow"),
            Status::Connected(h) => write!(
                f,
                "connected to {} ({}, {} {}, user {}, shell {})",
                h.hostname, h.os, h.os_version, h.arch, h.user, h.shell
            ),
            Status::Ended(why) => write!(f, "session ended: {why}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TechError {
    BadCode,
    AlreadyActive,
    NotConnected,
    /// No helper is waiting with that code (wrong, expired or used).
    NoSuchCode,
    RateLimited,
    Relay(String),
    Denied,
    Timeout,
    /// The session ended (reason) before an answer came.
    Ended(String),
    /// The helper answered with an error.
    Failed(String),
    TooLarge,
}

impl fmt::Display for TechError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TechError::BadCode => write!(
                f,
                "that isn't a valid code: it has 9 digits, like 482 913 557"
            ),
            TechError::AlreadyActive => write!(
                f,
                "a remote session is already open; call remote_disconnect first"
            ),
            TechError::NotConnected => write!(
                f,
                "not connected to anyone; call remote_connect with the person's code first"
            ),
            TechError::NoSuchCode => write!(
                f,
                "no helper is waiting with that code: check the digits, and that they still have sai-assist open (codes last 15 minutes and work once)"
            ),
            TechError::RateLimited => write!(f, "too many attempts; wait a minute and try again"),
            TechError::Relay(e) => write!(f, "relay problem: {e}"),
            TechError::Denied => write!(f, "the person clicked Deny"),
            TechError::Timeout => write!(
                f,
                "timed out waiting for the person to click Allow (2 minutes)"
            ),
            TechError::Ended(why) => write!(f, "the session ended: {why}"),
            TechError::Failed(e) => write!(f, "{e}"),
            TechError::TooLarge => write!(
                f,
                "that is too large to send in one message (limit about 700 KB); write it in pieces"
            ),
        }
    }
}

impl std::error::Error for TechError {}

type Answer = Result<Value, TechError>;

enum Cmd {
    Send(String),
    Close,
}

struct State {
    status: Status,
    next_id: u64,
    waiting: HashMap<u64, mpsc::Sender<Answer>>,
}

struct Shared {
    state: Mutex<State>,
    cmd: Mutex<mpsc::Sender<Cmd>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Observer = Arc<dyn Fn(&Status) + Send + Sync>;
static OBSERVER: Mutex<Option<Observer>> = Mutex::new(None);
static CURRENT: Mutex<Option<TechSession>> = Mutex::new(None);

/// Get called (from the session's thread) when a session connects and when
/// it ends, for a status-bar notice. Replaces any earlier observer.
pub fn set_observer(f: impl Fn(&Status) + Send + Sync + 'static) {
    *lock(&OBSERVER) = Some(Arc::new(f));
}

fn notify(status: &Status) {
    let f = lock(&OBSERVER).clone();
    if let Some(f) = f {
        f(status);
    }
}

/// Connect with the friend's code (spaces and dashes are fine) and wait for
/// them to click Allow, up to [`CONNECT_TIMEOUT`].
pub fn connect(code: &str) -> Result<Hello, TechError> {
    connect_at(&crate::relay_url(), code)
}

/// [`connect`] with an explicit relay URL.
pub fn connect_at(relay: &str, code: &str) -> Result<Hello, TechError> {
    let (session, ready) = {
        let mut cur = lock(&CURRENT);
        if cur.as_ref().is_some_and(|s| s.status().is_active()) {
            return Err(TechError::AlreadyActive);
        }
        let (s, ready) = TechSession::begin(relay, code)?;
        *cur = Some(s.clone());
        (s, ready)
    };
    session.wait_ready(ready)
}

/// Send a request on the global session and wait for the answer.
pub fn request(op: Op) -> Result<Value, TechError> {
    let s = lock(&CURRENT).clone().ok_or(TechError::NotConnected)?;
    s.request(op)
}

/// End the global session, if any.
pub fn disconnect() {
    if let Some(s) = lock(&CURRENT).take() {
        s.disconnect();
    }
}

pub fn status() -> Status {
    lock(&CURRENT)
        .as_ref()
        .map_or(Status::Disconnected, TechSession::status)
}

/// One session with one friend.
#[derive(Clone)]
pub struct TechSession {
    shared: Arc<Shared>,
}

impl TechSession {
    /// Connect to `relay` with `code` and wait for Allow.
    pub fn connect(relay: &str, code: &str) -> Result<(TechSession, Hello), TechError> {
        let (s, ready) = Self::begin(relay, code)?;
        let hello = s.wait_ready(ready)?;
        Ok((s, hello))
    }

    fn begin(
        relay: &str,
        code: &str,
    ) -> Result<(TechSession, mpsc::Receiver<Result<Hello, TechError>>), TechError> {
        let code = normalize_code(code).ok_or(TechError::BadCode)?;
        let url = format!("{}/v1/tech/{code}", relay.trim_end_matches('/'));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                status: Status::Connecting,
                next_id: 1,
                waiting: HashMap::new(),
            }),
            cmd: Mutex::new(cmd_tx),
        });
        let s = shared.clone();
        thread::Builder::new()
            .name("remote-tech".into())
            .spawn(move || run(&url, &s, cmd_rx, ready_tx))
            .map_err(|e| TechError::Relay(e.to_string()))?;
        Ok((TechSession { shared }, ready_rx))
    }

    fn wait_ready(
        &self,
        ready: mpsc::Receiver<Result<Hello, TechError>>,
    ) -> Result<Hello, TechError> {
        match ready.recv_timeout(CONNECT_TIMEOUT) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                self.disconnect();
                Err(TechError::Timeout)
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(TechError::Relay("connection thread died".into()))
            }
        }
    }

    pub fn status(&self) -> Status {
        lock(&self.shared.state).status.clone()
    }

    /// Send a request and wait for the answer. Errors with the helper's own
    /// message when it refuses or fails (including a declined request).
    pub fn request(&self, op: Op) -> Result<Value, TechError> {
        let wait = APPROVAL_WAIT
            + match &op {
                Op::Run { timeout_s, .. } => Duration::from_secs(
                    timeout_s
                        .unwrap_or(crate::exec::DEFAULT_TIMEOUT_S)
                        .min(crate::exec::MAX_TIMEOUT_S),
                ),
                _ => Duration::from_secs(60),
            };
        let (tx, rx) = mpsc::channel();
        let (id, json) = {
            let mut st = lock(&self.shared.state);
            match &st.status {
                Status::Connected(_) => {}
                Status::Connecting => {
                    return Err(TechError::Failed(
                        "the person hasn't clicked Allow yet".into(),
                    ));
                }
                Status::Ended(why) => return Err(TechError::Ended(why.clone())),
                Status::Disconnected => return Err(TechError::NotConnected),
            }
            let id = st.next_id;
            st.next_id += 1;
            let json = Frame::Req { id, op }.to_json();
            if json.len() > FRAME_MAX - 1024 {
                return Err(TechError::TooLarge);
            }
            st.waiting.insert(id, tx);
            (id, json)
        };
        if lock(&self.shared.cmd).send(Cmd::Send(json)).is_err() {
            lock(&self.shared.state).waiting.remove(&id);
            return Err(TechError::Ended("the connection thread is gone".into()));
        }
        match rx.recv_timeout(wait) {
            Ok(r) => r,
            Err(_) => {
                lock(&self.shared.state).waiting.remove(&id);
                Err(TechError::Timeout)
            }
        }
    }

    /// Say goodbye and close. Safe to call twice.
    pub fn disconnect(&self) {
        let _ = lock(&self.shared.cmd).send(Cmd::Close);
    }
}

/// Mark the session over, fail whoever is waiting, tell the observer.
fn finish(
    shared: &Shared,
    ready: &mut Option<mpsc::Sender<Result<Hello, TechError>>>,
    reason: String,
    during_connect: TechError,
) {
    let (waiting, status) = {
        let mut st = lock(&shared.state);
        if matches!(st.status, Status::Ended(_)) {
            return;
        }
        st.status = Status::Ended(reason.clone());
        (std::mem::take(&mut st.waiting), st.status.clone())
    };
    for (_, tx) in waiting {
        let _ = tx.send(Err(TechError::Ended(reason.clone())));
    }
    if let Some(r) = ready.take() {
        let _ = r.send(Err(during_connect));
    } else {
        notify(&status);
    }
}

fn run(
    url: &str,
    shared: &Shared,
    cmds: mpsc::Receiver<Cmd>,
    ready_tx: mpsc::Sender<Result<Hello, TechError>>,
) {
    let mut ready = Some(ready_tx);
    let mut ws = match net::connect(url, Duration::from_secs(15)) {
        Ok(ws) => ws,
        Err(e) => {
            let err = match e {
                ConnectError::Status(404 | 403 | 410) => TechError::NoSuchCode,
                ConnectError::Status(429) => TechError::RateLimited,
                ConnectError::Status(c) => TechError::Relay(format!("HTTP {c}")),
                ConnectError::Other(e) => {
                    TechError::Relay(format!("couldn't reach the relay: {e}"))
                }
            };
            return finish(shared, &mut ready, err.to_string(), err);
        }
    };
    let mut last_ping = Instant::now();
    let (reason, during) = 'session: loop {
        loop {
            match cmds.try_recv() {
                Ok(Cmd::Send(json)) => {
                    if let Err(e) = net::send(&mut ws, json) {
                        break 'session (format!("connection lost: {e}"), TechError::Relay(e));
                    }
                }
                Ok(Cmd::Close) => {
                    let bye = Frame::Bye {
                        reason: "the helper ended the session".into(),
                    };
                    let _ = net::send(&mut ws, bye.to_json());
                    break 'session (
                        "you disconnected".to_string(),
                        TechError::Ended("you disconnected".into()),
                    );
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    break 'session ("closed".to_string(), TechError::Ended("closed".into()));
                }
            }
        }
        if last_ping.elapsed() > Duration::from_secs(25) {
            last_ping = Instant::now();
            if let Err(e) = net::ping(&mut ws) {
                break (format!("connection lost: {e}"), TechError::Relay(e));
            }
        }
        match net::read(&mut ws) {
            Read::Idle => {}
            Read::Closed(why) => break (why.clone(), TechError::Relay(why)),
            Read::Text(text) => match Frame::parse(&text) {
                Some(Frame::Hello(h)) => {
                    let status = {
                        let mut st = lock(&shared.state);
                        st.status = Status::Connected(h.clone());
                        st.status.clone()
                    };
                    if let Some(r) = ready.take() {
                        let _ = r.send(Ok(h));
                    }
                    notify(&status);
                }
                Some(Frame::Denied) => {
                    break ("the person clicked Deny".to_string(), TechError::Denied);
                }
                Some(Frame::Res {
                    id,
                    ok,
                    output,
                    error,
                }) => {
                    let tx = lock(&shared.state).waiting.remove(&id);
                    if let Some(tx) = tx {
                        let _ = tx.send(if ok {
                            Ok(output.unwrap_or(Value::Null))
                        } else {
                            Err(TechError::Failed(error.unwrap_or_else(|| "failed".into())))
                        });
                    }
                }
                Some(Frame::Bye { reason }) => {
                    let why = if reason.is_empty() {
                        "the person ended the session".to_string()
                    } else {
                        format!("the person ended the session ({reason})")
                    };
                    break (why.clone(), TechError::Ended(why));
                }
                Some(Frame::PeerLeft) => {
                    let why = "the person closed sai-assist or lost their connection".to_string();
                    break (why.clone(), TechError::Ended(why));
                }
                _ => {}
            },
        }
    };
    net::close(&mut ws);
    finish(shared, &mut ready, reason, during);
}
