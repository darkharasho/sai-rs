//! LAN transport: the desktop serves a WebSocket on a TCP port and
//! advertises it over mDNS as `_sai-link._tcp.local.` with TXT `id=<desktop
//! id>`; devices browse for that id, or use the last known address, and dial.
//!
//! mDNS is best effort: every failure (no multicast, sandbox, daemon error,
//! even a panic inside the library) reads as "not found".

use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use tungstenite::stream::MaybeTlsStream;

use crate::ws::{self, WsWire};
use crate::{DesktopId, Wire};

/// The mDNS service type.
pub const SERVICE: &str = "_sai-link._tcp.local.";

/// How long an accepted connection gets to finish its WebSocket handshake.
const HANDSHAKE: Duration = Duration::from_secs(10);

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

    /// Block until a peer connects and finishes the WebSocket handshake.
    /// Peers whose handshake fails are dropped and the wait goes on; only a
    /// listener error ends it.
    pub fn accept(&self) -> io::Result<Box<dyn Wire>> {
        loop {
            let (stream, _) = self.inner.accept()?;
            if let Ok(ws) = ws::accept(stream, HANDSHAKE) {
                return Ok(Box::new(WsWire::new(ws, false)));
            }
        }
    }
}

/// A live mDNS advertisement; dropping it withdraws it.
pub struct Advert {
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

fn shutdown(daemon: &ServiceDaemon) {
    if let Ok(rx) = daemon.shutdown() {
        let _ = rx.recv_timeout(Duration::from_secs(1));
    }
}

/// The instance name: the display name (trimmed to fit a DNS label) plus a
/// short id, so two desktops with the same name don't collide.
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
pub fn advertise(id: &DesktopId, port: u16, name: &str) -> io::Result<Advert> {
    let err = |e: &dyn std::fmt::Display| io::Error::other(format!("mdns: {e}"));
    catch_unwind(AssertUnwindSafe(|| {
        let daemon = ServiceDaemon::new().map_err(|e| err(&e))?;
        let host = format!("sai-{}.local.", id.0);
        let props = [("id", id.0.as_str())];
        let info = ServiceInfo::new(
            SERVICE,
            &instance_name(id, name),
            &host,
            (),
            port,
            &props[..],
        )
        .map_err(|e| err(&e))?
        .enable_addr_auto();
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

/// `browse` that also gives up as soon as `cancel` is set.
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

/// Connect to a desktop's LAN listener.
pub fn dial(addr: SocketAddr, timeout: Duration) -> io::Result<Box<dyn Wire>> {
    let stream = TcpStream::connect_timeout(&addr, timeout)?;
    let _ = stream.set_nodelay(true);
    let handle = stream.try_clone()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let (socket, _) = tungstenite::client::client_with_config(
        format!("ws://{addr}/"),
        MaybeTlsStream::Plain(stream),
        Some(ws::config()),
    )
    .map_err(|e| match e {
        tungstenite::HandshakeError::Failure(tungstenite::Error::Io(e)) => e,
        e => io::Error::other(format!("link: LAN handshake: {e}")),
    })?;
    let _ = handle.set_read_timeout(Some(ws::POLL));
    let _ = handle.set_write_timeout(Some(Duration::from_secs(30)));
    Ok(Box::new(WsWire::new(socket, false)))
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
            let mut w = l.accept().unwrap();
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

    #[test]
    fn dial_refused_is_err_fast() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let start = Instant::now();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        assert!(dial(addr, Duration::from_secs(5)).is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn text_frame_is_a_protocol_error() {
        let l = Listener::bind(0).unwrap();
        let port = l.local_port();
        let server = std::thread::spawn(move || {
            let mut w = l.accept().unwrap();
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
}
