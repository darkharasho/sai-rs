//! Test support shared by the server and client tests: a `MockHost` and a
//! few helpers. Hermetic: no relay, no mDNS.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::server::{
    EventSink, Host, HostInfo, LinkServer, PairingRequest, Peer, ServerOptions, SubGuard,
};
use crate::{Identity, Pairing, PairingStore, PeerKind};

/// Generous upper bound for anything a test waits on.
pub const T: Duration = Duration::from_secs(15);

/// A `Host` that records calls. Ops: `echo` returns its args. Topic `count`
/// sends a snapshot `{"n":-1}` on subscribe; `push` sends `{"n":i}`.
pub struct MockHost {
    pub approve: Mutex<bool>,
    /// When set, `approve_pairing` waits for the answer here instead.
    pub gate: Mutex<Option<mpsc::Receiver<bool>>>,
    pub requests: Mutex<Vec<PairingRequest>>,
    pub approvals: mpsc::Sender<PairingRequest>,
    pub peers_changed: AtomicU64,
    sinks: Mutex<HashMap<u64, (String, EventSink)>>,
    next: AtomicU64,
    pub subscribes: AtomicU64,
}

impl MockHost {
    pub fn new(approve: bool) -> (Arc<MockHost>, mpsc::Receiver<PairingRequest>) {
        let (tx, rx) = mpsc::channel();
        let h = Arc::new(MockHost {
            approve: Mutex::new(approve),
            gate: Mutex::default(),
            requests: Mutex::default(),
            approvals: tx,
            peers_changed: AtomicU64::new(0),
            sinks: Mutex::default(),
            next: AtomicU64::new(0),
            subscribes: AtomicU64::new(0),
        });
        (h, rx)
    }

    /// Push `{"n":n}` to every live `count` subscription.
    pub fn push(&self, n: i64) {
        let sinks: Vec<EventSink> = self
            .sinks
            .lock()
            .unwrap()
            .values()
            .filter(|(t, _)| t == "count")
            .map(|(_, s)| s.clone())
            .collect();
        for s in sinks {
            s.send(json!({ "n": n }));
        }
    }

    pub fn live_sinks(&self) -> usize {
        self.sinks.lock().unwrap().len()
    }
}

struct Unsub(Arc<MockHost>, u64);

impl Drop for Unsub {
    fn drop(&mut self) {
        self.0.sinks.lock().unwrap().remove(&self.1);
    }
}

/// `Host` for `Arc<MockHost>` via a thin wrapper, so the guard can hold the
/// host.
pub struct MockRef(pub Arc<MockHost>);

impl Host for MockRef {
    fn info(&self) -> HostInfo {
        HostInfo {
            name: "workstation".into(),
            os: "linux".into(),
            app_version: "0.0.0-test".into(),
            features: vec!["chat".into()],
        }
    }

    fn request(&self, _peer: &Peer, op: &str, args: Value) -> Result<Value, String> {
        match op {
            "echo" => Ok(args),
            _ => Err(format!("unknown op {op}")),
        }
    }

    fn subscribe(
        &self,
        _peer: &Peer,
        topic: &str,
        _args: Value,
        sink: EventSink,
    ) -> Result<SubGuard, String> {
        if topic != "count" {
            return Err(format!("unknown topic {topic}"));
        }
        self.0.subscribes.fetch_add(1, Ordering::SeqCst);
        let id = self.0.next.fetch_add(1, Ordering::SeqCst);
        sink.snapshot(json!({ "n": -1 }));
        self.0
            .sinks
            .lock()
            .unwrap()
            .insert(id, (topic.to_string(), sink));
        Ok(Box::new(Unsub(self.0.clone(), id)))
    }

    fn approve_pairing(&self, req: PairingRequest) -> bool {
        self.0.requests.lock().unwrap().push(req.clone());
        let _ = self.0.approvals.send(req);
        let gate = self.0.gate.lock().unwrap().take();
        match gate {
            Some(rx) => rx.recv().unwrap_or(false),
            None => *self.0.approve.lock().unwrap(),
        }
    }

    fn peers_changed(&self) {
        self.0.peers_changed.fetch_add(1, Ordering::SeqCst);
    }
}

/// Server options for tests: LAN listener on loopback, no mDNS, no relay.
pub fn opts() -> ServerOptions {
    ServerOptions {
        relay_url: None,
        lan: true,
        mdns: false,
        ..ServerOptions::default()
    }
}

pub fn server(dir: &Path, host: &Arc<MockHost>) -> LinkServer {
    LinkServer::start_with(dir.to_path_buf(), Arc::new(MockRef(host.clone())), opts()).unwrap()
}

/// Pre-pair a device identity in `desktop_dir` directly through the store
/// and return the device-side pairing of the desktop (LAN hint set, relay
/// pointed at a closed port so tests never leave the machine).
pub fn pre_pair(srv: &LinkServer, desktop_dir: &Path, device_dir: &Path) -> Pairing {
    let dev = Identity::load_or_create(device_dir).unwrap();
    let mut s = PairingStore::load(desktop_dir).unwrap();
    s.add(Pairing {
        name: "phone".into(),
        public: dev.public,
        kind: PeerKind::Phone,
        added: 1,
        last_seen: None,
        relay: None,
        lan_addr: None,
        may_open_workspaces: false,
        may_start_agent_chats: false,
    })
    .unwrap();
    srv.reload_pairings().unwrap();
    desktop_pairing(srv)
}

/// The device's view of `srv`.
pub fn desktop_pairing(srv: &LinkServer) -> Pairing {
    Pairing {
        name: "workstation".into(),
        public: srv.public_key(),
        kind: PeerKind::Desktop,
        added: 1,
        last_seen: None,
        relay: Some("ws://127.0.0.1:1".into()),
        lan_addr: Some(format!("127.0.0.1:{}", srv.lan_port().unwrap())),
        may_open_workspaces: false,
        may_start_agent_chats: false,
    }
}

/// Poll `f` until it is true or `T` passes.
pub fn eventually(mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + T;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    f()
}

/// Next item from an async-channel receiver, waiting up to `t`.
pub fn next<V>(rx: &async_channel::Receiver<V>, t: Duration) -> Option<V> {
    let end = Instant::now() + t;
    loop {
        match rx.try_recv() {
            Ok(v) => return Some(v),
            Err(async_channel::TryRecvError::Closed) => return None,
            Err(async_channel::TryRecvError::Empty) => {}
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
