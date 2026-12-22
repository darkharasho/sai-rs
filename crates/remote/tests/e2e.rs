//! Helper and tech sessions talking through a mock relay that follows the
//! protocol in the design spec (section 1).

use std::{
    collections::HashMap,
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use sai_remote::{
    helper::{Event, HelperSession},
    proto::{Op, render},
    tech::{self, Status, TechError, TechSession},
};
use serde_json::json;
use tungstenite::{
    Message, WebSocket,
    handshake::server::{ErrorResponse, Request, Response},
};

// ---- mock relay ----------------------------------------------------------

enum To {
    Text(String),
    PeerJoined,
    PeerLeft,
}

struct Room {
    helper: Sender<To>,
    tech: Option<Sender<To>>,
    used: bool,
}

type Rooms = Arc<Mutex<HashMap<String, Room>>>;

/// Returns the relay's `ws://` URL.
fn mock_relay() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let rooms: Rooms = Arc::default();
    let next = Arc::new(AtomicU32::new(482_913_557));
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (rooms, next) = (rooms.clone(), next.clone());
            thread::spawn(move || serve(stream, rooms, next));
        }
    });
    url
}

fn serve(stream: TcpStream, rooms: Rooms, next: Arc<AtomicU32>) {
    let mut path = String::new();
    let mut deny = false;
    let mut joined: Option<(String, Receiver<To>)> = None;
    let cb = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        path = req.uri().path().to_string();
        let mut rooms = rooms.lock().unwrap();
        if let Some(code) = path.strip_prefix("/v1/tech/") {
            match rooms.get_mut(code) {
                Some(room) if room.tech.is_none() && !room.used => {
                    let (tx, rx) = mpsc::channel();
                    room.tech = Some(tx);
                    room.used = true;
                    let _ = room.helper.send(To::PeerJoined);
                    joined = Some((code.to_string(), rx));
                }
                _ => deny = true,
            }
        } else if path == "/v1/helper" {
            let code = next.fetch_add(1, Ordering::SeqCst).to_string();
            let (tx, rx) = mpsc::channel();
            rooms.insert(
                code.clone(),
                Room {
                    helper: tx,
                    tech: None,
                    used: false,
                },
            );
            joined = Some((code, rx));
        } else {
            deny = true;
        }
        if deny {
            let mut r = ErrorResponse::new(Some("no".into()));
            *r.status_mut() = tungstenite::http::StatusCode::NOT_FOUND;
            return Err(r);
        }
        Ok(resp)
    };
    let Ok(mut ws) = tungstenite::accept_hdr(stream, cb) else {
        return;
    };
    let Some((code, inbox)) = joined else { return };
    let is_helper = path == "/v1/helper";
    ws.get_ref()
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    if is_helper {
        let hello = json!({"t":"relay.code","code":code,"expires_in":900});
        ws.send(Message::text(hello.to_string())).unwrap();
    }
    let peer = |rooms: &Rooms| -> Option<Sender<To>> {
        let rooms = rooms.lock().unwrap();
        let room = rooms.get(&code)?;
        if is_helper {
            room.tech.clone()
        } else {
            Some(room.helper.clone())
        }
    };
    loop {
        match inbox.try_recv() {
            Ok(To::Text(t)) => {
                if ws.send(Message::text(t)).is_err() {
                    break;
                }
            }
            Ok(To::PeerJoined) => {
                let _ = ws.send(Message::text(json!({"t":"relay.peer_joined"}).to_string()));
            }
            Ok(To::PeerLeft) => {
                let _ = ws.send(Message::text(json!({"t":"relay.peer_left"}).to_string()));
                break;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                // Frames from peers that claim to be the relay are dropped.
                if !t.contains("\"t\":\"relay.")
                    && let Some(p) = peer(&rooms)
                {
                    let _ = p.send(To::Text(t.to_string()));
                }
            }
            Ok(Message::Close(_)) | Err(tungstenite::Error::ConnectionClosed) => break,
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
            Ok(_) => {}
        }
    }
    if let Some(p) = peer(&rooms) {
        let _ = p.send(To::PeerLeft);
    }
    if is_helper {
        rooms.lock().unwrap().remove(&code);
    }
    close(&mut ws);
}

fn close(ws: &mut WebSocket<TcpStream>) {
    let _ = ws.close(None);
    let _ = ws.flush();
}

// ---- helpers -------------------------------------------------------------

fn recv(rx: &async_channel::Receiver<Event>) -> Event {
    let t = Instant::now();
    loop {
        match rx.try_recv() {
            Ok(e) => return e,
            Err(async_channel::TryRecvError::Closed) => panic!("events closed"),
            Err(_) if t.elapsed() > Duration::from_secs(20) => panic!("no event in 20s"),
            Err(_) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("sai-remote-e2e-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Start a helper and a tech connecting with its code (typed with spaces).
/// Returns once the helper sees the peer.
type TechJoin = thread::JoinHandle<Result<(TechSession, sai_remote::proto::Hello), TechError>>;

fn pair(relay: &str) -> (HelperSession, async_channel::Receiver<Event>, TechJoin) {
    let (helper, events) = HelperSession::start_at(relay).unwrap();
    let Event::Code { code, expires_in } = recv(&events) else {
        panic!("code first")
    };
    assert_eq!(expires_in, 900);
    assert_eq!(code.len(), 9);
    let typed = sai_remote::display_code(&code).replace(' ', "  - ");
    let relay = relay.to_string();
    let tech = thread::spawn(move || TechSession::connect(&relay, &typed));
    assert_eq!(recv(&events), Event::PeerJoined);
    (helper, events, tech)
}

// ---- tests ---------------------------------------------------------------

#[test]
fn allow_then_work_then_disconnect() {
    let relay = mock_relay();
    let (helper, events, tech) = pair(&relay);
    helper.allow();
    let (tech, hello) = tech.join().unwrap().unwrap();
    assert_eq!(hello.os, std::env::consts::OS);
    assert!(matches!(tech.status(), Status::Connected(_)));

    // run
    let op = Op::Run {
        command: "echo hi".into(),
        cwd: None,
        timeout_s: None,
    };
    let out = tech.request(op.clone()).unwrap();
    assert_eq!(out["exit_code"], 0);
    assert_eq!(out["stdout"].as_str().unwrap().trim(), "hi");
    assert!(render(&op, &out).contains("exit code: 0"));
    let Event::Request {
        id,
        summary,
        needs_approval,
    } = recv(&events)
    else {
        panic!()
    };
    assert_eq!((summary.as_str(), needs_approval), ("Run: echo hi", false));
    let Event::Done {
        id: done_id,
        ok,
        detail,
        ..
    } = recv(&events)
    else {
        panic!()
    };
    assert_eq!((done_id, ok), (id, true));
    assert!(detail.contains("hi"));

    // write, read, list
    let dir = tmp("files");
    let file = dir.join("note.txt").display().to_string();
    tech.request(Op::WriteFile {
        path: file.clone(),
        content: "hello there".into(),
    })
    .unwrap();
    let r = tech
        .request(Op::ReadFile {
            path: file,
            offset: Some(6),
            max_bytes: None,
        })
        .unwrap();
    assert_eq!(r["content"], "there");
    let l = tech
        .request(Op::ListDir {
            path: dir.display().to_string(),
        })
        .unwrap();
    assert_eq!(l["entries"][0]["name"], "note.txt");
    let e = tech
        .request(Op::ReadFile {
            path: "/no/such/file".into(),
            offset: None,
            max_bytes: None,
        })
        .unwrap_err();
    assert!(matches!(e, TechError::Failed(_)), "{e:?}");
    assert!(tech.request(Op::SystemInfo {}).unwrap()["arch"].is_string());
    while events.try_recv().is_ok() {}

    // confirm each: decline, then approve
    helper.set_confirm_each(true);
    assert!(helper.confirm_each());
    let t2 = tech.clone();
    let declined = thread::spawn(move || {
        t2.request(Op::Run {
            command: "echo no".into(),
            cwd: None,
            timeout_s: None,
        })
    });
    let Event::Request {
        id, needs_approval, ..
    } = recv(&events)
    else {
        panic!()
    };
    assert!(needs_approval);
    helper.decline(id);
    let Event::Done { ok, detail, .. } = recv(&events) else {
        panic!()
    };
    assert!(!ok);
    assert_eq!(detail, "the user declined this request");
    assert_eq!(
        declined.join().unwrap().unwrap_err(),
        TechError::Failed("the user declined this request".into())
    );

    let t2 = tech.clone();
    let approved = thread::spawn(move || {
        t2.request(Op::Run {
            command: "echo yes".into(),
            cwd: None,
            timeout_s: None,
        })
    });
    let Event::Request { id, .. } = recv(&events) else {
        panic!()
    };
    helper.approve(id);
    assert_eq!(
        approved.join().unwrap().unwrap()["stdout"]
            .as_str()
            .unwrap()
            .trim(),
        "yes"
    );
    assert!(matches!(recv(&events), Event::Done { ok: true, .. }));

    // Switching confirm-each off runs what is waiting.
    let t2 = tech.clone();
    let waiting = thread::spawn(move || {
        t2.request(Op::Run {
            command: "echo later".into(),
            cwd: None,
            timeout_s: None,
        })
    });
    assert!(matches!(
        recv(&events),
        Event::Request {
            needs_approval: true,
            ..
        }
    ));
    helper.set_confirm_each(false);
    assert_eq!(
        waiting.join().unwrap().unwrap()["stdout"]
            .as_str()
            .unwrap()
            .trim(),
        "later"
    );
    assert!(matches!(recv(&events), Event::Done { ok: true, .. }));

    // The tech side hangs up.
    tech.disconnect();
    let Event::Ended { reason } = recv(&events) else {
        panic!()
    };
    assert_eq!(reason, "The person helping you ended the session.");
    let t = Instant::now();
    while !matches!(tech.status(), Status::Ended(_)) {
        assert!(t.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        tech.request(Op::SystemInfo {}).unwrap_err(),
        TechError::Ended("you disconnected".into())
    );
    // Nothing follows Ended.
    thread::sleep(Duration::from_millis(100));
    assert!(events.try_recv().is_err());
}

#[test]
fn helper_ends_the_session() {
    let relay = mock_relay();
    let (helper, events, tech) = pair(&relay);
    helper.allow();
    let (tech, _) = tech.join().unwrap().unwrap();
    helper.end();
    let Event::Ended { reason } = recv(&events) else {
        panic!()
    };
    assert_eq!(reason, "You ended the session.");
    let t = Instant::now();
    while tech.status().is_active() {
        assert!(t.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(10));
    }
    assert!(matches!(tech.status(), Status::Ended(_)));
}

#[test]
fn deny() {
    let relay = mock_relay();
    let (helper, events, tech) = pair(&relay);
    helper.deny();
    assert!(matches!(tech.join().unwrap(), Err(TechError::Denied)));
    let Event::Ended { reason } = recv(&events) else {
        panic!()
    };
    assert_eq!(reason, "You said no, so nobody was connected.");
}

#[test]
fn wrong_codes_fail_and_rooms_are_single_use() {
    let relay = mock_relay();
    assert!(matches!(
        TechSession::connect(&relay, "123 456 789"),
        Err(TechError::NoSuchCode)
    ));
    assert!(matches!(
        TechSession::connect(&relay, "12"),
        Err(TechError::BadCode)
    ));

    let (helper, events) = HelperSession::start_at(&relay).unwrap();
    let Event::Code { code, .. } = recv(&events) else {
        panic!()
    };
    let (mut first, _) = tungstenite::connect(format!("{relay}/v1/tech/{code}")).unwrap();
    assert_eq!(recv(&events), Event::PeerJoined);
    assert!(matches!(
        TechSession::connect(&relay, &code),
        Err(TechError::NoSuchCode)
    ));

    // A request before Allow is refused, not run.
    first
        .send(Message::text(
            r#"{"t":"req","id":1,"op":"run","command":"echo sneaky"}"#,
        ))
        .unwrap();
    let Message::Text(t) = first.read().unwrap() else {
        panic!()
    };
    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
    assert_eq!(
        (v["t"].as_str(), v["ok"].as_bool(), v["id"].as_u64()),
        (Some("res"), Some(false), Some(1))
    );
    // A peer pretending to be the relay doesn't reach the helper.
    first
        .send(Message::text(r#"{"t":"relay.peer_left"}"#))
        .unwrap();
    thread::sleep(Duration::from_millis(200));
    assert!(events.try_recv().is_err());
    helper.end();
    assert!(matches!(recv(&events), Event::Ended { .. }));
}

#[test]
fn dropping_the_helper_ends_the_session() {
    let relay = mock_relay();
    let (helper, events, tech) = pair(&relay);
    helper.allow();
    let (tech, _) = tech.join().unwrap().unwrap();
    drop(helper);
    assert!(matches!(recv(&events), Event::Ended { .. }));
    let t = Instant::now();
    while tech.status().is_active() {
        assert!(t.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn unreachable_relay_is_an_ended_event() {
    let (_helper, events) = HelperSession::start_at("ws://127.0.0.1:1").unwrap();
    let Event::Ended { reason } = recv(&events) else {
        panic!()
    };
    assert!(
        reason.contains("Couldn't connect to the internet"),
        "{reason}"
    );
}

/// The process-global API (the only test that touches it).
#[test]
fn global_session() {
    let relay = mock_relay();
    assert_eq!(tech::status(), Status::Disconnected);
    assert_eq!(
        tech::request(Op::SystemInfo {}).unwrap_err(),
        TechError::NotConnected
    );
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let s = seen.clone();
    // The observer is process-global: other tests' sessions report here too.
    tech::set_observer(move |st| {
        s.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(st.to_string())
    });

    let (helper, events) = HelperSession::start_at(&relay).unwrap();
    let Event::Code { code, .. } = recv(&events) else {
        panic!()
    };
    let r2 = relay.clone();
    let c = thread::spawn(move || tech::connect_at(&r2, &code));
    assert_eq!(recv(&events), Event::PeerJoined);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(tech::status(), Status::Connecting);
    assert_eq!(
        tech::connect_at(&relay, "111111111").unwrap_err(),
        TechError::AlreadyActive
    );
    helper.allow();
    c.join().unwrap().unwrap();
    assert!(matches!(tech::status(), Status::Connected(_)));
    let out = tech::request(Op::Run {
        command: "echo hi".into(),
        cwd: None,
        timeout_s: Some(10),
    })
    .unwrap();
    assert_eq!(out["stdout"].as_str().unwrap().trim(), "hi");
    tech::disconnect();
    assert_eq!(tech::status(), Status::Disconnected);
    assert!(matches!(recv(&events), Event::Request { .. }));
    assert!(matches!(recv(&events), Event::Done { .. }));
    assert!(matches!(recv(&events), Event::Ended { .. }));
    let has = |prefix: &str| {
        seen.lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|s| s.starts_with(prefix))
    };
    let t = Instant::now();
    while !(has("connected to") && has("session ended")) && t.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(10));
    }
    let seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    assert!(
        seen.iter().any(|s| s.starts_with("connected to")),
        "{seen:?}"
    );
    assert!(
        seen.iter().any(|s| s.starts_with("session ended")),
        "{seen:?}"
    );
}

/// Start a long command on the helper and return the pid it wrote.
#[cfg(unix)]
fn start_sleeper(
    tech: Arc<TechSession>,
    events: &async_channel::Receiver<Event>,
    name: &str,
) -> i32 {
    let pidfile = tmp(name).join("pid");
    let command = format!("echo $$ > {}; sleep 60 & sleep 60", pidfile.display());
    thread::spawn(move || {
        let _ = tech.request(Op::Run {
            command,
            cwd: None,
            timeout_s: Some(120),
        });
    });
    assert!(matches!(recv(events), Event::Request { .. }));
    let t = Instant::now();
    loop {
        if let Ok(s) = std::fs::read_to_string(&pidfile)
            && let Ok(pid) = s.trim().parse()
        {
            return pid;
        }
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "command never started"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn alive(pid: i32) -> bool {
    // Signal 0 only checks existence (a zombie still counts, but the shell is
    // reaped by the executor's wait()).
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(unix)]
#[test]
fn ending_the_session_kills_a_running_command() {
    let relay = mock_relay();
    let (helper, events, tech) = pair(&relay);
    helper.allow();
    let (tech, _) = tech.join().unwrap().unwrap();
    let pid = start_sleeper(Arc::new(tech), &events, "end-kills");
    assert!(alive(pid));
    helper.end();
    loop {
        if matches!(recv(&events), Event::Ended { .. }) {
            break;
        }
    }
    // Ended is sent only after the process tree is gone.
    assert!(!alive(pid), "command outlived the session");
}

#[cfg(unix)]
#[test]
fn the_tech_disconnecting_kills_a_running_command() {
    let relay = mock_relay();
    let (_helper, events, tech) = pair(&relay);
    _helper.allow();
    let (tech, _) = tech.join().unwrap().unwrap();
    let tech = Arc::new(tech);
    let pid = start_sleeper(tech.clone(), &events, "tech-kills");
    tech.disconnect();
    loop {
        if matches!(recv(&events), Event::Ended { .. }) {
            break;
        }
    }
    assert!(!alive(pid), "command outlived the session");
}
