//! `dial_any`: race the LAN against the relay and keep the first to connect.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::{DesktopId, Pairing, Wire, lan, relay, relay_url};

/// Which transport `dial_any` connected over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    Lan,
    Relay,
}

/// LAN leg: the last known address first, then an mDNS browse.
fn dial_lan(
    hint: Option<SocketAddr>,
    id: &DesktopId,
    deadline: Instant,
    cancel: &AtomicBool,
) -> io::Result<Box<dyn Wire>> {
    let left = || deadline.saturating_duration_since(Instant::now());
    let mut last = io::Error::new(
        io::ErrorKind::NotFound,
        "link: desktop not found on the LAN",
    );
    if let Some(addr) = hint {
        match lan::dial(addr, left()) {
            Ok(w) => return Ok(w),
            Err(e) => last = e,
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(last);
    }
    match lan::browse_until(id, deadline, cancel) {
        Some(addr) if Some(addr) != hint => lan::dial(addr, left()),
        _ => Err(last),
    }
}

/// Connect to a paired desktop over the LAN and the relay at once, keeping
/// whichever connects first; the other is closed. The relay is the
/// pairing's, or [`relay_url`] when it has none.
pub fn dial_any(
    p: &Pairing,
    desktop_id: &DesktopId,
    timeout: Duration,
) -> io::Result<(Box<dyn Wire>, Path)> {
    let deadline = Instant::now() + timeout;
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<(Path, io::Result<Box<dyn Wire>>)>();

    let hint = p.lan_addr.as_deref().and_then(|a| a.parse().ok());
    let (id, stop, t) = (desktop_id.clone(), cancel.clone(), tx.clone());
    std::thread::Builder::new()
        .name("link-dial-lan".into())
        .spawn(move || {
            let r = dial_lan(hint, &id, deadline, &stop);
            // If the race is over the receiver is gone and the wire drops
            // (closes) here.
            let _ = t.send((Path::Lan, r));
        })?;

    let url = p.relay.clone().unwrap_or_else(relay_url);
    let id = desktop_id.clone();
    std::thread::Builder::new()
        .name("link-dial-relay".into())
        .spawn(move || {
            let _ = tx.send((Path::Relay, relay::dial(&url, &id, timeout)));
        })?;

    let mut errors = Vec::new();
    let result = loop {
        match rx.recv() {
            Ok((path, Ok(w))) => break Ok((w, path)),
            Ok((path, Err(e))) => errors.push((path, e)),
            // Both legs reported failure.
            Err(_) => {
                let msg = errors
                    .iter()
                    .map(|(p, e)| format!("{p:?}: {e}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                // The relay's error is the more telling one (e.g. NotFound:
                // the desktop is offline).
                let kind = errors
                    .iter()
                    .find(|(p, _)| *p == Path::Relay)
                    .or(errors.first())
                    .map(|(_, e)| e.kind())
                    .unwrap_or(io::ErrorKind::NotFound);
                break Err(io::Error::new(
                    kind,
                    format!("link: could not connect ({msg})"),
                ));
            }
        }
    };
    cancel.store(true, Ordering::Relaxed);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PeerKind, lan};

    #[test]
    fn dial_any_uses_the_lan_when_the_relay_is_down() {
        let l = lan::Listener::bind(0).unwrap();
        let port = l.local_port();
        let server = std::thread::spawn(move || {
            let mut w = l.accept().unwrap().upgrade(lan::UPGRADE_DEADLINE).unwrap();
            w.send(b"hi").unwrap();
        });
        let p = Pairing {
            name: "d".into(),
            public: [1; 32],
            kind: PeerKind::Desktop,
            added: 0,
            last_seen: None,
            // Nothing listens on port 1.
            relay: Some("ws://127.0.0.1:1".into()),
            lan_addr: Some(format!("127.0.0.1:{port}")),
            may_open_workspaces: false,
            may_start_agent_chats: false,
        };
        let (mut w, path) = dial_any(&p, &DesktopId::of(&[1; 32]), Duration::from_secs(3)).unwrap();
        assert_eq!(path, Path::Lan);
        assert_eq!(
            w.recv(Some(Duration::from_secs(3))).unwrap().as_deref(),
            Some(&b"hi"[..])
        );
        server.join().unwrap();
    }
}
