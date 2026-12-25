//! One sai-rs while it lives in the tray: launching it again (from the
//! menu, a file manager or a terminal) shows the running one instead of
//! starting a second copy.
//!
//! The running copy listens on a loopback port and writes the port and a
//! random token to `<data>/instance.json` (owner-only on Unix). A new
//! launch that finds the file sends its arguments there with the token and
//! exits once the running copy says `ok`; otherwise it starts as usual.
//! Only a copy with the tray on listens, and it stops (and removes the
//! file) before it quits or restarts into an update, so a new version never
//! hands itself to the old one.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};

/// Longest message a launch may send.
const MESSAGE_MAX: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
struct Info {
    port: u16,
    token: String,
}

/// What a second launch asks for.
#[derive(Serialize, Deserialize)]
struct Message {
    token: String,
    /// Its arguments (paths are made absolute first).
    args: Vec<String>,
}

fn info_path() -> PathBuf {
    sai_settings::data_dir().join("instance.json")
}

/// Hand `args` to a running sai-rs. True when it took them (this launch
/// should exit).
pub fn forward(args: &[String]) -> bool {
    forward_to(&info_path(), args)
}

fn forward_to(path: &Path, args: &[String]) -> bool {
    let Some(info) = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Info>(&b).ok())
    else {
        return false;
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let args: Vec<String> = args
        .iter()
        .map(|a| {
            if a.starts_with("--") || a.contains("://") {
                return a.clone();
            }
            let p = Path::new(a);
            if p.is_absolute() || !cwd.join(p).exists() {
                a.clone()
            } else {
                cwd.join(p).to_string_lossy().into_owned()
            }
        })
        .collect();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, info.port));
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
    let msg = Message {
        token: info.token,
        args,
    };
    let Ok(mut line) = serde_json::to_vec(&msg) else {
        return false;
    };
    line.push(b'\n');
    if s.write_all(&line).is_err() {
        return false;
    }
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply).is_ok() && reply.trim() == "ok"
}

/// Listening for later launches; dropping it stops and removes the file.
pub struct Server {
    path: PathBuf,
    token: String,
    stop: Arc<AtomicBool>,
    port: u16,
}

impl Server {
    /// Listen; each launch's arguments arrive on `tx`.
    pub fn start(tx: async_channel::Sender<Vec<String>>) -> std::io::Result<Server> {
        Self::start_at(info_path(), tx)
    }

    fn start_at(path: PathBuf, tx: async_channel::Sender<Vec<String>>) -> std::io::Result<Server> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let info = serde_json::to_vec(&Info {
            port,
            token: token.clone(),
        })
        .map_err(std::io::Error::other)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        sai_settings::write_atomic(&path, &info)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (stop2, want) = (stop.clone(), token.clone());
        std::thread::Builder::new()
            .name("instance".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if stop2.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(conn) = conn else { continue };
                    if let Some(args) = take(conn, &want) {
                        let _ = tx.send_blocking(args);
                    }
                }
            })?;
        Ok(Server {
            path,
            token,
            stop,
            port,
        })
    }
}

/// Read one launch's message; answer `ok` when its token is right.
fn take(conn: TcpStream, want: &str) -> Option<Vec<String>> {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(3)));
    let mut reader = BufReader::new(conn.try_clone().ok()?).take(MESSAGE_MAX as u64);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let msg: Message = serde_json::from_str(line.trim()).ok()?;
    let ok = msg.token.len() == want.len()
        && msg
            .token
            .bytes()
            .zip(want.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    if !ok {
        return None;
    }
    let mut conn = conn;
    conn.write_all(b"ok\n").ok()?;
    Some(msg.args)
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Remove the file only while it's still ours.
        let ours = std::fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Info>(&b).ok())
            .is_some_and(|i| i.token == self.token);
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
        // Wake the accept loop so its thread ends.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            Duration::from_millis(200),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_launch_hands_over_its_args() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instance.json");
        assert!(!forward_to(&path, &[]), "nothing running");
        let (tx, rx) = async_channel::unbounded();
        let server = Server::start_at(path.clone(), tx).unwrap();
        assert!(forward_to(&path, &["/tmp/x".into(), "--flag".into()]));
        assert_eq!(
            rx.recv_blocking().unwrap(),
            vec!["/tmp/x".to_string(), "--flag".to_string()]
        );
        drop(server);
        assert!(!path.exists(), "gone with the server");
        assert!(!forward_to(&path, &[]));
    }

    #[test]
    fn a_wrong_token_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instance.json");
        let (tx, rx) = async_channel::unbounded();
        let _server = Server::start_at(path.clone(), tx).unwrap();
        let mut info: Info = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        info.token = "x".repeat(info.token.len());
        let forged = dir.path().join("forged.json");
        std::fs::write(&forged, serde_json::to_vec(&info).unwrap()).unwrap();
        assert!(!forward_to(&forged, &[]));
        assert!(rx.try_recv().is_err());
    }
}
