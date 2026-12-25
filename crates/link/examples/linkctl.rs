//! `linkctl`: a command-line link device, for testing a desktop.
//!
//! ```text
//! linkctl pair <code | sai-link:1?...>   pair (typed code via the relay, or a QR text)
//! linkctl list                           paired desktops, and whether each answers
//! linkctl projects                       workspaces.list
//! linkctl new-chat <project> <provider>  chat.new
//! linkctl send <chat> <text>             chat.send
//! linkctl watch <topic>                  subscribe and print events as JSON lines
//! linkctl req <op> [json args]           any request, its answer as JSON
//! ```
//!
//! State lives in `$SAI_LINK_HOME` (default `~/.local/share/sai-link-cli`).
//! The relay is `$SAI_LINK_RELAY` or the default; `$SAI_LINK_NAME` names this
//! device (default `linkctl`); `$SAI_LINK_DESKTOP` picks a desktop by name or
//! id when several are paired.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Value, json};

use sai_link::proto::ops;
use sai_link::{ClientEvent, DesktopId, LinkClient, Pairing, PairingStore, PeerKind};

const TIMEOUT: Duration = Duration::from_secs(30);

fn home() -> PathBuf {
    if let Some(h) = std::env::var_os("SAI_LINK_HOME").filter(|h| !h.is_empty()) {
        return PathBuf::from(h);
    }
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    base.join(".local/share/sai-link-cli")
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: linkctl pair <code|qr> | list | projects | new-chat <project> <provider> | \
         send <chat> <text> | watch <topic> | req <op> [json]"
    );
    ExitCode::from(2)
}

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("linkctl: {msg}");
    ExitCode::from(1)
}

fn desktop(dir: &std::path::Path) -> Result<Pairing, String> {
    let store = PairingStore::load(dir).map_err(|e| e.to_string())?;
    let want = std::env::var("SAI_LINK_DESKTOP").ok();
    let mut found = store.list().iter().filter(|p| match &want {
        Some(w) => &p.name == w || DesktopId::of(&p.public).0 == *w,
        None => true,
    });
    match (found.next(), found.next()) {
        (Some(p), None) => Ok(p.clone()),
        (None, _) => Err("not paired (run `linkctl pair <code>`)".into()),
        (Some(_), Some(_)) => Err("several desktops paired; set SAI_LINK_DESKTOP".into()),
    }
}

fn connect(dir: &std::path::Path) -> Result<LinkClient, String> {
    let p = desktop(dir)?;
    LinkClient::connect(dir.to_path_buf(), p)
        .map_err(|e| format!("not paired, or the desktop is unreachable: {e}"))
}

fn print(v: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
    );
}

fn pair(dir: &std::path::Path, code: &str) -> ExitCode {
    let name = std::env::var("SAI_LINK_NAME").unwrap_or_else(|_| "linkctl".into());
    let r = if code.starts_with("sai-link:") {
        sai_link::pair_with_qr(dir, code, &name, PeerKind::Desktop)
    } else {
        sai_link::pair_with_code(dir, &sai_link::relay_url(), code, &name, PeerKind::Desktop)
    };
    let (_p, sas, confirm) = match r {
        Ok(x) => x,
        Err(e) => return fail(e),
    };
    print!("Does the desktop show {sas}? [y/N] ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);
    if !line.trim().eq_ignore_ascii_case("y") {
        confirm.cancel();
        return fail("cancelled");
    }
    println!("Waiting for the desktop to allow it…");
    match confirm.matches() {
        Ok(p) => {
            println!("Paired with {}.", p.name);
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

fn list(dir: &std::path::Path) -> ExitCode {
    let store = match PairingStore::load(dir) {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    if store.list().is_empty() {
        return fail("not paired");
    }
    let mut code = ExitCode::SUCCESS;
    for p in store.list() {
        let id = DesktopId::of(&p.public).0;
        match LinkClient::connect(dir.to_path_buf(), p.clone()) {
            Ok(c) => {
                let h = c.host_info();
                println!(
                    "{}\t{id}\tconnected over {:?}\t{} {}\t{}",
                    p.name,
                    c.path(),
                    h.os,
                    h.app_version,
                    h.features.join(",")
                );
                c.close();
            }
            Err(e) => {
                println!("{}\t{id}\tnot paired, or unreachable: {e}", p.name);
                code = ExitCode::from(1);
            }
        }
    }
    code
}

fn request(dir: &std::path::Path, op: &str, args: Value) -> ExitCode {
    let c = match connect(dir) {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let r = c.request(op, args, TIMEOUT);
    c.close();
    match r {
        Ok(v) => {
            print(&v);
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

fn watch(dir: &std::path::Path, topic: &str) -> ExitCode {
    let c = match connect(dir) {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let rx = c.subscribe(topic, Value::Null);
    while let Ok(ev) = rx.recv_blocking() {
        let line = match ev {
            ClientEvent::Snapshot(d) => json!({"snapshot": true, "data": d}),
            ClientEvent::Event(d) => json!({"snapshot": false, "data": d}),
            ClientEvent::Lost => return fail(format!("subscription to {topic} ended")),
        };
        println!("{line}");
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = home();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["pair", code @ ..] if !code.is_empty() => pair(&dir, &code.join(" ")),
        ["list"] => list(&dir),
        ["projects"] => request(&dir, ops::WORKSPACES_LIST, json!({})),
        ["new-chat", project, provider] => request(
            &dir,
            ops::CHAT_NEW,
            json!({"project": project, "provider": provider}),
        ),
        ["send", chat, text @ ..] if !text.is_empty() => request(
            &dir,
            ops::CHAT_SEND,
            json!({"chat_id": chat, "text": text.join(" ")}),
        ),
        ["watch", topic] => watch(&dir, topic),
        ["req", op, rest @ ..] => match serde_json::from_str::<Value>(&rest.join(" ")) {
            Ok(args) => request(&dir, op, args),
            Err(_) if rest.is_empty() => request(&dir, op, json!({})),
            Err(e) => fail(format!("bad json args: {e}")),
        },
        _ => usage(),
    }
}
