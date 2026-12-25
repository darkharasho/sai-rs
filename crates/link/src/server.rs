//! `LinkServer`: the desktop side of link. It owns the identity and the
//! paired-devices store, listens on the LAN (advertised over mDNS), holds the
//! relay host socket, and gives every connection its own thread: mode byte,
//! IK or pairing handshake, `hello`, then requests and subscriptions served
//! by a [`Host`].
//!
//! Split by responsibility: pairing (both sides) is in `pairing.rs`, the
//! per-connection loop and resume buffers in `session.rs`.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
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

pub use crate::session::{EventSink, PARK_TTL, RESUME_BYTES, RESUME_EVENTS};

/// Most authenticated (live) sessions at once.
pub const MAX_SESSIONS: usize = 8;
/// Most connections still unauthenticated at once. They have their own cap,
/// so they can never starve paired devices; when it's full the oldest is
/// dropped to make room.
pub const MAX_PREAUTH: usize = 8;
/// Budget from a connection's start until it has authenticated (IK with a
/// known key, or a pairing psk proven).
pub const PREAUTH_DEADLINE: Duration = Duration::from_secs(10);
/// Budget from authentication to the device's `hello`.
pub const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(60);
/// Most LAN WebSocket upgrades in flight.
const MAX_UPGRADES: usize = 16;
/// How often parked subscriptions are swept.
const SWEEP_EVERY: Duration = Duration::from_secs(60);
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
    pub preauth: Duration,
}

impl Default for ServerOptions {
    fn default() -> Self {
        ServerOptions {
            relay_url: None,
            lan: true,
            mdns: true,
            handshake: HANDSHAKE_DEADLINE,
            preauth: PREAUTH_DEADLINE,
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
    live: AtomicUsize,
    preauth: Mutex<VecDeque<(u64, Arc<ConnCtl>)>>,
    upgrades: AtomicUsize,
    stopper: Stopper,
    threads: Mutex<Vec<JoinHandle<()>>>,
    pub(crate) lan_port: Option<u16>,
    advert: Mutex<Option<lan::Advert>>,
    /// Held while serving: one server per link dir (see [`lock_dir`]).
    dir_lock: Mutex<Option<DirLock>>,
}

/// A connection's place in the pre-auth gate, then (once authenticated) in
/// the live-session cap. Dropping it gives up both.
pub(crate) struct Admission {
    inner: Arc<Inner>,
    conn: u64,
    live: AtomicBool,
}

impl Admission {
    /// The peer authenticated: leave the pre-auth gate, take a live slot and
    /// switch to the normal deadline. False when every live slot is taken.
    pub(crate) fn promote(&self, ctl: &ConnCtl) -> bool {
        self.inner.leave_preauth(self.conn);
        if self.live.load(Ordering::SeqCst) {
            return true;
        }
        let got = self
            .inner
            .live
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < MAX_SESSIONS).then_some(n + 1)
            })
            .is_ok();
        if got {
            self.live.store(true, Ordering::SeqCst);
            ctl.set_deadline(Some(Instant::now() + self.inner.opts.handshake));
        }
        got
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.inner.leave_preauth(self.conn);
        if self.live.load(Ordering::SeqCst) {
            self.inner.live.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Counts a LAN upgrade in flight.
struct Upgrade(Arc<Inner>);

impl Drop for Upgrade {
    fn drop(&mut self) {
        self.0.upgrades.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Server side of an IK connection: closing it before it went live sends
/// the plaintext refusal frame `[0xFF, reason]` first. A connection killed
/// meanwhile is refused as busy (evicted), or as shutting down when the
/// server is stopping. Unauthenticated, so it's a hint for the device's UI
/// and nothing more.
struct Refusing {
    inner: ConnWire,
    reason: Arc<AtomicU8>,
    srv: Arc<Inner>,
    done: bool,
}

impl Refusing {
    /// Never send a refusal (the connection went live).
    const DISARMED: u8 = 0xFF;
}

impl Wire for Refusing {
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        self.inner.send(frame)
    }

    fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
        self.inner.recv(timeout)
    }

    fn close(&mut self) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        let reason = match self.reason.load(Ordering::SeqCst) {
            Self::DISARMED => 0,
            0 if self.inner.killed() => {
                if self.srv.stopped() {
                    pairing::REFUSED_SHUTTING_DOWN
                } else {
                    pairing::REFUSED_BUSY
                }
            }
            r => r,
        };
        if reason != 0 {
            let _ = self.inner.send_raw(&[pairing::REFUSAL, reason]);
        }
        self.inner.close();
    }
}

impl Drop for Refusing {
    fn drop(&mut self) {
        self.close();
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

/// What a second server on the same link dir fails with.
pub const DIR_IN_USE: &str =
    "Another sai on this computer is already serving link from the same data folder";

/// How long a server waits for this process's previous server on the same
/// dir to finish stopping (the app stops servers off its UI thread, so a
/// quick off-and-on overlaps).
const OWN_STOP_WAIT: Duration = Duration::from_secs(3);

/// Link dirs this process holds the lock of, and a condvar rung on release.
fn own_locks() -> &'static (Mutex<std::collections::HashSet<PathBuf>>, Condvar) {
    static OWN: std::sync::OnceLock<(Mutex<std::collections::HashSet<PathBuf>>, Condvar)> =
        std::sync::OnceLock::new();
    OWN.get_or_init(Default::default)
}

/// A link dir's exclusive lock (`link.lock`), so two processes on one data
/// dir never fight over the relay socket and the LAN port. The OS drops it
/// if the process dies.
pub(crate) struct DirLock {
    file: Option<std::fs::File>,
    key: PathBuf,
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let (set, cv) = own_locks();
        let mut own = lock(set);
        // Closed (so unlocked) before a waiter can look again.
        drop(self.file.take());
        own.remove(&self.key);
        cv.notify_all();
    }
}

/// Take `dir`'s lock. Held by another process: fails at once with
/// [`DIR_IN_USE`]. Held by a server of this process that is stopping:
/// waits for it a little.
fn lock_dir(dir: &std::path::Path) -> io::Result<DirLock> {
    let key = dunce_key(dir);
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("link.lock"))?;
    let end = Instant::now() + OWN_STOP_WAIT;
    let (set, cv) = own_locks();
    loop {
        // Checked before trying, under the registry's lock, so a release
        // between the two can't be missed.
        let own = lock(set);
        match f.try_lock() {
            Ok(()) => {
                drop(own);
                lock(set).insert(key.clone());
                return Ok(DirLock { file: Some(f), key });
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                let left = end.saturating_duration_since(Instant::now());
                if !own.contains(&key) {
                    return Err(io::Error::new(io::ErrorKind::ResourceBusy, DIR_IN_USE));
                }
                if left.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::ResourceBusy,
                        "sai link is still stopping; try again in a moment",
                    ));
                }
                let _ = cv
                    .wait_timeout(own, left.min(Duration::from_millis(50)))
                    .unwrap_or_else(|p| p.into_inner());
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// `dir` as the registry keys it.
fn dunce_key(dir: &std::path::Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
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
        let dir_lock = lock_dir(&dir)?;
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
            live: AtomicUsize::new(0),
            preauth: Mutex::default(),
            upgrades: AtomicUsize::new(0),
            stopper: Stopper::default(),
            threads: Mutex::default(),
            lan_port,
            advert: Mutex::new(None),
            dir_lock: Mutex::new(Some(dir_lock)),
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
        let me = inner.clone();
        inner.spawn("link-sweep", move || {
            while !me.stopper.sleep(SWEEP_EVERY) {
                me.resume.sweep();
            }
        });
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

    /// Open a pairing: `on_code` gets the typed code and the QR text, from
    /// another thread once the relay has issued the code (or at once without
    /// a relay). If the relay's pairing room can't be opened the code is made
    /// locally, and then only works over the LAN. The QR and the code race; the first device to arrive
    /// wins and the other is refused. On success the owner is asked
    /// (`Host::approve_pairing`), the pairing is stored, and
    /// `Host::peers_changed` is called. Valid for 10 minutes.
    pub fn begin_pairing(
        &self,
        on_code: impl FnOnce(PairingOffer) + Send + 'static,
    ) -> io::Result<()> {
        self.begin_pairing_with(on_code, |_| {})
    }

    /// [`begin_pairing`](Self::begin_pairing) that also reports how it ended:
    /// the stored pairing, or why it failed (denied, wrong code, expired,
    /// cancelled).
    pub fn begin_pairing_with(
        &self,
        on_code: impl FnOnce(PairingOffer) + Send + 'static,
        on_result: impl FnOnce(Result<Pairing, String>) + Send + 'static,
    ) -> io::Result<()> {
        pairing::begin(&self.inner, Box::new(on_code), Box::new(on_result))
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
        let (tx, rx) = std::sync::mpsc::channel();
        let entry = Entry::Code {
            code: code.to_string(),
            pc: None,
            done: Some(tx),
        };
        let me = self.inner.clone();
        if !self.inner.spawn("link-pair", move || {
            me.handle_conn(wire, Path::Relay, entry)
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

    /// Connections waiting in the pre-auth gate.
    #[cfg(test)]
    pub(crate) fn preauth_len(&self) -> usize {
        lock(&self.inner.preauth).len()
    }

    /// Remove a pairing and drop its live connections at once.
    pub fn revoke(&self, public: &[u8; 32]) -> io::Result<bool> {
        self.inner.revoke(public)
    }

    /// Paired devices, as stored.
    pub fn pairings(&self) -> Vec<Pairing> {
        lock(&self.inner.store).list().to_vec()
    }

    /// Change a stored pairing (say, its permissions). False when there is
    /// none with that key.
    pub fn update_pairing(
        &self,
        public: &[u8; 32],
        f: impl FnOnce(&mut Pairing),
    ) -> io::Result<bool> {
        let changed = lock(&self.inner.store).update(public, f)?;
        if changed {
            self.inner.host.peers_changed();
        }
        Ok(changed)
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

    /// Enter the pre-auth gate, dropping the oldest waiting connection when
    /// it's full.
    fn admit(self: &Arc<Self>, conn: u64, ctl: &Arc<ConnCtl>) -> Admission {
        let mut q = lock(&self.preauth);
        while q.len() >= MAX_PREAUTH {
            if let Some((_, old)) = q.pop_front() {
                old.kill();
            }
        }
        q.push_back((conn, ctl.clone()));
        Admission {
            inner: self.clone(),
            conn,
            live: AtomicBool::new(false),
        }
    }

    fn leave_preauth(&self, conn: u64) {
        lock(&self.preauth).retain(|(c, _)| *c != conn);
    }

    pub(crate) fn stopped(&self) -> bool {
        self.stopper.is_stopped()
    }

    /// A new connection gets its own thread.
    fn accept(self: &Arc<Self>, wire: Box<dyn Wire>, path: Path) {
        let me = self.clone();
        self.spawn("link-conn", move || me.handle_conn(wire, path, Entry::Any));
    }

    fn lan_loop(self: Arc<Self>, l: lan::Listener) {
        loop {
            let r = l.accept();
            if self.stopped() {
                break;
            }
            match r {
                Ok(p) => {
                    // Too many upgrades in flight: the TCP connection is
                    // just dropped.
                    let taken = self
                        .upgrades
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                            (n < MAX_UPGRADES).then_some(n + 1)
                        })
                        .is_ok();
                    if !taken {
                        continue;
                    }
                    let guard = Upgrade(self.clone());
                    let me = self.clone();
                    self.spawn("link-lan-conn", move || {
                        let w = p.upgrade(lan::UPGRADE_DEADLINE);
                        drop(guard);
                        if let Ok(w) = w {
                            me.handle_conn(w, Path::Lan, Entry::Any);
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
                            // Refused proof, or another host for this
                            // desktop took over: retrying fast can't help.
                            refused = matches!(
                                e.kind(),
                                io::ErrorKind::PermissionDenied | io::ErrorKind::AddrInUse
                            );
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
    pub(crate) fn handle_conn(self: &Arc<Self>, wire: Box<dyn Wire>, path: Path, entry: Entry) {
        let conn = self.next_conn.fetch_add(1, Ordering::SeqCst) + 1;
        let ctl = ConnCtl::new(Some(Instant::now() + self.opts.preauth));
        let adm = self.admit(conn, &ctl);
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
        self.dispatch(w, conn, path, &ctl, &adm, entry);
        drop(adm);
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
        adm: &Admission,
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
                self.serve_ik(w, conn, path, ctl, adm);
            }
            (pairing::MODE_QR, Entry::Any) => {
                pairing::accept_qr(self, w, rest, conn, path, ctl, adm);
            }
            // Typed codes come only over the LAN or through the relay's
            // pairing room, never the relay host route (section 4.1).
            (pairing::MODE_CODE, Entry::Any) if path == Path::Lan => {
                w.push_back(rest);
                pairing::accept_code(self, w, conn, path, ctl, adm);
            }
            (pairing::MODE_CODE, entry @ Entry::Code { .. }) => {
                w.push_back(rest);
                pairing::run_code(self, w, entry, conn, path, ctl, adm);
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
    /// Until the connection is live, closing it tells the device why with
    /// a refusal frame (section 3).
    fn serve_ik(
        self: &Arc<Self>,
        w: ConnWire,
        conn: u64,
        path: Path,
        ctl: &Arc<ConnCtl>,
        adm: &Admission,
    ) {
        let reason = Arc::new(AtomicU8::new(0));
        let w = Refusing {
            inner: w,
            reason: reason.clone(),
            srv: self.clone(),
            done: false,
        };
        let known = |k: &[u8; 32]| {
            let ok = lock(&self.store).find(k).is_some();
            if !ok {
                reason.store(pairing::REFUSED_NOT_PAIRED, Ordering::SeqCst);
            }
            ok
        };
        let Ok((mut ch, remote)) = noise::connect_responder(Box::new(w), &self.id, &known) else {
            return;
        };
        // A known key: out of the pre-auth gate. At the live cap the
        // connection is refused as busy.
        if !adm.promote(ctl) {
            reason.store(pairing::REFUSED_BUSY, Ordering::SeqCst);
            ch.close();
            return;
        }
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
            reason.store(pairing::REFUSED_NOT_PAIRED, Ordering::SeqCst);
            ch.close();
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
            reason.store(Refusing::DISARMED, Ordering::SeqCst);
            session::refuse_version(&mut ch, &version_text(e));
            return;
        }
        if self.go_live(&peer, path, ctl) {
            reason.store(Refusing::DISARMED, Ordering::SeqCst);
            session::serve(self, ch, peer, ctl.clone());
        } else {
            reason.store(pairing::REFUSED_NOT_PAIRED, Ordering::SeqCst);
            ch.close();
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
        drop(lock(&self.dir_lock).take());
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
