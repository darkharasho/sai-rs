use std::io;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::pairing::{
    MODE_CODE, MODE_IK, MODE_QR, ModeWire, REFUSAL, REFUSED_NOT_PAIRED, WRONG_ATTEMPTS,
    pair_with_code_over, pair_with_qr_over, parse_qr,
};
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
    // The desktop goes live after sending its hello, so this can trail
    // `matches()` by a moment.
    assert!(eventually(|| host.peers_changed.load(Ordering::SeqCst) >= 1));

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
fn device_cancel_before_allow_stores_nothing_on_either_side() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, approvals) = MockHost::new(true);
    let (allow, gate) = mpsc::channel();
    *host.gate.lock().unwrap() = Some(gate);
    let srv = server(desk.path(), &host);
    let (offer, result) = offer(&srv);
    let (_p, _sas, confirm) = pair_with_code_over(
        lan_wire(&srv),
        dev.path(),
        &offer.code,
        "Pixel",
        PeerKind::Phone,
    )
    .unwrap();
    approvals.recv_timeout(T).unwrap();
    let cancel = confirm.canceller();
    let waiting = std::thread::spawn(move || confirm.matches());
    // pair_confirm is out; the owner hasn't answered.
    std::thread::sleep(Duration::from_millis(200));
    let start = Instant::now();
    cancel.cancel();
    let e = waiting.join().unwrap().unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    assert!(start.elapsed() < Duration::from_secs(1));
    // The desktop noticed the close before the owner answered.
    let r = result.recv_timeout(T).unwrap();
    assert!(r.is_err(), "{r:?}");
    allow.send(true).unwrap();
    assert!(srv.pairings().is_empty());
    assert!(PairingStore::load(desk.path()).unwrap().list().is_empty());
    assert!(PairingStore::load(dev.path()).unwrap().list().is_empty());
    srv.stop();
}

#[test]
fn cancel_before_matches_fails_at_once() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (offer, _result) = offer(&srv);
    let (_p, _sas, confirm) = pair_with_code_over(
        lan_wire(&srv),
        dev.path(),
        &offer.code,
        "Pixel",
        PeerKind::Phone,
    )
    .unwrap();
    confirm.canceller().cancel();
    let e = confirm.matches().unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    assert!(srv.pairings().is_empty());
    assert!(PairingStore::load(dev.path()).unwrap().list().is_empty());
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
    assert!(host.requests.lock().unwrap().is_empty());
    assert!(PairingStore::load(desk.path()).unwrap().list().is_empty());
    // One wrong code doesn't end the offer; stopping does.
    srv.stop();
    assert!(result.recv_timeout(T).unwrap().is_err());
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
    assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
    // On the wire: the refusal frame comes back instead of IK message 2.
    let id = Identity::load_or_create(dev.path()).unwrap();
    let (a, b) = mem_pair();
    srv.accept_wire(Box::new(a), Path::Relay);
    let mut w = ModeWire::new(Box::new(b), MODE_IK);
    let mut hs = snow::Builder::new("Noise_IK_25519_ChaChaPoly_BLAKE2s".parse().unwrap())
        .local_private_key(&id.private)
        .unwrap()
        .remote_public_key(&srv.public_key())
        .unwrap()
        .build_initiator()
        .unwrap();
    let mut buf = vec![0u8; 1024];
    let n = hs.write_message(&[], &mut buf).unwrap();
    w.send(&buf[..n]).unwrap();
    assert_eq!(
        w.recv(Some(T)).unwrap().unwrap(),
        vec![REFUSAL, REFUSED_NOT_PAIRED]
    );
    assert!(w.recv(Some(T)).is_err());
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
fn stopping_refuses_handshakes_in_flight_as_shutting_down() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    pre_pair(&srv, desk.path(), dev.path());
    let id = Identity::load_or_create(dev.path()).unwrap();
    let (a, b) = mem_pair();
    srv.accept_wire(Box::new(a), Path::Relay);
    // Handshake done, hello not sent yet: then the desktop stops.
    let w = ModeWire::new(Box::new(crate::wire::RefusalWire(Box::new(b))), MODE_IK);
    let mut ch = noise::connect_initiator(Box::new(w), &id, &srv.public_key()).unwrap();
    srv.stop();
    let e = ch.recv(Some(T)).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::ConnectionRefused, "{e}");
    assert!(e.to_string().contains("shutting"), "{e}");
}

#[test]
fn one_server_per_link_dir() {
    let desk = tempfile::tempdir().unwrap();
    let (host, _approvals) = MockHost::new(true);
    // Another process holding the lock (a plain lock this process never
    // registered): refused at once.
    let other = std::fs::File::create(desk.path().join("link.lock")).unwrap();
    other.try_lock().unwrap();
    let started = Instant::now();
    let e = LinkServer::start_with(
        desk.path().to_path_buf(),
        Arc::new(MockRef(host.clone())),
        opts(),
    )
    .err()
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(e.kind(), io::ErrorKind::ResourceBusy);
    assert_eq!(e.to_string(), DIR_IN_USE);
    drop(other);
    // Free again: it starts.
    let srv = server(desk.path(), &host);
    // This process's own server still stopping: the next one waits for it.
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        srv.stop();
    });
    let again = server(desk.path(), &host);
    stopper.join().unwrap();
    drop(again);
    // Dropping released it too.
    let _third = server(desk.path(), &host);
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
    // The server's side of the connection ends on its own thread.
    assert!(eventually(|| srv.peers().is_empty()));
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
fn preauth_gate_evicts_oldest_and_stop_is_prompt() {
    let desk = tempfile::tempdir().unwrap();
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    // Eight silent connections fill the pre-auth gate.
    // One at a time, so the gate's order is known.
    let mut held = Vec::new();
    for i in 0..MAX_PREAUTH {
        let (a, b) = mem_pair();
        srv.accept_wire(Box::new(a), Path::Relay);
        held.push(b);
        assert!(eventually(|| srv.preauth_len() == i + 1));
    }
    // A ninth pushes out the oldest rather than being refused.
    let (a, mut ninth) = mem_pair();
    srv.accept_wire(Box::new(a), Path::Relay);
    let e = held[0].recv(Some(T)).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
    assert!(
        ninth
            .recv(Some(Duration::from_millis(100)))
            .unwrap()
            .is_none()
    );
    // Stop ends all of them at once, though they're mid-handshake.
    let start = Instant::now();
    srv.stop();
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    for mut w in held.into_iter().skip(1) {
        assert!(w.recv(Some(T)).is_err());
    }
    assert!(ninth.recv(Some(T)).is_err());
}

#[test]
fn idle_preauth_connections_do_not_block_paired_device() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let p = pre_pair(&srv, desk.path(), dev.path());
    let mut silent = Vec::new();
    for _ in 0..MAX_PREAUTH * 2 {
        let (a, b) = mem_pair();
        srv.accept_wire(Box::new(a), Path::Relay);
        silent.push(b);
    }
    // Over the LAN, too.
    let addr = format!("127.0.0.1:{}", srv.lan_port().unwrap());
    let lan_silent: Vec<_> = (0..MAX_PREAUTH)
        .map(|_| std::net::TcpStream::connect(&addr).unwrap())
        .collect();
    let c = LinkClient::connect(dev.path().to_path_buf(), p).unwrap();
    assert_eq!(c.request("echo", json!(1), T).unwrap(), json!(1));
    drop(lan_silent);
    c.close();
    srv.stop();
}

#[test]
fn live_session_cap() {
    let desk = tempfile::tempdir().unwrap();
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let devs: Vec<_> = (0..=MAX_SESSIONS)
        .map(|_| tempfile::tempdir().unwrap())
        .collect();
    let mut p = None;
    for d in &devs {
        p = Some(pre_pair(&srv, desk.path(), d.path()));
    }
    let p = p.unwrap();
    let clients: Vec<_> = devs[..MAX_SESSIONS]
        .iter()
        .map(|d| LinkClient::connect(d.path().to_path_buf(), p.clone()).unwrap())
        .collect();
    let last = devs[MAX_SESSIONS].path().to_path_buf();
    let e = LinkClient::connect(last.clone(), p.clone()).err().unwrap();
    // Full is not the same as refused: the refusal frame says busy.
    assert_eq!(e.kind(), io::ErrorKind::ConnectionRefused, "{e}");
    assert!(e.to_string().contains("busy"), "{e}");
    clients[0].close();
    assert!(eventually(|| srv.peers().len() < MAX_SESSIONS));
    let c = LinkClient::connect(last, p).unwrap();
    assert!(c.request("echo", json!(1), T).is_ok());
    c.close();
    for c in &clients {
        c.close();
    }
    srv.stop();
}

/// A code attempt that fails before authenticating, starting with the bare
/// mode byte (once a one-byte kill switch).
fn wrong_tries(srv: &LinkServer, dev: &std::path::Path, code: &str, n: usize) {
    let wrong = if code == "000000000" {
        "000000001"
    } else {
        "000000000"
    };
    for _ in 0..n {
        let r = pair_with_code_over(lan_wire(srv), dev, wrong, "x", PeerKind::Phone);
        if let Ok((_, _, c)) = r {
            assert!(c.matches().is_err());
        }
    }
}

#[test]
fn bogus_code_does_not_cancel_offer() {
    let (desk, dev, dev2) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (offer, result) = offer(&srv);
    wrong_tries(&srv, dev2.path(), &offer.code, WRONG_ATTEMPTS as usize - 1);
    let (_p, _sas, confirm) = pair_with_code_over(
        lan_wire(&srv),
        dev.path(),
        &offer.code,
        "Pixel",
        PeerKind::Phone,
    )
    .unwrap();
    assert!(confirm.matches().is_ok());
    assert!(result.recv_timeout(T).unwrap().is_ok());
    srv.stop();
}

#[test]
fn bare_mode_bytes_do_not_spend_budget() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (offer, result) = offer(&srv);
    // Bare mode bytes (malformed SPAKE2), and full SPAKE2 exchanges followed
    // by a truncated Noise message 1: none of them is a guess at the code.
    for i in 0..5 {
        if i % 2 == 1 {
            let mut w = lan_wire(&srv);
            w.send(&[MODE_CODE]).unwrap();
            while w.recv(Some(T)).is_ok() {}
        } else {
            let mut w = ModeWire::new(lan_wire(&srv), MODE_CODE);
            pake::exchange(&mut w, "123456789", pake::Side::Device).unwrap();
            w.send(&[0xAB; 10]).unwrap();
            while w.recv(Some(T)).is_ok() {}
        }
    }
    let (_p, _sas, confirm) = pair_with_code_over(
        lan_wire(&srv),
        dev.path(),
        &offer.code,
        "Pixel",
        PeerKind::Phone,
    )
    .unwrap();
    assert!(confirm.matches().is_ok());
    assert!(result.recv_timeout(T).unwrap().is_ok());
    srv.stop();
}

#[test]
fn three_wrong_codes_end_offer() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (offer, result) = offer(&srv);
    wrong_tries(&srv, dev.path(), &offer.code, WRONG_ATTEMPTS as usize);
    assert!(result.recv_timeout(T).unwrap().is_err());
    let r = pair_with_code_over(
        lan_wire(&srv),
        dev.path(),
        &offer.code,
        "x",
        PeerKind::Phone,
    );
    if let Ok((_, _, c)) = r {
        assert!(c.matches().is_err());
    }
    let r = pair_with_qr_over(lan_wire(&srv), dev.path(), &offer.qr, "x", PeerKind::Phone);
    if let Ok((_, _, c)) = r {
        assert!(c.matches().is_err());
    }
    assert!(PairingStore::load(desk.path()).unwrap().list().is_empty());
    srv.stop();
}

#[test]
fn qr_still_works_after_wrong_code() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (offer, result) = offer(&srv);
    wrong_tries(&srv, dev.path(), &offer.code, 1);
    // A wrong QR secret fails at message 3; it doesn't spend the budget.
    let mut bad = offer.qr.clone();
    let s = bad.find("&s=").unwrap() + 3;
    let flip = if &bad[s..s + 1] == "A" { "B" } else { "A" };
    bad.replace_range(s..s + 1, flip);
    let r = pair_with_qr_over(lan_wire(&srv), dev.path(), &bad, "x", PeerKind::Phone);
    if let Ok((_, _, c)) = r {
        assert!(c.matches().is_err());
    }
    let (_p, _sas, confirm) = pair_with_qr_over(
        lan_wire(&srv),
        dev.path(),
        &offer.qr,
        "Tab",
        PeerKind::Tablet,
    )
    .unwrap();
    assert!(confirm.matches().is_ok());
    assert!(result.recv_timeout(T).unwrap().is_ok());
    srv.stop();
}

#[test]
fn bad_qr_attempts_do_not_end_offer() {
    let (desk, dev, dev2) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (offer, result) = offer(&srv);
    // A mode frame with anything after the mode byte is closed at once.
    for frame in [vec![MODE_QR, 1, 2], vec![MODE_QR; 33]] {
        let (a, mut b) = mem_pair();
        srv.accept_wire(Box::new(a), Path::Relay);
        b.send(&frame).unwrap();
        assert!(b.recv(Some(T)).is_err());
    }
    // Wrong secrets are wrong-psk handshakes: they fail at message 3 and,
    // however many, never spend the budget.
    let id = Identity::load_or_create(dev2.path()).unwrap();
    for i in 0..WRONG_ATTEMPTS + 2 {
        let mut w = lan_wire(&srv);
        w.send(&[MODE_QR]).unwrap();
        let psk = crate::pairing::blake(&[i as u8; 32]);
        if let Ok(mut p) = noise::pair_initiator(w, &id, &psk) {
            assert!(p.channel.recv(Some(T)).is_err());
        }
    }
    let (_p, _sas, confirm) = pair_with_qr_over(
        lan_wire(&srv),
        dev.path(),
        &offer.qr,
        "Tab",
        PeerKind::Tablet,
    )
    .unwrap();
    assert!(confirm.matches().is_ok());
    assert!(result.recv_timeout(T).unwrap().is_ok());
    srv.stop();
}

/// Nothing secret goes on the wire: the QR mode frame is the mode byte
/// alone, and no later frame carries the secret or its psk.
#[test]
fn qr_mode_frame_carries_no_secret() {
    let dev = tempfile::tempdir().unwrap();
    let pk = Identity::load_or_create(tempfile::tempdir().unwrap().path())
        .unwrap()
        .public;
    let secret = [0x5Au8; 32];
    let enc =
        |b: &[u8]| base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, b);
    let uri = format!(
        "sai-link:1?id={}&pk={}&s={}&r=ws%3A%2F%2F127.0.0.1%3A1",
        DesktopId::of(&pk).0,
        enc(&pk),
        enc(&secret)
    );
    let (a, mut b) = mem_pair();
    let t = std::thread::spawn({
        let dir = dev.path().to_path_buf();
        move || pair_with_qr_over(Box::new(a), &dir, &uri, "x", PeerKind::Phone).err()
    });
    assert_eq!(b.recv(Some(T)).unwrap().unwrap(), vec![MODE_QR]);
    let msg1 = b.recv(Some(T)).unwrap().unwrap();
    let psk = crate::pairing::blake(&secret);
    for needle in [&secret[..], &psk[..]] {
        assert!(!msg1.windows(32).any(|w| w == needle));
    }
    drop(b);
    assert!(t.join().unwrap().is_some());
}

#[test]
fn relay_host_route_rejects_code_pairing() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (offer, result) = offer(&srv);
    let (a, b) = mem_pair();
    srv.accept_wire(Box::new(a), Path::Relay);
    let r = pair_with_code_over(Box::new(b), dev.path(), &offer.code, "x", PeerKind::Phone);
    if let Ok((_, _, c)) = r {
        assert!(c.matches().is_err());
    }
    assert!(host.requests.lock().unwrap().is_empty());
    // The offer is untouched: the same code works over the LAN.
    let (_p, _sas, confirm) = pair_with_code_over(
        lan_wire(&srv),
        dev.path(),
        &offer.code,
        "x",
        PeerKind::Phone,
    )
    .unwrap();
    assert!(confirm.matches().is_ok());
    assert!(result.recv_timeout(T).unwrap().is_ok());
    srv.stop();
}

#[test]
fn second_begin_cancels_first() {
    let desk = tempfile::tempdir().unwrap();
    let (host, _approvals) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let (_o1, r1) = offer(&srv);
    let (_o2, r2) = offer(&srv);
    assert!(r1.recv_timeout(T).unwrap().is_err());
    assert!(r2.recv_timeout(Duration::from_millis(100)).is_err());
    srv.stop();
}

#[test]
fn unreachable_relay_room_falls_back_to_local_code() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _approvals) = MockHost::new(true);
    let srv = LinkServer::start_with(
        desk.path().to_path_buf(),
        std::sync::Arc::new(MockRef(host.clone())),
        ServerOptions {
            relay_url: Some("ws://127.0.0.1:1".into()),
            ..opts()
        },
    )
    .unwrap();
    let start = Instant::now();
    let (offer, result) = offer(&srv);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(offer.code.len(), 9);
    let (_p, _sas, confirm) = pair_with_code_over(
        lan_wire(&srv),
        dev.path(),
        &offer.code,
        "x",
        PeerKind::Phone,
    )
    .unwrap();
    assert!(confirm.matches().is_ok());
    assert!(result.recv_timeout(T).unwrap().is_ok());
    srv.stop();
}

#[test]
fn handshake_deadline_is_overall() {
    let desk = tempfile::tempdir().unwrap();
    let (host, _approvals) = MockHost::new(true);
    let srv = LinkServer::start_with(
        desk.path().to_path_buf(),
        std::sync::Arc::new(MockRef(host.clone())),
        ServerOptions {
            preauth: Duration::from_millis(300),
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
    // ws:// under wrangler dev, wss:// against the deployed relay.
    assert!(offer.qr.contains("&r=ws%3A%2F%2F") || offer.qr.contains("&r=wss%3A%2F%2F"));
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
