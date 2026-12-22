//! The blocking WebSocket client both sides use.

use std::{
    io,
    net::{TcpStream, ToSocketAddrs},
    sync::Arc,
    time::Duration,
};

use tungstenite::{
    Connector, Error, Message, WebSocket, client::IntoClientRequest, client_tls_with_config,
    protocol::WebSocketConfig, stream::MaybeTlsStream,
};

pub(crate) type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

/// The relay's frame limit.
pub(crate) const FRAME_MAX: usize = 1 << 20;

/// How often a blocked read wakes up so its owner can check for commands.
const POLL: Duration = Duration::from_millis(50);

#[derive(Debug)]
pub(crate) enum ConnectError {
    /// The relay refused the upgrade with this HTTP status.
    Status(u16),
    Other(String),
}

// The replacement providers only add post-quantum key exchange, which
// this relay (Cloudflare) doesn't need from us.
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

/// Connect and finish the WebSocket handshake. After this, reads wake up
/// every [`POLL`] (see [`read`]).
pub(crate) fn connect(url: &str, timeout: Duration) -> Result<Ws, ConnectError> {
    let other = |e: &dyn std::fmt::Display| ConnectError::Other(e.to_string());
    let request = url.into_client_request().map_err(|e| other(&e))?;
    let uri = request.uri();
    let tls = uri.scheme_str() == Some("wss");
    let host = uri
        .host()
        .ok_or_else(|| other(&"no host in the relay URL"))?;
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let mut last = io::Error::other("no addresses");
    let mut stream = None;
    for addr in (host, port).to_socket_addrs().map_err(|e| other(&e))? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = e,
        }
    }
    let stream = stream.ok_or_else(|| other(&last))?;
    let _ = stream.set_nodelay(true);
    // Handshake with a generous timeout; keep a handle to switch it to the
    // short poll interval afterwards (the socket option is shared).
    let handle = stream.try_clone().map_err(|e| other(&e))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let connector = if tls {
        Connector::Rustls(tls_config())
    } else {
        Connector::Plain
    };
    let config = WebSocketConfig::default().max_message_size(Some(FRAME_MAX * 2));
    let (ws, _response) = client_tls_with_config(request, stream, Some(config), Some(connector))
        .map_err(|e| match e {
            tungstenite::HandshakeError::Failure(Error::Http(r)) => {
                ConnectError::Status(r.status().as_u16())
            }
            tungstenite::HandshakeError::Failure(e) => other(&e),
            tungstenite::HandshakeError::Interrupted(_) => other(&"handshake timed out"),
        })?;
    let _ = handle.set_read_timeout(Some(POLL));
    Ok(ws)
}

pub(crate) enum Read {
    Text(String),
    /// Nothing arrived within the poll interval.
    Idle,
    Closed(String),
}

/// Wait up to the poll interval for the next text frame.
pub(crate) fn read(ws: &mut Ws) -> Read {
    match ws.read() {
        Ok(Message::Text(t)) => Read::Text(t.to_string()),
        Ok(Message::Close(_)) => Read::Closed("the relay closed the connection".into()),
        Ok(_) => Read::Idle,
        Err(Error::Io(e))
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            Read::Idle
        }
        Err(Error::ConnectionClosed | Error::AlreadyClosed) => {
            Read::Closed("the relay closed the connection".into())
        }
        Err(e) => Read::Closed(format!("connection lost: {e}")),
    }
}

pub(crate) fn send(ws: &mut Ws, text: String) -> Result<(), String> {
    ws.send(Message::text(text)).map_err(|e| e.to_string())
}

pub(crate) fn ping(ws: &mut Ws) -> Result<(), String> {
    ws.send(Message::Ping(Vec::new().into()))
        .map_err(|e| e.to_string())
}

/// Close politely; errors don't matter at this point.
pub(crate) fn close(ws: &mut Ws) {
    let _ = ws.close(None);
    // Flush the close frame; the peer's reply (or EOF) ends the wait.
    for _ in 0..4 {
        if ws.read().is_err() {
            break;
        }
    }
    let _ = ws.flush();
}
