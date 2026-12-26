//! `Wire`: a bidirectional, message-framed byte transport. Real transports
//! (LAN WebSocket, relay) implement it; `mem_pair` is the in-process one used
//! by tests.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A framed transport. Frames arrive whole and in order.
pub trait Wire: Send {
    /// Send one frame.
    fn send(&mut self, frame: &[u8]) -> io::Result<()>;
    /// Wait for the next frame. `Ok(None)` means the timeout passed; an
    /// `Err` of kind `ConnectionAborted` means the peer closed.
    fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>>;
    /// Close the transport. Later calls fail with `ConnectionAborted`.
    fn close(&mut self);
}

pub(crate) fn aborted() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "link: peer closed")
}

/// [`aborted`] that says what went wrong, for logs.
pub(crate) fn aborted_by(e: &io::Error) -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        format!("link: connection failed: {e}"),
    )
}

/// One end of an in-memory wire. Dropping or closing it closes both
/// directions for the peer.
#[derive(Debug)]
pub struct MemWire {
    tx: Option<Sender<Vec<u8>>>,
    rx: Option<Receiver<Vec<u8>>>,
}

/// Two connected in-memory wire ends.
pub fn mem_pair() -> (MemWire, MemWire) {
    let (a_tx, b_rx) = mpsc::channel();
    let (b_tx, a_rx) = mpsc::channel();
    (
        MemWire {
            tx: Some(a_tx),
            rx: Some(a_rx),
        },
        MemWire {
            tx: Some(b_tx),
            rx: Some(b_rx),
        },
    )
}

impl Wire for MemWire {
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        let tx = self.tx.as_ref().ok_or_else(aborted)?;
        tx.send(frame.to_vec()).map_err(|_| aborted())
    }

    fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
        let rx = self.rx.as_ref().ok_or_else(aborted)?;
        match timeout {
            None => rx.recv().map(Some).map_err(|_| aborted()),
            Some(d) => match rx.recv_timeout(d) {
                Ok(f) => Ok(Some(f)),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err(aborted()),
            },
        }
    }

    fn close(&mut self) {
        self.tx = None;
        self.rx = None;
    }
}

/// Device side: prefixes the connection's first frame with its mode byte
/// (docs/link-protocol.md section 3).
pub struct ModeWire {
    inner: Box<dyn Wire>,
    mode: Option<u8>,
}

impl ModeWire {
    pub fn new(inner: Box<dyn Wire>, mode: u8) -> ModeWire {
        ModeWire {
            inner,
            mode: Some(mode),
        }
    }
}

impl Wire for ModeWire {
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        match self.mode.take() {
            Some(m) => {
                let mut f = Vec::with_capacity(frame.len() + 1);
                f.push(m);
                f.extend_from_slice(frame);
                self.inner.send(&f)
            }
            None => self.inner.send(frame),
        }
    }

    fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
        self.inner.recv(timeout)
    }

    fn close(&mut self) {
        self.inner.close();
    }
}

/// How often a [`ConnWire`] wakes to check for a kill or its deadline.
const SLICE: Duration = Duration::from_millis(25);

/// Control shared with a server-side connection: a kill switch and an
/// optional overall deadline, both honoured by every read.
#[derive(Debug, Default)]
pub(crate) struct ConnCtl {
    kill: AtomicBool,
    deadline: Mutex<Option<Instant>>,
}

impl ConnCtl {
    pub(crate) fn new(deadline: Option<Instant>) -> Arc<ConnCtl> {
        Arc::new(ConnCtl {
            kill: AtomicBool::new(false),
            deadline: Mutex::new(deadline),
        })
    }

    pub(crate) fn kill(&self) {
        self.kill.store(true, Ordering::SeqCst);
    }

    pub(crate) fn killed(&self) -> bool {
        self.kill.load(Ordering::SeqCst)
    }

    pub(crate) fn set_deadline(&self, d: Option<Instant>) {
        *self.deadline.lock().unwrap_or_else(|p| p.into_inner()) = d;
    }

    fn deadline(&self) -> Option<Instant> {
        *self.deadline.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Server side: a wire that can hand back a first frame already read (the
/// part after the mode byte), and that dies when its [`ConnCtl`] is killed or
/// its deadline passes, even while a read is blocked.
pub(crate) struct ConnWire {
    inner: Box<dyn Wire>,
    pushed: Option<Vec<u8>>,
    ctl: Arc<ConnCtl>,
}

impl ConnWire {
    pub(crate) fn new(inner: Box<dyn Wire>, ctl: Arc<ConnCtl>) -> ConnWire {
        ConnWire {
            inner,
            pushed: None,
            ctl,
        }
    }

    /// The next `recv` returns `frame`.
    pub(crate) fn push_back(&mut self, frame: Vec<u8>) {
        self.pushed = Some(frame);
    }

    /// Send even when killed (a refusal frame on the way out).
    pub(crate) fn send_raw(&mut self, frame: &[u8]) -> io::Result<()> {
        self.inner.send(frame)
    }

    pub(crate) fn killed(&self) -> bool {
        self.ctl.killed()
    }
}

/// Device side: turns the desktop's plaintext refusal frame `[0xFF, reason]`
/// (docs/link-protocol.md section 3) into an error and closes. No real frame
/// is two bytes long (Noise messages and ciphertexts are longer), so the
/// check never hides one.
pub(crate) struct RefusalWire(pub(crate) Box<dyn Wire>);

/// The error a refusal frame with `reason` reads as. Only "not paired" is
/// `PermissionDenied`, the kind `LinkClient` counts toward giving up.
pub(crate) fn refusal_error(reason: u8) -> io::Error {
    use crate::pairing::{REFUSED_BUSY, REFUSED_NOT_PAIRED, REFUSED_SHUTTING_DOWN};
    match reason {
        REFUSED_NOT_PAIRED => {
            io::Error::new(io::ErrorKind::PermissionDenied, crate::client::NOT_PAIRED)
        }
        REFUSED_BUSY => io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "link: the desktop is busy (too many devices connected)",
        ),
        REFUSED_SHUTTING_DOWN => io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "link: the desktop is shutting link down",
        ),
        _ => io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "link: the desktop refused the connection",
        ),
    }
}

impl Wire for RefusalWire {
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        self.0.send(frame)
    }

    fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
        match self.0.recv(timeout)? {
            Some(f) if f.len() == 2 && f[0] == crate::pairing::REFUSAL => {
                self.0.close();
                Err(refusal_error(f[1]))
            }
            f => Ok(f),
        }
    }

    fn close(&mut self) {
        self.0.close();
    }
}

impl Wire for ConnWire {
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        if self.ctl.killed() {
            self.inner.close();
            return Err(aborted());
        }
        self.inner.send(frame)
    }

    fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
        if let Some(f) = self.pushed.take() {
            return Ok(Some(f));
        }
        let until = timeout.map(|t| Instant::now() + t);
        loop {
            // Left open: the owner closes it, and may first send a last
            // frame (an IK refusal) with `send_raw`.
            if self.ctl.killed() {
                return Err(aborted());
            }
            let now = Instant::now();
            let dl = self.ctl.deadline();
            if dl.is_some_and(|d| now >= d) {
                self.inner.close();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "link: connection deadline passed",
                ));
            }
            let mut slice = SLICE;
            for t in [until, dl].into_iter().flatten() {
                slice = slice.min(t.saturating_duration_since(now));
            }
            if let Some(f) = self.inner.recv(Some(slice))? {
                return Ok(Some(f));
            }
            if until.is_some_and(|u| Instant::now() >= u) {
                return Ok(None);
            }
        }
    }

    fn close(&mut self) {
        self.inner.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_pair_delivers_times_out_and_reports_close() {
        let (mut a, mut b) = mem_pair();
        a.send(b"hi").unwrap();
        assert_eq!(b.recv(None).unwrap().as_deref(), Some(&b"hi"[..]));
        assert!(b.recv(Some(Duration::from_millis(10))).unwrap().is_none());
        a.close();
        let e = b.recv(None).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(
            b.send(b"x").unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        assert_eq!(
            a.send(b"x").unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
    }
}
