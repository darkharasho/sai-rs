//! Blocking WebSocket plumbing shared by the LAN and relay transports, and
//! `WsWire`, the `Wire` over one WebSocket.

use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tungstenite::{
    Connector, Error, Message, WebSocket, client::IntoClientRequest, client_tls_with_config,
    protocol::WebSocketConfig, stream::MaybeTlsStream,
};

use crate::wire::{Wire, aborted};

pub(crate) type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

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

fn handshake_err<S>(e: tungstenite::HandshakeError<S>) -> io::Error
where
    S: tungstenite::handshake::HandshakeRole,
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
        tungstenite::HandshakeError::Interrupted(_) => {
            io::Error::new(io::ErrorKind::TimedOut, "link: handshake timed out")
        }
    }
}

/// After a handshake: reads wake every [`POLL`], writes give up after 30 s.
fn arm(stream: &TcpStream) {
    let _ = stream.set_read_timeout(Some(POLL));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
}

/// Connect to a `ws://` or `wss://` URL (TLS only for `wss`) and finish the
/// WebSocket handshake within `timeout`.
pub(crate) fn connect(url: &str, timeout: Duration) -> io::Result<Ws> {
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
    let mut stream = None;
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = e,
        }
    }
    let stream = stream.ok_or(last)?;
    let _ = stream.set_nodelay(true);
    // The socket options are shared with the clone, so it can re-arm them
    // once the stream has moved into the WebSocket.
    let handle = stream.try_clone()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let connector = if tls {
        Connector::Rustls(tls_config())
    } else {
        Connector::Plain
    };
    let (ws, _) = client_tls_with_config(request, stream, Some(config()), Some(connector))
        .map_err(handshake_err)?;
    arm(&handle);
    Ok(ws)
}

/// Server side of the LAN handshake on an accepted stream.
pub(crate) fn accept(stream: TcpStream, timeout: Duration) -> io::Result<Ws> {
    let _ = stream.set_nodelay(true);
    let handle = stream.try_clone()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let ws = tungstenite::accept_with_config(MaybeTlsStream::Plain(stream), Some(config()))
        .map_err(handshake_err)?;
    arm(&handle);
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
        Ok(Message::Close(f)) => Got::Closed(f.map(|f| u16::from(f.code))),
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
