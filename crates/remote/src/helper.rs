//! The friend's side. A UI starts a [`HelperSession`], shows the code it
//! gets back, asks for consent, then shows what the other side does.
//!
//! One thread owns the relay connection and another runs requests one at a
//! time, so a UI never blocks. Events arrive on an [`async_channel`] a GPUI
//! app can await; control methods return at once.
//!
//! Flow: `start()` → [`Event::Code`] → [`Event::PeerJoined`] → the UI calls
//! [`allow`](HelperSession::allow) or [`deny`](HelperSession::deny) → each
//! request is an [`Event::Request`] then an [`Event::Done`] → [`Event::Ended`]
//! (always last, exactly once).

use std::{
    collections::BTreeMap,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::{
    exec,
    net::{self, ConnectError, FRAME_MAX, Read},
    proto::{DECLINED, Frame, Op, render},
};

/// What a UI gets to know.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The pairing code (9 digits; see [`crate::display_code`]) and how many
    /// seconds the relay keeps it.
    Code { code: String, expires_in: u64 },
    /// Someone connected with the code. Ask for consent now.
    PeerJoined,
    /// The other side asked for something. With "ask before each action" on,
    /// it waits for [`approve`](HelperSession::approve) or
    /// [`decline`](HelperSession::decline) (`needs_approval`); otherwise it
    /// is already running.
    Request {
        id: u64,
        summary: String,
        needs_approval: bool,
    },
    /// A request finished (or was declined). `detail` is its result as text,
    /// cut to a log-friendly length.
    Done {
        id: u64,
        summary: String,
        ok: bool,
        detail: String,
    },
    /// The session is over and the connection closed. Always the last event.
    Ended { reason: String },
}

enum Cmd {
    Allow,
    Deny,
    Approve(u64),
    Decline(u64),
    /// Run everything waiting for approval (confirm-each was switched off).
    Flush,
    End,
}

struct Inner {
    cmd: Mutex<mpsc::Sender<Cmd>>,
    confirm_each: Arc<AtomicBool>,
}

/// A handle to a running session. Cheap to clone; dropping every clone ends
/// the session.
#[derive(Clone)]
pub struct HelperSession {
    inner: Arc<Inner>,
}

impl HelperSession {
    /// Connect to the relay (`SAI_REMOTE_RELAY` or the default) and get a
    /// code. Returns at once: connection failures arrive as
    /// [`Event::Ended`].
    pub fn start() -> io::Result<(HelperSession, async_channel::Receiver<Event>)> {
        Self::start_at(&crate::relay_url())
    }

    /// Like [`start`](Self::start) with an explicit relay URL.
    pub fn start_at(relay: &str) -> io::Result<(HelperSession, async_channel::Receiver<Event>)> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (events, events_rx) = async_channel::unbounded();
        let inner = Arc::new(Inner {
            cmd: Mutex::new(cmd_tx),
            confirm_each: Arc::new(AtomicBool::new(false)),
        });
        let url = format!("{}/v1/helper", relay.trim_end_matches('/'));
        let flag = inner.confirm_each.clone();
        thread::Builder::new()
            .name("assist-relay".into())
            .spawn(move || run(&url, &flag, cmd_rx, events))?;
        Ok((HelperSession { inner }, events_rx))
    }

    fn send(&self, cmd: Cmd) {
        let _ = self
            .inner
            .cmd
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(cmd);
    }

    /// The friend clicked Allow: tell the other side who they're connected to.
    pub fn allow(&self) {
        self.send(Cmd::Allow);
    }

    /// The friend clicked Deny: tell the other side and end the session.
    pub fn deny(&self) {
        self.send(Cmd::Deny);
    }

    /// Whether requests wait for the friend's approval (off by default).
    pub fn set_confirm_each(&self, on: bool) {
        self.inner.confirm_each.store(on, Ordering::SeqCst);
        if !on {
            self.send(Cmd::Flush);
        }
    }

    pub fn confirm_each(&self) -> bool {
        self.inner.confirm_each.load(Ordering::SeqCst)
    }

    /// Run a request that is waiting for approval.
    pub fn approve(&self, id: u64) {
        self.send(Cmd::Approve(id));
    }

    /// Refuse a request that is waiting for approval; the other side is told
    /// "the user declined this request".
    pub fn decline(&self, id: u64) {
        self.send(Cmd::Decline(id));
    }

    /// End the session now. [`Event::Ended`] follows.
    pub fn end(&self) {
        self.send(Cmd::End);
    }
}

struct Job {
    id: u64,
    op: Op,
}

struct Finished {
    id: u64,
    op: Op,
    result: Result<Value, String>,
}

/// Cap on a result's text in [`Event::Done::detail`].
const DETAIL_MAX: usize = 4000;

fn detail_of(op: &Op, result: &Result<Value, String>) -> String {
    let text = match result {
        Ok(v) => render(op, v),
        Err(e) => e.clone(),
    };
    match text.char_indices().nth(DETAIL_MAX) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text,
    }
}

fn run(
    url: &str,
    confirm_each: &AtomicBool,
    cmds: mpsc::Receiver<Cmd>,
    events: async_channel::Sender<Event>,
) {
    let end = |reason: String| {
        let _ = events.send_blocking(Event::Ended { reason });
    };
    let mut ws = match net::connect(url, Duration::from_secs(15)) {
        Ok(ws) => ws,
        Err(ConnectError::Status(c)) => {
            return end(format!(
                "The sai-assist service turned the connection away (code {c}). Please try again in a few minutes."
            ));
        }
        Err(ConnectError::Other(e)) => {
            return end(format!(
                "Couldn't connect to the internet. Check your connection and try again. ({e})"
            ));
        }
    };

    // Requests run one at a time, off this thread.
    let (jobs_tx, jobs_rx) = mpsc::channel::<Job>();
    let (done_tx, done_rx) = mpsc::channel::<Finished>();
    // Set when the session ends: kills a command that is still running.
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    thread::spawn(move || {
        while let Ok(Job { id, op }) = jobs_rx.recv() {
            let result = exec::execute_cancellable(&op, &worker_cancel);
            if done_tx.send(Finished { id, op, result }).is_err() {
                break;
            }
        }
    });

    let mut allowed = false;
    let mut pending: BTreeMap<u64, Op> = BTreeMap::new();
    let mut last_ping = Instant::now();

    let reason: String = 'session: loop {
        // Control commands from the UI.
        loop {
            let cmd = match cmds.try_recv() {
                Ok(c) => c,
                Err(TryRecvError::Empty) => break,
                // Every handle is gone: nobody is watching.
                Err(TryRecvError::Disconnected) => Cmd::End,
            };
            match cmd {
                Cmd::Allow => {
                    allowed = true;
                    let _ = net::send(&mut ws, Frame::Hello(exec::hello()).to_json());
                }
                Cmd::Deny => {
                    let _ = net::send(&mut ws, Frame::Denied.to_json());
                    break 'session "You said no, so nobody was connected.".into();
                }
                Cmd::Approve(id) => {
                    if let Some(op) = pending.remove(&id) {
                        let _ = jobs_tx.send(Job { id, op });
                    }
                }
                Cmd::Decline(id) => {
                    if let Some(op) = pending.remove(&id) {
                        let result = Err(DECLINED.to_string());
                        let _ = net::send(&mut ws, Frame::fail(id, DECLINED).to_json());
                        let _ = events.send_blocking(Event::Done {
                            id,
                            summary: op.summary(),
                            ok: false,
                            detail: detail_of(&op, &result),
                        });
                    }
                }
                Cmd::Flush => {
                    for (id, op) in std::mem::take(&mut pending) {
                        let _ = jobs_tx.send(Job { id, op });
                    }
                }
                Cmd::End => {
                    let bye = Frame::Bye {
                        reason: "the other person ended the session".into(),
                    };
                    let _ = net::send(&mut ws, bye.to_json());
                    break 'session "You ended the session.".into();
                }
            }
        }

        // Finished requests.
        while let Ok(Finished { id, op, result }) = done_rx.try_recv() {
            let detail = detail_of(&op, &result);
            let ok = result.is_ok();
            let mut frame = match &result {
                Ok(v) => Frame::ok(id, v.clone()),
                Err(e) => Frame::fail(id, e.clone()),
            };
            if frame.to_json().len() > FRAME_MAX - 1024 {
                frame = Frame::fail(id, "the result is too large to send (binary file?)");
            }
            if let Err(e) = net::send(&mut ws, frame.to_json()) {
                break 'session format!("The connection was lost. ({e})");
            }
            let _ = events.send_blocking(Event::Done {
                id,
                summary: op.summary(),
                ok,
                detail,
            });
        }

        if last_ping.elapsed() > Duration::from_secs(25) {
            last_ping = Instant::now();
            if let Err(e) = net::ping(&mut ws) {
                break format!("The connection was lost. ({e})");
            }
        }

        match net::read(&mut ws) {
            Read::Idle => {}
            Read::Closed(_) => break "The connection was closed.".into(),
            Read::Text(text) => match Frame::parse(&text) {
                Some(Frame::RelayCode { code, expires_in }) => {
                    let _ = events.send_blocking(Event::Code { code, expires_in });
                }
                Some(Frame::PeerJoined) => {
                    let _ = events.send_blocking(Event::PeerJoined);
                }
                Some(Frame::PeerLeft) => break "The person helping you disconnected.".into(),
                Some(Frame::Bye { .. }) => {
                    break "The person helping you ended the session.".into();
                }
                Some(Frame::Req { id, op }) => {
                    if !allowed {
                        let msg = "the user hasn't allowed access yet";
                        let _ = net::send(&mut ws, Frame::fail(id, msg).to_json());
                        continue;
                    }
                    let needs_approval = confirm_each.load(Ordering::SeqCst);
                    let _ = events.send_blocking(Event::Request {
                        id,
                        summary: op.summary(),
                        needs_approval,
                    });
                    if needs_approval {
                        pending.insert(id, op);
                    } else {
                        let _ = jobs_tx.send(Job { id, op });
                    }
                }
                _ => {}
            },
        }
    };
    // Whatever is still running dies with the session. Wait (briefly) for the
    // executor to finish killing it so nothing outlives the final event.
    cancel.store(true, Ordering::SeqCst);
    drop(jobs_tx);
    let deadline = Instant::now() + Duration::from_secs(5);
    while let Err(mpsc::RecvTimeoutError::Timeout) =
        done_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        if Instant::now() >= deadline {
            break;
        }
    }
    net::close(&mut ws);
    end(reason);
}
