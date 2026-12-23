//! Terminals over link (docs/link-protocol.md, the `term.*` ops and the
//! `term/<id>` topic): list a project's terminals, make one, type into it,
//! and follow its screen.
//!
//! A project's terminals are its desktop terminal tabs and the terminals
//! devices made ([`ProjectModel::create_terminal`]). A device's terminal
//! lives in the project's model, held by this host for the device that
//! made it: it closes on `term.close`, or once that device has been gone
//! for [`PARK_TTL`] (as long as its subscriptions are kept). A device sizes
//! its own terminals; a desktop tab keeps the desktop's size, and a device
//! can type into it but not resize or close it.
//!
//! The screen travels as `sai-terminal` grid rows ([`Terminal::mirror`]):
//! a snapshot, then events with the rows that changed, the cursor, a new
//! title and the lines that scrolled into history. Output wakes the
//! terminal's watch, which sends at most one event per [`FRAME`], shared by
//! every subscription to that terminal.
//!
//! [`Terminal::mirror`]: sai_terminal::Terminal::mirror

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

use base64::Engine as _;
use gpui::{App, Entity, Subscription, Task};
use sai_link::{EventSink, PARK_TTL, Peer, proto::ops};
use sai_terminal::{Palette, Run, Scrolled, Since};
use serde_json::{Map, Value, json};

use super::{Reply, Shared, Topic, files, peers, register, str_arg};
use crate::project_model::{ProjectModel, Projects, TermLease, TermRef};

/// At most one event per terminal this often.
const FRAME: Duration = Duration::from_millis(33);
/// Most lines one event appends to the scrollback.
const SCROLL_MAX: usize = 1000;
/// How far back a full scrollback is searched for the screen's old top.
const MATCH_WINDOW: usize = 256;
/// Old top rows that must match to place a full scrollback's scroll.
const ANCHOR: usize = 4;
/// Most bytes one `term.input` takes (after base64).
const INPUT_MAX: usize = 1 << 20;
const COLS: std::ops::RangeInclusive<u64> = 2..=400;
const ROWS: std::ops::RangeInclusive<u64> = 2..=200;

/// Colours above `0xffffff` stand for ANSI index `n` (`SYM | n`) and the
/// default foreground and background: the device fills them in from its
/// own theme.
const SYM: u32 = 0x100_0000;
const FG: u32 = SYM | 0x100;
const BG: u32 = SYM | 0x101;
const PALETTE: Palette = Palette {
    ansi: ansi(),
    fg: FG,
    bg: BG,
    cursor: FG,
};

const fn ansi() -> [u32; 16] {
    let mut a = [0; 16];
    let mut i = 0;
    while i < 16 {
        a[i] = SYM | i as u32;
        i += 1;
    }
    a
}

type SubReply = mpsc::Sender<Result<u64, String>>;

/// Terminals devices made or follow.
#[derive(Default)]
pub(super) struct Terms {
    /// Device terminals this host holds, by id.
    held: HashMap<String, Held>,
    /// Terminals with subscribers, by id.
    watches: HashMap<String, Watch>,
}

/// A device's terminal, held for the device that made it.
struct Held {
    model: Entity<ProjectModel>,
    _lease: TermLease,
    creator: [u8; 32],
    /// Closes it once its creator has been gone for [`PARK_TTL`].
    expiry: Option<Task<()>>,
}

/// A followed terminal: what its subscribers have, and when they got it.
struct Watch {
    term: TermRef,
    base: Base,
    /// When the last event went out (the executor's clock).
    last: Option<Instant>,
    /// An event is due (waiting for [`FRAME`] to pass).
    pending: bool,
    /// Closed: the last event went out.
    gone: bool,
    _subs: Vec<Subscription>,
}

/// A terminal's screen as subscribers have it.
#[derive(Clone, Debug, PartialEq)]
struct Base {
    cols: usize,
    rows: Vec<Vec<Run>>,
    cursor: Option<(usize, usize)>,
    title: String,
    /// Where the last mirror left off (history size, which screen).
    since: Since,
    exited: bool,
    desktop: bool,
}

/// The shell device terminals run in tests, and its environment.
#[cfg(test)]
pub(super) struct TestShell {
    pub(super) program: String,
    pub(super) env: Vec<(String, String)>,
}

#[cfg(test)]
impl TestShell {
    /// `/bin/sh` with a plain prompt and no startup files, whatever the
    /// environment the tests run in sets (a distrobox's fancy `PS1`). On
    /// Windows, PowerShell (the app's own default there); tests give it a
    /// plain prompt themselves.
    pub(super) fn clean(home: &std::path::Path) -> Self {
        let env = [
            ("PS1", "$ "),
            ("PS2", "> "),
            ("ENV", ""),
            ("BASH_ENV", ""),
            ("PROMPT_COMMAND", ""),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .chain([("HOME".to_string(), home.to_string_lossy().into_owned())])
        .collect();
        TestShell {
            program: if cfg!(windows) {
                "powershell.exe"
            } else {
                "/bin/sh"
            }
            .into(),
            env,
        }
    }
}

#[cfg(test)]
impl gpui::Global for TestShell {}

/// The shell for a device terminal (the user's, outside tests) and extra
/// environment for it.
fn shell(cx: &App) -> (Option<String>, Vec<(String, String)>) {
    #[cfg(test)]
    if let Some(s) = cx.try_global::<TestShell>() {
        return (Some(s.program.clone()), s.env.clone());
    }
    let _ = cx;
    (None, Vec::new())
}

// ---- Requests ----

pub(super) fn request(
    st: &Shared,
    peer: &Peer,
    op: &str,
    args: &Value,
    reply: Reply,
    cx: &mut App,
) {
    let r = match op {
        ops::TERM_LIST => list(args, reply.clone(), cx),
        ops::TERM_CREATE => create(st, peer, args, reply.clone(), cx),
        ops::TERM_INPUT => input(args, cx).map(|v| {
            let _ = reply.send(Ok(v));
        }),
        ops::TERM_RESIZE => resize(args, cx).map(|v| {
            let _ = reply.send(Ok(v));
        }),
        ops::TERM_CLOSE => close(st, args, cx).map(|v| {
            let _ = reply.send(Ok(v));
        }),
        _ => Err(format!("unknown op: {op}")),
    };
    if let Err(e) = r {
        let _ = reply.send(Err(e));
    }
}

fn uint_arg(
    args: &Value,
    key: &str,
    range: std::ops::RangeInclusive<u64>,
) -> Result<usize, String> {
    args.get(key)
        .and_then(Value::as_u64)
        .filter(|n| range.contains(n))
        .map(|n| n as usize)
        .ok_or_else(|| format!("missing or bad argument: {key}"))
}

/// The model of the open project at canonical `root`.
fn model_at(root: &PathBuf, cx: &App) -> Option<Entity<ProjectModel>> {
    Projects::list(cx)
        .into_iter()
        .find(|m| Projects::root_of(m, cx).as_ref() == Some(root))
}

/// Terminal `id`, in whichever project has it.
fn find(id: &str, cx: &App) -> Option<(Entity<ProjectModel>, TermRef)> {
    Projects::list(cx)
        .into_iter()
        .find_map(|m| m.read(cx).terminal(id, cx).map(|t| (m.clone(), t)))
}

fn find_or_err(args: &Value, cx: &App) -> Result<(String, Entity<ProjectModel>, TermRef), String> {
    let id = str_arg(args, "id")?;
    let (model, term) = find(&id, cx).ok_or("unknown terminal")?;
    Ok((id, model, term))
}

fn owner(desktop: bool) -> &'static str {
    if desktop { "desktop" } else { "device" }
}

fn list(args: &Value, reply: Reply, cx: &mut App) -> Result<(), String> {
    let root = PathBuf::from(str_arg(args, "root")?);
    let roots = files::roots(cx);
    let check = cx
        .background_executor()
        .spawn(async move { files::project_of(&roots, &root) });
    cx.spawn(async move |cx| {
        let r = match check.await {
            Ok(root) => cx.update(|cx| {
                let model = model_at(&root, cx).ok_or("no such project")?;
                model.update(cx, |m, _| m.prune_terminals());
                let list: Vec<Value> = model
                    .read(cx)
                    .terminals(cx)
                    .into_iter()
                    .map(|(id, t)| {
                        json!({
                            "id": id,
                            "title": t.title(cx).unwrap_or_default(),
                            "owner": owner(t.is_desktop()),
                        })
                    })
                    .collect();
                Ok(Value::Array(list))
            }),
            Err(e) => Err(e),
        };
        let _ = reply.send(r);
    })
    .detach();
    Ok(())
}

fn create(
    st: &Shared,
    peer: &Peer,
    args: &Value,
    reply: Reply,
    cx: &mut App,
) -> Result<(), String> {
    let root = PathBuf::from(str_arg(args, "root")?);
    let cols = uint_arg(args, "cols", COLS)?;
    let rows = uint_arg(args, "rows", ROWS)?;
    // Relative to the root, or absolute; inside the project either way.
    let cwd = match args.get("cwd") {
        None | Some(Value::Null) => None,
        Some(Value::String(c)) => Some(root.join(c)),
        Some(_) => return Err("missing or bad argument: cwd".into()),
    };
    let roots = files::roots(cx);
    let check = cx.background_executor().spawn(async move {
        let root = files::project_of(&roots, &root)?;
        let Some(cwd) = cwd else {
            return Ok((root.clone(), root));
        };
        let (c, _) = files::inside(&roots, &cwd)?;
        if !c.starts_with(&root) {
            return Err("outside project".to_string());
        }
        if !c.is_dir() {
            return Err(format!("not a folder: {}", cwd.display()));
        }
        Ok((root, c))
    });
    let (st, peer) = (st.clone(), peer.clone());
    cx.spawn(async move |cx| {
        let r = match check.await {
            Ok((root, cwd)) => cx.update(|cx| start(&st, &peer, &root, cwd, cols, rows, cx)),
            Err(e) => Err(e),
        };
        let _ = reply.send(r);
    })
    .detach();
    Ok(())
}

fn start(
    st: &Shared,
    peer: &Peer,
    root: &PathBuf,
    cwd: PathBuf,
    cols: usize,
    rows: usize,
    cx: &mut App,
) -> Result<Value, String> {
    let model = model_at(root, cx).ok_or("no such project")?;
    let (shell, env) = shell(cx);
    let id = model
        .update(cx, |m, cx| {
            m.create_terminal(cwd, shell, &env, cols, rows, cx)
        })
        .map_err(|e| format!("couldn't start a shell: {e}"))?;
    let lease = model
        .read(cx)
        .terminal_lease(&id)
        .ok_or("couldn't start a shell")?;
    st.borrow_mut().terms.held.insert(
        id.clone(),
        Held {
            model,
            _lease: lease,
            creator: peer.public,
            expiry: None,
        },
    );
    // The device may have gone while the project was checked.
    peers_changed(st, cx);
    Ok(json!({ "id": id }))
}

fn input(args: &Value, cx: &mut App) -> Result<Value, String> {
    let (_, _, term) = find_or_err(args, cx)?;
    let data = str_arg(args, "data")?;
    if data.len() > INPUT_MAX / 3 * 4 + 4 {
        return Err("too large".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|_| "missing or bad argument: data".to_string())?;
    term.with(cx, |t| {
        t.clear_selection();
        t.scroll_to_bottom();
        t.write(bytes);
    })
    .ok_or("unknown terminal")?;
    Ok(json!({}))
}

fn resize(args: &Value, cx: &mut App) -> Result<Value, String> {
    let (_, _, term) = find_or_err(args, cx)?;
    let cols = uint_arg(args, "cols", COLS)?;
    let rows = uint_arg(args, "rows", ROWS)?;
    match term {
        TermRef::Desktop(_) => {
            Err("a desktop terminal keeps the desktop's size: scroll or zoom it".into())
        }
        TermRef::Device(d) => {
            let d = d.upgrade().ok_or("unknown terminal")?;
            d.update(cx, |d, cx| d.resize(cols, rows, cx));
            Ok(json!({}))
        }
    }
}

fn close(st: &Shared, args: &Value, cx: &mut App) -> Result<Value, String> {
    let (id, model, term) = find_or_err(args, cx)?;
    if term.is_desktop() {
        return Err("a desktop terminal is closed on the desktop".into());
    }
    close_now(st, &id, &model, cx);
    Ok(json!({}))
}

/// Close device terminal `id` and tell its subscribers.
fn close_now(st: &Shared, id: &str, model: &Entity<ProjectModel>, cx: &mut App) {
    let held = st.borrow_mut().terms.held.remove(id);
    drop(held);
    model.update(cx, |m, _| m.close_terminal(id));
    gone(st, id);
}

// ---- Holding device terminals ----

/// The connected devices changed: a terminal whose creator left closes
/// after [`PARK_TTL`] unless it comes back.
pub(super) fn peers_changed(st: &Shared, cx: &mut App) {
    let connected: HashSet<[u8; 32]> = peers(cx).into_iter().map(|(p, _)| p.public).collect();
    let starting: Vec<String> = {
        let mut s = st.borrow_mut();
        let mut starting = Vec::new();
        for (id, h) in s.terms.held.iter_mut() {
            if connected.contains(&h.creator) {
                h.expiry = None;
            } else if h.expiry.is_none() {
                starting.push(id.clone());
            }
        }
        starting
    };
    for id in starting {
        let weak = Rc::downgrade(st);
        let key = id.clone();
        let task = cx.spawn(async move |cx| {
            cx.background_executor().timer(PARK_TTL).await;
            cx.update(|cx| {
                let Some(st) = weak.upgrade() else {
                    return;
                };
                let held = st.borrow_mut().terms.held.remove(&key);
                if let Some(h) = held {
                    let model = h.model.clone();
                    drop(h);
                    model.update(cx, |m, _| m.release_terminal(&key));
                    gone(&st, &key);
                }
            });
        });
        if let Some(h) = st.borrow_mut().terms.held.get_mut(&id) {
            h.expiry = Some(task);
        }
    }
}

/// The server is gone: close every device terminal it held.
pub(super) fn release_all(st: &Shared, cx: &mut App) {
    let terms = std::mem::take(&mut st.borrow_mut().terms);
    for (id, h) in terms.held {
        let model = h.model.clone();
        drop(h);
        model.update(cx, |m, _| m.release_terminal(&id));
    }
}

// ---- Subscriptions ----

pub(super) fn subscribe(st: &Shared, id: &str, sink: EventSink, reply: SubReply, cx: &mut App) {
    let Some((_, term)) = find(id, cx) else {
        let _ = reply.send(Err("unknown terminal".into()));
        return;
    };
    if st.borrow().terms.watches.contains_key(id) {
        // Bring the others up to date: the snapshot is what they have.
        // That counts as their event for this frame.
        let now = cx.background_executor().now();
        if let Some(w) = st.borrow_mut().terms.watches.get_mut(id) {
            w.last = Some(now);
        }
        flush(st, id, cx);
    } else {
        let Some((base, _)) = frame(&term, None, cx) else {
            let _ = reply.send(Err("unknown terminal".into()));
            return;
        };
        let subs = watch(st, id, &term, cx);
        st.borrow_mut().terms.watches.insert(
            id.to_string(),
            Watch {
                term,
                base,
                last: None,
                pending: false,
                gone: false,
                _subs: subs,
            },
        );
    }
    let snap = st
        .borrow()
        .terms
        .watches
        .get(id)
        .map(|w| snapshot(id, &w.base));
    match snap {
        Some(snap) => {
            sink.snapshot(snap);
            register(st, Topic::Term(id.to_string()), sink, reply, cx);
        }
        None => {
            let _ = reply.send(Err("unknown terminal".into()));
        }
    }
}

/// Hear the terminal's output, title and exit, and its closing.
fn watch(st: &Shared, id: &str, term: &TermRef, cx: &mut App) -> Vec<Subscription> {
    let on_change = |st: &Shared, id: &str| {
        let (weak, id) = (Rc::downgrade(st), id.to_string());
        move |cx: &mut App| {
            if let Some(st) = weak.upgrade() {
                due(&st, &id, cx);
            }
        }
    };
    let mut subs = Vec::new();
    macro_rules! observe {
        ($entity:expr) => {{
            let f = on_change(st, id);
            subs.push(cx.observe(&$entity, move |_, cx| f(cx)));
            let f = on_change(st, id);
            subs.push(cx.observe_release(&$entity, move |_, cx| f(cx)));
        }};
    }
    match term {
        TermRef::Desktop(v) => {
            if let Some(v) = v.upgrade() {
                observe!(v);
            }
        }
        TermRef::Device(d) => {
            if let Some(d) = d.upgrade() {
                observe!(d);
            }
        }
    }
    subs
}

pub(super) fn unsubscribed(st: &Shared, id: &str) {
    let followed = st
        .borrow()
        .subs
        .values()
        .any(|s| matches!(&s.topic, Topic::Term(t) if t == id));
    if !followed {
        let w = st.borrow_mut().terms.watches.remove(id);
        drop(w);
    }
}

fn sinks(st: &Shared, id: &str) -> Vec<EventSink> {
    st.borrow()
        .subs
        .values()
        .filter(|s| matches!(&s.topic, Topic::Term(t) if t == id))
        .map(|s| s.sink.clone())
        .collect()
}

/// The terminal changed: send an event once [`FRAME`] has passed since
/// the last one.
fn due(st: &Shared, id: &str, cx: &mut App) {
    let delay = {
        let mut s = st.borrow_mut();
        let Some(w) = s.terms.watches.get_mut(id) else {
            return;
        };
        if w.pending || w.gone {
            return;
        }
        w.pending = true;
        let now = cx.background_executor().now();
        w.last
            .map(|t| (t + FRAME).saturating_duration_since(now))
            .unwrap_or_default()
    };
    let (weak, id) = (Rc::downgrade(st), id.to_string());
    cx.spawn(async move |cx| {
        if !delay.is_zero() {
            cx.background_executor().timer(delay).await;
        }
        cx.update(|cx| {
            let Some(st) = weak.upgrade() else {
                return;
            };
            let now = cx.background_executor().now();
            match st.borrow_mut().terms.watches.get_mut(&id) {
                Some(w) => {
                    w.pending = false;
                    w.last = Some(now);
                }
                None => return,
            }
            flush(&st, &id, cx);
        });
    })
    .detach();
}

/// Send subscribers of `id` what changed since they last heard.
fn flush(st: &Shared, id: &str, cx: &mut App) {
    let (term, prev) = {
        let s = st.borrow();
        match s.terms.watches.get(id) {
            Some(w) if !w.gone => (w.term.clone(), w.base.clone()),
            _ => return,
        }
    };
    let Some((base, scroll)) = frame(&term, Some(&prev), cx) else {
        gone(st, id);
        return;
    };
    let data = if base.cols != prev.cols || base.rows.len() != prev.rows.len() {
        Some((true, snapshot(id, &base)))
    } else {
        diff(&prev, &base, &scroll).map(|d| (false, d))
    };
    if let Some(w) = st.borrow_mut().terms.watches.get_mut(id) {
        w.base = base;
    }
    if let Some((whole, data)) = data {
        for sink in sinks(st, id) {
            if whole {
                sink.snapshot(data.clone());
            } else {
                sink.send(data.clone());
            }
        }
    }
}

/// Terminal `id` closed (or its desktop tab did): one last event, then
/// nothing.
fn gone(st: &Shared, id: &str) {
    let was = st
        .borrow_mut()
        .terms
        .watches
        .get_mut(id)
        .map(|w| std::mem::replace(&mut w.gone, true));
    if was == Some(false) {
        for sink in sinks(st, id) {
            sink.send(json!({ "closed": true }));
        }
    }
}

/// The terminal's screen now, and the lines that scrolled into history
/// since `prev`. `None` once it is closed.
fn frame(term: &TermRef, prev: Option<&Base>, cx: &App) -> Option<(Base, Vec<Vec<Run>>)> {
    let title = term.title(cx)?;
    let exited = term.exited(cx);
    let desktop = term.is_desktop();
    term.with(cx, |t| {
        // One lock: the screen and what went into history since `prev`.
        let m = t.mirror(&PALETTE, prev.map(|b| b.since), SCROLL_MAX, MATCH_WINDOW);
        let base = Base {
            cols: m.screen.cols,
            rows: m.screen.rows,
            cursor: m.screen.cursor,
            title,
            since: m.since,
            exited,
            desktop,
        };
        let scroll = match (m.scrolled, prev) {
            (Scrolled::New(lines), _) => lines,
            (Scrolled::Tail(mut tail), Some(prev)) => {
                let k = found(&prev.rows, &base.rows, &tail);
                tail.split_off(tail.len() - k)
            }
            _ => Vec::new(),
        };
        (base, scroll)
    })
}

/// With history full (its size says nothing), how many of the last lines
/// of `tail` scrolled off since the screen was `prev`: where the old
/// screen's top rows are found now. Not found (or blank) counts as none,
/// so lines can be missed but never sent twice.
fn found(prev: &[Vec<Run>], now: &[Vec<Run>], tail: &[Vec<Run>]) -> usize {
    let anchor = &prev[..ANCHOR.min(prev.len())];
    let blank = |r: &Vec<Run>| r.iter().all(|x| x.text.trim().is_empty() && x.bg.is_none());
    if anchor.iter().all(blank) {
        return 0;
    }
    (0..=tail.len())
        .find(|&k| {
            anchor.iter().enumerate().all(|(i, want)| {
                let line = if i < k {
                    tail.get(tail.len() - k + i)
                } else {
                    now.get(i - k)
                };
                line == Some(want)
            })
        })
        .unwrap_or(0)
}

/// A `term/<id>` event from `prev` to `now`, if anything changed. The
/// device appends `scroll` to its scrollback, then replaces `rows`.
fn diff(prev: &Base, now: &Base, scroll: &[Vec<Run>]) -> Option<Value> {
    let rows: Map<String, Value> = now
        .rows
        .iter()
        .enumerate()
        .filter(|(r, row)| prev.rows.get(*r) != Some(*row))
        .map(|(r, row)| (r.to_string(), runs(row)))
        .collect();
    let changed = !rows.is_empty()
        || !scroll.is_empty()
        || prev.cursor != now.cursor
        || prev.title != now.title
        || prev.exited != now.exited;
    if !changed {
        return None;
    }
    let mut ev = json!({ "rows": rows, "cursor": cursor(now.cursor) });
    if prev.title != now.title {
        ev["title"] = json!(now.title);
    }
    if !scroll.is_empty() {
        ev["scroll"] = scroll.iter().map(|l| runs(l)).collect();
    }
    if now.exited && !prev.exited {
        ev["exited"] = json!(true);
    }
    Some(ev)
}

fn snapshot(id: &str, b: &Base) -> Value {
    let mut v = json!({
        "id": id,
        "cols": b.cols,
        "rows": b.rows.len(),
        "title": b.title,
        "cursor": cursor(b.cursor),
        "lines": b.rows.iter().map(|l| runs(l)).collect::<Vec<_>>(),
        "owner": owner(b.desktop),
    });
    if b.exited {
        v["exited"] = json!(true);
    }
    v
}

fn cursor(c: Option<(usize, usize)>) -> Value {
    c.map_or(Value::Null, |(r, c)| json!([r, c]))
}

fn runs(line: &[Run]) -> Value {
    line.iter().map(run).collect()
}

/// A run as link sends it: colours as ANSI indices or `#rrggbb`, absent
/// for the default; reverse video on default colours as `inverse`.
fn run(r: &Run) -> Value {
    let mut v = json!({ "text": r.text, "cols": r.cols });
    if r.wide {
        v["wide"] = json!(true);
    }
    let inverse = r.fg == BG || r.bg == Some(FG);
    let (fg, bg) = if inverse {
        (r.bg, Some(r.fg))
    } else {
        (Some(r.fg), r.bg)
    };
    if let Some(c) = fg.filter(|&c| c != FG) {
        v["fg"] = colour(c);
    }
    if let Some(c) = bg.filter(|&c| c != BG) {
        v["bg"] = colour(c);
    }
    for (key, on) in [
        ("bold", r.bold),
        ("italic", r.italic),
        ("underline", r.underline),
        ("inverse", inverse),
    ] {
        if on {
            v[key] = json!(true);
        }
    }
    v
}

fn colour(c: u32) -> Value {
    if c & SYM != 0 && c & 0xff_ffff < 16 {
        json!(c & 0xff)
    } else {
        json!(format!("#{:06x}", c & 0xff_ffff))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use gpui::{AppContext, TestAppContext};
    use sai_link::ClientEvent;
    use serde_json::{Value, json};

    use super::super::tests::{Fx, T, call, setup, snapshot, until};
    use super::*;
    use crate::terminal_view::TerminalView;

    /// The clock moves on this much per look in tests.
    const STEP: Duration = Duration::from_millis(10);

    fn b64(s: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(s)
    }

    /// Run the app, moving its clock on, until `f` has something.
    fn wait_ticking<R>(cx: &mut TestAppContext, mut f: impl FnMut() -> Option<R>) -> R {
        let end = Instant::now() + T;
        loop {
            cx.run_until_parked();
            if let Some(r) = f() {
                return r;
            }
            assert!(Instant::now() < end, "timed out");
            cx.executor().advance_clock(STEP);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A device's copy of a terminal, from its snapshot and events.
    #[derive(Default, Debug)]
    struct Screen {
        lines: Vec<String>,
        scrollback: Vec<String>,
        events: Vec<Value>,
        exited: bool,
        closed: bool,
    }

    fn text(runs: &Value) -> String {
        runs.as_array()
            .unwrap()
            .iter()
            .map(|r| r["text"].as_str().unwrap())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    impl Screen {
        fn from(snap: &Value) -> Self {
            Screen {
                lines: snap["lines"].as_array().unwrap().iter().map(text).collect(),
                ..Screen::default()
            }
        }

        fn apply(&mut self, ev: &Value) {
            if let Some(s) = ev["scroll"].as_array() {
                self.scrollback.extend(s.iter().map(text));
            }
            if let Some(rows) = ev["rows"].as_object() {
                for (r, runs) in rows {
                    self.lines[r.parse::<usize>().unwrap()] = text(runs);
                }
            }
            self.exited |= ev["exited"] == true;
            self.closed |= ev["closed"] == true;
            self.events.push(ev.clone());
        }

        fn shows(&self, s: &str) -> bool {
            self.lines.iter().any(|l| l.contains(s))
        }

        /// Take events until `done`, moving the clock on.
        fn until(
            &mut self,
            cx: &mut TestAppContext,
            rx: &async_channel::Receiver<ClientEvent>,
            mut done: impl FnMut(&Screen) -> bool,
        ) {
            wait_ticking(cx, || {
                while let Ok(e) = rx.try_recv() {
                    match e {
                        ClientEvent::Event(v) => self.apply(&v),
                        other => panic!("wanted an event, got {other:?}"),
                    }
                }
                done(self).then_some(())
            });
        }
    }

    fn create(cx: &mut TestAppContext, fx: &Fx, cols: u64, rows: u64) -> String {
        let r = call(
            cx,
            fx,
            "term.create",
            json!({"root": fx.root, "cols": cols, "rows": rows}),
        )
        .unwrap();
        r["id"].as_str().unwrap().to_string()
    }

    fn type_in(cx: &mut TestAppContext, fx: &Fx, id: &str, s: &str) {
        let r = call(cx, fx, "term.input", json!({"id": id, "data": b64(s)}));
        assert_eq!(r, Ok(json!({})));
    }

    /// What tests type, in the test shell's language. Each prints a line
    /// its echoed input doesn't show (`sai-42` from `sai-$((40+2))`).
    #[cfg(not(windows))]
    mod cmd {
        pub const ECHO_42: &str = "echo sai-$((40+2))\r";
        pub const DESK_42: &str = "echo sai-desk-$((6*7))\r";
        /// 1 to 50 then `sai-end-42`.
        pub const SEQ_50: &str = "seq 1 50; echo sai-end-$((6*7))\r";
        /// A flood, then 60 slow lines, then `sai-end-42`.
        pub const FLOOD: &str = "head -c 1000000 /dev/zero | tr '\\0' x; echo; \
             for i in $(seq 1 60); do echo $i; sleep 0.01; done; echo sai-end-$((6*7))\r";
    }

    #[cfg(windows)]
    mod cmd {
        pub const ECHO_42: &str = "echo \"sai-$(40+2)\"\r";
        pub const DESK_42: &str = "echo \"sai-desk-$(6*7)\"\r";
        pub const SEQ_50: &str = "1..50; \"sai-end-$(6*7)\"\r";
        pub const FLOOD: &str = "'x' * 300000; ''; \
             foreach ($i in 1..60) { $i; Start-Sleep -Milliseconds 10 }; \"sai-end-$(6*7)\"\r";
    }

    /// PowerShell starts with a banner and a long prompt: give it `$ ` on a
    /// clear screen, as `/bin/sh` has. Nothing to do elsewhere.
    fn plain_prompt(
        cx: &mut TestAppContext,
        fx: &Fx,
        id: &str,
        rx: &async_channel::Receiver<ClientEvent>,
        screen: &mut Screen,
    ) {
        if cfg!(windows) {
            type_in(cx, fx, id, "function prompt { '$ ' }; Clear-Host\r");
            screen.until(cx, rx, |s| {
                s.lines[0] == "$" && s.lines[1..].iter().all(String::is_empty)
            });
        }
    }

    #[gpui::test]
    fn term_create_input_echoes(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let id = create(cx, &fx, 80, 24);
        let rx = fx.client.subscribe(&format!("term/{id}"), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(snap["id"], json!(id));
        assert_eq!(
            (snap["cols"].clone(), snap["rows"].clone()),
            (json!(80), json!(24))
        );
        assert_eq!(snap["owner"], "device");
        assert_eq!(snap["lines"].as_array().unwrap().len(), 24);
        let mut screen = Screen::from(&snap);
        plain_prompt(cx, &fx, &id, &rx, &mut screen);
        type_in(cx, &fx, &id, cmd::ECHO_42);
        screen.until(cx, &rx, |s| s.lines.iter().any(|l| l == "sai-42"));
        // Bad input is refused, and an unknown terminal too.
        let e = call(cx, &fx, "term.input", json!({"id": id, "data": "%%"}));
        assert!(e.unwrap_err().contains("data"));
        let e = call(
            cx,
            &fx,
            "term.input",
            json!({"id": "nope", "data": b64("x")}),
        );
        assert!(e.unwrap_err().contains("unknown terminal"));
        // Sizes past 400 × 200 cells are refused.
        for (cols, rows) in [(401, 24), (80, 201), (1, 24)] {
            let e = call(
                cx,
                &fx,
                "term.create",
                json!({"root": fx.root, "cols": cols, "rows": rows}),
            );
            assert!(e.is_err(), "{cols}x{rows}");
        }
        // A cwd outside the project is refused.
        let e = call(
            cx,
            &fx,
            "term.create",
            json!({"root": fx.root, "cwd": "..", "cols": 80, "rows": 24}),
        );
        assert!(e.unwrap_err().contains("outside project"));
        fx.stop(cx);
    }

    #[gpui::test]
    fn term_snapshot_then_row_diffs(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let id = create(cx, &fx, 40, 10);
        let rx = fx.client.subscribe(&format!("term/{id}"), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(snap["lines"].as_array().unwrap().len(), 10);
        let mut screen = Screen::from(&snap);
        plain_prompt(cx, &fx, &id, &rx, &mut screen);
        // Wait for the prompt, then type without enter: one row changes.
        screen.until(cx, &rx, |s| s.lines.iter().any(|l| !l.is_empty()));
        let prompt = screen.lines.iter().position(|l| !l.is_empty()).unwrap();
        let seen = screen.events.len();
        type_in(cx, &fx, &id, "echo ab");
        screen.until(cx, &rx, |s| s.shows("echo ab"));
        for ev in &screen.events[seen..] {
            let rows: Vec<&String> = ev["rows"].as_object().unwrap().keys().collect();
            assert!(rows.iter().all(|r| **r == prompt.to_string()), "{ev}");
            assert!(ev["cursor"].is_array(), "{ev}");
            assert!(ev.get("scroll").is_none(), "{ev}");
        }
        // Output that scrolls goes to the scrollback, every line once.
        // Run it and wait for the next prompt before typing more: input typed
        // early is echoed ahead of the prompt and output shares its row.
        type_in(cx, &fx, &id, "\r");
        screen.until(cx, &rx, |s| {
            s.lines.windows(2).any(|w| w[0] == "ab" && !w[1].is_empty())
        });
        type_in(cx, &fx, &id, cmd::SEQ_50);
        screen.until(cx, &rx, |s| s.lines.iter().any(|l| l == "sai-end-42"));
        let all: Vec<&String> = screen.scrollback.iter().chain(&screen.lines).collect();
        let first = all.iter().position(|l| *l == "1").expect("1 scrolled by");
        for n in 1..=50 {
            assert_eq!(all[first + n - 1], &n.to_string(), "{all:?}");
        }
        fx.stop(cx);
    }

    #[gpui::test]
    fn term_output_is_coalesced(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let id = create(cx, &fx, 80, 24);
        let rx = fx.client.subscribe(&format!("term/{id}"), Value::Null);
        let mut screen = Screen::from(&snapshot(cx, &rx));
        plain_prompt(cx, &fx, &id, &rx, &mut screen);
        let seen = screen.events.len();
        let start = cx.executor().now();
        type_in(cx, &fx, &id, cmd::FLOOD);
        screen.until(cx, &rx, |s| s.lines.iter().any(|l| l == "sai-end-42"));
        let elapsed = cx.executor().now() - start;
        let n = (screen.events.len() - seen) as u32;
        // At most one event per 33 ms (30 a second), though the clock
        // moves on 10 ms per look.
        assert!(n >= 5, "{n}");
        assert!(
            Duration::from_millis(33) * (n - 1) <= elapsed,
            "{n} events in {elapsed:?}"
        );
        fx.stop(cx);
    }

    #[gpui::test]
    fn attach_desktop_terminal_read_only_size(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let root = fx.root.clone();
        let env = cx.read(|cx| cx.global::<TestShell>().env.clone());
        let view = cx.new(|cx| TerminalView::new(root, env, cx));
        let id = fx
            .model
            .update(cx, |m, _| m.add_desktop_terminal(view.downgrade()));
        let list = call(cx, &fx, "term.list", json!({"root": fx.root})).unwrap();
        assert_eq!(
            list,
            json!([{"id": id, "title": "Terminal", "owner": "desktop"}])
        );
        let rx = fx.client.subscribe(&format!("term/{id}"), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(snap["owner"], "desktop");
        assert_eq!(
            (snap["cols"].clone(), snap["rows"].clone()),
            (json!(80), json!(24))
        );
        let mut screen = Screen::from(&snap);
        // Shown at the desktop's size: a device can't resize or close it.
        let e = call(
            cx,
            &fx,
            "term.resize",
            json!({"id": id, "cols": 40, "rows": 10}),
        );
        assert!(e.unwrap_err().contains("desktop"));
        let e = call(cx, &fx, "term.close", json!({"id": id}));
        assert!(e.unwrap_err().contains("desktop"));
        let size = view.read_with(cx, |v, _| v.terminal().unwrap().size());
        assert_eq!(size, (80, 24));
        // But the owner can type into it from the phone.
        plain_prompt(cx, &fx, &id, &rx, &mut screen);
        type_in(cx, &fx, &id, cmd::DESK_42);
        screen.until(cx, &rx, |s| s.lines.iter().any(|l| l == "sai-desk-42"));
        // Gone with its tab.
        drop(view);
        cx.update(|_| {}); // Released at the end of an update.
        screen.until(cx, &rx, |s| s.closed);
        let list = call(cx, &fx, "term.list", json!({"root": fx.root})).unwrap();
        assert_eq!(list, json!([]));
        assert_eq!(fx.model.read_with(cx, |m, _| m.terminal_slots()), 0);
        fx.stop(cx);
    }

    #[gpui::test]
    fn term_close_and_lease(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let id = create(cx, &fx, 80, 24);
        let list = call(cx, &fx, "term.list", json!({"root": fx.root})).unwrap();
        assert_eq!(
            list,
            json!([{"id": id, "title": "Terminal", "owner": "device"}])
        );
        let rx = fx.client.subscribe(&format!("term/{id}"), Value::Null);
        let mut screen = Screen::from(&snapshot(cx, &rx));
        // A device sizes its own terminal: subscribers get a new snapshot.
        let r = call(
            cx,
            &fx,
            "term.resize",
            json!({"id": id, "cols": 50, "rows": 12}),
        );
        assert_eq!(r, Ok(json!({})));
        let snap = wait_ticking(cx, || match rx.try_recv() {
            Ok(ClientEvent::Snapshot(v)) => Some(v),
            _ => None,
        });
        assert_eq!(
            (snap["cols"].clone(), snap["rows"].clone()),
            (json!(50), json!(12))
        );
        assert_eq!(
            call(cx, &fx, "term.close", json!({"id": id})),
            Ok(json!({}))
        );
        screen.until(cx, &rx, |s| s.closed);
        assert_eq!(screen.events.last(), Some(&json!({"closed": true})));
        let list = call(cx, &fx, "term.list", json!({"root": fx.root})).unwrap();
        assert_eq!(list, json!([]));
        assert!(
            fx.model
                .read_with(cx, |m, cx| m.terminal(&id, cx).is_none())
        );
        let e = call(cx, &fx, "term.close", json!({"id": id}));
        assert!(e.unwrap_err().contains("unknown terminal"));

        // Its creator gone: kept as long as subscriptions are, then closed.
        let id = create(cx, &fx, 80, 24);
        fx.client.close();
        until(cx, |cx| cx.update(|cx| peers(cx).is_empty()));
        std::thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
        let there = |cx: &mut TestAppContext| {
            fx.model
                .read_with(cx, |m, cx| m.terminal(&id, cx).is_some())
        };
        cx.executor()
            .advance_clock(PARK_TTL - Duration::from_secs(1));
        cx.run_until_parked();
        assert!(there(cx), "kept while it may come back");
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(!there(cx), "closed once its creator stayed away");
        fx.stop(cx);
    }

    #[gpui::test]
    fn features_include_term(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let features = fx.client.host_info().features;
        assert!(features.iter().any(|f| f == "term"), "{features:?}");
        let hello: Value = serde_json::from_str(include_str!(
            "../../../link/fixtures/v1/hello_desktop_2b.json"
        ))
        .unwrap();
        let want: Vec<String> = serde_json::from_value(hello["features"].clone()).unwrap();
        assert_eq!(features, want);
        fx.stop(cx);
    }

    fn run_of(text: &str, fg: u32, bg: Option<u32>) -> Run {
        Run {
            text: text.into(),
            cols: text
                .chars()
                .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
                .count(),
            wide: false,
            fg,
            bg,
            bold: false,
            italic: false,
            underline: false,
        }
    }

    #[test]
    fn runs_carry_ansi_indices_hex_and_defaults() {
        assert_eq!(run(&run_of("a", FG, None)), json!({"text": "a", "cols": 1}));
        assert_eq!(
            run(&run_of("b", SYM | 1, Some(0x12ab34))),
            json!({"text": "b", "cols": 1, "fg": 1, "bg": "#12ab34"})
        );
        // Reverse video on the defaults.
        assert_eq!(
            run(&run_of("c", BG, Some(FG))),
            json!({"text": "c", "cols": 1, "inverse": true})
        );
        assert_eq!(
            run(&run_of("d", BG, Some(SYM | 2))),
            json!({"text": "d", "cols": 1, "fg": 2, "inverse": true})
        );
        let mut bold = run_of("e", SYM | 9, None);
        bold.bold = true;
        assert_eq!(
            run(&bold),
            json!({"text": "e", "cols": 1, "fg": 9, "bold": true})
        );
        // Cell widths: wide characters take two; combining marks none.
        assert_eq!(
            run(&wide_of("日本")),
            json!({"text": "日本", "cols": 4, "wide": true})
        );
        assert_eq!(
            run(&run_of("e\u{301}x", FG, None)),
            json!({"text": "e\u{301}x", "cols": 2})
        );
    }

    fn wide_of(text: &str) -> Run {
        let mut r = run_of(text, FG, None);
        r.cols *= 2;
        r.wide = true;
        r
    }

    fn line(s: &str) -> Vec<Run> {
        vec![run_of(s, FG, None)]
    }

    fn base(rows: &[&str], history: usize) -> Base {
        Base {
            cols: 10,
            rows: rows.iter().map(|r| line(r)).collect(),
            cursor: None,
            title: String::new(),
            since: Since {
                history_size: history,
                alt_screen: false,
            },
            exited: false,
            desktop: false,
        }
    }

    /// The `term/<id>` fixtures are what the desktop sends.
    #[test]
    fn term_fixtures_are_desktop_output() {
        let fixture = |name: &str| -> Value {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../link/fixtures/v1");
            let text = std::fs::read_to_string(dir.join(name)).unwrap();
            serde_json::from_str::<Value>(&text).unwrap()["data"].clone()
        };
        let styled = |text: &str, fg: u32, bg: Option<u32>, bold: bool| {
            let mut r = run_of(text, fg, bg);
            r.bold = bold;
            r
        };
        let prompt = vec![
            styled("$ ls", SYM | 2, None, true),
            run_of("    ", FG, None),
        ];
        let file = vec![run_of("a.txt", 0x5fafff, None), run_of("   ", FG, None)];
        let mut prev = base(&[], 0);
        prev.cols = 8;
        prev.rows = vec![prompt.clone(), file.clone()];
        prev.cursor = Some((1, 0));
        prev.title = "Terminal".into();
        assert_eq!(
            super::snapshot("t3", &prev),
            fixture("ev_term_snapshot.json")
        );
        let mut now = prev.clone();
        now.rows = vec![
            file,
            vec![
                styled("$ ", SYM | 2, None, true),
                wide_of("日本"),
                run_of("e\u{301}", FG, None),
                run_of(" ", BG, Some(FG)),
            ],
        ];
        now.cursor = Some((1, 7));
        now.title = "sh".into();
        assert_eq!(
            diff(&prev, &now, &[prompt]),
            Some(fixture("ev_term_rows.json"))
        );
    }

    /// With history full, what scrolled is found by the old top rows.
    #[test]
    fn full_history_scroll_is_found_by_matching() {
        let rows = |ls: &[&str]| ls.iter().map(|l| line(l)).collect::<Vec<_>>();
        let prev = rows(&["a", "b", "c", "d", "e"]);
        let now = rows(&["c", "d", "e", "f", "g"]);
        assert_eq!(found(&prev, &now, &rows(&["x", "a", "b"])), 2);
        let now = rows(&["g", "h", "i", "j", "k"]);
        assert_eq!(
            found(&prev, &now, &rows(&["a", "b", "c", "d", "e", "f"])),
            6
        );
        // Nothing moved, not found, or a blank top: none.
        assert_eq!(found(&prev, &prev, &rows(&["x"])), 0);
        assert_eq!(found(&prev, &now, &rows(&["x", "y"])), 0);
        assert_eq!(found(&rows(&["", ""]), &now, &rows(&["", ""])), 0);
    }
}
