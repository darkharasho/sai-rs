//! `LinkServer`: the desktop side of link. It owns the identity and the
//! paired-devices store, listens on the LAN (advertised over mDNS), holds the
//! relay host socket, and gives every connection its own thread: mode byte,
//! IK or pairing handshake, `hello`, then requests and subscriptions served
//! by a [`Host`].
//!
//! Split by responsibility: pairing (both sides) is in `pairing.rs`, the
//! per-connection loop and resume buffers in `session.rs`.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::pairing::{self, Entry, PairCtl, PairingOffer};
use crate::proto::{self, Msg, VersionError};
use crate::relay::{self, HostEvent};
use crate::session::{self, Resume};
use crate::wire::{ConnCtl, ConnWire};
use crate::{DesktopId, Identity, Pairing, PairingStore, Path, PeerKind, Wire, lan, noise};

pub use crate::session::{EventSink, RESUME_EVENTS};

/// Most connections (handshaking or live) served at once.
pub const MAX_SESSIONS: usize = 8;
/// Default overall budget from a connection's first byte to the device's
/// `hello`.
pub const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(60);
const RELAY_BACKOFF_MIN: Duration = Duration::from_secs(1);
const RELAY_BACKOFF_MAX: Duration = Duration::from_secs(60);
/// A relay host socket that stayed up this long resets the backoff.
const RELAY_STABLE: Duration = Duration::from_secs(60);

/// What the desktop says about itself in its `hello`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostInfo {
    pub name: String,
    pub os: String,
    pub app_version: String,
    pub features: Vec<String>,
}

/// A device asking to pair: show `name`, `kind` and `sas` to the owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingRequest {
    pub name: String,
    pub kind: PeerKind,
    pub sas: String,
}

/// A connected, paired device. `conn` is unique per connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub public: [u8; 32],
    pub name: String,
    pub kind: PeerKind,
    pub conn: u64,
}

/// Keeps a subscription alive; dropping it unsubscribes.
pub type SubGuard = Box<dyn Send>;

/// What a `LinkServer` serves. Calls come from link threads and may block.
pub trait Host: Send + Sync + 'static {
    fn info(&self) -> HostInfo;
    fn request(&self, peer: &Peer, op: &str, args: Value) -> Result<Value, String>;
    /// Start a subscription. Its first event must be `sink.snapshot(..)`.
    fn subscribe(
        &self,
        peer: &Peer,
        topic: &str,
        args: Value,
        sink: EventSink,
    ) -> Result<SubGuard, String>;
    /// Ask the desktop owner. Blocks until they answer, or returns `false`
    /// after 120 s.
    fn approve_pairing(&self, req: PairingRequest) -> bool;
    /// The set of pairings or live peers changed.
    fn peers_changed(&self);
}

/// How to run a server. `LinkServer::start` uses the defaults (LAN and mDNS
/// on unless `SAI_LINK_NO_LAN` is set).
#[derive(Clone, Debug)]
pub struct ServerOptions {
    pub relay_url: Option<String>,
    pub lan: bool,
    pub mdns: bool,
    pub handshake: Duration,
}

impl Default for ServerOptions {
    fn default() -> Self {
        ServerOptions {
            relay_url: None,
            lan: true,
            mdns: true,
            handshake: HANDSHAKE_DEADLINE,
        }
    }
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The text a version mismatch reports; always contains "update".
pub(crate) fn version_text(e: VersionError) -> String {
    match e {
        VersionError::DesktopTooOld => {
            "The desktop's sai is too old for this app: update sai on the desktop".into()
        }
        VersionError::AppTooOld => {
            "This app is too old for the desktop's sai: update the app".into()
        }
    }
}

/// A stop flag that sleeping threads wake on.
#[derive(Default)]
struct Stopper {
    stopped: Mutex<bool>,
    cv: Condvar,
}

impl Stopper {
    fn is_stopped(&self) -> bool {
        *lock(&self.stopped)
    }

    /// Sleep for `d` or until stopped; true if stopped.
    fn sleep(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        let mut s = lock(&self.stopped);
        while !*s {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            s = self
                .cv
                .wait_timeout(s, left)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        true
    }
}

struct Conn {
    ctl: Arc<ConnCtl>,
    /// Set once the device's `hello` arrived (it's a connected peer).
    peer: Option<(Peer, Path)>,
}

pub(crate) struct Inner {
    pub(crate) dir: PathBuf,
    pub(crate) id: Identity,
    pub(crate) host: Arc<dyn Host>,
    pub(crate) opts: ServerOptions,
    pub(crate) store: Mutex<PairingStore>,
    pub(crate) resume: Resume,
    pub(crate) pairing: Mutex<Option<Arc<PairCtl>>>,
    conns: Mutex<HashMap<u64, Conn>>,
    next_conn: AtomicU64,
    slots: AtomicUsize,
    stopper: Stopper,
    threads: Mutex<Vec<JoinHandle<()>>>,
    pub(crate) lan_port: Option<u16>,
    advert: Mutex<Option<lan::Advert>>,
}

/// A held connection slot; dropping it frees the slot.
pub(crate) struct Slot(Arc<Inner>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.slots.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The desktop's link server. Dropping it stops it.
pub struct LinkServer {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for LinkServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkServer")
            .field("id", &DesktopId::of(&self.inner.id.public).0)
            .finish_non_exhaustive()
    }
}

/// Bind the LAN listener on the port used last time (so devices' address
/// hints stay valid across restarts), or a fresh one.
fn bind_lan(dir: &std::path::Path) -> io::Result<lan::Listener> {
    let path = dir.join("lan.port");
    let saved = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|p| *p != 0);
    if let Some(port) = saved
        && let Ok(l) = lan::Listener::bind(port)
    {
        return Ok(l);
    }
    let l = lan::Listener::bind(0)?;
    let _ = std::fs::write(&path, l.local_port().to_string());
    Ok(l)
}

impl LinkServer {
    /// Start serving: loads the identity and pairings in `dir`, listens on
    /// the LAN and advertises it (unless `SAI_LINK_NO_LAN` is set), and holds
    /// the relay host socket at `relay_url`.
    pub fn start(
        dir: PathBuf,
        host: Arc<dyn Host>,
        relay_url: Option<String>,
    ) -> io::Result<LinkServer> {
        let no_lan = std::env::var_os("SAI_LINK_NO_LAN").is_some_and(|v| !v.is_empty());
        Self::start_with(
            dir,
            host,
            ServerOptions {
                relay_url,
                lan: !no_lan,
                mdns: !no_lan,
                ..ServerOptions::default()
            },
        )
    }

    /// `start` with every option explicit.
    pub fn start_with(
        dir: PathBuf,
        host: Arc<dyn Host>,
        opts: ServerOptions,
    ) -> io::Result<LinkServer> {
        std::fs::create_dir_all(&dir)?;
        let id = Identity::load_or_create(&dir)?;
        let store = PairingStore::load(&dir)?;
        let listener = if opts.lan {
            Some(bind_lan(&dir)?)
        } else {
            None
        };
        let lan_port = listener.as_ref().map(|l| l.local_port());
        let inner = Arc::new(Inner {
            dir,
            id,
            host,
            opts,
            store: Mutex::new(store),
            resume: Resume::default(),
            pairing: Mutex::new(None),
            conns: Mutex::default(),
            next_conn: AtomicU64::new(0),
            slots: AtomicUsize::new(0),
            stopper: Stopper::default(),
            threads: Mutex::default(),
            lan_port,
            advert: Mutex::new(None),
        });
        if let Some(l) = listener {
            if inner.opts.mdns {
                let did = DesktopId::of(&inner.id.public);
                match lan::advertise(&did, l.local_port(), &inner.host.info().name) {
                    Ok(a) => *lock(&inner.advert) = Some(a),
                    Err(e) => eprintln!("sai-link: LAN advert failed: {e}"),
                }
            }
            let me = inner.clone();
            inner.spawn("link-lan", move || me.lan_loop(l));
        }
        if let Some(url) = inner.opts.relay_url.clone() {
            let me = inner.clone();
            inner.spawn("link-relay", move || me.relay_loop(url));
        }
        Ok(LinkServer { inner })
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.inner.id.public
    }

    pub fn desktop_id(&self) -> DesktopId {
        DesktopId::of(&self.inner.id.public)
    }

    /// The LAN listener's port, when the LAN is on.
    pub fn lan_port(&self) -> Option<u16> {
        self.inner.lan_port
    }

    /// Open a pairing: `on_code` gets the typed code and the QR text before
    /// this returns. The QR and the code race; the first device to arrive
    /// wins and the other is refused. On success the owner is asked
    /// (`Host::approve_pairing`), the pairing is stored, and
    /// `Host::peers_changed` is called. Valid for 10 minutes.
    pub fn begin_pairing(&self, on_code: impl FnOnce(PairingOffer)) -> io::Result<()> {
        self.begin_pairing_with(on_code, |_| {})
    }

    /// [`begin_pairing`](Self::begin_pairing) that also reports how it ended:
    /// the stored pairing, or why it failed (denied, wrong code, expired,
    /// cancelled).
    pub fn begin_pairing_with(
        &self,
        on_code: impl FnOnce(PairingOffer),
        on_result: impl FnOnce(Result<Pairing, String>) + Send + 'static,
    ) -> io::Result<()> {
        pairing::begin(&self.inner, on_code, Box::new(on_result))
    }

    /// End an open pairing (the code and QR stop working).
    pub fn cancel_pairing(&self) {
        self.inner.cancel_pairing();
    }

    /// Run the desktop side of code pairing over `wire` (its first frame
    /// must be mode `0x03`). Blocks until the pairing is stored or fails;
    /// on success the connection carries on as a session.
    #[doc(hidden)]
    pub fn pair_over(&self, wire: Box<dyn Wire>, code: &str) -> io::Result<Pairing> {
        let Some(slot) = self.inner.try_slot() else {
            return Err(io::Error::other("link: too many connections"));
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let entry = Entry::Code {
            code: code.to_string(),
            pc: None,
            done: Some(tx),
        };
        let me = self.inner.clone();
        if !self.inner.spawn("link-pair", move || {
            me.handle_conn(wire, Path::Relay, slot, entry)
        }) {
            return Err(io::Error::other("link: server stopped"));
        }
        rx.recv()
            .unwrap_or_else(|_| Err(io::Error::other("link: pairing ended")))
    }

    /// Serve `wire` as if it had just connected over `path`.
    #[doc(hidden)]
    pub fn accept_wire(&self, wire: Box<dyn Wire>, path: Path) {
        self.inner.accept(wire, path);
    }

    /// Remove a pairing and drop its live connections at once.
    pub fn revoke(&self, public: &[u8; 32]) -> io::Result<bool> {
        self.inner.revoke(public)
    }

    /// Paired devices, as stored.
    pub fn pairings(&self) -> Vec<Pairing> {
        lock(&self.inner.store).list().to_vec()
    }

    /// Re-read the pairings file (after editing it directly).
    pub fn reload_pairings(&self) -> io::Result<()> {
        let s = PairingStore::load(&self.inner.dir)?;
        *lock(&self.inner.store) = s;
        Ok(())
    }

    /// Connected devices and the path each came over.
    pub fn peers(&self) -> Vec<(Peer, Path)> {
        let mut v: Vec<(Peer, Path)> = lock(&self.inner.conns)
            .values()
            .filter_map(|c| c.peer.clone())
            .collect();
        v.sort_by_key(|(p, _)| p.conn);
        v
    }

    /// Stop everything: the listener, the relay socket, any pairing, and
    /// every connection. Returns once the server's threads have ended.
    pub fn stop(&self) {
        self.inner.stop();
    }
}

impl Drop for LinkServer {
    fn drop(&mut self) {
        self.inner.stop();
    }
}

impl Inner {
    /// Spawn a tracked thread (joined by `stop`). False once stopped.
    pub(crate) fn spawn(&self, name: &str, f: impl FnOnce() + Send + 'static) -> bool {
        let mut threads = lock(&self.threads);
        if self.stopper.is_stopped() {
            return false;
        }
        threads.retain(|t| !t.is_finished());
        match std::thread::Builder::new().name(name.into()).spawn(f) {
            Ok(t) => {
                threads.push(t);
                true
            }
            Err(_) => false,
        }
    }

    pub(crate) fn try_slot(self: &Arc<Self>) -> Option<Slot> {
        self.slots
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < MAX_SESSIONS).then_some(n + 1)
            })
            .ok()
            .map(|_| Slot(self.clone()))
    }

    pub(crate) fn stopped(&self) -> bool {
        self.stopper.is_stopped()
    }

    /// A new connection: take a slot (or close it) and give it a thread.
    fn accept(self: &Arc<Self>, mut wire: Box<dyn Wire>, path: Path) {
        let Some(slot) = self.try_slot() else {
            wire.close();
            return;
        };
        let me = self.clone();
        self.spawn("link-conn", move || {
            me.handle_conn(wire, path, slot, Entry::Any)
        });
    }

    fn lan_loop(self: Arc<Self>, l: lan::Listener) {
        loop {
            let r = l.accept();
            if self.stopped() {
                break;
            }
            match r {
                Ok(p) => {
                    // At the cap the TCP connection is just dropped.
                    let Some(slot) = self.try_slot() else {
                        continue;
                    };
                    let me = self.clone();
                    self.spawn("link-lan-conn", move || {
                        if let Ok(w) = p.upgrade(lan::UPGRADE_DEADLINE) {
                            me.handle_conn(w, Path::Lan, slot, Entry::Any);
                        }
                    });
                }
                Err(_) => {
                    if self.stopper.sleep(Duration::from_millis(100)) {
                        break;
                    }
                }
            }
        }
    }

    /// Hold the relay host socket, reconnecting with backoff (1 s to 60 s).
    fn relay_loop(self: Arc<Self>, url: String) {
        let mut backoff = RELAY_BACKOFF_MIN;
        while !self.stopped() {
            let started = Instant::now();
            let mut refused = false;
            match relay::Host::connect(&url, &self.id) {
                Ok(mut h) => loop {
                    if self.stopped() {
                        break;
                    }
                    match h.next_timeout(Some(Duration::from_millis(200))) {
                        Ok(Some(HostEvent::Joined(w))) => self.accept(w, Path::Relay),
                        Ok(Some(HostEvent::Closed)) => break,
                        Ok(None) => {}
                        Err(e) => {
                            refused = e.kind() == io::ErrorKind::PermissionDenied;
                            eprintln!("sai-link: relay host: {e}");
                            break;
                        }
                    }
                },
                Err(e) => {
                    refused = e.kind() == io::ErrorKind::PermissionDenied;
                    eprintln!("sai-link: relay host connect: {e}");
                }
            }
            if refused {
                // The relay refused our proof: retrying fast can't help.
                backoff = RELAY_BACKOFF_MAX;
            } else if started.elapsed() >= RELAY_STABLE {
                backoff = RELAY_BACKOFF_MIN;
            }
            if self.stopper.sleep(backoff) {
                break;
            }
            backoff = (backoff * 2).min(RELAY_BACKOFF_MAX);
        }
    }

    /// One connection, start to end, on its own thread.
    pub(crate) fn handle_conn(
        self: &Arc<Self>,
        wire: Box<dyn Wire>,
        path: Path,
        _slot: Slot,
        entry: Entry,
    ) {
        let conn = self.next_conn.fetch_add(1, Ordering::SeqCst) + 1;
        let ctl = ConnCtl::new(Some(Instant::now() + self.opts.handshake));
        lock(&self.conns).insert(
            conn,
            Conn {
                ctl: ctl.clone(),
                peer: None,
            },
        );
        // `stop` kills what it finds in `conns`; one registered just after
        // that must see the flag.
        if self.stopped() {
            ctl.kill();
        }
        let w = ConnWire::new(wire, ctl.clone());
        self.dispatch(w, conn, path, &ctl, entry);
        let was_live = lock(&self.conns)
            .remove(&conn)
            .is_some_and(|c| c.peer.is_some());
        if was_live {
            self.host.peers_changed();
        }
    }

    fn dispatch(
        self: &Arc<Self>,
        mut w: ConnWire,
        conn: u64,
        path: Path,
        ctl: &Arc<ConnCtl>,
        entry: Entry,
    ) {
        let first = match w.recv(None) {
            Ok(Some(f)) if !f.is_empty() => f,
            _ => {
                entry.fail("link: no first frame");
                w.close();
                return;
            }
        };
        let (mode, rest) = (first[0], first[1..].to_vec());
        match (mode, entry) {
            (pairing::MODE_IK, Entry::Any) => {
                w.push_back(rest);
                self.serve_ik(w, conn, path, ctl);
            }
            (pairing::MODE_QR | pairing::MODE_CODE, Entry::Any) => {
                pairing::accept(self, w, mode, rest, conn, path, ctl);
            }
            (pairing::MODE_CODE, entry @ Entry::Code { .. }) => {
                w.push_back(rest);
                pairing::run_code(self, w, entry, conn, path, ctl);
            }
            (_, entry) => {
                entry.fail("link: unexpected connection mode");
                w.close();
            }
        }
    }

    pub(crate) fn hello(&self) -> Msg {
        let info = self.host.info();
        Msg::Hello {
            version: proto::VERSION,
            min_version: proto::MIN_VERSION,
            name: info.name,
            os: info.os,
            app_version: info.app_version,
            features: info.features,
            kind: None,
        }
    }

    /// IK reconnect: known key, the device's `hello`, our `hello`, serve.
    fn serve_ik(self: &Arc<Self>, w: ConnWire, conn: u64, path: Path, ctl: &Arc<ConnCtl>) {
        let known = |k: &[u8; 32]| lock(&self.store).find(k).is_some();
        let Ok((mut ch, remote)) = noise::connect_responder(Box::new(w), &self.id, &known) else {
            return;
        };
        // IK message 1 can be replayed: nothing counts until the device's
        // first authenticated frame, its hello.
        let Ok(Some(Msg::Hello {
            version,
            min_version,
            ..
        })) = session::recv_msg(&mut ch, None)
        else {
            return;
        };
        let Some(pairing) = lock(&self.store).find(&remote).cloned() else {
            return;
        };
        let peer = Peer {
            public: remote,
            name: pairing.name,
            kind: pairing.kind,
            conn,
        };
        let verdict =
            proto::negotiate((proto::VERSION, proto::MIN_VERSION), (version, min_version));
        if session::send_msg(&mut ch, &self.hello()).is_err() {
            return;
        }
        if let Err(e) = verdict {
            session::refuse_version(&mut ch, &version_text(e));
            return;
        }
        if self.go_live(&peer, path, ctl) {
            session::serve(self, ch, peer, ctl.clone());
        }
    }

    /// Mark a connection as a live peer (after its hello). False when the
    /// pairing was revoked meanwhile.
    pub(crate) fn go_live(&self, peer: &Peer, path: Path, ctl: &Arc<ConnCtl>) -> bool {
        {
            // Same lock order as `revoke`: store, then conns.
            let mut store = lock(&self.store);
            if store.find(&peer.public).is_none() {
                return false;
            }
            let mut conns = lock(&self.conns);
            let Some(c) = conns.get_mut(&peer.conn) else {
                return false;
            };
            c.peer = Some((peer.clone(), path));
            let _ = store.touch(&peer.public, now_secs());
        }
        ctl.set_deadline(None);
        self.resume.sweep();
        self.host.peers_changed();
        true
    }

    fn revoke(&self, public: &[u8; 32]) -> io::Result<bool> {
        let removed;
        let ctls: Vec<Arc<ConnCtl>>;
        {
            let mut store = lock(&self.store);
            removed = store.revoke(public)?;
            ctls = lock(&self.conns)
                .values()
                .filter(|c| c.peer.as_ref().is_some_and(|(p, _)| &p.public == public))
                .map(|c| c.ctl.clone())
                .collect();
        }
        for c in ctls {
            c.kill();
        }
        self.resume.forget_peer(public);
        self.host.peers_changed();
        Ok(removed)
    }

    pub(crate) fn cancel_pairing(&self) {
        let pc = lock(&self.pairing).take();
        if let Some(pc) = pc {
            pc.cancel();
        }
    }

    /// `host:port` of the LAN listener as other machines would reach it.
    pub(crate) fn lan_hint(&self) -> Option<String> {
        let port = self.lan_port?;
        // No packet is sent: connecting a UDP socket just picks the route.
        let s = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        s.connect(("192.0.2.1", 9)).ok()?;
        let ip = s.local_addr().ok()?.ip();
        (!ip.is_unspecified() && !ip.is_loopback()).then(|| format!("{ip}:{port}"))
    }

    fn stop(&self) {
        {
            let _t = lock(&self.threads);
            *lock(&self.stopper.stopped) = true;
            self.stopper.cv.notify_all();
        }
        self.cancel_pairing();
        // Wake the blocking accept.
        if let Some(port) = self.lan_port {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            let _ = TcpStream::connect_timeout(&addr, Duration::from_secs(1));
        }
        for c in lock(&self.conns).values() {
            c.ctl.kill();
        }
        let me = std::thread::current().id();
        let threads: Vec<JoinHandle<()>> = std::mem::take(&mut *lock(&self.threads));
        for t in threads {
            if t.thread().id() != me {
                let _ = t.join();
            }
        }
        drop(lock(&self.advert).take());
        self.resume.clear();
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
