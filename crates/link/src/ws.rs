//! Blocking WebSocket plumbing shared by the LAN and relay transports, and
//! `WsWire`, the `Wire` over one WebSocket.

use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tungstenite::{
    Connector, Error, Message, WebSocket, client::IntoClientRequest, client_tls_with_config,
    protocol::WebSocketConfig, stream::MaybeTlsStream,
};

use crate::wire::{Wire, aborted, aborted_by};

pub(crate) type Ws = WebSocket<MaybeTlsStream<Sock>>;

/// The relay's frame limit (1 MiB); the host's mux header rides on top.
pub(crate) const FRAME_MAX: usize = 1 << 20;

/// How long one blocked read waits, so owners can check their deadlines,
/// flags and queues.
pub(crate) const POLL: Duration = Duration::from_millis(20);

/// Idle sockets send a ping this often so middleboxes keep them open.
pub(crate) const KEEPALIVE: Duration = Duration::from_secs(30);

/// Pings an idle socket every `keepalive`, and calls the peer dead only when
/// our own pings went unanswered: at least two pings sent since anything
/// last arrived, and nothing (data, ping or pong) for 2.5 × `keepalive`.
/// A gap longer than `keepalive` between the owner's `idle` calls means the
/// owner wasn't reading (so it sent no pings and couldn't see pongs); that
/// says nothing about the peer, so it restarts the count.
pub(crate) struct Liveness {
    keepalive: Duration,
    last_ping: Instant,
    last_heard: Instant,
    last_idle: Instant,
    pings: u32,
}

impl Liveness {
    pub(crate) fn new(keepalive: Duration) -> Liveness {
        let now = Instant::now();
        Liveness {
            keepalive,
            last_ping: now,
            last_heard: now,
            last_idle: now,
            pings: 0,
        }
    }

    /// Something arrived from the peer.
    pub(crate) fn heard(&mut self) {
        let now = Instant::now();
        self.last_heard = now;
        self.last_idle = now;
        self.pings = 0;
    }

    /// On an idle read: ping when due. True when the peer is dead.
    pub(crate) fn idle(&mut self, ws: &mut Ws) -> bool {
        let now = Instant::now();
        if now.duration_since(self.last_idle) > self.keepalive {
            // The owner wasn't reading: not evidence about the peer.
            self.last_heard = now;
            self.last_ping = now;
            self.pings = 0;
        }
        self.last_idle = now;
        if self.pings >= 2 && self.last_heard.elapsed() >= self.keepalive * 5 / 2 {
            return true;
        }
        if self.last_ping.elapsed() >= self.keepalive {
            self.last_ping = Instant::now();
            self.pings += 1;
            let _ = ws.send(Message::Ping(Vec::new().into()));
        }
        false
    }
}

pub(crate) fn dead_peer() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "link: the peer stopped answering")
}

pub(crate) fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(FRAME_MAX + 64))
        .max_frame_size(Some(FRAME_MAX + 64))
}

// Copied from sai-remote's net.rs. The replacement providers only add
// post-quantum key exchange, which the relay (Cloudflare) doesn't need.
#[allow(deprecated)]
fn tls_config() -> Arc<rustls::ClientConfig> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(config)
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn into_io(e: Error) -> io::Error {
    match e {
        Error::Io(e) => e,
        e => other(e),
    }
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "link: handshake timed out")
}

/// The TCP stream under every link WebSocket. While `deadline` is set (the
/// handshake) each read and write gets only the time left until it, so a
/// peer trickling bytes can't stretch the handshake; afterwards a read gets
/// [`POLL`] and a write the socket's own timeout.
#[derive(Debug)]
pub(crate) struct Sock {
    tcp: TcpStream,
    deadline: Option<Instant>,
}

impl Sock {
    fn left(&self) -> io::Result<Option<Duration>> {
        match self.deadline {
            None => Ok(None),
            Some(d) => match d.checked_duration_since(Instant::now()) {
                Some(left) if !left.is_zero() => Ok(Some(left)),
                _ => Err(timed_out()),
            },
        }
    }
}

/// Wait until a read on `tcp` won't block (data, EOF or an error), or fail
/// with `TimedOut`.
///
/// Windows only, in place of a receive timeout. `SO_RCVTIMEO` there works by
/// cancelling the receive when time is up. If data is being delivered to it
/// right then, `recv` fails with `WSA_IO_PENDING` (997) and that data is gone
/// from the stream, so the connection can't go on. Waiting first means no
/// receive is ever cancelled. Unix timeouts don't take data with them.
#[cfg(windows)]
fn wait_readable(tcp: &TcpStream, timeout: Duration) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        POLLRDNORM, SOCKET, SOCKET_ERROR, WSAPOLLFD, WSAPoll,
    };
    let mut fd = WSAPOLLFD {
        fd: tcp.as_raw_socket() as SOCKET,
        events: POLLRDNORM,
        revents: 0,
    };
    // Rounded up, so a wait under 1 ms doesn't become a busy loop.
    let ms = i32::try_from(timeout.as_micros().div_ceil(1000)).unwrap_or(i32::MAX);
    // SAFETY: `fd` is one valid entry, and `tcp` keeps its socket open
    // throughout the call.
    match unsafe { WSAPoll(&mut fd, 1, ms) } {
        0 => Err(io::ErrorKind::TimedOut.into()),
        SOCKET_ERROR => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

impl io::Read for Sock {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left()?;
        #[cfg(windows)]
        wait_readable(&self.tcp, left.unwrap_or(POLL))?;
        #[cfg(not(windows))]
        if let Some(left) = left {
            self.tcp.set_read_timeout(Some(left))?;
        }
        self.tcp.read(buf)
    }
}

impl io::Write for Sock {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(left) = self.left()? {
            self.tcp.set_write_timeout(Some(left))?;
        }
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

fn handshake_err<R>(e: tungstenite::HandshakeError<R>) -> io::Error
where
    R: tungstenite::handshake::HandshakeRole,
{
    match e {
        tungstenite::HandshakeError::Failure(Error::Http(r)) => {
            let status = r.status().as_u16();
            let kind = if status == 404 {
                io::ErrorKind::NotFound
            } else {
                io::ErrorKind::ConnectionRefused
            };
            io::Error::new(kind, format!("link: upgrade refused with HTTP {status}"))
        }
        tungstenite::HandshakeError::Failure(Error::Io(e)) => e,
        tungstenite::HandshakeError::Failure(e) => other(e),
        tungstenite::HandshakeError::Interrupted(_) => timed_out(),
    }
}

/// Run a handshake to the end. A socket timeout interrupts it; it resumes
/// until [`Sock`]'s deadline turns the next read into `TimedOut`.
fn drive<R>(
    mut r: Result<R::FinalResult, tungstenite::HandshakeError<R>>,
) -> io::Result<R::FinalResult>
where
    R: tungstenite::handshake::HandshakeRole,
{
    loop {
        match r {
            Ok(v) => return Ok(v),
            Err(tungstenite::HandshakeError::Interrupted(mid)) => r = mid.handshake(),
            Err(e) => return Err(handshake_err(e)),
        }
    }
}

/// After the handshake: no deadline, reads wake every [`POLL`], writes give
/// up after 30 s.
fn arm(ws: &mut Ws) {
    let sock = match ws.get_mut() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => &mut s.sock,
        _ => return,
    };
    sock.deadline = None;
    // Windows waits in `wait_readable` instead.
    #[cfg(not(windows))]
    let _ = sock.tcp.set_read_timeout(Some(POLL));
    let _ = sock.tcp.set_write_timeout(Some(Duration::from_secs(30)));
}

/// Client handshake on a connected stream, finished by `deadline`.
fn client(
    request: tungstenite::handshake::client::Request,
    tcp: TcpStream,
    tls: bool,
    deadline: Instant,
) -> io::Result<Ws> {
    let _ = tcp.set_nodelay(true);
    let sock = Sock {
        tcp,
        deadline: Some(deadline),
    };
    let connector = if tls {
        Connector::Rustls(tls_config())
    } else {
        Connector::Plain
    };
    let (mut ws, _) = drive(client_tls_with_config(
        request,
        sock,
        Some(config()),
        Some(connector),
    ))?;
    arm(&mut ws);
    Ok(ws)
}

/// Connect to a `ws://` or `wss://` URL (TLS only for `wss`). TCP connect,
/// TLS and the WebSocket handshake together take at most `timeout`; the DNS
/// lookup before them is the system resolver's and is not bounded by it.
pub(crate) fn connect(url: &str, timeout: Duration) -> io::Result<Ws> {
    let deadline = Instant::now() + timeout;
    let request = url.into_client_request().map_err(other)?;
    let uri = request.uri();
    let tls = match uri.scheme_str() {
        Some("wss") => true,
        Some("ws") => false,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "link: not a ws(s) URL",
            ));
        }
    };
    let host = uri
        .host()
        .ok_or_else(|| other("link: no host in the URL"))?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let mut last = io::Error::new(io::ErrorKind::NotFound, "link: no addresses");
    for addr in (host, port).to_socket_addrs()? {
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(timed_out)?;
        match TcpStream::connect_timeout(&addr, left) {
            Ok(tcp) => return client(request, tcp, tls, deadline),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Connect to a LAN listener at `addr`: TCP connect and handshake within
/// `timeout` overall.
pub(crate) fn connect_addr(addr: SocketAddr, timeout: Duration) -> io::Result<Ws> {
    let deadline = Instant::now() + timeout;
    let tcp = TcpStream::connect_timeout(&addr, timeout)?;
    let request = format!("ws://{addr}/")
        .into_client_request()
        .map_err(other)?;
    client(request, tcp, false, deadline)
}

/// Server side of the LAN handshake on an accepted stream, finished within
/// `timeout` overall.
pub(crate) fn accept(tcp: TcpStream, timeout: Duration) -> io::Result<Ws> {
    let _ = tcp.set_nodelay(true);
    let sock = Sock {
        tcp,
        deadline: Some(Instant::now() + timeout),
    };
    let mut ws = drive(tungstenite::accept_with_config(
        MaybeTlsStream::Plain(sock),
        Some(config()),
    ))?;
    arm(&mut ws);
    Ok(ws)
}

pub(crate) enum Got {
    Binary(Vec<u8>),
    Text(String),
    /// Nothing whole arrived within [`POLL`].
    Idle,
    /// Only a control frame (ping or pong) arrived: the peer is alive.
    Alive,
    /// The peer closed the connection; its close code if it sent one.
    Closed(Option<u16>),
    /// The connection failed, or ended without a close frame.
    Failed(io::Error),
}

/// One read, waiting at most [`POLL`].
pub(crate) fn read(ws: &mut Ws) -> Got {
    match ws.read() {
        Ok(Message::Binary(b)) => Got::Binary(b.to_vec()),
        Ok(Message::Text(t)) => Got::Text(t.to_string()),
        Ok(Message::Close(f)) => {
            // Send tungstenite's queued close reply.
            let _ = ws.flush();
            Got::Closed(f.map(|f| u16::from(f.code)))
        }
        Ok(_) => Got::Alive,
        Err(Error::Io(e))
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
            ) =>
        {
            Got::Idle
        }
        Err(e) => Got::Failed(into_io(e)),
    }
}

/// Close politely; errors don't matter at this point.
pub(crate) fn close(ws: &mut Ws) {
    let _ = ws.close(None);
    // Flush the close frame; the peer's reply, EOF or the poll timeout ends
    // the wait.
    for _ in 0..4 {
        if ws.read().is_err() {
            break;
        }
    }
    let _ = ws.flush();
}

/// Whether a text frame is a relay control frame (`{"t":"relay.…"}`).
pub(crate) fn is_relay_control(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("t")?.as_str().map(|t| t.starts_with("relay.")))
        .unwrap_or(false)
}

/// A `Wire` over one WebSocket: one binary message per frame. On a relay
/// socket, relay control text frames are consumed here; any other text frame
/// is a protocol error that closes the wire.
pub(crate) struct WsWire {
    ws: Option<Ws>,
    relay: bool,
    live: Liveness,
}

impl WsWire {
    pub(crate) fn new(ws: Ws, relay: bool) -> WsWire {
        Self::with_keepalive(ws, relay, KEEPALIVE)
    }

    pub(crate) fn with_keepalive(ws: Ws, relay: bool, keepalive: Duration) -> WsWire {
        WsWire {
            ws: Some(ws),
            relay,
            live: Liveness::new(keepalive),
        }
    }
}

impl Wire for WsWire {
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        let ws = self.ws.as_mut().ok_or_else(aborted)?;
        if frame.len() > FRAME_MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "link: frame over 1 MiB",
            ));
        }
        if let Err(e) = ws.send(Message::binary(frame.to_vec())) {
            self.ws = None;
            return Err(aborted_by(&into_io(e)));
        }
        Ok(())
    }

    fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            let ws = self.ws.as_mut().ok_or_else(aborted)?;
            let got = read(ws);
            if !matches!(got, Got::Idle) {
                self.live.heard();
            }
            match got {
                Got::Binary(b) => return Ok(Some(b)),
                Got::Text(t) if self.relay && is_relay_control(&t) => {}
                Got::Text(_) => {
                    self.close();
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "link: text frame from the peer",
                    ));
                }
                Got::Idle | Got::Alive => {
                    if self.live.idle(ws) {
                        self.close();
                        return Err(dead_peer());
                    }
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Ok(None);
                    }
                }
                Got::Closed(_) => {
                    self.ws = None;
                    return Err(aborted());
                }
                Got::Failed(e) => {
                    self.ws = None;
                    return Err(aborted_by(&e));
                }
            }
        }
    }

    fn close(&mut self) {
        if let Some(mut ws) = self.ws.take() {
            close(&mut ws);
        }
    }
}

impl Drop for WsWire {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A local WebSocket peer. With `answer` it keeps reading (so it answers
    /// pings) until `stop`; without, it accepts and then goes silent.
    pub(crate) fn peer(
        answer: bool,
        stop: Arc<AtomicBool>,
    ) -> (SocketAddr, std::thread::JoinHandle<()>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (tcp, _) = l.accept().unwrap();
            let mut ws = accept(tcp, Duration::from_secs(5)).unwrap();
            while !stop.load(Ordering::SeqCst) {
                if answer {
                    if let Got::Closed(_) | Got::Failed(_) = read(&mut ws) {
                        break;
                    }
                } else {
                    std::thread::sleep(POLL);
                }
            }
        });
        (addr, t)
    }

    #[test]
    fn silent_peer_is_dead_after_two_and_a_half_keepalives() {
        let stop = Arc::new(AtomicBool::new(false));
        let (addr, t) = peer(false, stop.clone());
        let ws = connect_addr(addr, Duration::from_secs(5)).unwrap();
        let ka = Duration::from_millis(100);
        let mut w = WsWire::with_keepalive(ws, false, ka);
        let start = Instant::now();
        let e = w.recv(Some(Duration::from_secs(10))).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        let took = start.elapsed();
        assert!(
            took >= ka * 5 / 2 && took < Duration::from_secs(5),
            "{took:?}"
        );
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap();
    }

    #[test]
    fn answering_peer_stays_alive() {
        let stop = Arc::new(AtomicBool::new(false));
        let (addr, t) = peer(true, stop.clone());
        let ws = connect_addr(addr, Duration::from_secs(5)).unwrap();
        let ka = Duration::from_millis(100);
        let mut w = WsWire::with_keepalive(ws, false, ka);
        // Ten keepalives of silence apart from pongs: still up.
        assert!(w.recv(Some(ka * 10)).unwrap().is_none());
        stop.store(true, Ordering::SeqCst);
        w.close();
        t.join().unwrap();
    }

    #[test]
    fn liveness_ignores_own_silence() {
        let stop = Arc::new(AtomicBool::new(false));
        let (addr, t) = peer(true, stop.clone());
        let ws = connect_addr(addr, Duration::from_secs(5)).unwrap();
        let ka = Duration::from_millis(100);
        let mut w = WsWire::with_keepalive(ws, false, ka);
        // The owner isn't reading for 3 keepalives (a SAS confirm wait).
        std::thread::sleep(ka * 3);
        // Then reads against a peer that answers pings: still alive.
        assert!(w.recv(Some(ka * 6)).unwrap().is_none());
        stop.store(true, Ordering::SeqCst);
        w.close();
        t.join().unwrap();
    }

    #[test]
    fn liveness_detects_unanswered_pings() {
        let stop = Arc::new(AtomicBool::new(false));
        let (addr, t) = peer(false, stop.clone());
        let ws = connect_addr(addr, Duration::from_secs(5)).unwrap();
        let ka = Duration::from_millis(100);
        let mut w = WsWire::with_keepalive(ws, false, ka);
        let start = Instant::now();
        let e = w.recv(Some(Duration::from_secs(10))).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() <= ka * 5 / 2 + Duration::from_secs(1));
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap();
    }

    /// Frames that land just as a read's wait runs out arrive whole and in
    /// order. On Windows, a receive with a timeout (`SO_RCVTIMEO`) that is
    /// given up while its data is being delivered fails with `WSA_IO_PENDING`
    /// and the bytes are lost, so reads there must not use one.
    ///
    /// Chance rarely hits the race, so each pair aims for it: a
    /// thread at a higher priority holds the reader's core past the end of
    /// the read's wait, so the read gives up when the core is let go, and the
    /// sender moves its frame earlier after a miss and later after a hit.
    /// Other systems run the same exchange without holding the core.
    #[test]
    fn frames_arriving_as_a_read_times_out_are_not_lost() {
        let end = Instant::now() + Duration::from_secs(4);
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        // Each on its own core, leaving half the machine alone.
        let pairs: Vec<_> = (0..(cores / 2).clamp(1, 8) as u32)
            .map(|core| std::thread::spawn(move || close_calls(core, end)))
            .collect();
        let bad: Vec<_> = pairs.into_iter().filter_map(|p| p.join().err()).collect();
        assert!(bad.is_empty(), "{} connections failed", bad.len());
    }

    fn spin_until(t: Instant) {
        let left = t.saturating_duration_since(Instant::now());
        std::thread::sleep(left.saturating_sub(Duration::from_millis(2)));
        while Instant::now() < t {
            std::hint::spin_loop();
        }
    }

    /// One reader and one sender, a frame per read until `end`.
    fn close_calls(core: u32, end: Instant) {
        // Past the end of a POLL wait, which Windows can stretch by a system
        // tick (15.6 ms).
        const HOLD: Duration = Duration::from_millis(40);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let (hold, holds) = std::sync::mpsc::channel::<Instant>();
        let holder = std::thread::spawn(move || {
            pin(core, true);
            for start in holds {
                std::thread::sleep(POLL / 2);
                while start.elapsed() < HOLD {
                    std::hint::spin_loop();
                }
            }
        });
        let (go, sends) = std::sync::mpsc::channel::<Instant>();
        let sender = std::thread::spawn(move || {
            let mut ws = connect_addr(addr, Duration::from_secs(5)).unwrap();
            for (n, at) in (0u64..).zip(sends) {
                spin_until(at);
                if ws.send(Message::binary(n.to_be_bytes().to_vec())).is_err() {
                    break;
                }
            }
        });
        pin(core, false);
        let mut ws = accept(l.accept().unwrap().0, Duration::from_secs(5)).unwrap();
        // How long before the core is let go the frame is sent.
        let mut early = Duration::from_micros(15);
        let mut n = 0u64;
        while Instant::now() < end {
            let start = Instant::now();
            hold.send(start).unwrap();
            go.send(start + HOLD - early).unwrap();
            let mut missed = false;
            loop {
                match read(&mut ws) {
                    Got::Binary(b) => {
                        assert_eq!(b, n.to_be_bytes(), "a frame was lost");
                        break;
                    }
                    Got::Idle => missed = true,
                    Got::Failed(e) => panic!("the connection failed at frame {n}: {e}"),
                    _ => panic!("the connection closed at frame {n}"),
                }
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "frame {n} never came"
                );
            }
            // Uneven steps, so pairs don't settle on one spot.
            let step = Duration::from_nanos(500 + n * 700 % 3000);
            early = if missed {
                early + step
            } else {
                early.saturating_sub(step)
            };
            n += 1;
        }
        drop((hold, go));
        holder.join().unwrap();
        sender.join().unwrap();
    }

    /// Pin this thread to `core`, optionally at a raised priority.
    #[cfg(windows)]
    fn pin(core: u32, raise: bool) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        // SAFETY: plain calls on the current thread's pseudo handle.
        unsafe {
            SetThreadAffinityMask(GetCurrentThread(), 1 << core);
            if raise {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            }
        }
    }

    #[cfg(not(windows))]
    fn pin(_core: u32, _raise: bool) {}
}
