//! Against an in-process `LinkServer` on LAN loopback: no relay, no mDNS.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use sai_link::{
    EventSink, Host, HostInfo, Identity, LinkServer, PairingOffer, PairingRequest, PairingStore,
    Peer, ServerOptions, SubGuard,
};

use crate::api::*;

const T: Duration = Duration::from_secs(15);

/// Ops: `echo` returns its args. Topic `count`: snapshot `{"n":-1}`, then
/// whatever `push` sends.
#[derive(Default)]
struct MockHost {
    sinks: Mutex<HashMap<u64, EventSink>>,
    next: AtomicU64,
    /// When set, `approve_pairing` reports on `.0` and waits for `.1`.
    gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<bool>)>>,
}

impl MockHost {
    fn push(&self, n: i64) {
        let sinks: Vec<EventSink> = self.sinks.lock().unwrap().values().cloned().collect();
        for s in sinks {
            s.send(json!({ "n": n }));
        }
    }

    fn live(&self) -> usize {
        self.sinks.lock().unwrap().len()
    }
}

struct Unsub(Arc<MockHost>, u64);

impl Drop for Unsub {
    fn drop(&mut self) {
        self.0.sinks.lock().unwrap().remove(&self.1);
    }
}

struct MockRef(Arc<MockHost>);

impl Host for MockRef {
    fn info(&self) -> HostInfo {
        HostInfo {
            name: "workstation".into(),
            os: "linux".into(),
            app_version: "0.0.0-test".into(),
            features: vec!["chat".into(), "files".into()],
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
        let id = self.0.next.fetch_add(1, Ordering::SeqCst);
        sink.snapshot(json!({ "n": -1 }));
        self.0.sinks.lock().unwrap().insert(id, sink);
        Ok(Box::new(Unsub(self.0.clone(), id)))
    }

    fn approve_pairing(&self, _req: PairingRequest) -> bool {
        let gate = self.0.gate.lock().unwrap().take();
        match gate {
            Some((asked, allow)) => {
                let _ = asked.send(());
                allow.recv().unwrap_or(false)
            }
            None => true,
        }
    }

    fn peers_changed(&self) {}
}

fn server(dir: &std::path::Path) -> (LinkServer, Arc<MockHost>) {
    let host = Arc::new(MockHost::default());
    let opts = ServerOptions {
        relay_url: None,
        lan: true,
        mdns: false,
        ..ServerOptions::default()
    };
    let srv =
        LinkServer::start_with(dir.to_path_buf(), Arc::new(MockRef(host.clone())), opts).unwrap();
    (srv, host)
}

fn offer(srv: &LinkServer) -> PairingOffer {
    let (tx, rx) = mpsc::channel();
    srv.begin_pairing(move |o| tx.send(o).unwrap()).unwrap();
    rx.recv_timeout(T).unwrap()
}

fn loopback(srv: &LinkServer) -> String {
    format!("127.0.0.1:{}", srv.lan_port().unwrap())
}

fn device(dir: &std::path::Path) -> Device {
    Device {
        private: new_identity(),
        dir: dir.to_string_lossy().into_owned(),
        app_version: "1.0.0-test".into(),
    }
}

/// Point every stored pairing's relay at a closed port, so connects never
/// leave the machine.
fn no_relay(dir: &std::path::Path) {
    let mut s = PairingStore::load(dir).unwrap();
    for mut p in s.list().to_vec() {
        p.relay = Some("ws://127.0.0.1:1".into());
        s.add(p).unwrap();
    }
}

fn eventually(mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + T;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    f()
}

#[test]
fn identity_from_private_matches_public() {
    let tmp = tempfile::tempdir().unwrap();
    let disk = Identity::load_or_create(tmp.path()).unwrap();
    let id = Identity::from_private(&disk.private);
    assert_eq!(id.public, disk.public);
    assert_eq!(id.private, disk.private);
    assert_eq!(
        public_of(disk.private.to_vec()).unwrap(),
        disk.public.to_vec()
    );

    let a = new_identity();
    assert_eq!(a.len(), 32);
    assert_ne!(a, new_identity());
    let pa = public_of(a.clone()).unwrap();
    assert_eq!(pa.len(), 32);
    assert_eq!(pa, public_of(a).unwrap());
    assert!(public_of(vec![1; 31]).is_err());
}

#[test]
fn kind_strings_map_to_peer_kinds() {
    use sai_link::PeerKind;
    assert_eq!(parse_kind("phone").unwrap(), PeerKind::Phone);
    assert_eq!(parse_kind("tablet").unwrap(), PeerKind::Tablet);
    assert_eq!(parse_kind("desktop").unwrap(), PeerKind::Desktop);
    assert!(parse_kind("watch").is_err());
    assert!(parse_kind("Phone").is_err());
}

#[test]
fn a_bad_private_key_is_an_error_not_a_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = Device {
        private: vec![7; 16],
        dir: tmp.path().to_string_lossy().into_owned(),
        app_version: String::new(),
    };
    assert!(connect(dev.clone(), "x".into(), None).is_err());
    assert!(
        pair_code(
            dev,
            "ws://127.0.0.1:1".into(),
            "123".into(),
            "p".into(),
            "phone".into()
        )
        .is_err()
    );
    assert!(!tmp.path().join("identity.key").exists());
}

#[test]
fn pair_code_then_connect_roundtrip() {
    let (desk, phone) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (srv, host) = server(desk.path());
    let dev = device(phone.path());
    let code = offer(&srv).code;
    let wire = sai_link::lan::dial(loopback(&srv).parse().unwrap(), T).unwrap();
    let attempt = pair_code_over(&dev, wire, &code, "Pixel", "phone").unwrap();
    assert_eq!(attempt.sas().len(), 6, "{}", attempt.sas());
    let info = attempt.matches().unwrap();
    let did = srv.desktop_id().0;
    assert_eq!(info.desktop_id, did);
    assert_eq!(info.name, "workstation");
    assert_eq!(public_b64_bytes(&info.public_b64), srv.public_key());
    // A second answer is an error, not a hang.
    assert!(attempt.matches().is_err());
    // The desktop stored the phone under its key.
    let me = public_of(dev.private.clone()).unwrap();
    let stored = srv.pairings();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].public.to_vec(), me);
    assert_eq!(stored[0].name, "Pixel");
    assert_eq!(stored[0].kind, sai_link::PeerKind::Phone);
    // The key never went to a file on the phone.
    assert!(!phone.path().join("identity.key").exists());

    let list = pairings(dev.clone()).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].desktop_id, did);

    no_relay(phone.path());
    // Paired under a name the computer has since changed.
    sai_link::PairingStore::load(phone.path())
        .unwrap()
        .update(&srv.public_key(), |p| p.name = "old name".into())
        .unwrap();
    let link = connect(dev.clone(), did.clone(), Some(loopback(&srv))).unwrap();
    assert_eq!(link.path(), "lan");
    assert!(!link.is_refused());
    let named = pairings(dev.clone()).unwrap();
    assert_eq!(named[0].name, "workstation");
    // What the desktop's hello said, for the app to hide what it lacks.
    assert_eq!(
        link.host_info(),
        crate::api::HostInfo {
            name: "workstation".into(),
            app_version: "0.0.0-test".into(),
            features: vec!["chat".into(), "files".into()],
        }
    );
    let echoed = link
        .request("echo".into(), r#"{"x":1}"#.into(), 5000)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&echoed).unwrap(),
        json!({"x": 1})
    );
    assert_eq!(
        link.request("echo".into(), String::new(), 5000).unwrap(),
        "null"
    );
    assert!(link.request("nope".into(), "{}".into(), 5000).is_err());
    assert!(link.request("echo".into(), "{".into(), 5000).is_err());

    let (tx, rx) = mpsc::channel();
    link.subscribe_with("count".into(), "{}".into(), move |e| tx.send(e).is_ok())
        .unwrap();
    assert_eq!(
        rx.recv_timeout(T).unwrap(),
        LinkEvent::Snapshot(r#"{"n":-1}"#.into())
    );
    assert!(eventually(|| host.live() == 1));
    host.push(1);
    assert_eq!(
        rx.recv_timeout(T).unwrap(),
        LinkEvent::Event(r#"{"n":1}"#.into())
    );
    // Subscribing to the topic again replaces it: the old stream ends.
    let (tx2, rx2) = mpsc::channel();
    link.subscribe_with("count".into(), "{}".into(), move |e| tx2.send(e).is_ok())
        .unwrap();
    assert_eq!(rx.recv_timeout(T).unwrap(), LinkEvent::Lost);
    assert!(matches!(
        rx2.recv_timeout(T).unwrap(),
        LinkEvent::Snapshot(_)
    ));
    assert!(eventually(|| host.live() == 1));
    assert_eq!(link.sub_count(), 1);
    // Unsubscribing ends the desktop's subscription and the stream, and
    // nothing more arrives.
    link.unsubscribe("count".into());
    assert_eq!(rx2.recv_timeout(T).unwrap(), LinkEvent::Lost);
    assert!(eventually(|| host.live() == 0));
    host.push(2);
    assert!(rx2.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(link.sub_count(), 0);

    // Closing reports Lost to live subscriptions.
    let (tx, rx) = mpsc::channel();
    link.subscribe_with("count".into(), String::new(), move |e| tx.send(e).is_ok())
        .unwrap();
    assert!(matches!(
        rx.recv_timeout(T).unwrap(),
        LinkEvent::Snapshot(_)
    ));
    link.close();
    assert_eq!(rx.recv_timeout(T).unwrap(), LinkEvent::Lost);
    // A lost subscription's entry goes away with it.
    assert!(eventually(|| link.sub_count() == 0));
    assert!(link.request("echo".into(), "1".into(), 1000).is_err());
    assert!(eventually(|| srv.peers().is_empty()));

    // Dropping a Link (Dart GC) closes it too.
    let link = connect(dev.clone(), did.clone(), Some(loopback(&srv))).unwrap();
    assert!(eventually(|| srv.peers().len() == 1));
    drop(link);
    assert!(eventually(|| srv.peers().is_empty()));

    forget(dev.clone(), did.clone()).unwrap();
    assert!(pairings(dev.clone()).unwrap().is_empty());
    assert!(connect(dev, did, Some(loopback(&srv))).is_err());
    srv.stop();
}

#[test]
fn pair_qr_with_a_lan_hint() {
    let (desk, phone) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (srv, _host) = server(desk.path());
    let dev = device(phone.path());
    let qr = offer(&srv).qr;
    let attempt = pair_qr(
        dev.clone(),
        qr,
        "iPad".into(),
        "tablet".into(),
        Some(loopback(&srv)),
    )
    .unwrap();
    assert_eq!(attempt.sas().len(), 6);
    let info = attempt.matches().unwrap();
    assert_eq!(info.desktop_id, srv.desktop_id().0);
    assert_eq!(srv.pairings()[0].kind, sai_link::PeerKind::Tablet);
    assert_eq!(pairings(dev).unwrap().len(), 1);
    srv.stop();
}

#[test]
fn cancelled_attempt_stores_nothing() {
    let (desk, phone) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (srv, _host) = server(desk.path());
    let dev = device(phone.path());
    let code = offer(&srv).code;
    let wire = sai_link::lan::dial(loopback(&srv).parse().unwrap(), T).unwrap();
    let attempt = pair_code_over(&dev, wire, &code, "Pixel", "phone").unwrap();
    attempt.cancel();
    assert!(attempt.matches().is_err());
    assert!(pairings(dev).unwrap().is_empty());
    srv.stop();
}

#[test]
fn bad_kind_fails_before_any_io() {
    let phone = tempfile::tempdir().unwrap();
    let dev = device(phone.path());
    let e = pair_code(
        dev,
        "ws://127.0.0.1:1".into(),
        "123456789".into(),
        "p".into(),
        "watch".into(),
    );
    assert!(e.is_err());
}

fn public_b64_bytes(s: &str) -> [u8; 32] {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .unwrap()
        .try_into()
        .unwrap()
}

/// Pair `dev` with `srv` over the LAN, relay pointed at `relay`.
fn paired(srv: &LinkServer, dev: &Device, relay: &str) -> String {
    let code = offer(srv).code;
    let wire = sai_link::lan::dial(loopback(srv).parse().unwrap(), T).unwrap();
    pair_code_over(dev, wire, &code, "Pixel", "phone")
        .unwrap()
        .matches()
        .unwrap();
    let dir = std::path::Path::new(&dev.dir);
    let mut s = PairingStore::load(dir).unwrap();
    for mut p in s.list().to_vec() {
        p.relay = Some(relay.into());
        s.add(p).unwrap();
    }
    srv.desktop_id().0
}

#[test]
fn dropping_a_reconnecting_link_returns_at_once() {
    let (desk, phone) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (srv, _host) = server(desk.path());
    let dev = device(phone.path());
    // A "relay" that accepts TCP and never answers: a reconnect attempt
    // hangs on it for the whole dial timeout.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = format!("ws://{}", silent.local_addr().unwrap());
    let did = paired(&srv, &dev, &relay);
    let link = connect(dev, did, Some(loopback(&srv))).unwrap();
    assert_eq!(link.path(), "lan");
    srv.stop();
    // Past the first backoff: the I/O thread is now stuck dialing.
    std::thread::sleep(Duration::from_millis(900));
    let start = Instant::now();
    drop(link);
    let took = start.elapsed();
    assert!(took < Duration::from_millis(100), "{took:?}");
}

#[test]
fn cancel_while_waiting_for_allow_stores_nothing() {
    let (desk, phone) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (srv, host) = server(desk.path());
    let (asked_tx, asked) = mpsc::channel();
    let (allow, allow_rx) = mpsc::channel();
    *host.gate.lock().unwrap() = Some((asked_tx, allow_rx));
    let dev = device(phone.path());
    let (otx, orx) = mpsc::channel();
    let (rtx, result) = mpsc::channel();
    srv.begin_pairing_with(
        move |o| otx.send(o).unwrap(),
        move |r| {
            let _ = rtx.send(r);
        },
    )
    .unwrap();
    let code = orx.recv_timeout(T).unwrap().code;
    let wire = sai_link::lan::dial(loopback(&srv).parse().unwrap(), T).unwrap();
    let attempt = Arc::new(pair_code_over(&dev, wire, &code, "Pixel", "phone").unwrap());
    asked.recv_timeout(T).unwrap();
    let a = attempt.clone();
    let waiting = std::thread::spawn(move || a.matches());
    // pair_confirm is out; the owner hasn't answered.
    std::thread::sleep(Duration::from_millis(200));
    let start = Instant::now();
    attempt.cancel();
    assert_eq!(kind_of(waiting.join().unwrap().err().unwrap()), "cancelled");
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    // The owner allows after all: too late, nothing is stored anywhere.
    allow.send(true).unwrap();
    assert!(result.recv_timeout(T).unwrap().is_err());
    assert!(srv.pairings().is_empty());
    assert!(pairings(dev).unwrap().is_empty());
    srv.stop();
}

/// The `[kind]` prefix of an error.
fn kind_of(e: anyhow::Error) -> String {
    let s = e.to_string();
    assert!(s.starts_with('['), "no kind: {s}");
    s[1..s.find(']').unwrap()].to_string()
}

#[test]
fn errors_carry_stable_kinds() {
    let (desk, phone) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let dev = device(phone.path());
    let closed = "ws://127.0.0.1:1".to_string();
    let code = |c: &str| {
        pair_code(
            dev.clone(),
            closed.clone(),
            c.into(),
            "p".into(),
            "phone".into(),
        )
    };
    assert_eq!(kind_of(code("123").err().unwrap()), "bad_code");
    assert_eq!(kind_of(code("123456789").err().unwrap()), "network");
    let qr = pair_qr(dev.clone(), "nope".into(), "p".into(), "phone".into(), None);
    assert_eq!(kind_of(qr.err().unwrap()), "bad_code");
    let bad_key = Device {
        private: vec![1; 3],
        dir: dev.dir.clone(),
        app_version: String::new(),
    };
    assert_eq!(
        kind_of(connect(bad_key, "x".into(), None).err().unwrap()),
        "invalid"
    );
    assert_eq!(
        kind_of(connect(dev.clone(), "x".into(), None).err().unwrap()),
        "not_paired"
    );

    // A wrong code: the desktop never allows it.
    let (srv, _host) = server(desk.path());
    let good = offer(&srv).code;
    let wrong: String = good
        .chars()
        .map(|c| if c == '9' { '0' } else { '9' })
        .collect();
    let wire = sai_link::lan::dial(loopback(&srv).parse().unwrap(), T).unwrap();
    let e = match pair_code_over(&dev, wire, &wrong, "Pixel", "phone") {
        Ok(a) => a.matches().err().unwrap(),
        Err(e) => e,
    };
    assert_eq!(kind_of(e), "refused");

    // Cancelled before matches.
    let code = offer(&srv).code;
    let wire = sai_link::lan::dial(loopback(&srv).parse().unwrap(), T).unwrap();
    let a = pair_code_over(&dev, wire, &code, "Pixel", "phone").unwrap();
    a.cancel();
    assert_eq!(kind_of(a.matches().err().unwrap()), "cancelled");

    // Paired: a desktop answer is `failed`; a closed link is `offline`.
    let did = paired(&srv, &dev, &closed);
    let link = connect(dev.clone(), did.clone(), Some(loopback(&srv))).unwrap();
    assert!(link.is_connected());
    let e = link
        .request("nope".into(), "{}".into(), 5000)
        .err()
        .unwrap();
    assert_eq!(kind_of(e), "failed");
    let e = link.request("echo".into(), "{".into(), 5000).err().unwrap();
    assert_eq!(kind_of(e), "invalid");
    link.close();
    assert!(!link.is_connected());
    let e = link.request("echo".into(), "1".into(), 1000).err().unwrap();
    assert_eq!(kind_of(e), "offline");
    srv.stop();
    // The desktop is gone: connecting is `offline`, not `not_paired`.
    let e = connect(dev, did, Some(loopback(&srv))).err().unwrap();
    assert_eq!(kind_of(e), "offline");
}
