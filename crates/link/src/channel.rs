//! `SecureChannel`: Noise transport messages over a `Wire`, with app frames
//! of any size split into pieces that fit one Noise message.

use std::io;
use std::time::{Duration, Instant};

use crate::wire::{Wire, aborted};

/// Largest Noise message, and the AEAD tag it carries.
pub(crate) const MAX_NOISE_MSG: usize = 65535;
const TAG: usize = 16;
/// Header byte: more pieces of this message follow.
const MORE: u8 = 0x01;
/// Header byte: last piece of this message.
const LAST: u8 = 0x00;
/// Payload bytes per piece: one Noise message minus tag and header.
const MAX_PIECE: usize = MAX_NOISE_MSG - TAG - 1;
/// Largest reassembled message accepted.
pub(crate) const MAX_MESSAGE: usize = 64 * 1024 * 1024;

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("link: {what}"))
}

/// An encrypted, authenticated message channel. Messages of any size up to
/// `MAX_MESSAGE` are split into pieces of one Noise message each.
///
/// Any malformed or undecryptable piece is fatal: the wire is closed and
/// every later call fails.
pub struct SecureChannel {
    wire: Box<dyn Wire>,
    noise: snow::TransportState,
    /// Payload of a message still being reassembled.
    partial: Vec<u8>,
    buf: Vec<u8>,
    dead: bool,
}

impl std::fmt::Debug for SecureChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecureChannel")
            .field("dead", &self.dead)
            .finish_non_exhaustive()
    }
}

impl SecureChannel {
    pub(crate) fn new(wire: Box<dyn Wire>, noise: snow::TransportState) -> Self {
        SecureChannel {
            wire,
            noise,
            partial: Vec::new(),
            buf: vec![0u8; MAX_NOISE_MSG],
            dead: false,
        }
    }

    /// The peer's static public key, as authenticated by the handshake.
    pub fn remote_public(&self) -> Option<[u8; 32]> {
        self.noise.get_remote_static()?.try_into().ok()
    }

    /// Send one message. Messages over `MAX_MESSAGE` are refused with
    /// `InvalidInput` since the peer would reject them.
    pub fn send(&mut self, msg: &[u8]) -> io::Result<()> {
        if msg.len() > MAX_MESSAGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "link: message over 64 MiB",
            ));
        }
        let mut pieces = msg.chunks(MAX_PIECE).peekable();
        if pieces.peek().is_none() {
            return self.send_piece(LAST, &[]);
        }
        while let Some(p) = pieces.next() {
            let header = if pieces.peek().is_some() { MORE } else { LAST };
            self.send_piece(header, p)?;
        }
        Ok(())
    }

    fn send_piece(&mut self, header: u8, payload: &[u8]) -> io::Result<()> {
        if self.dead {
            return Err(aborted());
        }
        debug_assert!(payload.len() <= MAX_PIECE);
        let mut plain = Vec::with_capacity(payload.len() + 1);
        plain.push(header);
        plain.extend_from_slice(payload);
        let n = match self.noise.write_message(&plain, &mut self.buf) {
            Ok(n) => n,
            Err(e) => {
                self.fail();
                return Err(io::Error::other(format!("link: encrypt: {e}")));
            }
        };
        // The nonce is spent and the peer may hold part of a message: a
        // failed send is fatal, or the next message could be spliced on.
        if let Err(e) = self.wire.send(&self.buf[..n]) {
            self.fail();
            return Err(e);
        }
        Ok(())
    }

    /// Receive the next whole message. `Ok(None)` means `timeout` passed;
    /// a partly received message is kept for the next call.
    pub fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
        if self.dead {
            return Err(aborted());
        }
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            let frame = match self.wire.recv(left) {
                Ok(Some(f)) => f,
                Ok(None) => return Ok(None),
                Err(e) => {
                    if e.kind() == io::ErrorKind::ConnectionAborted {
                        self.dead = true;
                    }
                    return Err(e);
                }
            };
            match self.take_piece(&frame) {
                Ok(Some(msg)) => return Ok(Some(msg)),
                Ok(None) => continue,
                Err(e) => {
                    self.fail();
                    return Err(e);
                }
            }
        }
    }

    /// Decrypt one piece and add it to the message being reassembled.
    fn take_piece(&mut self, frame: &[u8]) -> io::Result<Option<Vec<u8>>> {
        if frame.len() > MAX_NOISE_MSG {
            return Err(invalid("frame over 65535 bytes"));
        }
        let n = self
            .noise
            .read_message(frame, &mut self.buf)
            .map_err(|_| invalid("decrypt failed"))?;
        let (&header, payload) = self.buf[..n]
            .split_first()
            .ok_or_else(|| invalid("empty piece"))?;
        if header != MORE && header != LAST {
            return Err(invalid("bad piece header"));
        }
        if self.partial.len() + payload.len() > MAX_MESSAGE {
            return Err(invalid("message over 64 MiB"));
        }
        self.partial.extend_from_slice(payload);
        if header == LAST {
            Ok(Some(std::mem::take(&mut self.partial)))
        } else {
            Ok(None)
        }
    }

    fn fail(&mut self) {
        self.dead = true;
        self.partial = Vec::new();
        self.wire.close();
    }

    /// Close the channel and its wire.
    pub fn close(&mut self) {
        self.fail();
    }
}

impl Drop for SecureChannel {
    fn drop(&mut self) {
        self.wire.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::mem_pair;

    /// Two channels joined by an unauthenticated NN handshake, enough to
    /// exercise the transport layer on its own.
    fn channel_pair() -> (SecureChannel, SecureChannel) {
        let (mut wa, mut wb) = mem_pair();
        let p: snow::params::NoiseParams = "Noise_NN_25519_ChaChaPoly_BLAKE2s".parse().unwrap();
        let mut i = snow::Builder::new(p.clone()).build_initiator().unwrap();
        let mut r = snow::Builder::new(p).build_responder().unwrap();
        let mut buf = [0u8; 1024];
        let mut scratch = [0u8; 1024];
        let n = i.write_message(&[], &mut buf).unwrap();
        wa.send(&buf[..n]).unwrap();
        r.read_message(&wb.recv(None).unwrap().unwrap(), &mut scratch)
            .unwrap();
        let n = r.write_message(&[], &mut buf).unwrap();
        wb.send(&buf[..n]).unwrap();
        i.read_message(&wa.recv(None).unwrap().unwrap(), &mut scratch)
            .unwrap();
        (
            SecureChannel::new(Box::new(wa), i.into_transport_mode().unwrap()),
            SecureChannel::new(Box::new(wb), r.into_transport_mode().unwrap()),
        )
    }

    /// Deterministic pseudo-random bytes (xorshift64).
    fn noise_bytes(len: usize, mut seed: u64) -> Vec<u8> {
        let mut v = Vec::with_capacity(len);
        while v.len() < len {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            v.extend_from_slice(&seed.to_le_bytes());
        }
        v.truncate(len);
        v
    }

    #[test]
    fn chunks_large_frames() {
        let (mut a, mut b) = channel_pair();
        for (len, seed) in [(5 * 1024 * 1024, 7u64), (70 * 1024, 11)] {
            let msg = noise_bytes(len, seed);
            let sender = std::thread::spawn(move || {
                a.send(&msg).unwrap();
                (a, msg)
            });
            let got = b.recv(Some(Duration::from_secs(30))).unwrap().unwrap();
            let (a2, msg) = sender.join().unwrap();
            a = a2;
            assert_eq!(got.len(), msg.len());
            assert!(got == msg, "payload of {len} bytes differs");
        }
        // Both directions, and the empty message.
        b.send(b"").unwrap();
        assert_eq!(a.recv(Some(Duration::from_secs(5))).unwrap(), Some(vec![]));
        b.send(b"pong").unwrap();
        assert_eq!(
            a.recv(Some(Duration::from_secs(5))).unwrap().as_deref(),
            Some(&b"pong"[..])
        );
    }

    #[test]
    fn rejects_oversize_reassembly() {
        let (mut a, mut b) = channel_pair();
        // 1025 full pieces, all marked "more": over 64 MiB in total.
        let piece = vec![0x5Au8; MAX_PIECE];
        for _ in 0..1025 {
            a.send_piece(MORE, &piece).unwrap();
        }
        let e = b.recv(Some(Duration::from_secs(30))).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn bad_header_and_tampered_pieces_are_invalid_data() {
        let (mut a, mut b) = channel_pair();
        a.send_piece(0x07, b"x").unwrap();
        let e = b.recv(Some(Duration::from_secs(5))).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);

        let (mut a, mut b) = channel_pair();
        a.wire.send(b"not a noise message at all").unwrap();
        let e = b.recv(Some(Duration::from_secs(5))).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    /// A wire whose `send` fails once `sends_left` runs out.
    struct FlakyWire {
        inner: Box<dyn Wire>,
        sends_left: usize,
    }

    impl Wire for FlakyWire {
        fn send(&mut self, frame: &[u8]) -> io::Result<()> {
            if self.sends_left == 0 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            self.sends_left -= 1;
            self.inner.send(frame)
        }
        fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
            self.inner.recv(timeout)
        }
        fn close(&mut self) {
            self.inner.close();
        }
    }

    #[test]
    fn failed_send_kills_the_channel() {
        let (mut a, mut b) = channel_pair();
        let inner = std::mem::replace(&mut a.wire, Box::new(mem_pair().0));
        a.wire = Box::new(FlakyWire {
            inner,
            sends_left: 1,
        });
        // Message A: the first piece ("more") goes out, the second fails.
        assert!(a.send(&vec![1u8; MAX_PIECE + 10]).is_err());
        // Message B must not be accepted, let alone spliced onto A's prefix.
        assert_eq!(
            a.send(b"B").unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        let e = b.recv(Some(Duration::from_secs(5))).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
    }

    #[test]
    fn timeout_is_none_and_peer_close_is_aborted() {
        let (mut a, mut b) = channel_pair();
        assert!(b.recv(Some(Duration::from_millis(20))).unwrap().is_none());
        a.close();
        let e = b.recv(Some(Duration::from_secs(5))).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
    }
}
