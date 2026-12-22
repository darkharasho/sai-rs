use std::io;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::pairing::{ModeWire, pair_with_code_over, pair_with_qr_over, parse_qr};
use crate::proto::Msg;
use crate::testkit::*;
use crate::{Identity, LinkClient, PairingStore, PeerKind, lan, mem_pair, noise, pake};

fn lan_wire(srv: &LinkServer) -> Box<dyn Wire> {
    let addr = format!("127.0.0.1:{}", srv.lan_port().unwrap());
    lan::dial(addr.parse().unwrap(), T).unwrap()
}

fn offer(srv: &LinkServer) -> (PairingOffer, mpsc::Receiver<Result<Pairing, String>>) {
    let (otx, orx) = mpsc::channel();
    let (rtx, rrx) = mpsc::channel();
    srv.begin_pairing_with(
        move |o| otx.send(o).unwrap(),
        move |r| {
            let _ = rtx.send(r);
        },
    )
    .unwrap();
    (orx.recv_timeout(T).unwrap(), rrx)
}

fn send(ch: &mut crate::SecureChannel, m: &Msg) {
    ch.send(&serde_json::to_vec(m).unwrap()).unwrap();
}

fn recv(ch: &mut crate::SecureChannel) -> io::Result<Msg> {
    let b = ch.recv(Some(T))?.expect("timed out");
    Ok(serde_json::from_slice(&b).unwrap())
}

fn hello(version: u32, min_version: u32, kind: Option<&str>) -> Msg {
    Msg::Hello {
        version,
        min_version,
        name: "raw".into(),
        os: "linux".into(),
        app_version: "0".into(),
        features: vec![],
        kind: kind.map(str::to_string),
    }
}

#[test]
fn pair_with_code_then_ik_connect() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (offer, result) = offer(&srv);
    assert_eq!(offer.code.len(), 9);
    let (p, sas, confirm) = pair_with_code_over(
        lan_wire(&srv),
        dev.path(),
        &offer.code,
        "Pixel",
        PeerKind::Phone,
    )
    .unwrap();
    assert_eq!(p.public, srv.public_key());
    // The desktop owner is asked with the same SAS the device shows.
    let req = approvals.recv_timeout(T).unwrap();
    assert_eq!(req.sas, sas);
    assert_eq!(req.name, "Pixel");
    assert_eq!(req.kind, PeerKind::Phone);
    let p = confirm.matches().unwrap();
    assert_eq!(p.name, "workstation");
    assert_eq!(p.public, srv.public_key());
    let stored = result.recv_timeout(T).unwrap().unwrap();
    let dev_id = Identity::load_or_create(dev.path()).unwrap();
    assert_eq!(stored.public, dev_id.public);
    let s = PairingStore::load(desk.path()).unwrap();
    assert_eq!(s.list().len(), 1);
    assert_eq!(s.list()[0].name, "Pixel");
    // The device kept the desktop.
    let d = PairingStore::load(dev.path()).unwrap();
    assert_eq!(d.find(&srv.public_key()).unwrap().name, "workstation");
    assert!(host.peers_changed.load(Ordering::SeqCst) >= 1);

    let mut dp = desktop_pairing(&srv);
    dp.name = p.name;
    let c = LinkClient::connect(dev.path().to_path_buf(), dp).unwrap();
    assert_eq!(c.path(), Path::Lan);
    assert_eq!(
        c.request("echo", json!({"x": 1}), T).unwrap(),
        json!({"x": 1})
    );
    assert!(c.request("nope", json!(null), T).is_err());
    assert!(eventually(|| srv.peers().iter().any(|(p, path)| p.public
        == dev_id.public
        && *path == Path::Lan)));
    c.close();
    srv.stop();
}

#[test]
fn denied_pairing_stores_nothing() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(false);
    let srv = server(desk.path(), &host);
    let (a, b) = mem_pair();
    std::thread::scope(|s| {
        let t = s.spawn(|| srv.pair_over(Box::new(a), "482913557"));
        let (_p, _sas, confirm) = pair_with_code_over(
            Box::new(b),
            dev.path(),
            "482 913 557",
            "Pixel",
            PeerKind::Phone,
        )
        .unwrap();
        assert!(confirm.matches().is_err());
        assert!(t.join().unwrap().is_err());
    });
    assert!(PairingStore::load(desk.path()).unwrap().list().is_empty());
    assert!(PairingStore::load(dev.path()).unwrap().list().is_empty());
    assert_eq!(host.requests.lock().unwrap().len(), 1);
    srv.stop();
}

#[test]
fn wrong_code_stores_nothing_and_never_asks() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (offer, result) = offer(&srv);
    let wrong = if offer.code == "000000000" {
        "000000001"
    } else {
        "000000000"
    };
    let r = pair_with_code_over(lan_wire(&srv), dev.path(), wrong, "Pixel", PeerKind::Phone);
    if let Ok((_, _, confirm)) = r {
        assert!(confirm.matches().is_err());
    }
    assert!(result.recv_timeout(T).unwrap().is_err());
    assert!(host.requests.lock().unwrap().is_empty());
    assert!(PairingStore::load(desk.path()).unwrap().list().is_empty());
    srv.stop();
}

#[test]
fn typed_code_is_normalised_before_any_io() {
    let dev = tempfile::tempdir().unwrap();
    for bad in ["12345678", "1234567890", "abc", ""] {
        let (a, _b) = mem_pair();
        let e = pair_with_code_over(Box::new(a), dev.path(), bad, "x", PeerKind::Phone)
            .err()
            .unwrap();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{bad}");
        assert!(e.to_string().contains("That code didn't work"));
    }
    // Relay variant: no network either (the relay URL is unroutable).
    let e = crate::pair_with_code(
        dev.path(),
        "ws://127.0.0.1:1",
        "12-34",
        "x",
        PeerKind::Phone,
    )
    .err()
    .unwrap();
    assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn qr_pairing_wins_and_code_is_then_refused() {
    let (desk, dev, dev2) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (offer, result) = offer(&srv);
    let q = parse_qr(&offer.qr).unwrap();
    assert_eq!(q.public, srv.public_key());
    assert!(offer.qr.starts_with(&format!(
        "sai-link:1?id={}&pk=",
        DesktopId::of(&srv.public_key()).0
    )));
    assert!(offer.qr.contains("&r="));
    let (_p, _sas, confirm) = pair_with_qr_over(
        lan_wire(&srv),
        dev.path(),
        &offer.qr,
        "Tab",
        PeerKind::Tablet,
    )
    .unwrap();
    let p = confirm.matches().unwrap();
    assert_eq!(p.public, srv.public_key());
    assert_eq!(
        result.recv_timeout(T).unwrap().unwrap().kind,
        PeerKind::Tablet
    );
    // The typed code lost the race; and the QR is single use.
    let r = pair_with_code_over(
        lan_wire(&srv),
        dev2.path(),
        &offer.code,
        "x",
        PeerKind::Phone,
    );
    if let Ok((_, _, c)) = r {
        assert!(c.matches().is_err());
    }
    let r = pair_with_qr_over(lan_wire(&srv), dev2.path(), &offer.qr, "x", PeerKind::Phone);
    if let Ok((_, _, c)) = r {
        assert!(c.matches().is_err());
    }
    assert_eq!(PairingStore::load(desk.path()).unwrap().list().len(), 1);
    srv.stop();
}

#[test]
fn cancel_pairing_ends_it() {
    let desk = tempfile::tempdir().unwrap();
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (_offer, result) = offer(&srv);
    srv.cancel_pairing();
    assert!(result.recv_timeout(T).unwrap().is_err());
    srv.stop();
}

#[test]
fn version_mismatch_while_pairing_stores_nothing() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (a, b) = mem_pair();
    let id = Identity::load_or_create(dev.path()).unwrap();
    std::thread::scope(|s| {
        let t = s.spawn(|| srv.pair_over(Box::new(a), "111222333"));
        let mut w = ModeWire::new(Box::new(b), 0x03);
        let psk = pake::exchange(&mut w, "111222333", pake::Side::Device).unwrap();
        let mut paired = noise::pair_initiator(Box::new(w), &id, &psk).unwrap();
        // Far newer than this desktop serves.
        send(&mut paired.channel, &hello(9, 8, Some("phone")));
        assert!(matches!(recv(&mut paired.channel), Ok(Msg::Hello { .. })));
        assert!(t.join().unwrap().is_err());
    });
    assert!(host.requests.lock().unwrap().is_empty());
    assert!(PairingStore::load(desk.path()).unwrap().list().is_empty());
    srv.stop();
}

#[test]
fn unknown_key_refused() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    // Never paired: the desktop's key is known to the device, not the other
    // way round.
    let e = LinkClient::connect(dev.path().to_path_buf(), desktop_pairing(&srv))
        .err()
        .unwrap();
    assert_ne!(e.kind(), io::ErrorKind::InvalidInput);
    assert!(srv.peers().is_empty());
    assert_eq!(host.peers_changed.load(Ordering::SeqCst), 0);
    srv.stop();
}

#[test]
fn replayed_ik_without_hello_is_never_connected() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    pre_pair(&srv, desk.path(), dev.path());
    let id = Identity::load_or_create(dev.path()).unwrap();
    let (a, b) = mem_pair();
    srv.accept_wire(Box::new(a), Path::Relay);
    let ch = noise::connect_initiator(
        Box::new(ModeWire::new(Box::new(b), 0x01)),
        &id,
        &srv.public_key(),
    )
    .unwrap();
    // Handshake done, but no hello yet: not a connected peer.
    std::thread::sleep(Duration::from_millis(100));
    assert!(srv.peers().is_empty());
    assert_eq!(host.peers_changed.load(Ordering::SeqCst), 0);
    drop(ch);
    srv.stop();
}

#[test]
fn revoke_drops_live_connection() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let p = pre_pair(&srv, desk.path(), dev.path());
    let c = LinkClient::connect(dev.path().to_path_buf(), p.clone()).unwrap();
    assert!(c.request("echo", json!(1), T).is_ok());
    let id = Identity::load_or_create(dev.path()).unwrap();
    assert!(srv.revoke(&id.public).unwrap());
    assert!(eventually(|| !c.is_connected()));
    assert!(c.request("echo", json!(1), T).is_err());
    assert!(srv.peers().is_empty());
    assert!(PairingStore::load(desk.path()).unwrap().list().is_empty());
    // Reconnecting is refused.
    assert!(LinkClient::connect(dev.path().to_path_buf(), p).is_err());
    c.close();
    srv.stop();
}

#[test]
fn ik_reconnect_after_restart() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let p = pre_pair(&srv, desk.path(), dev.path());
    let port = srv.lan_port();
    let c = LinkClient::connect(dev.path().to_path_buf(), p).unwrap();
    assert!(c.request("echo", json!(1), T).is_ok());
    srv.stop();
    assert!(eventually(|| !c.is_connected()));
    let srv = server(desk.path(), &host);
    // Same LAN port across restarts, so the device's address hint holds.
    assert_eq!(srv.lan_port(), port);
    assert!(c.wait_connected(T));
    assert_eq!(c.request("echo", json!(2), T).unwrap(), json!(2));
    c.close();
    srv.stop();
}

#[test]
fn old_client_gets_version_error() {
    // This desktop serves versions 0 and 1 (docs section 8), so a v0 device
    // is fine; a device that needs v2+ gets told to update.
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    pre_pair(&srv, desk.path(), dev.path());
    let id = Identity::load_or_create(dev.path()).unwrap();
    for (v, min, want_ok) in [(0, 0, true), (3, 2, false)] {
        let (a, b) = mem_pair();
        srv.accept_wire(Box::new(a), Path::Relay);
        let mut ch = noise::connect_initiator(
            Box::new(ModeWire::new(Box::new(b), 0x01)),
            &id,
            &srv.public_key(),
        )
        .unwrap();
        send(&mut ch, &hello(v, min, None));
        assert!(matches!(
            recv(&mut ch).unwrap(),
            Msg::Hello { version: 1, .. }
        ));
        send(
            &mut ch,
            &Msg::Req {
                id: 7,
                op: "echo".into(),
                args: json!(5),
            },
        );
        match recv(&mut ch).unwrap() {
            Msg::Res {
                id: 7, ok, error, ..
            } => {
                assert_eq!(ok, want_ok);
                if !ok {
                    assert!(error.unwrap().contains("update"));
                }
            }
            m => panic!("{m:?}"),
        }
    }
    srv.stop();
}

#[test]
fn session_cap_and_stop_is_prompt() {
    let desk = tempfile::tempdir().unwrap();
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    // Eight silent connections fill every slot.
    let mut held = Vec::new();
    for _ in 0..MAX_SESSIONS {
        let (a, b) = mem_pair();
        srv.accept_wire(Box::new(a), Path::Relay);
        held.push(b);
    }
    let (a, mut b) = mem_pair();
    srv.accept_wire(Box::new(a), Path::Relay);
    let e = b.recv(Some(T)).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
    // Stop ends all of them at once, though they're mid-handshake.
    let start = Instant::now();
    srv.stop();
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    for mut w in held {
        assert!(w.recv(Some(T)).is_err());
    }
}

#[test]
fn handshake_deadline_is_overall() {
    let desk = tempfile::tempdir().unwrap();
    let (host, _approvals) = MockHost::new(true);
    let srv = LinkServer::start_with(
        desk.path().to_path_buf(),
        std::sync::Arc::new(MockRef(host.clone())),
        ServerOptions {
            handshake: Duration::from_millis(300),
            ..opts()
        },
    )
    .unwrap();
    let (a, mut b) = mem_pair();
    let start = Instant::now();
    srv.accept_wire(Box::new(a), Path::Relay);
    // A first frame that is a valid mode but goes nowhere.
    b.send(&[0x01]).unwrap();
    let e = b.recv(Some(T)).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
    assert!(start.elapsed() < Duration::from_secs(5));
    srv.stop();
}

#[test]
fn unknown_mode_byte_closes() {
    let desk = tempfile::tempdir().unwrap();
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (a, mut b) = mem_pair();
    srv.accept_wire(Box::new(a), Path::Relay);
    b.send(&[0x7f, 1, 2, 3]).unwrap();
    assert!(b.recv(Some(T)).is_err());
    srv.stop();
}

/// Relay end to end: pair with a typed code through a pairing room, then
/// IK connect through the relay host route.
#[test]
#[ignore = "needs SAI_LINK_RELAY (scripts/link-e2e.sh)"]
fn relay_code_pairing_then_ik_connect() {
    let url = std::env::var("SAI_LINK_RELAY").expect("run via scripts/link-e2e.sh");
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, approvals) = MockHost::new(true);
    let srv = LinkServer::start_with(
        desk.path().to_path_buf(),
        std::sync::Arc::new(MockRef(host.clone())),
        ServerOptions {
            relay_url: Some(url.clone()),
            lan: false,
            mdns: false,
            ..ServerOptions::default()
        },
    )
    .unwrap();
    let (offer, result) = offer(&srv);
    assert!(offer.qr.contains("&r=ws%3A%2F%2F"));
    let (_p, sas, confirm) =
        crate::pair_with_code(dev.path(), &url, &offer.code, "Pixel", PeerKind::Phone).unwrap();
    assert_eq!(approvals.recv_timeout(T).unwrap().sas, sas);
    let p = confirm.matches().unwrap();
    assert_eq!(p.relay.as_deref(), Some(url.as_str()));
    assert!(result.recv_timeout(T).unwrap().is_ok());
    // The host socket may still be proving itself.
    let mut client = None;
    for _ in 0..50 {
        match LinkClient::connect_relay_only(dev.path().to_path_buf(), p.clone()) {
            Ok(c) => {
                client = Some(c);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    let c = client.expect("never connected over the relay");
    assert_eq!(c.path(), Path::Relay);
    assert_eq!(c.request("echo", json!("r"), T).unwrap(), json!("r"));
    assert!(eventually(|| srv
        .peers()
        .iter()
        .any(|(_, path)| *path == Path::Relay)));
    c.close();
    srv.stop();
}

/// QR pairing through the relay's client route.
#[test]
#[ignore = "needs SAI_LINK_RELAY (scripts/link-e2e.sh)"]
fn relay_qr_pairing() {
    let url = std::env::var("SAI_LINK_RELAY").expect("run via scripts/link-e2e.sh");
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = LinkServer::start_with(
        desk.path().to_path_buf(),
        std::sync::Arc::new(MockRef(host.clone())),
        ServerOptions {
            relay_url: Some(url.clone()),
            lan: false,
            mdns: false,
            ..ServerOptions::default()
        },
    )
    .unwrap();
    let (offer, result) = offer(&srv);
    let mut done = None;
    for _ in 0..50 {
        match crate::pair_with_qr(dev.path(), &offer.qr, "Pixel", PeerKind::Phone) {
            Ok(x) => {
                done = Some(x);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    let (_p, _sas, confirm) = done.expect("host never reachable");
    assert!(confirm.matches().is_ok());
    assert!(result.recv_timeout(T).unwrap().is_ok());
    srv.stop();
}
