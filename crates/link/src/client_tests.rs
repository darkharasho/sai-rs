use std::time::Duration;

use serde_json::json;

use super::*;
use crate::RESUME_EVENTS;
use crate::testkit::*;

fn n(ev: ClientEvent) -> (bool, i64) {
    match ev {
        ClientEvent::Snapshot(v) => (true, v["n"].as_i64().unwrap()),
        ClientEvent::Event(v) => (false, v["n"].as_i64().unwrap()),
        ClientEvent::Lost => panic!("lost"),
    }
}

/// Nothing more arrives for a short while.
fn quiet(rx: &async_channel::Receiver<ClientEvent>) {
    if let Some(ev) = next(rx, Duration::from_millis(300)) {
        panic!("unexpected {ev:?}");
    }
}

#[test]
fn resume_replays_missed_events() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _a) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let p = pre_pair(&srv, desk.path(), dev.path());
    let c = LinkClient::connect(dev.path().to_path_buf(), p).unwrap();
    let rx = c.subscribe("count", json!(null));
    assert_eq!(n(next(&rx, T).unwrap()), (true, -1));
    for i in 0..4 {
        host.push(i);
    }
    for i in 0..4 {
        assert_eq!(n(next(&rx, T).unwrap()), (false, i));
    }
    // Transport gone, and kept down until released.
    let hold = c.drop_transport_and_hold();
    assert!(eventually(|| srv.peers().is_empty()));
    for i in 4..7 {
        host.push(i);
    }
    drop(hold);
    assert!(c.wait_connected(T));
    for i in 4..7 {
        assert_eq!(n(next(&rx, T).unwrap()), (false, i));
    }
    quiet(&rx);
    // The host was asked to subscribe once: the resume reused it.
    assert_eq!(host.subscribes.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Live again afterwards.
    host.push(7);
    assert_eq!(n(next(&rx, T).unwrap()), (false, 7));
    c.close();
    srv.stop();
    assert_eq!(host.live_sinks(), 0);
}

#[test]
fn resume_beyond_buffer_gets_snapshot() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _a) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let p = pre_pair(&srv, desk.path(), dev.path());
    let c = LinkClient::connect(dev.path().to_path_buf(), p).unwrap();
    let rx = c.subscribe("count", json!(null));
    assert_eq!(n(next(&rx, T).unwrap()), (true, -1));
    host.push(0);
    assert_eq!(n(next(&rx, T).unwrap()), (false, 0));
    let hold = c.drop_transport_and_hold();
    assert!(eventually(|| srv.peers().is_empty()));
    for i in 1..=(RESUME_EVENTS as i64 + 10) {
        host.push(i);
    }
    drop(hold);
    assert!(c.wait_connected(T));
    // Too much was missed: a fresh subscription, so a snapshot first.
    assert_eq!(n(next(&rx, T).unwrap()), (true, -1));
    quiet(&rx);
    host.push(99);
    assert_eq!(n(next(&rx, T).unwrap()), (false, 99));
    c.close();
    srv.stop();
}

#[test]
fn unknown_topic_is_lost_and_dropping_receiver_unsubscribes() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _a) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let p = pre_pair(&srv, desk.path(), dev.path());
    let c = LinkClient::connect(dev.path().to_path_buf(), p).unwrap();
    let bad = c.subscribe("nope", json!(null));
    assert!(matches!(next(&bad, T), Some(ClientEvent::Lost)));
    let rx = c.subscribe("count", json!(null));
    assert!(next(&rx, T).is_some());
    assert_eq!(host.live_sinks(), 1);
    drop(rx);
    // The next round trip flushes the unsub.
    assert!(eventually(|| {
        let _ = c.request("echo", json!(0), T);
        host.live_sinks() == 0
    }));
    c.close();
    srv.stop();
}

#[test]
fn refused_client_stops_and_reports_not_paired() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _a) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let p = pre_pair(&srv, desk.path(), dev.path());
    let c = LinkClient::connect(dev.path().to_path_buf(), p).unwrap();
    let rx = c.subscribe("count", json!(null));
    assert!(matches!(next(&rx, T), Some(ClientEvent::Snapshot(_))));
    let id = crate::Identity::load_or_create(dev.path()).unwrap();
    srv.revoke(&id.public).unwrap();
    assert!(eventually(|| c.is_refused()));
    assert!(matches!(next(&rx, T), Some(ClientEvent::Lost)));
    assert_eq!(c.request("echo", json!(1), T).unwrap_err(), NOT_PAIRED);
    let late = c.subscribe("count", json!(null));
    assert!(matches!(next(&late, T), Some(ClientEvent::Lost)));
    // Paired again: retry brings it back.
    pre_pair(&srv, desk.path(), dev.path());
    c.retry();
    assert!(c.wait_connected(T));
    assert_eq!(c.request("echo", json!(2), T).unwrap(), json!(2));
    c.close();
    srv.stop();
}

#[test]
fn second_sub_on_same_topic_replaces_the_first() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _a) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let p = pre_pair(&srv, desk.path(), dev.path());
    let c = LinkClient::connect(dev.path().to_path_buf(), p).unwrap();
    let first = c.subscribe("count", json!(null));
    assert!(matches!(next(&first, T), Some(ClientEvent::Snapshot(_))));
    let second = c.subscribe("count", json!(null));
    assert!(matches!(next(&second, T), Some(ClientEvent::Snapshot(_))));
    assert!(matches!(next(&first, T), Some(ClientEvent::Lost)));
    host.push(5);
    assert_eq!(n(next(&second, T).unwrap()), (false, 5));
    c.close();
    srv.stop();
}

#[test]
fn host_info_is_the_desktops_hello() {
    let (desk, dev) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (host, _a) = MockHost::new(true);
    let srv = server(desk.path(), &host);
    let p = pre_pair(&srv, desk.path(), dev.path());
    let c = LinkClient::connect(dev.path().to_path_buf(), p).unwrap();
    let h = c.host_info();
    assert_eq!(
        (
            h.name.as_str(),
            h.app_version.as_str(),
            h.features.as_slice()
        ),
        ("workstation", "0.0.0-test", ["chat".to_string()].as_slice())
    );
    // Still known after a reconnect.
    drop(c.drop_transport_and_hold());
    assert!(c.wait_connected(T));
    assert_eq!(c.host_info(), h);
    c.close();
    srv.stop();
}
