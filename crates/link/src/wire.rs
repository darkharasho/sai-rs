//! `Wire`: a bidirectional, message-framed byte transport. Real transports
//! (LAN WebSocket, relay) implement it; `mem_pair` is the in-process one used
//! by tests.

use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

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
