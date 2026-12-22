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

use crate::wire::{Wire, aborted};

pub(crate) type Ws = WebSocket<MaybeTlsStream<Sock>>;

/// The relay's frame limit (1 MiB); the host's mux header rides on top.
pub(crate) const FRAME_MAX: usize = 1 << 20;

/// How long one blocked read waits, so owners can check their deadlines,
/// flags and queues.
pub(crate) const POLL: Duration = Duration::from_millis(20);

/// Idle sockets send a ping this often so middleboxes keep them open.
pub(crate) const KEEPALIVE: Duration = Duration::from_secs(30);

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

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "link: handshake timed out")
}

/// The TCP stream under every link WebSocket. While `deadline` is set (the
/// handshake) each read and write gets only the time left until it, so a
/// peer trickling bytes can't stretch the handshake; afterwards it is a
/// plain stream with the socket's own timeouts.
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

impl io::Read for Sock {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(left) = self.left()? {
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
    /// Nothing whole arrived within [`POLL`] (or only a control frame).
    Idle,
    /// The connection ended; the close code if the peer sent one.
    Closed(Option<u16>),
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
        Ok(_) => Got::Idle,
        Err(Error::Io(e))
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
            ) =>
        {
            Got::Idle
        }
        Err(_) => Got::Closed(None),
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
    last_ping: Instant,
}

impl WsWire {
    pub(crate) fn new(ws: Ws, relay: bool) -> WsWire {
        WsWire {
            ws: Some(ws),
            relay,
            last_ping: Instant::now(),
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
        if ws.send(Message::binary(frame.to_vec())).is_err() {
            self.ws = None;
            return Err(aborted());
        }
        Ok(())
    }

    fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            let ws = self.ws.as_mut().ok_or_else(aborted)?;
            match read(ws) {
                Got::Binary(b) => return Ok(Some(b)),
                Got::Text(t) if self.relay && is_relay_control(&t) => {}
                Got::Text(_) => {
                    self.close();
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "link: text frame from the peer",
                    ));
                }
                Got::Idle => {
                    if self.last_ping.elapsed() >= KEEPALIVE {
                        self.last_ping = Instant::now();
                        let _ = ws.send(Message::Ping(Vec::new().into()));
                    }
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Ok(None);
                    }
                }
                Got::Closed(_) => {
                    self.ws = None;
                    return Err(aborted());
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
