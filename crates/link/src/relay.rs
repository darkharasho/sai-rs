//! Relay transport (docs/link-protocol.md section 2).
//!
//! - The desktop holds one host socket at `/v1/link/host/<id>`, proves it owns
//!   the desktop key, and gets every device as its own channel: frames are
//!   `[u32 BE channel][payload]`, demuxed here on a background thread.
//! - A device dials `/v1/link/client/<id>` and sees a plain frame stream.
//! - Code pairing meets in a room: `/v1/link/pair/host` and
//!   `/v1/link/pair/<code>`.
//!
//! `relay.*` text frames are consumed here and never reach a `Wire`'s
//! caller; any other text frame is a protocol error.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use curve25519_dalek::montgomery::MontgomeryPoint;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use tungstenite::Message;

use crate::wire::{aborted, aborted_by};
use crate::ws::{self, Got, Ws, WsWire};
use crate::{DesktopId, Identity, Wire};

/// Connect and handshake budget for relay sockets.
const CONNECT: Duration = Duration::from_secs(15);

/// The relay closes an unproven host after 10 s; wait a little longer for
/// the challenge than that is never useful.
const CHALLENGE: Duration = Duration::from_secs(10);

/// MAC context of the host proof.
const PROOF_CTX: &[u8] = b"sai-link relay host v1";

/// Most frames the host loop writes between two reads.
const WRITE_BATCH: usize = 64;

/// Close code of a host whose proof the relay refused.
const UNPROVEN: u16 = 4003;

/// Close code of a host another proven host for the same desktop replaced.
const REPLACED: u16 = 4000;

fn url_for(base: &str, path: &str) -> String {
    format!("{}{path}", base.trim_end_matches('/'))
}

fn bad_data(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("link relay: {msg}"))
}

/// HMAC-SHA256(key = X25519(static private, eph public),
/// msg = "sai-link relay host v1" || eph public).
pub(crate) fn host_proof(private: &[u8; 32], eph: &[u8; 32]) -> io::Result<[u8; 32]> {
    let shared = MontgomeryPoint(*eph).mul_clamped(*private).to_bytes();
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&shared)
        .map_err(|e| io::Error::other(e.to_string()))?;
    mac.update(PROOF_CTX);
    mac.update(eph);
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&tag);
    Ok(out)
}

/// Read until a `relay.*` text frame arrives (or `deadline` passes, or the
/// socket closes), pinging while idle. Binary frames before it are a
/// protocol error.
fn control(
    ws: &mut Ws,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
) -> io::Result<serde_json::Value> {
    let mut live = ws::Liveness::new(ws::KEEPALIVE);
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            ws::close(ws);
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "link relay: cancelled",
            ));
        }
        let got = ws::read(ws);
        if !matches!(got, Got::Idle) {
            live.heard();
        }
        match got {
            Got::Text(t) => {
                if !ws::is_relay_control(&t) {
                    return Err(bad_data("unexpected text frame"));
                }
                return serde_json::from_str(&t).map_err(|_| bad_data("bad control frame"));
            }
            Got::Binary(_) => return Err(bad_data("binary frame before the relay was ready")),
            Got::Idle | Got::Alive => {
                if live.idle(ws) {
                    ws::close(ws);
                    return Err(ws::dead_peer());
                }
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "link relay: no answer from the relay",
                    ));
                }
            }
            Got::Closed(Some(UNPROVEN)) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "link relay: host proof refused",
                ));
            }
            Got::Closed(_) => return Err(aborted()),
            Got::Failed(e) => return Err(aborted_by(&e)),
        }
    }
}

fn kind(v: &serde_json::Value) -> &str {
    v.get("t").and_then(|t| t.as_str()).unwrap_or("")
}

/// What the host socket hands out.
pub enum HostEvent {
    /// A device connected; this is its channel.
    Joined(Box<dyn Wire>),
    /// The host socket is gone (relay closed it, replaced by another host,
    /// or the network dropped). Reconnect with [`Host::connect`].
    Closed,
}

impl std::fmt::Debug for HostEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostEvent::Joined(_) => f.write_str("Joined"),
            HostEvent::Closed => f.write_str("Closed"),
        }
    }
}

enum Out {
    Frame(u32, Vec<u8>),
    Kick(u32),
}

enum Ev {
    Joined(ChanWire),
    End(Option<u16>),
}

type Chans = Arc<Mutex<HashMap<u32, Sender<Vec<u8>>>>>;

fn lock(c: &Chans) -> MutexGuard<'_, HashMap<u32, Sender<Vec<u8>>>> {
    c.lock().unwrap_or_else(|p| p.into_inner())
}

/// The desktop's relay host socket. One background thread owns the socket:
/// it demuxes device frames to their channels and writes queued frames.
/// Dropping the `Host` closes the socket and every channel it carries, and
/// ends the thread.
pub struct Host {
    events: Receiver<Ev>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    ended: bool,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host").finish_non_exhaustive()
    }
}

impl Host {
    /// Open `/v1/link/host/<id>` and answer the relay's challenge with a
    /// proof of `id`'s private key. The relay doesn't acknowledge the proof:
    /// a refused one shows up as `PermissionDenied` from [`Host::next`].
    pub fn connect(url: &str, id: &Identity) -> io::Result<Host> {
        let did = DesktopId::of(&id.public);
        let mut socket = ws::connect(&url_for(url, &format!("/v1/link/host/{}", did.0)), CONNECT)?;
        let challenge = control(&mut socket, Some(Instant::now() + CHALLENGE), None)?;
        if kind(&challenge) != "relay.challenge" {
            return Err(bad_data("expected relay.challenge"));
        }
        let eph: [u8; 32] = challenge
            .get("eph")
            .and_then(|e| e.as_str())
            .and_then(|e| URL_SAFE_NO_PAD.decode(e).ok())
            .and_then(|e| e.try_into().ok())
            .ok_or_else(|| bad_data("bad challenge key"))?;
        let mac = host_proof(&id.private, &eph)?;
        let prove = serde_json::json!({
            "t": "relay.prove",
            "pk": URL_SAFE_NO_PAD.encode(id.public),
            "mac": URL_SAFE_NO_PAD.encode(mac),
        });
        socket
            .send(Message::text(prove.to_string()))
            .map_err(|e| io::Error::other(e.to_string()))?;

        let (ev_tx, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("link-relay-host".into())
            .spawn(move || host_loop(socket, ev_tx, flag, ws::KEEPALIVE))?;
        Ok(Host {
            events,
            stop,
            thread: Some(thread),
            ended: false,
        })
    }

    /// Wait for the next device or the end of the socket. After `Closed` (or
    /// an error) every call returns `Closed`. A refused proof is
    /// `PermissionDenied`; being replaced by another host for this desktop
    /// (close 4000) is `AddrInUse`.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> io::Result<HostEvent> {
        self.next_timeout(None)
            .map(|e| e.unwrap_or(HostEvent::Closed))
    }

    /// [`Host::next`] that gives up after `timeout` with `Ok(None)`.
    pub fn next_timeout(&mut self, timeout: Option<Duration>) -> io::Result<Option<HostEvent>> {
        if self.ended {
            return Ok(Some(HostEvent::Closed));
        }
        let ev = match timeout {
            None => self
                .events
                .recv()
                .map_err(|_| RecvTimeoutError::Disconnected),
            Some(t) => self.events.recv_timeout(t),
        };
        match ev {
            Ok(Ev::Joined(w)) => Ok(Some(HostEvent::Joined(Box::new(w)))),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Ok(Ev::End(code)) => {
                self.ended = true;
                if code == Some(UNPROVEN) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "link relay: host proof refused",
                    ));
                }
                if code == Some(REPLACED) {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "link relay: another host for this desktop replaced this one",
                    ));
                }
                Ok(Some(HostEvent::Closed))
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.ended = true;
                Ok(Some(HostEvent::Closed))
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The host socket's owner thread. A relay that stops answering (nothing,
/// not even a pong, for 2.5 × `keepalive`) ends it like a close, so the
/// server reconnects.
fn host_loop(mut socket: Ws, events: Sender<Ev>, stop: Arc<AtomicBool>, keepalive: Duration) {
    let chans: Chans = Arc::default();
    let (out_tx, out) = mpsc::channel::<Out>();
    let mut live = ws::Liveness::new(keepalive);
    let end = 'run: loop {
        if stop.load(Ordering::Relaxed) {
            ws::close(&mut socket);
            break None;
        }
        // Writes first, so a reply goes out within one poll; at most
        // WRITE_BATCH per turn, so a busy queue can't starve reads or stop.
        let mut wrote = false;
        for _ in 0..WRITE_BATCH {
            let msg = match out.try_recv() {
                Ok(Out::Frame(ch, payload)) => {
                    let mut b = Vec::with_capacity(4 + payload.len());
                    b.extend_from_slice(&ch.to_be_bytes());
                    b.extend_from_slice(&payload);
                    Message::binary(b)
                }
                Ok(Out::Kick(ch)) => {
                    Message::text(serde_json::json!({"t": "relay.kick", "ch": ch}).to_string())
                }
                // `out_tx` lives here, so the queue never disconnects.
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            };
            if socket.write(msg).is_err() {
                break 'run None;
            }
            wrote = true;
        }
        if wrote && socket.flush().is_err() {
            break None;
        }
        let got = ws::read(&mut socket);
        if !matches!(got, Got::Idle) {
            live.heard();
        }
        match got {
            Got::Binary(b) => {
                if b.len() < 4 {
                    continue;
                }
                let ch = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
                let mut map = lock(&chans);
                if let Some(tx) = map.get(&ch)
                    && tx.send(b[4..].to_vec()).is_err()
                {
                    map.remove(&ch);
                }
            }
            Got::Text(t) => {
                if !ws::is_relay_control(&t) {
                    ws::close(&mut socket);
                    break None;
                }
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else {
                    continue;
                };
                let ch = v
                    .get("ch")
                    .and_then(|c| c.as_u64())
                    .and_then(|c| u32::try_from(c).ok());
                match (kind(&v), ch) {
                    ("relay.client_joined", Some(ch)) => {
                        let (tx, rx) = mpsc::channel();
                        lock(&chans).insert(ch, tx);
                        let w = ChanWire {
                            ch,
                            out: out_tx.clone(),
                            rx: Some(rx),
                            chans: chans.clone(),
                        };
                        if events.send(Ev::Joined(w)).is_err() {
                            ws::close(&mut socket);
                            break None;
                        }
                    }
                    ("relay.client_left", Some(ch)) => {
                        lock(&chans).remove(&ch);
                    }
                    // Unknown relay control frames are ignored.
                    _ => {}
                }
            }
            Got::Idle | Got::Alive => {
                if live.idle(&mut socket) {
                    eprintln!("sai-link: relay host socket stopped answering");
                    ws::close(&mut socket);
                    break None;
                }
            }
            Got::Closed(code) => break code,
            Got::Failed(e) => {
                eprintln!("sai-link: relay host socket failed: {e}");
                break None;
            }
        }
    };
    // Every channel ends with the socket.
    lock(&chans).clear();
    let _ = events.send(Ev::End(end));
}

/// One device's channel on the host socket.
struct ChanWire {
    ch: u32,
    out: Sender<Out>,
    rx: Option<Receiver<Vec<u8>>>,
    chans: Chans,
}

impl Wire for ChanWire {
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        if self.rx.is_none() || !lock(&self.chans).contains_key(&self.ch) {
            return Err(aborted());
        }
        if frame.len() > ws::FRAME_MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "link: frame over 1 MiB",
            ));
        }
        self.out
            .send(Out::Frame(self.ch, frame.to_vec()))
            .map_err(|_| aborted())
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

    /// Kicks the device off the relay.
    fn close(&mut self) {
        if self.rx.take().is_some() && lock(&self.chans).remove(&self.ch).is_some() {
            let _ = self.out.send(Out::Kick(self.ch));
        }
    }
}

impl Drop for ChanWire {
    fn drop(&mut self) {
        self.close();
    }
}

/// Connect to desktop `id` through the relay at `url`. `NotFound` means the
/// desktop has no (proven) host socket there right now.
pub fn dial(url: &str, id: &DesktopId, timeout: Duration) -> io::Result<Box<dyn Wire>> {
    let socket = ws::connect(&url_for(url, &format!("/v1/link/client/{}", id.0)), timeout)?;
    Ok(Box::new(WsWire::new(socket, true)))
}

/// Open a code-pairing room. Calls `on_code` with the 9-digit code once the
/// relay issues it, then blocks until a device joins (or the room expires
/// after 10 minutes, which reads as `ConnectionAborted`). See [`PairRoom`]
/// for a cancellable version.
pub fn pair_host(url: &str, on_code: impl FnOnce(&str)) -> io::Result<Box<dyn Wire>> {
    let room = PairRoom::open(url)?;
    on_code(room.code());
    room.wait(&AtomicBool::new(false))
}

/// A code-pairing room the relay has issued a code for.
pub struct PairRoom {
    socket: Ws,
    code: String,
}

impl std::fmt::Debug for PairRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairRoom").finish_non_exhaustive()
    }
}

impl PairRoom {
    /// Open `/v1/link/pair/host` and wait (bounded) for the relay's code.
    pub fn open(url: &str) -> io::Result<PairRoom> {
        let mut socket = ws::connect(&url_for(url, "/v1/link/pair/host"), CONNECT)?;
        let deadline = Instant::now() + CONNECT;
        loop {
            let v = control(&mut socket, Some(deadline), None)?;
            match kind(&v) {
                "relay.code" => {
                    let code = v
                        .get("code")
                        .and_then(|c| c.as_str())
                        .ok_or_else(|| bad_data("relay.code without a code"))?;
                    return Ok(PairRoom {
                        socket,
                        code: code.to_string(),
                    });
                }
                "relay.peer_left" => return Err(aborted()),
                _ => {}
            }
        }
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    /// Block until a device joins. Setting `cancel` closes the room within
    /// one poll and returns `Interrupted`.
    pub fn wait(mut self, cancel: &AtomicBool) -> io::Result<Box<dyn Wire>> {
        loop {
            let v = control(&mut self.socket, None, Some(cancel))?;
            match kind(&v) {
                "relay.peer_joined" => return Ok(Box::new(WsWire::new(self.socket, true))),
                "relay.peer_left" => return Err(aborted()),
                _ => {}
            }
        }
    }
}

/// Join the pairing room for a typed code (spaces allowed). `NotFound`
/// means no such room (wrong, used or expired code).
pub fn pair_join(url: &str, code: &str) -> io::Result<Box<dyn Wire>> {
    let digits: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.len() != 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "link: a pairing code is 9 digits",
        ));
    }
    let socket = ws::connect(&url_for(url, &format!("/v1/link/pair/{digits}")), CONNECT)?;
    Ok(Box::new(WsWire::new(socket, true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Option<Duration> = Some(Duration::from_secs(10));

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn host_loop_on(answer: bool) -> (Receiver<Ev>, Arc<AtomicBool>, JoinHandle<()>) {
        let stop = Arc::new(AtomicBool::new(false));
        let (addr, _peer) = crate::ws::tests::peer(answer, stop.clone());
        let socket = ws::connect_addr(addr, Duration::from_secs(5)).unwrap();
        let (tx, rx) = mpsc::channel();
        let flag = Arc::new(AtomicBool::new(false));
        let f = flag.clone();
        let t = std::thread::spawn(move || {
            host_loop(socket, tx, f, Duration::from_millis(100));
            stop.store(true, Ordering::SeqCst);
        });
        (rx, flag, t)
    }

    #[test]
    fn replaced_host_is_addr_in_use() {
        let (tx, events) = mpsc::channel();
        let mut h = Host {
            events,
            stop: Arc::default(),
            thread: None,
            ended: false,
        };
        tx.send(Ev::End(Some(REPLACED))).unwrap();
        let e = h.next().err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::AddrInUse);
        assert!(matches!(h.next(), Ok(HostEvent::Closed)));
    }

    #[test]
    fn host_socket_ends_when_the_relay_stops_answering() {
        let (rx, _flag, t) = host_loop_on(false);
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ev::End(None)) => {}
            Ok(Ev::End(c)) => panic!("closed with {c:?}"),
            Ok(Ev::Joined(_)) => panic!("joined"),
            Err(e) => panic!("host loop still running: {e}"),
        }
        t.join().unwrap();
    }

    #[test]
    fn host_socket_stays_up_while_the_relay_answers() {
        let (rx, flag, t) = host_loop_on(true);
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(1)),
            Err(RecvTimeoutError::Timeout)
        ));
        flag.store(true, Ordering::Relaxed);
        assert!(matches!(rx.recv_timeout(T.unwrap()), Ok(Ev::End(None))));
        t.join().unwrap();
    }

    /// Pinned in relay/test/link.test.ts too, so both sides agree.
    #[test]
    fn host_proof_vector() {
        let mac = host_proof(&[7u8; 32], &[9u8; 32]).unwrap();
        assert_eq!(hex(&mac), PROOF_VECTOR);
    }
    const PROOF_VECTOR: &str = "95ec65d595e24ca08a9604895fa363e3feb44a91f8409e40c00d231fa55a67ad";

    /// The relay under test (`scripts/link-e2e.sh` sets it); never the
    /// production relay.
    fn relay() -> String {
        std::env::var("SAI_LINK_RELAY").expect("run via scripts/link-e2e.sh")
    }

    fn identity() -> (tempfile::TempDir, Identity) {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        (dir, id)
    }

    /// Clients get 404 until the host's proof is processed.
    fn dial_proven(url: &str, id: &DesktopId) -> Box<dyn Wire> {
        for _ in 0..20 {
            match dial(url, id, Duration::from_secs(5)) {
                Ok(w) => return w,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(150))
                }
                Err(e) => panic!("dial: {e}"),
            }
        }
        panic!("host never proven");
    }

    fn joined(h: &mut Host) -> Box<dyn Wire> {
        match h.next().unwrap() {
            HostEvent::Joined(w) => w,
            HostEvent::Closed => panic!("host closed"),
        }
    }

    #[test]
    #[ignore = "needs SAI_LINK_RELAY (scripts/link-e2e.sh)"]
    fn host_and_client_roundtrip() {
        let url = relay();
        let (_d, me) = identity();
        let did = DesktopId::of(&me.public);
        let mut host = Host::connect(&url, &me).unwrap();
        let mut c = dial_proven(&url, &did);
        let mut w = joined(&mut host);
        for i in 0..3u8 {
            c.send(&[b'c', i]).unwrap();
        }
        for i in 0..3u8 {
            assert_eq!(w.recv(T).unwrap(), Some(vec![b'c', i]));
        }
        for i in 0..3u8 {
            w.send(&[b'h', i]).unwrap();
        }
        for i in 0..3u8 {
            assert_eq!(c.recv(T).unwrap(), Some(vec![b'h', i]));
        }
        // Closing the host side kicks the client.
        w.close();
        let e = c.recv(T).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
    }

    #[test]
    #[ignore = "needs SAI_LINK_RELAY (scripts/link-e2e.sh)"]
    fn two_clients_are_separate_channels() {
        let url = relay();
        let (_d, me) = identity();
        let did = DesktopId::of(&me.public);
        let mut host = Host::connect(&url, &me).unwrap();
        let mut a = dial_proven(&url, &did);
        let mut wa = joined(&mut host);
        let mut b = dial_proven(&url, &did);
        let mut wb = joined(&mut host);
        a.send(b"from a").unwrap();
        b.send(b"from b").unwrap();
        assert_eq!(wa.recv(T).unwrap().as_deref(), Some(&b"from a"[..]));
        assert_eq!(wb.recv(T).unwrap().as_deref(), Some(&b"from b"[..]));
        wa.send(b"to a").unwrap();
        wb.send(b"to b").unwrap();
        assert_eq!(a.recv(T).unwrap().as_deref(), Some(&b"to a"[..]));
        assert_eq!(b.recv(T).unwrap().as_deref(), Some(&b"to b"[..]));
        // A client leaving ends only its own channel.
        a.close();
        let e = wa.recv(T).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
        wb.send(b"still").unwrap();
        assert_eq!(b.recv(T).unwrap().as_deref(), Some(&b"still"[..]));
        // Dropping the host ends every channel.
        drop(host);
        let e = wb.recv(T).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
        let e = b.recv(T).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
    }

    #[test]
    #[ignore = "needs SAI_LINK_RELAY (scripts/link-e2e.sh)"]
    fn host_proves_and_client_roundtrip() {
        let url = relay();
        let (_d, me) = identity();
        let did = DesktopId::of(&me.public);
        // No host yet.
        let e = dial(&url, &did, Duration::from_secs(5)).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        // A host that doesn't hold the private key is refused (4003).
        let (_d2, other) = identity();
        let forged = Identity {
            private: other.private,
            public: me.public,
        };
        let mut bad = Host::connect(&url, &forged).unwrap();
        let e = bad.next().err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        let e = dial(&url, &did, Duration::from_secs(5)).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        // The real key proves and serves clients.
        let mut host = Host::connect(&url, &me).unwrap();
        let mut c = dial_proven(&url, &did);
        let mut w = joined(&mut host);
        c.send(b"ping").unwrap();
        assert_eq!(w.recv(T).unwrap().as_deref(), Some(&b"ping"[..]));
        w.send(b"pong").unwrap();
        assert_eq!(c.recv(T).unwrap().as_deref(), Some(&b"pong"[..]));
    }

    #[test]
    #[ignore = "needs SAI_LINK_RELAY (scripts/link-e2e.sh)"]
    fn pair_host_and_join() {
        let url = relay();
        let (tx, rx) = std::sync::mpsc::channel();
        let u = url.clone();
        let host = std::thread::spawn(move || {
            pair_host(&u, |code| tx.send(code.to_string()).unwrap()).unwrap()
        });
        let code = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(code.len(), 9);
        let mut d = pair_join(&url, &code).unwrap();
        let mut h = host.join().unwrap();
        d.send(b"spake").unwrap();
        assert_eq!(h.recv(T).unwrap().as_deref(), Some(&b"spake"[..]));
        h.send(b"answer").unwrap();
        assert_eq!(d.recv(T).unwrap().as_deref(), Some(&b"answer"[..]));
        // The room is single use.
        let e = pair_join(&url, &code).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        d.close();
        let e = h.recv(T).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
    }
}
