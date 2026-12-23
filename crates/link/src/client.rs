//! `LinkClient`: the device side of a paired connection. IK connect over
//! the LAN or the relay (whichever is first), requests, subscriptions, and
//! automatic reconnect that resumes every subscription from its last `seq`.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::device::{device_hello, device_name};
use crate::pairing::{MODE_IK, ModeWire};
use crate::proto::{self, Msg};
use crate::server::{HostInfo, lock, version_text};
use crate::session::{recv_msg, send_msg};
use crate::wire::RefusalWire;
use crate::{DesktopId, Identity, Pairing, Path, SecureChannel, dial_any, noise, relay, relay_url};

const DIAL: Duration = Duration::from_secs(5);
const HELLO: Duration = Duration::from_secs(30);
const BACKOFF_MIN: Duration = Duration::from_millis(500);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(20);
/// Consecutive refusals of our key after which the client gives up.
const REFUSALS: u32 = 3;
/// What requests answer once the desktop has refused us for good.
pub const NOT_PAIRED: &str = "not paired: the desktop refused this device";

/// What a subscription delivers.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientEvent {
    /// The topic's full state: replace what you have.
    Snapshot(Value),
    Event(Value),
    /// The subscription ended for good (refused by the desktop, or the
    /// client closed). Transient disconnects are not reported: the client
    /// reconnects and resumes on its own.
    Lost,
}

enum Cmd {
    Req {
        id: u64,
        op: String,
        args: Value,
        reply: Sender<Result<Value, String>>,
    },
    Sub {
        id: u64,
        topic: String,
        args: Value,
        tx: async_channel::Sender<ClientEvent>,
    },
    #[cfg(test)]
    DropTransport,
}

struct State {
    connected: bool,
    path: Path,
    closed: bool,
    /// The desktop kept refusing our key (revoked): no more retries.
    refused: bool,
    /// Tests: keep the transport down until released.
    hold: bool,
    /// What the desktop said in its hello on the latest connect.
    host: HostInfo,
}

struct Shared {
    cmd: Sender<Cmd>,
    state: Mutex<State>,
    cv: Condvar,
    next_id: AtomicU64,
}

impl Shared {
    fn set_connected(&self, path: Option<Path>) {
        let mut s = lock(&self.state);
        s.connected = path.is_some();
        if let Some(p) = path {
            s.path = p;
        }
        self.cv.notify_all();
    }

    fn closed(&self) -> bool {
        lock(&self.state).closed
    }

    /// Wait `d` before the next connect attempt; false if closed meanwhile.
    fn wait_retry(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        let mut s = lock(&self.state);
        loop {
            if s.closed {
                return false;
            }
            let now = Instant::now();
            if now >= end && !s.hold {
                return true;
            }
            let wait = if now >= end {
                Duration::from_secs(1)
            } else {
                end - now
            };
            s = self
                .cv
                .wait_timeout(s, wait)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }
}

/// A connection to a paired desktop.
pub struct LinkClient {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for LinkClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkClient").finish_non_exhaustive()
    }
}

/// How to reach the desktop.
#[derive(Clone)]
struct Target {
    id: Identity,
    p: Pairing,
    did: DesktopId,
    relay_only: bool,
}

/// IK over `w`, then the hello exchange and the version check. Returns the
/// channel and what the desktop's hello said.
fn handshake(w: Box<dyn crate::Wire>, t: &Target) -> io::Result<(SecureChannel, HostInfo)> {
    // A desktop that won't serve us says why in a plaintext refusal frame
    // before closing; only "not paired" reads as `PermissionDenied`. A bare
    // close is just a dropped connection.
    let w = ModeWire::new(Box::new(RefusalWire(w)), MODE_IK);
    let mut ch = noise::connect_initiator(Box::new(w), &t.id, &t.p.public)?;
    send_msg(&mut ch, &device_hello(&device_name(), None))?;
    let end = Instant::now() + HELLO;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "link: no hello"));
        }
        match recv_msg(&mut ch, Some(left))? {
            Some(Msg::Hello {
                version,
                min_version,
                name,
                os,
                app_version,
                features,
                ..
            }) => {
                proto::negotiate((version, min_version), (proto::VERSION, proto::MIN_VERSION))
                    .map_err(|e| io::Error::other(version_text(e)))?;
                let host = HostInfo {
                    name,
                    os,
                    app_version,
                    features,
                };
                return Ok((ch, host));
            }
            Some(Msg::Unknown) | None => {}
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "link: expected hello",
                ));
            }
        }
    }
}

/// One connect attempt: LAN and relay raced; an IK failure over the LAN
/// (stale address, spoofed advert) retries over the relay.
fn connect_once(t: &Target) -> io::Result<(SecureChannel, HostInfo, Path)> {
    let relay = t.p.relay.clone().unwrap_or_else(relay_url);
    let no_lan = std::env::var_os("SAI_LINK_NO_LAN").is_some_and(|v| !v.is_empty());
    if t.relay_only || no_lan {
        let w = relay::dial(&relay, &t.did, DIAL)?;
        return handshake(w, t).map(|(c, h)| (c, h, Path::Relay));
    }
    let (w, path) = dial_any(&t.p, &t.did, DIAL)?;
    match handshake(w, t) {
        Ok((c, h)) => Ok((c, h, path)),
        Err(e) if path == Path::Lan => relay::dial(&relay, &t.did, DIAL)
            .and_then(|w| handshake(w, t))
            .map(|(c, h)| (c, h, Path::Relay))
            .map_err(|_| e),
        Err(e) => Err(e),
    }
}

impl LinkClient {
    /// Connect to the paired desktop `p` with the identity in `dir`. Fails if
    /// the first connect fails; after that the client reconnects on its own.
    pub fn connect(dir: PathBuf, p: Pairing) -> io::Result<LinkClient> {
        Self::start(Identity::load_or_create(&dir)?, p, false)
    }

    /// `connect` with an identity the caller holds (a phone keeps its key
    /// in the keychain, never in a file).
    pub fn connect_with(id: Identity, p: Pairing) -> io::Result<LinkClient> {
        Self::start(id, p, false)
    }

    /// `connect` that only uses the relay.
    #[doc(hidden)]
    pub fn connect_relay_only(dir: PathBuf, p: Pairing) -> io::Result<LinkClient> {
        Self::start(Identity::load_or_create(&dir)?, p, true)
    }

    fn start(id: Identity, p: Pairing, relay_only: bool) -> io::Result<LinkClient> {
        let did = DesktopId::of(&p.public);
        let t = Target {
            id,
            p,
            did,
            relay_only,
        };
        let (ch, host, path) = connect_once(&t)?;
        let (cmd, cmds) = mpsc::channel();
        let shared = Arc::new(Shared {
            cmd,
            state: Mutex::new(State {
                connected: true,
                path,
                closed: false,
                refused: false,
                hold: false,
                host,
            }),
            cv: Condvar::new(),
            next_id: AtomicU64::new(1),
        });
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("link-client".into())
            .spawn(move || Io::new(s, t, cmds).run(Some(ch)))?;
        Ok(LinkClient {
            shared,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// Send a request and wait up to `timeout` for its answer. Fails at once
    /// while disconnected.
    pub fn request(&self, op: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        {
            let s = lock(&self.shared.state);
            if s.refused {
                return Err(NOT_PAIRED.into());
            }
            if !s.connected {
                return Err("not connected".into());
            }
        }
        let (reply, rx) = mpsc::channel();
        let id = self.shared.next_id.fetch_add(1, Ordering::SeqCst);
        let cmd = Cmd::Req {
            id,
            op: op.to_string(),
            args,
            reply,
        };
        if self.shared.cmd.send(cmd).is_err() {
            return Err("client closed".into());
        }
        match rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => Err("timed out".into()),
            Err(RecvTimeoutError::Disconnected) => Err("connection lost".into()),
        }
    }

    /// Subscribe to `topic`. The first event is a snapshot; after a
    /// reconnect the subscription resumes where it left off. Dropping the
    /// receiver unsubscribes.
    pub fn subscribe(&self, topic: &str, args: Value) -> async_channel::Receiver<ClientEvent> {
        let (tx, rx) = async_channel::unbounded();
        let id = self.shared.next_id.fetch_add(1, Ordering::SeqCst);
        let cmd = Cmd::Sub {
            id,
            topic: topic.to_string(),
            args,
            tx,
        };
        if let Err(mpsc::SendError(Cmd::Sub { tx, .. })) = self.shared.cmd.send(cmd) {
            let _ = tx.try_send(ClientEvent::Lost);
        }
        rx
    }

    /// What the desktop said about itself (name, app version, features)
    /// in its hello on the latest connect. A desktop updated while the
    /// link was down shows its new features after the reconnect.
    pub fn host_info(&self) -> HostInfo {
        lock(&self.shared.state).host.clone()
    }

    /// The transport in use (or last used).
    pub fn path(&self) -> Path {
        lock(&self.shared.state).path
    }

    pub fn is_connected(&self) -> bool {
        lock(&self.shared.state).connected
    }

    /// The desktop refused this device's key repeatedly (it was revoked):
    /// the client stopped reconnecting, and subscriptions got `Lost`.
    pub fn is_refused(&self) -> bool {
        lock(&self.shared.state).refused
    }

    /// Leave the refused state and start reconnecting again (say, after the
    /// user re-paired, or if the refusals were really a busy desktop
    /// closing slow handshakes, which looks the same from here).
    pub fn retry(&self) {
        lock(&self.shared.state).refused = false;
        self.shared.cv.notify_all();
    }

    /// Wait until connected; false if `timeout` passed or the client closed.
    pub fn wait_connected(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        let mut s = lock(&self.shared.state);
        while !s.connected {
            let left = end.saturating_duration_since(Instant::now());
            if s.closed || s.refused || left.is_zero() {
                return false;
            }
            s = self
                .shared
                .cv
                .wait_timeout(s, left)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        true
    }

    /// Disconnect for good. Subscriptions get `Lost`.
    pub fn close(&self) {
        {
            let mut s = lock(&self.shared.state);
            s.closed = true;
            self.shared.cv.notify_all();
        }
        if let Some(t) = lock(&self.thread).take() {
            let _ = t.join();
        }
    }

    /// `close` without waiting: the I/O thread finishes on its own (after
    /// at most one connect attempt). For callers that must not block, like
    /// a drop on a UI thread. Subscriptions still get `Lost`.
    pub fn close_nowait(&self) {
        {
            let mut s = lock(&self.shared.state);
            s.closed = true;
            self.shared.cv.notify_all();
        }
        // Detach it; a later `close` (or drop) then has nothing to join.
        drop(lock(&self.thread).take());
    }

    /// Tests: drop the transport and keep it down until the guard drops.
    #[cfg(test)]
    pub(crate) fn drop_transport_and_hold(&self) -> Hold {
        lock(&self.shared.state).hold = true;
        let _ = self.shared.cmd.send(Cmd::DropTransport);
        let mut s = lock(&self.shared.state);
        while s.connected {
            s = self.shared.cv.wait(s).unwrap_or_else(|p| p.into_inner());
        }
        Hold(self.shared.clone())
    }
}

impl Drop for LinkClient {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
pub(crate) struct Hold(Arc<Shared>);

#[cfg(test)]
impl Drop for Hold {
    fn drop(&mut self) {
        lock(&self.0.state).hold = false;
        self.0.cv.notify_all();
    }
}

struct SubState {
    topic: String,
    args: Value,
    last: Option<u64>,
    tx: async_channel::Sender<ClientEvent>,
}

/// The client's I/O thread.
struct Io {
    shared: Arc<Shared>,
    target: Target,
    cmds: Receiver<Cmd>,
    subs: HashMap<u64, SubState>,
    pending: HashMap<u64, Sender<Result<Value, String>>>,
}

impl Io {
    fn new(shared: Arc<Shared>, target: Target, cmds: Receiver<Cmd>) -> Io {
        Io {
            shared,
            target,
            cmds,
            subs: HashMap::new(),
            pending: HashMap::new(),
        }
    }

    fn run(mut self, mut conn: Option<SecureChannel>) {
        let mut backoff = BACKOFF_MIN;
        let mut refusals = 0;
        while !self.shared.closed() {
            match conn.as_mut() {
                Some(ch) => {
                    if !self.step(ch) {
                        ch.close();
                        conn = None;
                        self.shared.set_connected(None);
                        for (_, r) in self.pending.drain() {
                            let _ = r.send(Err("connection lost".into()));
                        }
                        backoff = BACKOFF_MIN;
                    }
                }
                None => {
                    self.drain_offline();
                    if !self.shared.wait_retry(backoff) {
                        break;
                    }
                    match connect_once(&self.target) {
                        Ok((mut ch, host, path)) => {
                            refusals = 0;
                            lock(&self.shared.state).host = host;
                            if self.resubscribe(&mut ch) {
                                self.shared.set_connected(Some(path));
                                conn = Some(ch);
                            }
                        }
                        Err(e) => {
                            if e.kind() == io::ErrorKind::PermissionDenied {
                                refusals += 1;
                                if refusals >= REFUSALS {
                                    if !self.refused() {
                                        break;
                                    }
                                    refusals = 0;
                                    backoff = BACKOFF_MIN;
                                    continue;
                                }
                            } else {
                                refusals = 0;
                            }
                            backoff = (backoff * 2).min(BACKOFF_MAX);
                        }
                    }
                }
            }
        }
        if let Some(mut ch) = conn {
            ch.close();
        }
        self.shared.set_connected(None);
        for (_, s) in self.subs.drain() {
            let _ = s.tx.try_send(ClientEvent::Lost);
        }
        let why = if lock(&self.shared.state).refused {
            NOT_PAIRED
        } else {
            "client closed"
        };
        for (_, r) in self.pending.drain() {
            let _ = r.send(Err(why.into()));
        }
        // Commands queued meanwhile.
        while let Ok(c) = self.cmds.try_recv() {
            match c {
                Cmd::Req { reply, .. } => {
                    let _ = reply.send(Err(why.into()));
                }
                Cmd::Sub { tx, .. } => {
                    let _ = tx.try_send(ClientEvent::Lost);
                }
                #[cfg(test)]
                Cmd::DropTransport => {}
            }
        }
    }

    /// The desktop refused us for good: every subscription ends, and the
    /// thread waits for `retry` (true) or `close` (false).
    fn refused(&mut self) -> bool {
        lock(&self.shared.state).refused = true;
        self.shared.cv.notify_all();
        for (_, s) in self.subs.drain() {
            let _ = s.tx.try_send(ClientEvent::Lost);
        }
        loop {
            while let Ok(c) = self.cmds.try_recv() {
                match c {
                    Cmd::Req { reply, .. } => {
                        let _ = reply.send(Err(NOT_PAIRED.into()));
                    }
                    Cmd::Sub { tx, .. } => {
                        let _ = tx.try_send(ClientEvent::Lost);
                    }
                    #[cfg(test)]
                    Cmd::DropTransport => {}
                }
            }
            let s = lock(&self.shared.state);
            if s.closed {
                return false;
            }
            if !s.refused {
                return true;
            }
            let _ = self
                .shared
                .cv
                .wait_timeout(s, Duration::from_millis(100))
                .unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Commands while disconnected: requests fail, subscriptions wait.
    fn drain_offline(&mut self) {
        while let Ok(c) = self.cmds.try_recv() {
            match c {
                Cmd::Req { reply, .. } => {
                    let _ = reply.send(Err("not connected".into()));
                }
                Cmd::Sub {
                    id,
                    topic,
                    args,
                    tx,
                } => {
                    self.subs.insert(
                        id,
                        SubState {
                            topic,
                            args,
                            last: None,
                            tx,
                        },
                    );
                }
                #[cfg(test)]
                Cmd::DropTransport => {}
            }
        }
    }

    /// Re-send every subscription with the last seq seen.
    fn resubscribe(&mut self, ch: &mut SecureChannel) -> bool {
        self.subs.retain(|_, s| !s.tx.is_closed());
        for (id, s) in &self.subs {
            let m = Msg::Sub {
                id: *id,
                topic: s.topic.clone(),
                since: s.last,
                args: s.args.clone(),
            };
            if send_msg(ch, &m).is_err() {
                return false;
            }
        }
        true
    }

    /// One round on a live connection; false when it's gone.
    fn step(&mut self, ch: &mut SecureChannel) -> bool {
        match recv_msg(ch, Some(POLL)) {
            Ok(Some(m)) => self.incoming(m),
            Ok(None) => {}
            Err(_) => return false,
        }
        loop {
            let c = match self.cmds.try_recv() {
                Ok(c) => c,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            };
            let m = match c {
                Cmd::Req {
                    id,
                    op,
                    args,
                    reply,
                } => {
                    self.pending.insert(id, reply);
                    Msg::Req { id, op, args }
                }
                Cmd::Sub {
                    id,
                    topic,
                    args,
                    tx,
                } => {
                    let m = Msg::Sub {
                        id,
                        topic: topic.clone(),
                        since: None,
                        args: args.clone(),
                    };
                    self.subs.insert(
                        id,
                        SubState {
                            topic,
                            args,
                            last: None,
                            tx,
                        },
                    );
                    m
                }
                #[cfg(test)]
                Cmd::DropTransport => return false,
            };
            if send_msg(ch, &m).is_err() {
                return false;
            }
        }
        let gone: Vec<u64> = self
            .subs
            .iter()
            .filter(|(_, s)| s.tx.is_closed())
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            self.subs.remove(&id);
            if send_msg(ch, &Msg::Unsub { sub: id }).is_err() {
                return false;
            }
        }
        true
    }

    fn incoming(&mut self, m: Msg) {
        match m {
            Msg::Res {
                id,
                ok,
                data,
                error,
            } => {
                if let Some(r) = self.pending.remove(&id) {
                    let _ = r.send(if ok {
                        Ok(data.unwrap_or(Value::Null))
                    } else {
                        Err(error.unwrap_or_else(|| "request failed".into()))
                    });
                } else if let Some(s) = self.subs.remove(&id) {
                    // A failed `sub`.
                    let _ = s.tx.try_send(ClientEvent::Lost);
                }
            }
            Msg::Ev {
                sub,
                seq,
                snapshot,
                data,
            } => {
                let Some(s) = self.subs.get_mut(&sub) else {
                    return;
                };
                if !snapshot && s.last.is_some_and(|l| seq <= l) {
                    return;
                }
                s.last = Some(seq);
                let ev = if snapshot {
                    ClientEvent::Snapshot(data)
                } else {
                    ClientEvent::Event(data)
                };
                let _ = s.tx.try_send(ev);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
