//! LAN transport: the desktop serves a WebSocket on a TCP port and
//! advertises it over mDNS as `_sai-link._tcp.local.` with TXT `id=<desktop
//! id>`; devices browse for that id, or use the last known address, and dial.
//!
//! mDNS is best effort: every failure (no multicast, sandbox, daemon error,
//! even a panic inside the library) reads as "not found". Without the `mdns`
//! feature advertising fails with `NotFound` and browsing finds nothing.

use std::io;
#[cfg(feature = "mdns")]
use std::net::IpAddr;
use std::net::{SocketAddr, TcpListener, TcpStream};
#[cfg(feature = "mdns")]
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::AtomicBool;
#[cfg(feature = "mdns")]
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[cfg(feature = "mdns")]
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

use crate::ws::{self, WsWire};
use crate::{DesktopId, Wire};

/// The mDNS service type.
pub const SERVICE: &str = "_sai-link._tcp.local.";

/// Default overall deadline for [`Pending::upgrade`].
pub const UPGRADE_DEADLINE: Duration = Duration::from_secs(10);

/// A TCP listener serving link WebSockets.
#[derive(Debug)]
pub struct Listener {
    inner: TcpListener,
}

impl Listener {
    /// Listen on all interfaces; `port` 0 picks any free port.
    pub fn bind(port: u16) -> io::Result<Listener> {
        let inner = TcpListener::bind(("0.0.0.0", port))?;
        Ok(Listener { inner })
    }

    pub fn local_port(&self) -> u16 {
        self.inner.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    /// Block until a peer opens a TCP connection, and return it without
    /// reading from it, so no peer can stall the listener. Finish it with
    /// [`Pending::upgrade`] on the connection's own thread.
    pub fn accept(&self) -> io::Result<Pending> {
        let (stream, peer) = self.inner.accept()?;
        Ok(Pending { stream, peer })
    }
}

/// An accepted TCP connection whose WebSocket handshake hasn't run yet.
#[derive(Debug)]
pub struct Pending {
    stream: TcpStream,
    peer: SocketAddr,
}

impl Pending {
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer
    }

    /// Run the WebSocket handshake, all of it within `deadline` (see
    /// [`UPGRADE_DEADLINE`]) however the peer paces its bytes.
    pub fn upgrade(self, deadline: Duration) -> io::Result<Box<dyn Wire>> {
        let ws = ws::accept(self.stream, deadline)?;
        Ok(Box::new(WsWire::new(ws, false)))
    }
}

/// A live mDNS advertisement; dropping it withdraws it.
pub struct Advert {
    #[cfg(feature = "mdns")]
    daemon: ServiceDaemon,
    fullname: String,
}

impl std::fmt::Debug for Advert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Advert")
            .field("fullname", &self.fullname)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "mdns")]
impl Drop for Advert {
    fn drop(&mut self) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // Wait (briefly) for the goodbye packets and the daemon thread.
            if let Ok(rx) = self.daemon.unregister(&self.fullname) {
                let _ = rx.recv_timeout(Duration::from_secs(1));
            }
            shutdown(&self.daemon);
        }));
    }
}

#[cfg(feature = "mdns")]
fn shutdown(daemon: &ServiceDaemon) {
    if let Ok(rx) = daemon.shutdown() {
        let _ = rx.recv_timeout(Duration::from_secs(1));
    }
}

/// The instance name: the display name (trimmed to fit a DNS label) plus a
/// short id, so two desktops with the same name don't collide.
#[cfg_attr(not(feature = "mdns"), allow(dead_code))]
fn instance_name(id: &DesktopId, name: &str) -> String {
    let short = &id.0[..id.0.len().min(8)];
    let mut n: String = name
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    while n.len() > 48 {
        n.pop();
    }
    if n.is_empty() {
        format!("sai {short}")
    } else {
        format!("{n} ({short})")
    }
}

/// Advertise this desktop's listener on the LAN.
#[cfg(not(feature = "mdns"))]
pub fn advertise(_id: &DesktopId, _port: u16, _name: &str) -> io::Result<Advert> {
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "mdns: not in this build",
    ))
}

/// Advertise this desktop's listener on the LAN.
#[cfg(feature = "mdns")]
pub fn advertise(id: &DesktopId, port: u16, name: &str) -> io::Result<Advert> {
    let err = |e: &dyn std::fmt::Display| io::Error::other(format!("mdns: {e}"));
    catch_unwind(AssertUnwindSafe(|| {
        let daemon = ServiceDaemon::new().map_err(|e| err(&e))?;
        let host = format!("sai-{}.local.", id.0);
        let props = [("id", id.0.as_str())];
        let info = match ServiceInfo::new(
            SERVICE,
            &instance_name(id, name),
            &host,
            (),
            port,
            &props[..],
        ) {
            Ok(info) => info.enable_addr_auto(),
            Err(e) => {
                shutdown(&daemon);
                return Err(err(&e));
            }
        };
        let fullname = info.get_fullname().to_string();
        if let Err(e) = daemon.register(info) {
            shutdown(&daemon);
            return Err(err(&e));
        }
        Ok(Advert { daemon, fullname })
    }))
    .unwrap_or_else(|_| Err(io::Error::other("mdns: advertise panicked")))
}

/// Look for the desktop `id` on the LAN for up to `timeout`.
pub fn browse(id: &DesktopId, timeout: Duration) -> Option<SocketAddr> {
    browse_until(id, Instant::now() + timeout, &AtomicBool::new(false))
}

/// `browse` without mDNS: nothing to find.
#[cfg(not(feature = "mdns"))]
pub(crate) fn browse_until(
    _id: &DesktopId,
    _deadline: Instant,
    _cancel: &AtomicBool,
) -> Option<SocketAddr> {
    None
}

/// `browse` that also gives up as soon as `cancel` is set.
#[cfg(feature = "mdns")]
pub(crate) fn browse_until(
    id: &DesktopId,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Option<SocketAddr> {
    catch_unwind(AssertUnwindSafe(|| {
        let daemon = ServiceDaemon::new().ok()?;
        let found = (|| {
            let rx = daemon.browse(SERVICE).ok()?;
            while !cancel.load(Ordering::Relaxed) {
                let left = deadline.checked_duration_since(Instant::now())?;
                let wait = left.min(Duration::from_millis(100));
                let Ok(ev) = rx.recv_timeout(wait) else {
                    continue;
                };
                let ServiceEvent::ServiceResolved(info) = ev else {
                    continue;
                };
                if info.get_property_val_str("id") != Some(id.0.as_str()) {
                    continue;
                }
                let mut ips: Vec<IpAddr> = info
                    .get_addresses()
                    .iter()
                    .map(|a| a.to_ip_addr())
                    .collect();
                // Prefer routable IPv4, then any IPv4, then IPv6.
                ips.sort_by_key(|ip| (!ip.is_ipv4(), ip.is_loopback()));
                if let Some(ip) = ips.first() {
                    return Some(SocketAddr::new(*ip, info.get_port()));
                }
            }
            None
        })();
        let _ = daemon.stop_browse(SERVICE);
        shutdown(&daemon);
        found
    }))
    .ok()
    .flatten()
}

/// Connect to a desktop's LAN listener; TCP connect and handshake take at
/// most `timeout` together.
pub fn dial(addr: SocketAddr, timeout: Duration) -> io::Result<Box<dyn Wire>> {
    let ws = ws::connect_addr(addr, timeout)?;
    Ok(Box::new(WsWire::new(ws, false)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const T: Option<Duration> = Some(Duration::from_secs(5));

    #[test]
    fn loopback_listener_roundtrip() {
        let l = Listener::bind(0).unwrap();
        let port = l.local_port();
        assert_ne!(port, 0);
        let server = std::thread::spawn(move || {
            let mut w = l.accept().unwrap().upgrade(UPGRADE_DEADLINE).unwrap();
            for i in 0..3u8 {
                assert_eq!(w.recv(T).unwrap(), Some(vec![b'c', i]));
            }
            for i in 0..3u8 {
                w.send(&[b's', i]).unwrap();
            }
            // The client closes; that reads as an abort here.
            let e = w.recv(T).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
        });
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let mut c = dial(addr, Duration::from_secs(2)).unwrap();
        for i in 0..3u8 {
            c.send(&[b'c', i]).unwrap();
        }
        for i in 0..3u8 {
            assert_eq!(c.recv(T).unwrap(), Some(vec![b's', i]));
        }
        assert!(c.recv(Some(Duration::from_millis(30))).unwrap().is_none());
        c.close();
        assert_eq!(
            c.send(b"x").unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        server.join().unwrap();
    }

    #[cfg(not(feature = "mdns"))]
    #[test]
    fn without_mdns_advertise_and_browse_find_nothing() {
        let id = DesktopId::of(&[4; 32]);
        let e = advertise(&id, 1234, "desk").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        let start = Instant::now();
        assert_eq!(browse(&id, Duration::from_secs(5)), None);
        assert!(start.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn dial_refused_is_err_fast() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let start = Instant::now();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        assert!(dial(addr, Duration::from_secs(5)).is_err());
        // Windows retries a refused connect a few times before giving up
        // (about 2 s). Turning that off would also drop
        // SYN retries on a lossy Wi-Fi LAN, and the desktop races relay
        // alongside LAN anyway; still well short of the 5 s timeout.
        let bound = Duration::from_secs(if cfg!(windows) { 4 } else { 2 });
        assert!(start.elapsed() < bound, "{:?}", start.elapsed());
    }

    #[test]
    fn text_frame_is_a_protocol_error() {
        let l = Listener::bind(0).unwrap();
        let port = l.local_port();
        let server = std::thread::spawn(move || {
            let mut w = l.accept().unwrap().upgrade(UPGRADE_DEADLINE).unwrap();
            let e = w.recv(T).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        });
        let s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (mut ws, _) =
            tungstenite::client::client(format!("ws://127.0.0.1:{port}/"), s).unwrap();
        ws.send(tungstenite::Message::text("{\"t\":\"relay.x\"}"))
            .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn silent_peer_does_not_block_accept() {
        let l = Listener::bind(0).unwrap();
        let port = l.local_port();
        // Connected first, never sends a byte.
        let silent = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let server = std::thread::spawn(move || {
            let first = l.accept().unwrap();
            let stalled = std::thread::spawn(move || first.upgrade(Duration::from_secs(10)));
            let mut w = l.accept().unwrap().upgrade(UPGRADE_DEADLINE).unwrap();
            let f = w.recv(T).unwrap().unwrap();
            w.send(&f).unwrap();
            stalled
        });
        let start = Instant::now();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let mut c = dial(addr, Duration::from_secs(5)).unwrap();
        c.send(b"echo").unwrap();
        assert_eq!(c.recv(T).unwrap().as_deref(), Some(&b"echo"[..]));
        assert!(start.elapsed() < Duration::from_secs(2));
        let stalled = server.join().unwrap();
        // Closing the silent peer ends its pending upgrade.
        drop(silent);
        assert!(stalled.join().unwrap().is_err());
    }

    #[test]
    fn upgrade_deadline_is_overall() {
        use std::io::Write;
        let l = Listener::bind(0).unwrap();
        let port = l.local_port();
        // Each byte comes well within any per-read timeout, but the request
        // as a whole never completes.
        let trickle = std::thread::spawn(move || {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            for b in b"GET / HTTP/1.1\r\nHost: x\r\n".iter() {
                if s.write_all(&[*b]).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let p = l.accept().unwrap();
        let start = Instant::now();
        assert!(p.upgrade(Duration::from_secs(1)).is_err());
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(900), "{took:?}");
        assert!(took < Duration::from_millis(1500), "{took:?}");
        trickle.join().unwrap();
    }
}
