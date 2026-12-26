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

pub(crate) type Ws = WebSocket<MaybeTlsStream<Sock>>;

/// The relay's frame limit.
pub(crate) const FRAME_MAX: usize = 1 << 20;

/// How often a blocked read wakes up so its owner can check for commands.
const POLL: Duration = Duration::from_millis(50);

/// The TCP stream under the WebSocket; a read waits at most `wait`.
#[derive(Debug)]
pub(crate) struct Sock {
    tcp: TcpStream,
    wait: Duration,
}

impl Sock {
    fn new(tcp: TcpStream, wait: Duration) -> Sock {
        let mut s = Sock { tcp, wait };
        s.set_wait(wait);
        s
    }

    fn set_wait(&mut self, wait: Duration) {
        self.wait = wait;
        // Windows waits in `wait_readable` instead.
        #[cfg(not(windows))]
        let _ = self.tcp.set_read_timeout(Some(wait));
    }
}

/// Wait until a read on `tcp` won't block, or fail with `TimedOut`. Windows
/// only, in place of a receive timeout, which there can lose data that
/// arrives just as time runs out (sai-link's ws.rs has the details and the
/// test).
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
        #[cfg(windows)]
        wait_readable(&self.tcp, self.wait)?;
        self.tcp.read(buf)
    }
}

impl io::Write for Sock {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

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
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    // Handshake with a generous timeout, then the short poll interval.
    let stream = Sock::new(stream, timeout);
    let connector = if tls {
        Connector::Rustls(tls_config())
    } else {
        Connector::Plain
    };
    let config = WebSocketConfig::default().max_message_size(Some(FRAME_MAX * 2));
    let (mut ws, _response) =
        client_tls_with_config(request, stream, Some(config), Some(connector)).map_err(
            |e| match e {
                tungstenite::HandshakeError::Failure(Error::Http(r)) => {
                    ConnectError::Status(r.status().as_u16())
                }
                tungstenite::HandshakeError::Failure(e) => other(&e),
                tungstenite::HandshakeError::Interrupted(_) => other(&"handshake timed out"),
            },
        )?;
    match ws.get_mut() {
        MaybeTlsStream::Plain(s) => s.set_wait(POLL),
        MaybeTlsStream::Rustls(s) => s.sock.set_wait(POLL),
        _ => {}
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, time::Instant};

    /// An idle read gives up after the poll interval, and the next message
    /// still arrives whole.
    #[test]
    fn idle_reads_time_out_and_lose_nothing() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let peer = std::thread::spawn(move || {
            let mut ws = tungstenite::accept(l.accept().unwrap().0).unwrap();
            for n in 0..5 {
                wait.recv().unwrap();
                ws.send(Message::text(format!("message {n}"))).unwrap();
            }
            let _ = wait.recv();
        });
        let mut ws = connect(&format!("ws://{addr}/"), Duration::from_secs(5)).unwrap();
        for n in 0..5 {
            let start = Instant::now();
            assert!(matches!(read(&mut ws), Read::Idle));
            assert!(start.elapsed() < Duration::from_secs(2));
            go.send(()).unwrap();
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                match read(&mut ws) {
                    Read::Text(t) => break assert_eq!(t, format!("message {n}")),
                    Read::Idle => assert!(Instant::now() < end, "message {n} never came"),
                    Read::Closed(e) => panic!("closed at message {n}: {e}"),
                }
            }
        }
        drop(go);
        peer.join().unwrap();
    }
}
