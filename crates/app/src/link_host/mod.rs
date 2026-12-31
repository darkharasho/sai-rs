//! sai link on the desktop: paired devices list projects, start and drive
//! chats, and get notifications (docs/link-protocol.md).
//!
//! The [`LinkServer`] calls [`Host`] on its own threads. Every call goes
//! over a channel to a loop on the UI thread (like the MCP bridge's tool
//! calls) and is answered there from the projects' [`ProjectModel`]s, so a
//! device sees exactly the chats the desktop's windows do, and nothing it
//! does opens a window.
//!
//! A device holds a chat (a [`ChatLease`]) while it is subscribed to it,
//! including while its subscription is parked after a disconnect, and from
//! any op that starts work until that work is over, so a phone can send a
//! prompt and lock its screen without stopping the agent.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use gpui::{
    App, AppContext, BorrowAppContext, Entity, EntityId, EventEmitter, Global, Subscription, Task,
};
use sai_chat::{ApprovalMode, ApprovalState, ChatEvent, Item, ProviderKind, log};
use sai_link::{
    EventSink, Host, HostInfo, LinkServer, Pairing, PairingOffer, PairingRequest, PairingStore,
    Peer, SubGuard,
    proto::{features, ops, topics},
};
use serde_json::{Value, json};

mod agents;
mod attachments;
mod files;
mod git;
mod push;
mod search;
mod starts;
mod term;

use crate::{
    app_settings::AppSettings,
    chat_core::{ChatCore, ChatLease},
    chat_view::ChatStatus,
    notifications,
    project_model::{Answered, ProjectEvent, ProjectModel, Projects},
};

/// Items a chat snapshot carries; earlier ones come from `chat.page`.
const SNAPSHOT_ITEMS: usize = 200;
/// Most items one `chat.page` returns.
const PAGE_MAX: usize = 1000;
/// Chats listed per workspace.
const WORKSPACE_CHATS: usize = 200;
/// How long a link thread waits for the UI thread to answer.
const ANSWER_WAIT: Duration = Duration::from_secs(60);
/// How long the owner has to allow a pairing.
const PAIRING_WAIT: Duration = Duration::from_secs(120);

/// The running link server, if any, and the channel to its UI loop.
pub struct LinkHandle(Option<LinkServer>, Option<async_channel::Sender<LinkCall>>);

impl Global for LinkHandle {}

impl Drop for LinkHandle {
    fn drop(&mut self) {
        if let Some(server) = self.0.take() {
            stop_off_thread(server);
        }
    }
}

/// What outlives one server: where pairings are kept, the name devices
/// see, the current pairing offer, and the settings last acted on.
#[derive(Default)]
struct LinkMeta {
    /// `<data>/link`, or a test's own directory.
    dir: Option<PathBuf>,
    /// Read by the running server's `hello`s, so a rename applies at once.
    name: Arc<Mutex<String>>,
    /// Bumped by every [`begin_pairing`]; a result from an older offer is
    /// stale (that offer was replaced, and its "cancelled" means nothing).
    pairing: u64,
    /// `link.enabled` as last seen, to act only when it changes.
    enabled: Option<bool>,
    /// Why the last start failed (say, another sai serves link from the
    /// same data folder), until a start works or link is turned off.
    error: Option<String>,
    /// A start is being retried because another process held the link
    /// dir (an updated app starting while the old one still exits).
    retrying: bool,
    /// Tests: [`start`] serves on loopback only (no relay, no mDNS).
    #[cfg(test)]
    offline: bool,
}

impl Global for LinkMeta {}

fn meta(cx: &mut App) -> &mut LinkMeta {
    if !cx.has_global::<LinkMeta>() {
        cx.set_global(LinkMeta::default());
    }
    cx.global_mut::<LinkMeta>()
}

/// The name this desktop shows paired devices.
pub(crate) fn meta_name(cx: &App) -> String {
    cx.try_global::<LinkMeta>()
        .map(|m| m.name.lock().unwrap_or_else(|p| p.into_inner()).clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "this computer".into())
}

/// Where pairings are stored.
pub(crate) fn link_dir(cx: &App) -> PathBuf {
    cx.try_global::<LinkMeta>()
        .and_then(|m| m.dir.clone())
        .unwrap_or_else(|| sai_settings::data_dir().join("link"))
}

/// Stopping joins the server's threads, and one may be waiting on the UI
/// thread: never stop it there.
fn stop_off_thread(server: LinkServer) {
    let _ = std::thread::Builder::new()
        .name("link-stop".into())
        .spawn(move || server.stop());
}

/// What the link UI hears about.
pub enum LinkHostEvent {
    /// The paired or the connected devices changed.
    PeersChanged,
    /// A device wants to pair: show its name, kind and code, then answer.
    PairingPrompt(PairingRequest, PairingReply),
    /// A device ticked or unticked a canvas task (`canvas.toggle`). The
    /// tick is already in the project's model (it goes with the next
    /// message to any of its chats); windows reload the canvas and show
    /// the pending tick. `roots` are the project's root as the desktop
    /// knows it (canonical first); `name` is the canvas file's name.
    CanvasTask { roots: Vec<PathBuf>, name: String },
}

/// The owner's answer to a [`LinkHostEvent::PairingPrompt`]. Not
/// answering (dropping every copy) denies it.
#[derive(Clone)]
pub struct PairingReply(mpsc::Sender<bool>);

impl PairingReply {
    pub fn answer(&self, allow: bool) {
        let _ = self.0.send(allow);
    }
}

/// Emits [`LinkHostEvent`]s to the UI.
pub struct LinkUi;

impl EventEmitter<LinkHostEvent> for LinkUi {}

struct LinkUiEntity(Entity<LinkUi>);

impl Global for LinkUiEntity {}

impl LinkUi {
    /// The app's one emitter, made on first use.
    pub fn global(cx: &mut App) -> Entity<LinkUi> {
        if let Some(g) = cx.try_global::<LinkUiEntity>() {
            return g.0.clone();
        }
        let e = cx.new(|_| LinkUi);
        cx.set_global(LinkUiEntity(e.clone()));
        e
    }
}

/// A call from a link thread, answered on the UI thread.
pub enum LinkCall {
    Request {
        peer: Peer,
        op: String,
        args: Value,
        reply: mpsc::Sender<Result<Value, String>>,
    },
    Subscribe {
        peer: Peer,
        topic: String,
        args: Value,
        sink: EventSink,
        reply: mpsc::Sender<Result<u64, String>>,
    },
    Unsubscribe(u64),
    Prompt(PairingRequest, mpsc::Sender<bool>),
    PeersChanged,
    PairingEnded {
        ok: bool,
        /// Which [`begin_pairing`] it ends.
        offer: u64,
    },
}

/// The [`Host`] the server calls, on its threads.
struct AppHost {
    info: HostInfo,
    name: Arc<Mutex<String>>,
    calls: async_channel::Sender<LinkCall>,
    /// `push.*` ops are answered here, on the link thread.
    push: push::Push,
}

impl AppHost {
    fn ask<T>(&self, call: LinkCall, rx: mpsc::Receiver<Result<T, String>>) -> Result<T, String> {
        if self.calls.try_send(call).is_err() {
            return Err("sai-rs is shutting down".into());
        }
        match rx.recv_timeout(ANSWER_WAIT) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => Err("the desktop didn't answer in time".into()),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("sai-rs is shutting down".into()),
        }
    }
}

/// Ends a subscription on the UI thread when the server drops it.
struct Unsub {
    key: u64,
    calls: async_channel::Sender<LinkCall>,
}

impl Drop for Unsub {
    fn drop(&mut self) {
        let _ = self.calls.try_send(LinkCall::Unsubscribe(self.key));
    }
}

impl Host for AppHost {
    fn info(&self) -> HostInfo {
        let mut info = self.info.clone();
        info.name = self.name.lock().unwrap_or_else(|p| p.into_inner()).clone();
        info
    }

    fn request(&self, peer: &Peer, op: &str, args: Value) -> Result<Value, String> {
        if let Some(r) = self.push.request(peer, op, &args) {
            return r;
        }
        let (reply, rx) = mpsc::channel();
        let call = LinkCall::Request {
            peer: peer.clone(),
            op: op.to_string(),
            args,
            reply,
        };
        self.ask(call, rx)
    }

    fn subscribe(
        &self,
        peer: &Peer,
        topic: &str,
        args: Value,
        sink: EventSink,
    ) -> Result<SubGuard, String> {
        let (reply, rx) = mpsc::channel();
        let call = LinkCall::Subscribe {
            peer: peer.clone(),
            topic: topic.to_string(),
            args,
            sink,
            reply,
        };
        let key = self.ask(call, rx)?;
        Ok(Box::new(Unsub {
            key,
            calls: self.calls.clone(),
        }))
    }

    fn approve_pairing(&self, req: PairingRequest) -> bool {
        let (tx, rx) = mpsc::channel();
        if self.calls.try_send(LinkCall::Prompt(req, tx)).is_err() {
            return false;
        }
        rx.recv_timeout(PAIRING_WAIT).unwrap_or(false)
    }

    fn peers_changed(&self) {
        let _ = self.calls.try_send(LinkCall::PeersChanged);
    }
}

/// Where the host reads saved chats and recent projects from.
#[derive(Clone)]
struct Sources {
    chats_dir: PathBuf,
    recent: fn() -> Vec<PathBuf>,
    /// Adds a project to the recent ones (a fresh clone for an agent).
    remember: fn(&Path),
}

/// A chat a device holds.
struct Held {
    model: Entity<ProjectModel>,
    _lease: ChatLease,
    /// The device that made the chat (`chat.new`), while no work has
    /// started in it: the hold ends if that device goes before it does.
    creator: Option<[u8; 32]>,
}

enum Topic {
    Workspaces,
    /// A project, by canonical root.
    Project(PathBuf),
    Chat {
        id: String,
        held: Held,
    },
    Notify,
    /// A file, by canonical path (`buffer/<root>/<path>`).
    Buffer(PathBuf),
    /// A canvas file, by canonical path (`canvas/<root>/<name>`).
    Canvas(PathBuf),
    /// A terminal, by id (`term/<id>`).
    Term(String),
    /// A project's repository, by canonical project root (`git/<root>`).
    Git(PathBuf),
    /// A project search (`search/<root>`).
    Search(Arc<search::Ctl>),
}

struct Sub {
    topic: Topic,
    sink: EventSink,
}

struct State {
    sources: Sources,
    ui: Entity<LinkUi>,
    subs: HashMap<u64, Sub>,
    next: u64,
    /// Chats held while work a device started runs, by chat id.
    work: HashMap<String, Held>,
    watched: HashSet<EntityId>,
    model_subs: Vec<Subscription>,
    projects_sub: Option<Subscription>,
    /// A workspaces refresh is running; `dirty`: run another after it.
    refreshing: bool,
    dirty: bool,
    /// Files and canvases devices follow or asked about.
    files: files::Files,
    /// Terminals devices made or follow.
    terms: term::Terms,
    /// Repositories devices follow or work in.
    gits: git::Gits,
    /// Notifications to phones that are away.
    push: push::Push,
    /// Agent chats being set up (cloned, worktree made) before they exist.
    agent_prep: HashMap<String, agents::Prep>,
}

type Shared = Rc<RefCell<State>>;

/// Serve paired devices while `link.enabled` is on, and follow the
/// setting (and `link.name`) as it changes.
pub fn init(cx: &mut App) {
    let enabled = crate::app_settings::AppSettings::get(cx).link.enabled;
    meta(cx).enabled = Some(enabled);
    if enabled {
        start(cx);
    }
    cx.observe_global::<crate::app_settings::AppSettings>(settings_changed)
        .detach();
}

/// Act on `link.enabled` only when it changes: an unrelated setting must
/// not stop a server a pairing started while link is off.
fn settings_changed(cx: &mut App) {
    let link = crate::app_settings::AppSettings::get(cx).link.clone();
    // The hostname is only looked up while serving.
    if running(cx) {
        let display = link.display_name();
        let m = meta(cx);
        let mut name = m.name.lock().unwrap_or_else(|p| p.into_inner());
        if *name != display {
            *name = display;
        }
    }
    let was = meta(cx).enabled.replace(link.enabled);
    if was == Some(link.enabled) {
        return;
    }
    if link.enabled {
        start(cx);
    } else {
        stop(cx);
    }
}

/// Start serving paired devices. Errors are reported and leave link off.
pub fn start(cx: &mut App) {
    if running(cx) {
        return;
    }
    start_once(cx);
}

/// One try at starting the server; a busy link dir schedules retries.
fn start_once(cx: &mut App) {
    let name = cx
        .try_global::<AppSettings>()
        .map(|s| s.file.settings.link.display_name())
        .unwrap_or_else(sai_settings::hostname);
    let sources = Sources {
        chats_dir: log::chats_dir(),
        recent: crate::workspace::recent,
        remember: crate::workspace::remember,
    };
    let dir = link_dir(cx);
    let relay = sai_link::relay_url();
    let push_base = push::relay_base(&relay);
    let d = dir.clone();
    #[cfg(test)]
    let offline = meta(cx).offline;
    let r = start_server(cx, name, sources, dir, push_base, move |host| {
        #[cfg(test)]
        if offline {
            let opts = sai_link::ServerOptions {
                relay_url: None,
                lan: true,
                mdns: false,
                ..sai_link::ServerOptions::default()
            };
            return LinkServer::start_with(d, host, opts);
        }
        LinkServer::start(d, host, Some(relay))
    });
    let error = r.err().map(|e| e.to_string());
    let busy = error.as_deref() == Some(sai_link::DIR_IN_USE);
    set_start_error(error, cx);
    if busy {
        retry_start(cx);
    }
}

/// Another process holds the link dir: try again now and then while link
/// is on. After an update the new app starts while the old one is still
/// exiting, and a second instance may close later; link must come up then
/// without a restart.
fn retry_start(cx: &mut App) {
    if std::mem::replace(&mut meta(cx).retrying, true) {
        return;
    }
    cx.spawn(async move |cx| {
        let mut wait = Duration::from_secs(1);
        loop {
            cx.background_executor().timer(wait).await;
            wait = (wait * 2).min(Duration::from_secs(15));
            let again = cx.update(|cx| {
                if running(cx) || meta(cx).enabled != Some(true) {
                    return false;
                }
                start_once(cx);
                !running(cx) && meta(cx).error.as_deref() == Some(sai_link::DIR_IN_USE)
            });
            if !again {
                break;
            }
        }
        cx.update(|cx| meta(cx).retrying = false);
    })
    .detach();
}

/// Remember why link didn't start (or that it did), and tell the UI.
pub(crate) fn set_start_error(error: Option<String>, cx: &mut App) {
    if meta(cx).error == error {
        return;
    }
    if let Some(e) = &error {
        eprintln!("sai-rs: sai link didn't start: {e}");
    }
    meta(cx).error = error;
    let ui = LinkUi::global(cx);
    ui.update(cx, |_, cx| cx.emit(LinkHostEvent::PeersChanged));
}

/// Why link isn't running although it should be, if a start failed.
pub fn start_error(cx: &App) -> Option<String> {
    cx.try_global::<LinkMeta>().and_then(|m| m.error.clone())
}

/// Whether a server is running (link on, or a pairing open).
pub fn running(cx: &App) -> bool {
    cx.try_global::<LinkHandle>().is_some_and(|h| h.0.is_some())
}

/// Stop serving: every device is disconnected.
pub fn stop(cx: &mut App) {
    if cx.has_global::<LinkMeta>() {
        set_start_error(None, cx);
    }
    if cx.has_global::<LinkHandle>() {
        let h = cx.global_mut::<LinkHandle>();
        h.1 = None;
        if let Some(server) = h.0.take() {
            stop_off_thread(server);
        }
    }
}

/// Open a pairing (a code and a QR, see [`LinkServer::begin_pairing_with`]),
/// replacing any open one. The server starts for it if link is off; if the
/// pairing fails and link is still off, it stops again. A pairing that
/// succeeds turns link on. Both callbacks run on a link thread: keep them
/// short. `on_result` hears only how this offer ended, also when a later
/// call replaced it (as "pairing cancelled").
pub fn begin_pairing(
    cx: &mut App,
    on_offer: impl FnOnce(PairingOffer) + Send + 'static,
    on_result: impl FnOnce(Result<Pairing, String>) + Send + 'static,
) -> io::Result<()> {
    if !running(cx) {
        start(cx);
    }
    let offer = {
        let m = meta(cx);
        m.pairing += 1;
        m.pairing
    };
    let Some(LinkHandle(Some(server), calls)) = cx.try_global::<LinkHandle>() else {
        let why = start_error(cx).unwrap_or_else(|| "sai link didn't start".into());
        return Err(io::Error::other(why));
    };
    let calls = calls.clone();
    server.begin_pairing_with(on_offer, move |r| {
        if let Some(c) = calls {
            let _ = c.try_send(LinkCall::PairingEnded {
                ok: r.is_ok(),
                offer,
            });
        }
        on_result(r);
    })
}

/// End the open pairing, if any (its `on_result` hears "pairing cancelled").
pub fn cancel_pairing(cx: &App) {
    if let Some(s) = cx.try_global::<LinkHandle>().and_then(|h| h.0.as_ref()) {
        s.cancel_pairing();
    }
}

/// Forget a paired device and drop its connections. Works with link off
/// too (on the stored pairings).
pub fn revoke(cx: &mut App, public: &[u8; 32]) -> io::Result<bool> {
    let r = match cx.try_global::<LinkHandle>().and_then(|h| h.0.as_ref()) {
        Some(s) => s.revoke(public),
        None => PairingStore::load(&link_dir(cx))?.revoke(public),
    }?;
    // Its push secret goes with it.
    match cx.try_global::<push::PushGlobal>() {
        Some(p) if running(cx) => p.0.forget(public),
        _ => push::forget_in(&link_dir(cx), public),
    }
    Ok(r)
}

/// This computer paired itself with another one (Settings › Devices ›
/// Pair a computer), which wrote the pairing to the link folder: the
/// running server takes it in, and link turns on, so the other computer
/// can reach this one too (the pairing is mutual).
pub fn joined_computer(cx: &mut App) {
    if let Some(s) = cx.try_global::<LinkHandle>().and_then(|h| h.0.as_ref())
        && let Err(e) = s.reload_pairings()
    {
        eprintln!("sai-rs: couldn't reload pairings: {e}");
    }
    pairing_ended(true, cx);
    if !running(cx) {
        start(cx);
    }
    LinkUi::global(cx).update(cx, |_, cx| cx.emit(LinkHostEvent::PeersChanged));
}

/// Let a paired computer's agents start chats here, or stop them.
pub fn set_agent_chats(cx: &mut App, public: &[u8; 32], allow: bool) -> io::Result<bool> {
    let set = |p: &mut Pairing| p.may_start_agent_chats = allow;
    let r = match cx.try_global::<LinkHandle>().and_then(|h| h.0.as_ref()) {
        Some(s) => s.update_pairing(public, set),
        None => PairingStore::load(&link_dir(cx))?.update(public, set),
    }?;
    LinkUi::global(cx).update(cx, |_, cx| cx.emit(LinkHostEvent::PeersChanged));
    Ok(r)
}

/// Paired devices: the running server's, else as stored.
pub fn pairings(cx: &App) -> Vec<Pairing> {
    match cx.try_global::<LinkHandle>().and_then(|h| h.0.as_ref()) {
        Some(s) => s.pairings(),
        None => PairingStore::load(&link_dir(cx))
            .map(|s| s.list().to_vec())
            .unwrap_or_default(),
    }
}

/// Connected devices and how each is connected.
pub fn peers(cx: &App) -> Vec<(Peer, sai_link::Path)> {
    cx.try_global::<LinkHandle>()
        .and_then(|h| h.0.as_ref())
        .map(LinkServer::peers)
        .unwrap_or_default()
}

/// A server for tests: LAN loopback only (no relay, no mDNS), pairings in
/// `dir`. Returns its LAN port.
#[cfg(test)]
pub(crate) fn start_for_test(cx: &mut App, dir: PathBuf) -> u16 {
    if !cx.has_global::<Projects>() {
        cx.set_global(Projects::default());
    }
    meta(cx).dir = Some(dir.clone());
    let sources = Sources {
        chats_dir: dir.join("chats"),
        recent: Vec::new,
        remember: |_| {},
    };
    let opts = sai_link::ServerOptions {
        relay_url: None,
        lan: true,
        mdns: false,
        ..sai_link::ServerOptions::default()
    };
    let d = dir.clone();
    start_server(
        cx,
        "workstation".into(),
        sources,
        dir,
        NO_RELAY.into(),
        move |host| LinkServer::start_with(d, host, opts),
    )
    .unwrap();
    cx.global::<LinkHandle>()
        .0
        .as_ref()
        .unwrap()
        .lan_port()
        .unwrap()
}

/// A push relay that is never there, for tests that don't set one.
#[cfg(test)]
const NO_RELAY: &str = "http://127.0.0.1:9";

/// Start a server made by `launch` around this app's host. `dir` is the
/// folder it keeps pairings in; `push_base` the relay's https base.
fn start_server(
    cx: &mut App,
    name: String,
    sources: Sources,
    dir: PathBuf,
    push_base: String,
    launch: impl FnOnce(Arc<dyn Host>) -> io::Result<LinkServer>,
) -> io::Result<()> {
    let (tx, rx) = async_channel::unbounded::<LinkCall>();
    let push = push::Push::new(dir, push_base);
    let shared_name = meta(cx).name.clone();
    *shared_name.lock().unwrap_or_else(|p| p.into_inner()) = name.clone();
    let host = AppHost {
        name: shared_name,
        info: HostInfo {
            name,
            os: std::env::consts::OS.to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            features: [
                features::CHAT,
                features::WORKSPACES,
                features::NOTIFY,
                features::FILES,
                features::BUFFER,
                features::CANVAS,
                features::CHAT_UNQUEUE,
                features::ATTACHMENTS,
                features::TERM,
                features::BUFFER_EDIT,
                features::GIT,
                features::SEARCH,
                features::BUFFER_REVERT,
                features::PUSH,
                features::AGENTS,
                features::AGENT_CLONE,
                features::AGENT_BUNDLE,
                features::PEER_UPDATE,
            ]
            .into_iter()
            .filter(|f| *f != features::PEER_UPDATE || crate::unattended::possible())
            .map(String::from)
            .collect(),
        },
        calls: tx.clone(),
        push: push.clone(),
    };
    let server = launch(Arc::new(host))?;
    push.set_machine(sai_link::DesktopId::of(&server.public_key()).0);
    cx.set_global(push::PushGlobal(push.clone()));
    let st: Shared = Rc::new(RefCell::new(State {
        sources,
        ui: LinkUi::global(cx),
        subs: HashMap::new(),
        next: 0,
        work: HashMap::new(),
        watched: HashSet::new(),
        model_subs: Vec::new(),
        projects_sub: None,
        refreshing: false,
        dirty: false,
        files: files::Files::default(),
        terms: term::Terms::default(),
        gits: git::Gits::default(),
        push,
        agent_prep: HashMap::new(),
    }));
    watch_projects(&st, cx);
    agents::start_over(&st, cx);
    cx.spawn(async move |cx| {
        while let Ok(call) = rx.recv().await {
            cx.update(|cx| handle(&st, call, cx));
        }
        // The server is gone: let go of every chat it held.
        cx.update(|cx| release_all(&st, cx));
    })
    .detach();
    cx.set_global(LinkHandle(Some(server), Some(tx)));
    Ok(())
}

fn release_all(st: &Shared, cx: &mut App) {
    let (subs, work) = {
        let mut s = st.borrow_mut();
        s.model_subs.clear();
        s.projects_sub = None;
        (std::mem::take(&mut s.subs), std::mem::take(&mut s.work))
    };
    for sub in subs.values() {
        if let Topic::Search(stop) = &sub.topic {
            search::stop(stop);
        }
    }
    files::release_all(st, cx);
    st.borrow_mut().files = files::Files::default();
    term::release_all(st, cx);
    st.borrow_mut().gits = git::Gits::default();
    let mut held: Vec<(String, Held)> = work.into_iter().collect();
    held.extend(subs.into_values().filter_map(|sub| match sub.topic {
        Topic::Chat { id, held } => Some((id, held)),
        _ => None,
    }));
    for (id, h) in held {
        let model = h.model.clone();
        drop(h);
        model.update(cx, |m, cx| m.release(&id, cx));
    }
}

fn handle(st: &Shared, call: LinkCall, cx: &mut App) {
    match call {
        LinkCall::Request {
            peer,
            op,
            args,
            reply,
        } => request(st, &peer, &op, args, reply, cx),
        LinkCall::Subscribe {
            peer,
            topic,
            args,
            sink,
            reply,
        } => subscribe(st, &peer, &topic, args, sink, reply, cx),
        LinkCall::Unsubscribe(key) => unsubscribe(st, key, cx),
        LinkCall::Prompt(req, tx) => {
            let ui = st.borrow().ui.clone();
            ui.update(cx, |_, cx| {
                cx.emit(LinkHostEvent::PairingPrompt(req, PairingReply(tx)))
            });
        }
        LinkCall::PeersChanged => {
            release_orphans(st, cx);
            term::peers_changed(st, cx);
            files::peers_changed(st, cx);
            let ui = st.borrow().ui.clone();
            ui.update(cx, |_, cx| cx.emit(LinkHostEvent::PeersChanged));
        }
        LinkCall::PairingEnded { ok, offer } => {
            // A replaced offer's end ("cancelled") says nothing about the
            // one open now.
            if cx
                .try_global::<LinkMeta>()
                .is_some_and(|m| m.pairing == offer)
            {
                pairing_ended(ok, cx);
            }
        }
    }
}

/// Chats a device made and never started work in are let go once that
/// device is no longer connected.
fn release_orphans(st: &Shared, cx: &mut App) {
    let connected: HashSet<[u8; 32]> = peers(cx).into_iter().map(|(p, _)| p.public).collect();
    let orphans: Vec<(String, Held)> = {
        let mut s = st.borrow_mut();
        let ids: Vec<String> = s
            .work
            .iter()
            .filter(|(_, h)| h.creator.is_some_and(|k| !connected.contains(&k)))
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| s.work.remove(&id).map(|h| (id, h)))
            .collect()
    };
    for (id, h) in orphans {
        let model = h.model.clone();
        drop(h);
        model.update(cx, |m, cx| m.release(&id, cx));
    }
}

/// A pairing that worked turns link on; one that didn't stops the server
/// it was started for.
fn pairing_ended(ok: bool, cx: &mut App) {
    let enabled = cx
        .try_global::<AppSettings>()
        .map(|s| s.file.settings.link.enabled);
    if ok {
        if enabled == Some(false) {
            let r = cx.update_global::<AppSettings, _>(|s, _| {
                s.file
                    .set("link", "enabled", sai_settings::SettingValue::Bool(true))
            });
            match r {
                Ok(()) => crate::app_settings::reapply(cx),
                Err(e) => eprintln!("sai-rs: couldn't turn sai link on: {e}"),
            }
        }
    } else if enabled != Some(true) {
        stop(cx);
    }
}

// ---- Projects and their events ----

/// Hear every project model's events, including models made later.
fn watch_projects(st: &Shared, cx: &mut App) {
    watch_new(st, cx);
    let weak = Rc::downgrade(st);
    let sub = cx.observe_global::<Projects>(move |cx| {
        if let Some(st) = weak.upgrade() {
            watch_new(&st, cx);
        }
    });
    st.borrow_mut().projects_sub = Some(sub);
}

fn watch_new(st: &Shared, cx: &mut App) {
    let mut added = false;
    for model in Projects::list(cx) {
        if !st.borrow_mut().watched.insert(model.entity_id()) {
            continue;
        }
        added = true;
        let weak = Rc::downgrade(st);
        let sub = cx.subscribe(&model, move |model, ev: &ProjectEvent, cx| {
            if let Some(st) = weak.upgrade() {
                on_project_event(&st, model, ev, cx);
            }
        });
        st.borrow_mut().model_subs.push(sub);
    }
    if added {
        refresh_workspaces(st, cx);
    }
}

/// The sinks of the subscriptions to chat `id`.
fn chat_sinks(st: &Shared, id: &str) -> Vec<EventSink> {
    st.borrow()
        .subs
        .values()
        .filter(|s| matches!(&s.topic, Topic::Chat { id: c, .. } if c == id))
        .map(|s| s.sink.clone())
        .collect()
}

fn on_project_event(st: &Shared, model: Entity<ProjectModel>, ev: &ProjectEvent, cx: &mut App) {
    match ev {
        ProjectEvent::Chat { chat_id, events } => {
            let data = model
                .read(cx)
                .core(chat_id)
                .map(|c| events_data(events, &c.queued));
            if let Some(data) = data {
                for sink in chat_sinks(st, chat_id) {
                    sink.send(data.clone());
                }
            }
            check_work(st, chat_id, cx);
        }
        ProjectEvent::Queued { chat_id } => {
            let data = model
                .read(cx)
                .core(chat_id)
                .map(|c| events_data(&[], &c.queued));
            if let Some(data) = data {
                for sink in chat_sinks(st, chat_id) {
                    sink.send(data.clone());
                }
            }
            check_work(st, chat_id, cx);
        }
        ProjectEvent::ChatReset { chat_id } => {
            let snap = model.read(cx).core(chat_id).map(chat_snapshot);
            if let Some(snap) = snap {
                for sink in chat_sinks(st, chat_id) {
                    sink.snapshot(snap.clone());
                }
            }
            check_work(st, chat_id, cx);
        }
        ProjectEvent::Status { chat_id } => {
            check_work(st, chat_id, cx);
            refresh_workspaces(st, cx);
        }
        ProjectEvent::ChatsChanged => refresh_workspaces(st, cx),
        ProjectEvent::Deleting { .. } => {}
        ProjectEvent::Notify {
            kind,
            chat_id,
            title,
            message,
        } => {
            let root = Projects::root_of(&model, cx);
            let m = model.read(cx);
            let root = root.unwrap_or_else(|| m.root().to_path_buf());
            let kind = match kind {
                notifications::Kind::Done => "done",
                notifications::Kind::Failed => "error",
                notifications::Kind::NeedsYou => needs_kind(m.core(chat_id)),
                // Not one of protocol v1's kinds.
                notifications::Kind::Agent => return,
            };
            let data = json!({
                "kind": kind,
                "project": root,
                "chat_id": chat_id,
                "title": title,
                "message": message,
            });
            let sinks: Vec<EventSink> = st
                .borrow()
                .subs
                .values()
                .filter(|s| matches!(s.topic, Topic::Notify))
                .map(|s| s.sink.clone())
                .collect();
            for sink in sinks {
                sink.send(data.clone());
            }
            // Phones that are away get it through the relay.
            let note = push::Note {
                kind,
                project: root.to_string_lossy().into_owned(),
                chat_id: chat_id.clone(),
                title: title.clone(),
                message: message.clone(),
            };
            let paired: Vec<[u8; 32]> = pairings(cx).iter().map(|p| p.public).collect();
            let live: Vec<Peer> = peers(cx).into_iter().map(|(p, _)| p).collect();
            let push = st.borrow().push.clone();
            push.notify(&note, &live, &paired);
        }
    }
}

/// `approval` or `question`: what the chat waits on (its latest open card).
fn needs_kind(core: Option<&ChatCore>) -> &'static str {
    let open = core.and_then(|c| {
        c.transcript.items.iter().rev().find_map(|i| match i {
            Item::Approval {
                state: ApprovalState::Pending,
                ..
            } => Some("approval"),
            Item::Question { answers: None, .. } => Some("question"),
            _ => None,
        })
    });
    open.unwrap_or("approval")
}

/// Work a device started on chat `id` is over: stop holding it for that.
fn check_work(st: &Shared, id: &str, cx: &mut App) {
    let Some(model) = st.borrow().work.get(id).map(|h| h.model.clone()) else {
        return;
    };
    if model.read(cx).core(id).is_some_and(ChatCore::live) {
        // Work started: the hold no longer depends on its creator.
        if let Some(h) = st.borrow_mut().work.get_mut(id) {
            h.creator = None;
        }
        return;
    }
    let held = st.borrow_mut().work.remove(id);
    drop(held);
    model.update(cx, |m, cx| m.release(id, cx));
}

/// Hold chat `id` until the work about to start on it is over. True if
/// this took the hold.
fn hold_for_work(st: &Shared, model: &Entity<ProjectModel>, id: &str, cx: &App) -> bool {
    if st.borrow().work.contains_key(id) {
        return false;
    }
    let Some(lease) = model.read(cx).lease(id) else {
        return false;
    };
    st.borrow_mut().work.insert(
        id.to_string(),
        Held {
            model: model.clone(),
            _lease: lease,
            creator: None,
        },
    );
    true
}

/// A chat loaded only to answer a request goes again if nothing holds it.
fn drop_if_unheld(model: &Entity<ProjectModel>, id: &str, cx: &mut App) {
    let unheld = model.read(cx).core(id).is_some_and(|c| !c.holds.held());
    if unheld {
        model.update(cx, |m, cx| m.release(id, cx));
    }
}

// ---- Data shapes (docs/link-protocol.md section 12) ----

fn chat_header(core: &ChatCore) -> Value {
    let header = log::Header {
        chat_id: core.chat_id.clone(),
        provider: core.provider.id().into(),
        project: core.project.clone(),
        created: core.created,
        origin: core.origin.clone(),
        approvals: None,
        model: None,
    };
    serde_json::to_value(header).unwrap_or(Value::Null)
}

fn chat_snapshot(core: &ChatCore) -> Value {
    let items = &core.transcript.items;
    let first = items.len().saturating_sub(SNAPSHOT_ITEMS);
    let mut snap = json!({
        "header": chat_header(core),
        "items": &items[first..],
        "first_index": first,
        "working": core.transcript.working(),
        "busy": core.transcript.busy,
        "queued": core.queued,
    });
    // How long the running turn has taken, so a device that subscribes
    // mid-turn times it from when it started, not from when it looked.
    if let Some(started) = core.turn_started.filter(|_| core.transcript.busy) {
        let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        snap["turn_elapsed_ms"] = json!(ms);
    }
    snap
}

/// A `chat/<id>` event: the batch, minus what link doesn't carry, and the
/// queue after it.
fn events_data(events: &[ChatEvent], queued: &[String]) -> Value {
    let events: Vec<&ChatEvent> = events
        .iter()
        .filter(|e| {
            !matches!(
                e,
                ChatEvent::Subagent { .. } | ChatEvent::ModelChoices { .. }
            )
        })
        .collect();
    json!({ "events": events, "queued": queued })
}

fn status_text(status: Option<ChatStatus>) -> &'static str {
    match status {
        None | Some(ChatStatus::Complete) => "idle",
        Some(ChatStatus::Running) => "working",
        Some(ChatStatus::NeedsYou) => "waiting",
        Some(ChatStatus::Background) => "background",
    }
}

/// A chat a project model has in memory.
struct LiveChat {
    id: String,
    title: Option<String>,
    status: &'static str,
    origin: Option<String>,
    created: u64,
}

/// What the UI thread knows of an open project.
struct OpenProject {
    root: PathBuf,
    chats: Vec<LiveChat>,
}

fn gather(cx: &App) -> Vec<OpenProject> {
    Projects::list(cx)
        .into_iter()
        .map(|model| {
            let m = model.read(cx);
            let mut chats: Vec<LiveChat> = m
                .chat_ids()
                .filter_map(|id| m.core(id))
                .map(|c| LiveChat {
                    id: c.chat_id.clone(),
                    title: c.transcript.title(),
                    status: status_text(c.status()),
                    origin: c.origin.clone(),
                    created: c.created,
                })
                .collect();
            chats.sort_by_key(|c| std::cmp::Reverse(c.created));
            OpenProject {
                root: Projects::root_of(&model, cx).unwrap_or_else(|| m.root().to_path_buf()),
                chats,
            }
        })
        .collect()
}

fn canonical(p: &Path) -> PathBuf {
    dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn secs(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Every workspace (open projects, then recent ones), each with its
/// canonical root. Reads the disk: run it off the UI thread.
fn build_workspaces(
    open: Vec<OpenProject>,
    recent: Vec<PathBuf>,
    chats_dir: &Path,
    auto_archive_days: u16,
) -> Vec<(PathBuf, Value)> {
    let now = std::time::SystemTime::now();
    let working: HashSet<String> = open
        .iter()
        .flat_map(|p| &p.chats)
        .filter(|c| c.status != "idle")
        .map(|c| c.id.clone())
        .collect();
    // The desktop's archive, hidden here too.
    let saved: Vec<log::ChatSummary> = log::list(chats_dir);
    let archived: HashSet<String> = saved
        .iter()
        .filter(|c| c.archived(auto_archive_days, now) && !working.contains(&c.header.chat_id))
        .map(|c| c.header.chat_id.clone())
        .collect();
    let mut canon: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut canon_of = |p: &Path| -> PathBuf {
        canon
            .entry(p.to_path_buf())
            .or_insert_with(|| canonical(p))
            .clone()
    };
    // Reported by canonical root.
    let mut roots: Vec<(PathBuf, Vec<LiveChat>)> = Vec::new();
    for p in open {
        let c = canon_of(&p.root);
        if !roots.iter().any(|(k, _)| *k == c) {
            roots.push((c, p.chats));
        }
    }
    for r in recent {
        let c = canon_of(&r);
        if !roots.iter().any(|(k, _)| *k == c) {
            roots.push((c, Vec::new()));
        }
    }
    let saved: Vec<(PathBuf, log::ChatSummary)> = saved
        .into_iter()
        .map(|s| (canon_of(&s.header.project), s))
        .collect();
    roots
        .into_iter()
        .map(|(key, live)| {
            let status: HashMap<&str, &'static str> =
                live.iter().map(|c| (c.id.as_str(), c.status)).collect();
            let on_disk: HashSet<&str> = saved
                .iter()
                .filter(|(k, _)| *k == key)
                .map(|(_, s)| s.header.chat_id.as_str())
                .collect();
            // Chats with nothing logged yet come first (they're newest).
            let mut chats: Vec<Value> = live
                .iter()
                .filter(|c| !on_disk.contains(c.id.as_str()))
                .map(|c| {
                    chat_entry(
                        &c.id,
                        c.title.as_deref().unwrap_or(""),
                        c.status,
                        c.created,
                        c.origin.as_deref(),
                    )
                })
                .collect();
            let listed = saved
                .iter()
                .filter(|(k, s)| *k == key && !archived.contains(&s.header.chat_id));
            chats.extend(listed.map(|(_, s)| {
                let id = s.header.chat_id.as_str();
                chat_entry(
                    id,
                    &s.title,
                    status.get(id).copied().unwrap_or("idle"),
                    secs(s.modified),
                    s.header.origin.as_deref(),
                )
            }));
            chats.truncate(WORKSPACE_CHATS);
            let name = key
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| key.to_string_lossy().into_owned());
            let w = json!({ "root": key, "name": name, "chats": chats });
            (key, w)
        })
        .collect()
}

fn chat_entry(id: &str, title: &str, status: &str, modified: u64, origin: Option<&str>) -> Value {
    let mut v = json!({ "id": id, "title": title, "status": status, "modified": modified });
    if let Some(o) = origin {
        v["origin"] = json!(o);
    }
    v
}

/// The workspaces, built off the UI thread.
fn workspaces_task(st: &Shared, cx: &mut App) -> Task<Vec<(PathBuf, Value)>> {
    let open = gather(cx);
    let sources = st.borrow().sources.clone();
    let days = cx
        .try_global::<AppSettings>()
        .map_or(0, |s| s.file.settings.chat.auto_archive_days);
    cx.background_executor()
        .spawn(async move { build_workspaces(open, (sources.recent)(), &sources.chats_dir, days) })
}

/// Send fresh snapshots to every `workspaces` and `project/<root>`
/// subscription. Refreshes asked for while one runs fold into one more.
fn refresh_workspaces(st: &Shared, cx: &mut App) {
    {
        let mut s = st.borrow_mut();
        let wanted = s
            .subs
            .values()
            .any(|x| matches!(x.topic, Topic::Workspaces | Topic::Project(_)));
        if !wanted {
            return;
        }
        if s.refreshing {
            s.dirty = true;
            return;
        }
        s.refreshing = true;
    }
    let st = st.clone();
    cx.spawn(async move |cx| {
        loop {
            let task = cx.update(|cx| workspaces_task(&st, cx));
            let all = task.await;
            let again = cx.update(|_| {
                let mut s = st.borrow_mut();
                for sub in s.subs.values() {
                    match &sub.topic {
                        Topic::Workspaces => {
                            sub.sink
                                .snapshot(all.iter().map(|(_, w)| w.clone()).collect());
                        }
                        Topic::Project(root) => {
                            if let Some((_, w)) = all.iter().find(|(k, _)| k == root) {
                                sub.sink.snapshot(w.clone());
                            }
                        }
                        _ => {}
                    }
                }
                let again = std::mem::take(&mut s.dirty);
                s.refreshing = again;
                again
            });
            if !again {
                break;
            }
        }
    })
    .detach();
}

// ---- Requests ----

fn str_arg(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("missing or bad argument: {key}"))
}

fn mode_arg(s: &str) -> Result<ApprovalMode, String> {
    match s {
        "ask" => Ok(ApprovalMode::Ask),
        "auto-edits" => Ok(ApprovalMode::AutoEdits),
        "bypass" => Ok(ApprovalMode::Bypass),
        _ => Err(format!("unknown approval mode: {s}")),
    }
}

/// A project root a device named, canonical. It must be a folder. Checked
/// off the UI thread (a hung mount mustn't freeze the app).
fn project_root(path: String, cx: &App) -> Task<Result<PathBuf, String>> {
    cx.background_executor().spawn(async move {
        let p = PathBuf::from(&path);
        let missing = || format!("no such project: {path}");
        if !p.is_absolute() {
            return Err(missing());
        }
        let c = dunce::canonicalize(&p).map_err(|_| missing())?;
        if !c.is_dir() {
            return Err(missing());
        }
        Ok(c)
    })
}

/// Answer `reply` with `f(root)` once the device's project path in
/// `args[key]` is checked.
fn with_project(
    args: &Value,
    key: &str,
    cx: &mut App,
    reply: Reply,
    f: impl FnOnce(PathBuf, &mut App, Reply) + 'static,
) {
    let path = match str_arg(args, key) {
        Ok(p) => p,
        Err(e) => {
            let _ = reply.send(Err(e));
            return;
        }
    };
    let check = project_root(path, cx);
    cx.spawn(async move |cx| match check.await {
        Ok(root) => cx.update(|cx| f(root, cx, reply)),
        Err(e) => {
            let _ = reply.send(Err(e));
        }
    })
    .detach();
}

type Reply = mpsc::Sender<Result<Value, String>>;

fn request(st: &Shared, peer: &Peer, op: &str, args: Value, reply: Reply, cx: &mut App) {
    let args = if args.is_null() { json!({}) } else { args };
    // Computers ask these on their own; anything else is someone's doing.
    if !matches!(op, ops::PEER_INFO | ops::PEER_UPDATE | ops::AGENT_READ) {
        crate::unattended::touch();
    }
    match op {
        ops::WORKSPACES_LIST => {
            let task = workspaces_task(st, cx);
            cx.spawn(async move |_| {
                let all: Vec<Value> = task.await.into_iter().map(|(_, w)| w).collect();
                let _ = reply.send(Ok(Value::Array(all)));
            })
            .detach();
        }
        ops::PROJECT_OPEN => {
            let st = st.clone();
            with_project(&args, "path", cx, reply, move |root, cx, reply| {
                Projects::get_or_create(&root, cx);
                let task = workspaces_task(&st, cx);
                cx.spawn(async move |_| {
                    let w = task
                        .await
                        .into_iter()
                        .find(|(k, _)| *k == root)
                        .map(|(_, w)| w)
                        .ok_or_else(|| "couldn't open that project".to_string());
                    let _ = reply.send(w);
                })
                .detach();
            });
        }
        ops::CHAT_NEW => {
            let (st, peer) = (st.clone(), peer.clone());
            let a = args.clone();
            with_project(&args, "project", cx, reply, move |root, cx, reply| {
                let _ = reply.send(chat_new(&st, &peer, root, &a, cx));
            });
        }
        ops::CHAT_SEND
        | ops::CHAT_QUEUE
        | ops::CHAT_UNQUEUE
        | ops::CHAT_INJECT
        | ops::CHAT_INTERRUPT
        | ops::CHAT_RESPOND
        | ops::CHAT_ANSWER
        | ops::CHAT_SET_MODE
        | ops::CHAT_PAGE => {
            let id = match str_arg(&args, "chat_id") {
                Ok(id) => id,
                Err(e) => {
                    let _ = reply.send(Err(e));
                    return;
                }
            };
            let mut args = args;
            if op == ops::CHAT_SEND
                && args.get("agent").and_then(Value::as_bool) == Some(true)
                && let Ok(text) = str_arg(&args, "text")
            {
                args["text"] = json!(sai_chat::peer::from_agent(&peer.name, &text));
            }
            let op = op.to_string();
            let st2 = st.clone();
            with_chat(st, id.clone(), cx, reply, move |model, cx| {
                chat_op(&st2, &op, &id, &args, model, cx)
            });
        }
        ops::FS_LIST
        | ops::BUFFER_SPANS
        | ops::BUFFER_EDIT
        | ops::BUFFER_SAVE
        | ops::BUFFER_REVERT
        | ops::CANVAS_LIST
        | ops::CANVAS_TOGGLE => {
            files::request(st, peer, op, &args, reply, cx);
        }
        ops::CHAT_UPLOAD | ops::CHAT_ATTACHMENT => attachments::request(op, args, reply, cx),
        ops::TERM_LIST
        | ops::TERM_CREATE
        | ops::TERM_INPUT
        | ops::TERM_RESIZE
        | ops::TERM_CLOSE => {
            term::request(st, peer, op, &args, reply, cx);
        }
        ops::GIT_DIFF
        | ops::GIT_STAGE
        | ops::GIT_UNSTAGE
        | ops::GIT_COMMIT
        | ops::GIT_BRANCHES
        | ops::GIT_SWITCH
        | ops::GIT_PULL
        | ops::GIT_PUSH => git::request(st, op, &args, reply, cx),
        _ if agents::handles(op) => agents::request(st, peer, op, args, reply, cx),
        _ => {
            let _ = reply.send(Err(format!("unknown op: {op}")));
        }
    }
}

fn chat_new(
    st: &Shared,
    peer: &Peer,
    root: PathBuf,
    args: &Value,
    cx: &mut App,
) -> Result<Value, String> {
    let provider = str_arg(args, "provider")?;
    let provider =
        ProviderKind::from_id(&provider).ok_or_else(|| format!("unknown provider: {provider}"))?;
    // `ask` unless the device says otherwise, whatever this desktop uses.
    let mode = match args.get("approval_mode").and_then(Value::as_str) {
        Some(m) => mode_arg(m)?,
        None => ApprovalMode::Ask,
    };
    let model = Projects::get_or_create(&root, cx);
    let id = model.update(cx, |m, cx| {
        let id = m.new_chat(provider, Some(peer.name.clone()), cx);
        if let Some(c) = m.core_mut(&id) {
            c.approvals = Some(mode);
        }
        id
    });
    // Held until its first turn is over, or until this device goes before
    // starting one.
    hold_for_work(st, &model, &id, cx);
    if let Some(h) = st.borrow_mut().work.get_mut(&id) {
        h.creator = Some(peer.public);
    }
    // The device may have left while the project was checked: then nothing
    // will ever let go of this hold.
    release_orphans(st, cx);
    Ok(json!({ "chat_id": id }))
}

fn chat_op(
    st: &Shared,
    op: &str,
    id: &str,
    args: &Value,
    model: Entity<ProjectModel>,
    cx: &mut App,
) -> Result<Value, String> {
    let starts_work = matches!(
        op,
        ops::CHAT_SEND | ops::CHAT_QUEUE | ops::CHAT_INJECT | ops::CHAT_RESPOND | ops::CHAT_ANSWER
    );
    let took = starts_work && hold_for_work(st, &model, id, cx);
    let r = run_chat_op(op, id, args, &model, cx);
    if took {
        // A request that didn't start anything (bad args, a refused or
        // expired answer) holds nothing. A hold taken before (a chat a
        // device just made) stays until its work is over.
        check_work(st, id, cx);
    } else if !starts_work {
        drop_if_unheld(&model, id, cx);
    }
    r
}

fn run_chat_op(
    op: &str,
    id: &str,
    args: &Value,
    model: &Entity<ProjectModel>,
    cx: &mut App,
) -> Result<Value, String> {
    // Canvas ticks a message takes along come back if it fails.
    let saved = model.read(cx).saved_canvas_ticks();
    let r = apply_chat_op(op, id, args, model, cx);
    if r.is_err() && matches!(op, ops::CHAT_SEND | ops::CHAT_QUEUE | ops::CHAT_INJECT) {
        model.update(cx, |m, _| m.restore_canvas_ticks(saved));
    }
    r
}

fn apply_chat_op(
    op: &str,
    id: &str,
    args: &Value,
    model: &Entity<ProjectModel>,
    cx: &mut App,
) -> Result<Value, String> {
    // A turn running (as the desktop's composer sees it; background work
    // alone doesn't hold a message back).
    let working = model.read(cx).core(id).is_some_and(|c| c.transcript.busy);
    match op {
        ops::CHAT_SEND => {
            // Canvas ticks waiting in this project go with it.
            let text = str_arg(args, "text")?;
            let text = model.update(cx, |m, _| m.with_canvas_ticks(text));
            if working {
                model.update(cx, |m, cx| m.queue(id, text, cx));
                Ok(json!({ "queued": true }))
            } else {
                model
                    .update(cx, |m, cx| m.send(id, text, None, cx))
                    .map(|()| json!({ "queued": false }))
            }
        }
        ops::CHAT_QUEUE => {
            let text = str_arg(args, "text")?;
            let text = model.update(cx, |m, _| m.with_canvas_ticks(text));
            // Nothing running to wait for: it goes now.
            if working {
                model.update(cx, |m, cx| m.queue(id, text, cx));
                Ok(json!({}))
            } else {
                model
                    .update(cx, |m, cx| m.send(id, text, None, cx))
                    .map(|()| json!({}))
            }
        }
        ops::CHAT_UNQUEUE => {
            // By index and text, so a queue that changed meanwhile (sent,
            // or taken back elsewhere) doesn't lose the wrong message.
            let index = args
                .get("index")
                .and_then(Value::as_u64)
                .ok_or("missing or bad argument: index")? as usize;
            let text = str_arg(args, "text")?;
            let at = model
                .read(cx)
                .core(id)
                .ok_or("unknown chat")?
                .queued
                .get(index)
                .is_some_and(|q| *q == text);
            if !at {
                return Err("not in the queue any more".into());
            }
            model.update(cx, |m, cx| m.unqueue(id, index, cx));
            Ok(json!({}))
        }
        ops::CHAT_INJECT => {
            let text = str_arg(args, "text")?;
            let text = if working {
                model.update(cx, |m, _| m.with_canvas_ticks(text))
            } else {
                text
            };
            match model.update(cx, |m, cx| m.inject(id, &text, cx)) {
                None => Err("no turn is running".into()),
                Some(Ok(sai_chat::Injected::Sent)) => Ok(json!({})),
                // This provider can't take it mid-turn: after the turn.
                Some(Ok(sai_chat::Injected::Queue)) => {
                    model.update(cx, |m, cx| m.queue(id, text, cx));
                    Ok(json!({}))
                }
                Some(Err(e)) => Err(e),
            }
        }
        ops::CHAT_INTERRUPT => {
            if model.update(cx, |m, cx| m.interrupt(id, None, cx)) {
                Ok(json!({}))
            } else {
                Err("no turn is running".into())
            }
        }
        ops::CHAT_RESPOND => {
            let approval = str_arg(args, "approval_id")?;
            let allow = args
                .get("allow")
                .and_then(Value::as_bool)
                .ok_or("missing or bad argument: allow")?;
            answered(model.update(cx, |m, cx| m.respond(id, approval, allow, cx)))
        }
        ops::CHAT_ANSWER => {
            let question = str_arg(args, "question_id")?;
            let answers: Vec<String> = args
                .get("answers")
                .and_then(|a| serde_json::from_value(a.clone()).ok())
                .ok_or("missing or bad argument: answers")?;
            let reply = args
                .get("reply")
                .and_then(Value::as_str)
                .map(str::to_string);
            answered(model.update(cx, |m, cx| m.answer(id, question, answers, reply, cx)))
        }
        ops::CHAT_SET_MODE => {
            let mode = mode_arg(&str_arg(args, "mode")?)?;
            model.update(cx, |m, cx| {
                if let Some(c) = m.core_mut(id) {
                    c.approvals = Some(mode);
                }
                m.set_approvals(id, mode, cx);
            });
            Ok(json!({}))
        }
        ops::CHAT_PAGE => {
            let before = args
                .get("before")
                .and_then(Value::as_u64)
                .ok_or("missing or bad argument: before")? as usize;
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .ok_or("missing or bad argument: limit")? as usize;
            let m = model.read(cx);
            let items = &m.core(id).ok_or("unknown chat")?.transcript.items;
            let end = before.min(items.len());
            let start = end.saturating_sub(limit.min(PAGE_MAX));
            Ok(json!({ "items": &items[start..end], "first_index": start }))
        }
        _ => Err(format!("unknown op: {op}")),
    }
}

fn answered(a: Answered) -> Result<Value, String> {
    match a {
        Answered::Sent => Ok(json!({})),
        Answered::NoAgent => Err("the agent isn't running any more; that request expired".into()),
        Answered::Failed => Err("the agent couldn't take the answer".into()),
    }
}

/// Run `f` on the model holding chat `id`, loading the chat from its log
/// first if no project has it in memory, and send its result to `reply`.
fn with_chat(
    st: &Shared,
    id: String,
    cx: &mut App,
    reply: Reply,
    f: impl FnOnce(Entity<ProjectModel>, &mut App) -> Result<Value, String> + 'static,
) {
    if let Some(model) = find_chat(&id, cx) {
        let _ = reply.send(f(model, cx));
        return;
    }
    let load = load_chat(st, &id, cx);
    cx.spawn(async move |cx| {
        let r = match load.await {
            Ok(model) => cx.update(|cx| f(model, cx)),
            Err(e) => Err(e),
        };
        let _ = reply.send(r);
    })
    .detach();
}

fn find_chat(id: &str, cx: &App) -> Option<Entity<ProjectModel>> {
    Projects::list(cx)
        .into_iter()
        .find(|m| m.read(cx).core(id).is_some())
}

/// Load saved chat `id` into its project's model (made if need be).
fn load_chat(st: &Shared, id: &str, cx: &mut App) -> Task<Result<Entity<ProjectModel>, String>> {
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid {
        return Task::ready(Err("unknown chat".into()));
    }
    let path = st.borrow().sources.chats_dir.join(format!("{id}.jsonl"));
    let id = id.to_string();
    cx.spawn(async move |cx| {
        let p = path.clone();
        let header = cx
            .background_executor()
            .spawn(async move { read_header(&p) })
            .await
            .ok_or("unknown chat")?;
        // Loaded meanwhile?
        if let Some(model) = cx.update(|cx| find_chat(&id, cx)) {
            return Ok(model);
        }
        let model = cx.update(|cx| Projects::get_or_create(&header.project, cx));
        let open = cx.update(|cx| model.update(cx, |m, cx| m.open_chat(&path, cx)));
        let got = open
            .await
            .map_err(|e| format!("couldn't open that chat: {e}"))?;
        if got != id {
            // The file's header names another chat: don't keep it.
            cx.update(|cx| drop_if_unheld(&model, &got, cx));
            return Err("unknown chat".into());
        }
        Ok(model)
    })
}

fn read_header(path: &Path) -> Option<log::Header> {
    use std::io::BufRead;
    let f = std::fs::File::open(path).ok()?;
    let line = std::io::BufReader::new(f).lines().next()?.ok()?;
    serde_json::from_str(&line).ok()
}

// ---- Subscriptions ----

fn subscribe(
    st: &Shared,
    peer: &Peer,
    topic: &str,
    args: Value,
    sink: EventSink,
    reply: mpsc::Sender<Result<u64, String>>,
    cx: &mut App,
) {
    if topic == topics::WORKSPACES {
        register(st, Topic::Workspaces, sink, reply, cx);
        refresh_workspaces(st, cx);
    } else if topic == topics::NOTIFY {
        sink.snapshot(Value::Null);
        register(st, Topic::Notify, sink, reply, cx);
    } else if let Some(root) = topic.strip_prefix(topics::PROJECT_PREFIX) {
        let check = project_root(root.to_string(), cx);
        let st = st.clone();
        cx.spawn(async move |cx| match check.await {
            Ok(root) => cx.update(|cx| {
                Projects::get_or_create(&root, cx);
                register(&st, Topic::Project(root), sink, reply, cx);
                refresh_workspaces(&st, cx);
            }),
            Err(e) => {
                let _ = reply.send(Err(e));
            }
        })
        .detach();
    } else if let Some(id) = topic.strip_prefix(topics::CHAT_PREFIX) {
        let id = id.to_string();
        let attach = {
            let (st, id) = (st.clone(), id.clone());
            move |found: Result<Entity<ProjectModel>, String>, cx: &mut App| {
                let model = match found {
                    Ok(m) => m,
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        return;
                    }
                };
                let m = model.read(cx);
                let (Some(core), Some(lease)) = (m.core(&id), m.lease(&id)) else {
                    let _ = reply.send(Err("unknown chat".into()));
                    return;
                };
                sink.snapshot(chat_snapshot(core));
                let held = Held {
                    model: model.clone(),
                    _lease: lease,
                    creator: None,
                };
                register(&st, Topic::Chat { id, held }, sink, reply, cx);
            }
        };
        if let Some(model) = find_chat(&id, cx) {
            attach(Ok(model), cx);
            return;
        }
        let load = load_chat(st, &id, cx);
        cx.spawn(async move |cx| {
            let found = load.await;
            cx.update(|cx| attach(found, cx));
        })
        .detach();
    } else if let Some(file) = topic.strip_prefix(topics::BUFFER_PREFIX) {
        files::subscribe_buffer(st, file, sink, reply, cx);
    } else if let Some(rest) = topic.strip_prefix(topics::CANVAS_PREFIX) {
        files::subscribe_canvas(st, rest, sink, reply, cx);
    } else if let Some(id) = topic.strip_prefix(topics::TERM_PREFIX) {
        term::subscribe(st, id, sink, reply, cx);
    } else if let Some(root) = topic.strip_prefix(topics::GIT_PREFIX) {
        git::subscribe(st, root, sink, reply, cx);
    } else if let Some(root) = topic.strip_prefix(topics::SEARCH_PREFIX) {
        search::subscribe(st, peer, root, &args, sink, reply, cx);
    } else {
        let _ = reply.send(Err(format!("unknown topic: {topic}")));
    }
}

/// Add a subscription and tell the server its key. If the server gave
/// up waiting meanwhile, nobody will end it: end it now.
fn register(
    st: &Shared,
    topic: Topic,
    sink: EventSink,
    reply: mpsc::Sender<Result<u64, String>>,
    cx: &mut App,
) {
    let key = {
        let mut s = st.borrow_mut();
        s.next += 1;
        let key = s.next;
        s.subs.insert(key, Sub { topic, sink });
        key
    };
    if reply.send(Ok(key)).is_err() {
        unsubscribe(st, key, cx);
    }
}

fn unsubscribe(st: &Shared, key: u64, cx: &mut App) {
    let sub = st.borrow_mut().subs.remove(&key);
    match sub.map(|s| s.topic) {
        Some(Topic::Chat { id, held }) => {
            let model = held.model.clone();
            drop(held);
            model.update(cx, |m, cx| m.release(&id, cx));
        }
        Some(Topic::Buffer(path)) => files::buffer_unsubscribed(st, &path),
        Some(Topic::Canvas(path)) => files::canvas_unsubscribed(st, &path),
        Some(Topic::Term(id)) => term::unsubscribed(st, &id),
        Some(Topic::Git(root)) => git::unsubscribed(st, &root),
        Some(Topic::Search(stop)) => search::stop(&stop),
        _ => {}
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::Instant;

    use gpui::TestAppContext;
    use sai_link::{ClientEvent, Identity, LinkClient, PairingStore, PeerKind, ServerOptions};

    use super::*;
    use crate::project_model::test_support::ScriptedSession;

    /// Generous bound for anything a test waits on.
    pub(super) const T: Duration = Duration::from_secs(15);

    /// A desktop serving one project over LAN loopback (no relay, no
    /// mDNS), and a paired device connected to it.
    pub(super) struct Fx {
        pub(super) _dir: tempfile::TempDir,
        pub(super) root: PathBuf,
        /// Where uploads go (`chat.upload`).
        pub(super) attachments: PathBuf,
        pub(super) model: Entity<ProjectModel>,
        pub(super) client: Arc<LinkClient>,
        /// The device's identity folder and its pairing with the desktop,
        /// to connect again ([`Fx::reconnect`]).
        pub(super) dev: PathBuf,
        pub(super) desktop: Pairing,
        /// The desktop's folder (its pairings).
        pub(super) desk: PathBuf,
    }

    /// After an update the new app starts while the old one still holds
    /// the link dir: link comes up once it's free, with no restart.
    #[gpui::test]
    fn start_retries_while_another_process_holds_the_dir(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let tmp = tempfile::tempdir().unwrap();
        let dir = dunce::canonicalize(tmp.path()).unwrap().join("link");
        std::fs::create_dir_all(&dir).unwrap();
        // Another process's lock: a separate open file, not this process's
        // server registry.
        let other = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("link.lock"))
            .unwrap();
        other.try_lock().unwrap();
        cx.update(|cx| {
            cx.set_global(Projects::default());
            let m = meta(cx);
            m.dir = Some(dir.clone());
            m.offline = true;
            m.enabled = Some(true);
            start(cx);
            assert!(!running(cx));
            assert_eq!(start_error(cx).as_deref(), Some(sai_link::DIR_IN_USE));
        });
        // Still held: retries keep failing quietly.
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
        assert!(cx.update(|cx| !running(cx)));
        drop(other);
        cx.executor().advance_clock(Duration::from_secs(16));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(running(cx), "link didn't come up once the dir was free");
            assert_eq!(start_error(cx), None);
            stop(cx);
        });
    }

    /// Turning link off stops the retries.
    #[gpui::test]
    fn retries_stop_when_link_is_turned_off(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let tmp = tempfile::tempdir().unwrap();
        let dir = dunce::canonicalize(tmp.path()).unwrap().join("link");
        std::fs::create_dir_all(&dir).unwrap();
        let other = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("link.lock"))
            .unwrap();
        other.try_lock().unwrap();
        cx.update(|cx| {
            cx.set_global(Projects::default());
            let m = meta(cx);
            m.dir = Some(dir.clone());
            m.offline = true;
            m.enabled = Some(true);
            start(cx);
            meta(cx).enabled = Some(false);
            stop(cx);
        });
        drop(other);
        cx.executor().advance_clock(Duration::from_secs(20));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(!running(cx));
            assert!(!meta(cx).retrying);
        });
    }

    pub(super) fn setup(cx: &mut TestAppContext) -> Fx {
        // Link's own threads wake the UI loop: real threads, not the
        // test scheduler's.
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let (root, chats, desk, dev) = (
            base.join("app"),
            base.join("chats"),
            base.join("desk"),
            base.join("dev"),
        );
        std::fs::create_dir_all(&root).unwrap();
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        cx.update(|cx| cx.set_global(term::TestShell::clean(&home)));
        let model = cx.new(|_| {
            let mut m = ProjectModel::new(root.clone());
            m.chats_dir = chats.clone();
            m
        });
        let attachments = base.join("attachments");
        let (public, port) = cx.update(|cx| {
            // Link-off paths (revoke) use the test's folder too.
            meta(cx).dir = Some(desk.clone());
            cx.set_global(attachments::AttachmentsDir(attachments.clone()));
            cx.set_global(Projects::default());
            Projects::insert(model.clone(), cx);
            let sources = Sources {
                chats_dir: chats.clone(),
                recent: Vec::new,
                remember: |_| {},
            };
            let desk = desk.clone();
            let d = desk.clone();
            start_server(
                cx,
                "workstation".into(),
                sources,
                d,
                NO_RELAY.into(),
                move |host| {
                    let opts = ServerOptions {
                        relay_url: None,
                        lan: true,
                        mdns: false,
                        ..ServerOptions::default()
                    };
                    LinkServer::start_with(desk, host, opts)
                },
            )
            .unwrap();
            let s = cx.global::<LinkHandle>().0.as_ref().unwrap();
            (s.public_key(), s.lan_port().unwrap())
        });
        let device = Identity::load_or_create(&dev).unwrap();
        let mut store = PairingStore::load(&desk).unwrap();
        let desk_dir = desk.clone();
        store
            .add(Pairing {
                name: "Pixel 9".into(),
                public: device.public,
                kind: PeerKind::Phone,
                added: 1,
                last_seen: None,
                relay: None,
                lan_addr: None,
                may_open_workspaces: false,
                may_start_agent_chats: false,
            })
            .unwrap();
        cx.update(|cx| {
            let s = cx.global::<LinkHandle>().0.as_ref().unwrap();
            s.reload_pairings().unwrap();
        });
        let desktop = Pairing {
            name: "workstation".into(),
            public,
            kind: PeerKind::Desktop,
            added: 1,
            last_seen: None,
            relay: Some("ws://127.0.0.1:1".into()),
            lan_addr: Some(format!("127.0.0.1:{port}")),
            may_open_workspaces: false,
            may_start_agent_chats: false,
        };
        let client = Arc::new(LinkClient::connect(dev.clone(), desktop.clone()).unwrap());
        Fx {
            _dir: dir,
            root,
            attachments,
            model,
            client,
            dev,
            desktop,
            desk: desk_dir,
        }
    }

    impl Fx {
        /// The same device, connected again.
        pub(super) fn reconnect(&self) -> Arc<LinkClient> {
            Arc::new(LinkClient::connect(self.dev.clone(), self.desktop.clone()).unwrap())
        }

        /// Pair another device named `name` and connect it.
        pub(super) fn pair_another(&self, name: &str, cx: &mut TestAppContext) -> Arc<LinkClient> {
            // The server saves the pairings file when the first device
            // goes live (its `last_seen`): wait for that, so it can't
            // overwrite (or race) the file written here.
            let first = Identity::load_or_create(&self.dev).unwrap().public;
            until(cx, |cx| {
                cx.update(|cx| {
                    let s = cx.global::<LinkHandle>().0.as_ref().unwrap();
                    s.pairings()
                        .iter()
                        .any(|p| p.public == first && p.last_seen.is_some())
                })
            });
            let dir = self.desk.with_file_name(format!("dev-{name}"));
            let device = Identity::load_or_create(&dir).unwrap();
            let mut store = PairingStore::load(&self.desk).unwrap();
            store
                .add(Pairing {
                    name: name.into(),
                    public: device.public,
                    kind: PeerKind::Phone,
                    added: 1,
                    last_seen: None,
                    relay: None,
                    lan_addr: None,
                    may_open_workspaces: false,
                    may_start_agent_chats: false,
                })
                .unwrap();
            cx.update(|cx| {
                let s = cx.global::<LinkHandle>().0.as_ref().unwrap();
                s.reload_pairings().unwrap();
            });
            Arc::new(LinkClient::connect(dir, self.desktop.clone()).unwrap())
        }

        pub(super) fn stop(self, cx: &mut TestAppContext) {
            self.client.close();
            cx.update(stop);
        }
    }

    /// Run the app until `f` has something, or fail after `T`.
    pub(super) fn wait<R>(cx: &mut TestAppContext, mut f: impl FnMut() -> Option<R>) -> R {
        let end = Instant::now() + T;
        loop {
            cx.run_until_parked();
            if let Some(r) = f() {
                return r;
            }
            assert!(Instant::now() < end, "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Run the app until `f` holds, or fail after `T`.
    pub(super) fn until(cx: &mut TestAppContext, mut f: impl FnMut(&mut TestAppContext) -> bool) {
        let end = Instant::now() + T;
        loop {
            cx.run_until_parked();
            if f(cx) {
                return;
            }
            assert!(Instant::now() < end, "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A request from the device (it blocks, so off the test thread).
    pub(super) fn call(
        cx: &mut TestAppContext,
        fx: &Fx,
        op: &str,
        args: Value,
    ) -> Result<Value, String> {
        let (tx, rx) = mpsc::channel();
        let (c, op) = (fx.client.clone(), op.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(c.request(&op, args, T));
        });
        wait(cx, || rx.try_recv().ok())
    }

    pub(super) fn next(
        cx: &mut TestAppContext,
        rx: &async_channel::Receiver<ClientEvent>,
    ) -> ClientEvent {
        wait(cx, || rx.try_recv().ok())
    }

    pub(super) fn snapshot(
        cx: &mut TestAppContext,
        rx: &async_channel::Receiver<ClientEvent>,
    ) -> Value {
        match next(cx, rx) {
            ClientEvent::Snapshot(v) => v,
            other => panic!("wanted a snapshot, got {other:?}"),
        }
    }

    pub(super) fn event(
        cx: &mut TestAppContext,
        rx: &async_channel::Receiver<ClientEvent>,
    ) -> Value {
        match next(cx, rx) {
            ClientEvent::Event(v) => v,
            other => panic!("wanted an event, got {other:?}"),
        }
    }

    /// A chat with a scripted agent mid-turn, and the agent's events.
    fn working_chat(
        fx: &Fx,
        cx: &mut TestAppContext,
    ) -> (String, ScriptedSession, async_channel::Sender<ChatEvent>) {
        let session = ScriptedSession::default();
        let (tx, rx) = async_channel::unbounded();
        let s = session.clone();
        let id = fx.model.update(cx, |m, cx| {
            let id = m.new_chat(ProviderKind::Claude, None, cx);
            m.start_with(&id, Box::new(s), rx, cx);
            m.push(&id, ChatEvent::User { text: "go".into() }, cx);
            id
        });
        (id, session, tx)
    }

    /// Hold `id` as a desktop window would.
    fn hold(fx: &Fx, id: &str, cx: &mut TestAppContext) -> ChatLease {
        fx.model.read_with(cx, |m, _| m.lease(id).unwrap())
    }

    fn workspace<'a>(list: &'a Value, root: &Path) -> &'a Value {
        list.as_array()
            .unwrap()
            .iter()
            .find(|w| w["root"] == json!(root))
            .unwrap_or_else(|| panic!("{} not in {list}", root.display()))
    }

    fn chat_in<'a>(w: &'a Value, id: &str) -> Option<&'a Value> {
        w["chats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
    }

    #[gpui::test]
    fn lists_projects_and_chats(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let (id, _session, _tx) = working_chat(&fx, cx);
        let _view = hold(&fx, &id, cx);
        // Logged, so it's a saved chat too.
        fx.model.update(cx, |m, cx| m.ensure_log(&id, cx));
        let list = call(cx, &fx, "workspaces.list", Value::Null).unwrap();
        let w = workspace(&list, &fx.root);
        assert_eq!(w["name"], "app");
        let c = chat_in(w, &id).expect("the chat is listed");
        assert_eq!(c["status"], "working");
        assert!(c.get("origin").is_none());

        // The topic: a snapshot, then a fresh one when a chat appears.
        let rx = fx.client.subscribe("workspaces", Value::Null);
        let snap = snapshot(cx, &rx);
        assert!(chat_in(workspace(&snap, &fx.root), &id).is_some());
        let other = fx
            .model
            .update(cx, |m, cx| m.new_chat(ProviderKind::Codex, None, cx));
        let snap = wait(cx, || match rx.try_recv() {
            Ok(ClientEvent::Snapshot(v)) if chat_in(workspace(&v, &fx.root), &other).is_some() => {
                Some(v)
            }
            Ok(ClientEvent::Snapshot(_)) | Err(_) => None,
            Ok(e) => panic!("unexpected {e:?}"),
        });
        assert_eq!(
            chat_in(workspace(&snap, &fx.root), &other).unwrap()["status"],
            "idle"
        );
        // A project opened later is listed too.
        let second = fx.root.with_file_name("second");
        std::fs::create_dir_all(&second).unwrap();
        cx.update(|cx| Projects::get_or_create(&second, cx));
        wait(cx, || match rx.try_recv() {
            Ok(ClientEvent::Snapshot(v)) => v
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w["root"] == json!(second))
                .then_some(()),
            Ok(e) => panic!("unexpected {e:?}"),
            Err(_) => None,
        });
        fx.stop(cx);
    }

    #[gpui::test]
    fn chat_new_from_link_has_origin_and_no_window(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let started: Rc<RefCell<Vec<ScriptedSession>>> = Rc::default();
        let s = started.clone();
        fx.model.update(cx, |m, _| {
            m.start_override = Some(Box::new(move || {
                let session = ScriptedSession::default();
                s.borrow_mut().push(session.clone());
                let (_tx, rx) = async_channel::unbounded();
                (Box::new(session) as Box<dyn sai_chat::Session>, rx)
            }));
        });
        let r = call(
            cx,
            &fx,
            "chat.new",
            json!({"project": fx.root, "provider": "claude", "approval_mode": "bypass"}),
        )
        .unwrap();
        let id = r["chat_id"].as_str().unwrap().to_string();
        // A bad request doesn't lose the new chat.
        assert!(call(cx, &fx, "chat.send", json!({"chat_id": id})).is_err());
        fx.model.read_with(cx, |m, _| {
            let c = m.core(&id).expect("the model has it");
            assert_eq!(c.origin.as_deref(), Some("Pixel 9"));
            assert_eq!(c.approvals, Some(ApprovalMode::Bypass));
        });
        assert!(cx.windows().is_empty(), "no window opens");
        let r = call(cx, &fx, "chat.send", json!({"chat_id": id, "text": "hi"})).unwrap();
        assert_eq!(r, json!({"queued": false}));
        assert_eq!(started.borrow()[0].calls(), ["send hi"]);
        // The log's header says where it came from.
        let path = fx
            .model
            .read_with(cx, |m, _| m.core(&id).unwrap().log_path.clone());
        let header = read_header(&path.unwrap()).unwrap();
        assert_eq!(header.origin.as_deref(), Some("Pixel 9"));
        let list = call(cx, &fx, "workspaces.list", Value::Null).unwrap();
        let c = chat_in(workspace(&list, &fx.root), &id).unwrap().clone();
        assert_eq!(c["origin"], "Pixel 9");
        assert_eq!(c["title"], "hi");
        fx.stop(cx);
    }

    #[gpui::test]
    fn chat_events_stream_to_subscriber(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let (id, _session, tx) = working_chat(&fx, cx);
        let rx = fx.client.subscribe(&format!("chat/{id}"), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(snap["header"]["chat_id"], json!(id));
        assert_eq!(snap["header"]["provider"], "claude");
        assert_eq!(snap["header"]["project"], json!(fx.root));
        assert_eq!(snap["items"], json!([{"kind": "user", "value": "go"}]));
        assert_eq!(snap["first_index"], 0);
        assert_eq!(snap["working"], true);
        assert_eq!(snap["queued"], json!([]));
        tx.try_send(ChatEvent::TextDelta { text: "hi".into() })
            .unwrap();
        let ev = event(cx, &rx);
        assert_eq!(
            ev,
            json!({"events": [{"kind": "text_delta", "text": "hi"}], "queued": []})
        );
        // Queued messages ride along.
        fx.model
            .update(cx, |m, cx| m.queue(&id, "later".into(), cx));
        assert_eq!(event(cx, &rx), json!({"events": [], "queued": ["later"]}));
        fx.stop(cx);
    }

    #[gpui::test]
    fn chat_snapshot_pages_from_end(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let id = fx.model.update(cx, |m, cx| {
            let id = m.new_chat(ProviderKind::Claude, None, cx);
            let t = &mut m.core_mut(&id).unwrap().transcript;
            for i in 0..500 {
                t.apply(&ChatEvent::Notice {
                    text: format!("n{i}"),
                });
            }
            id
        });
        let _view = hold(&fx, &id, cx);
        let rx = fx.client.subscribe(&format!("chat/{id}"), Value::Null);
        let snap = snapshot(cx, &rx);
        let items = snap["items"].as_array().unwrap();
        assert_eq!(items.len(), 200);
        assert_eq!(snap["first_index"], 300);
        assert_eq!(items[0], json!({"kind": "notice", "value": "n300"}));
        let page = call(
            cx,
            &fx,
            "chat.page",
            json!({"chat_id": id, "before": 300, "limit": 200}),
        )
        .unwrap();
        assert_eq!(page["first_index"], 100);
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 200);
        assert_eq!(items[0], json!({"kind": "notice", "value": "n100"}));
        assert_eq!(items[199], json!({"kind": "notice", "value": "n299"}));
        fx.stop(cx);
    }

    #[gpui::test]
    fn respond_reaches_session(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let (id, session, tx) = working_chat(&fx, cx);
        let _view = hold(&fx, &id, cx);
        tx.try_send(ChatEvent::Approval {
            id: "a1".into(),
            title: "Allow Bash?".into(),
            detail: String::new(),
            tool: "Bash".into(),
        })
        .unwrap();
        cx.run_until_parked();
        let r = call(
            cx,
            &fx,
            "chat.respond",
            json!({"chat_id": id, "approval_id": "a1", "allow": true}),
        );
        assert_eq!(r, Ok(json!({})));
        assert_eq!(session.calls(), ["respond a1 true"]);
        let r = call(
            cx,
            &fx,
            "chat.answer",
            json!({"chat_id": id, "question_id": "q1", "answers": ["Yes", ""], "reply": null}),
        );
        assert_eq!(r, Ok(json!({})));
        assert_eq!(session.calls()[1], "answer q1 [\"Yes\", \"\"] None");
        fx.stop(cx);
    }

    /// The snapshot tells a running turn from background work alone, so a
    /// device can see the chat stop working when that work ends.
    #[gpui::test]
    fn chat_snapshot_says_whether_a_turn_runs(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let (id, _session, tx) = working_chat(&fx, cx);
        let _view = hold(&fx, &id, cx);
        let rx = fx.client.subscribe(&format!("chat/{id}"), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(
            (snap["working"].clone(), snap["busy"].clone()),
            (json!(true), json!(true))
        );
        drop(rx);
        tx.try_send(ChatEvent::BackgroundTasks {
            tasks: vec![sai_chat::BackgroundTask {
                id: "b1".into(),
                kind: "local_bash".into(),
                description: "sleep".into(),
                tool_id: None,
            }],
        })
        .unwrap();
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        let rx = fx.client.subscribe(&format!("chat/{id}"), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(
            (snap["working"].clone(), snap["busy"].clone()),
            (json!(true), json!(false))
        );
        fx.stop(cx);
    }

    /// While a turn runs the snapshot says how long it has been running;
    /// once it ends the field is gone.
    #[gpui::test]
    fn chat_snapshot_carries_turn_elapsed_while_busy(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let (id, _session, tx) = working_chat(&fx, cx);
        let _view = hold(&fx, &id, cx);
        fx.model.update(cx, |m, _| {
            let core = m.core_mut(&id).unwrap();
            core.turn_started = Some(Instant::now() - Duration::from_secs(34));
        });
        let rx = fx.client.subscribe(&format!("chat/{id}"), Value::Null);
        let snap = snapshot(cx, &rx);
        let ms = snap["turn_elapsed_ms"]
            .as_u64()
            .expect("busy: elapsed sent");
        assert!((34_000..60_000).contains(&ms), "{ms}");
        drop(rx);
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        let rx = fx.client.subscribe(&format!("chat/{id}"), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(snap["busy"], json!(false));
        assert!(snap.get("turn_elapsed_ms").is_none(), "idle: {snap}");
        fx.stop(cx);
    }

    /// A queued message comes back out by index and text; a stale pair
    /// (the queue moved on) changes nothing.
    #[gpui::test]
    fn unqueue_takes_a_queued_message_back(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let (id, _session, _tx) = working_chat(&fx, cx);
        let _view = hold(&fx, &id, cx);
        for text in ["one", "two", "three"] {
            let r = call(cx, &fx, "chat.queue", json!({"chat_id": id, "text": text}));
            assert_eq!(r, Ok(json!({})));
        }
        let queued = |cx: &mut TestAppContext| {
            fx.model
                .read_with(cx, |m, _| m.core(&id).unwrap().queued.clone())
        };
        let r = call(
            cx,
            &fx,
            "chat.unqueue",
            json!({"chat_id": id, "index": 0, "text": "two"}),
        );
        assert!(r.unwrap_err().contains("not in the queue"));
        let r = call(
            cx,
            &fx,
            "chat.unqueue",
            json!({"chat_id": id, "index": 1, "text": "two"}),
        );
        assert_eq!(r, Ok(json!({})));
        assert_eq!(queued(cx), ["one", "three"]);
        let r = call(
            cx,
            &fx,
            "chat.unqueue",
            json!({"chat_id": id, "index": 5, "text": "one"}),
        );
        assert!(r.is_err());
        assert_eq!(queued(cx), ["one", "three"]);
        fx.stop(cx);
    }

    #[gpui::test]
    fn notify_topic_gets_approval(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let (id, _session, tx) = working_chat(&fx, cx);
        let _view = hold(&fx, &id, cx);
        let rx = fx.client.subscribe("notify", Value::Null);
        assert_eq!(snapshot(cx, &rx), Value::Null);
        tx.try_send(ChatEvent::Approval {
            id: "a1".into(),
            title: "Allow Bash?".into(),
            detail: "cargo test".into(),
            tool: "Bash".into(),
        })
        .unwrap();
        let ev = event(cx, &rx);
        assert_eq!(ev["kind"], "approval");
        assert_eq!(ev["project"], json!(fx.root));
        assert_eq!(ev["chat_id"], json!(id));
        assert_eq!(ev["title"], "go");
        assert_eq!(ev["message"], "Allow Bash?");
        fx.stop(cx);
    }

    #[gpui::test]
    fn unknown_op_is_error_not_crash(cx: &mut TestAppContext) {
        let fx = setup(cx);
        // The hello lists every feature this desktop serves, as the
        // fixture does.
        let hello: Value = serde_json::from_str(include_str!(
            "../../../link/fixtures/v1/hello_desktop_2b.json"
        ))
        .unwrap();
        let want: Vec<String> = serde_json::from_value(hello["features"].clone()).unwrap();
        assert_eq!(fx.client.host_info().features, want);
        let e = call(cx, &fx, "chat.fly", json!({})).unwrap_err();
        assert!(e.contains("unknown op"), "{e}");
        let e = call(
            cx,
            &fx,
            "chat.send",
            json!({"chat_id": "nope", "text": "x"}),
        )
        .unwrap_err();
        assert!(e.contains("unknown chat"), "{e}");
        let e = call(cx, &fx, "chat.send", json!({"text": "x"})).unwrap_err();
        assert!(e.contains("chat_id"), "{e}");
        let rx = fx.client.subscribe("weather", Value::Null);
        assert_eq!(next(cx, &rx), ClientEvent::Lost);
        // Still serving.
        assert!(call(cx, &fx, "workspaces.list", Value::Null).is_ok());
        fx.stop(cx);
    }

    /// A change the chat's events don't carry (here: open cards expiring
    /// with no agent) reaches a subscriber as a fresh snapshot.
    #[gpui::test]
    fn chat_reset_resends_snapshot(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let id = fx.model.update(cx, |m, cx| {
            let id = m.new_chat(ProviderKind::Claude, None, cx);
            m.core_mut(&id)
                .unwrap()
                .transcript
                .apply(&ChatEvent::Approval {
                    id: "a1".into(),
                    title: "Allow?".into(),
                    detail: String::new(),
                    tool: "Bash".into(),
                });
            id
        });
        let _view = hold(&fx, &id, cx);
        let rx = fx.client.subscribe(&format!("chat/{id}"), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(snap["items"][0]["value"]["state"], "pending");
        let r = fx
            .model
            .update(cx, |m, cx| m.respond(&id, "a1".into(), true, cx));
        assert_eq!(r, Answered::NoAgent);
        // The notice comes as an event, then the whole chat again.
        assert_eq!(event(cx, &rx)["events"][0]["kind"], "notice");
        let snap = snapshot(cx, &rx);
        assert_eq!(snap["items"][0]["value"]["state"], "expired");
        assert_eq!(snap["items"][1]["kind"], "notice");
        fx.stop(cx);
    }

    /// A device's prompt keeps its agent running with nothing subscribed
    /// and no window, until the turn is over.
    #[gpui::test]
    fn sent_chat_runs_until_its_turn_ends(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let agent: Rc<RefCell<Option<async_channel::Sender<ChatEvent>>>> = Rc::default();
        let a = agent.clone();
        fx.model.update(cx, |m, _| {
            m.start_override = Some(Box::new(move || {
                let (tx, rx) = async_channel::unbounded();
                *a.borrow_mut() = Some(tx);
                (
                    Box::new(ScriptedSession::default()) as Box<dyn sai_chat::Session>,
                    rx,
                )
            }));
        });
        let r = call(
            cx,
            &fx,
            "chat.new",
            json!({"project": fx.root, "provider": "claude"}),
        )
        .unwrap();
        let id = r["chat_id"].as_str().unwrap().to_string();
        call(cx, &fx, "chat.send", json!({"chat_id": id, "text": "go"})).unwrap();
        let tx = agent.borrow().clone().unwrap();
        tx.try_send(ChatEvent::TextDelta { text: "hi".into() })
            .unwrap();
        cx.run_until_parked();
        fx.model.read_with(cx, |m, _| {
            let c = m.core(&id).expect("still held");
            assert!(c.live());
        });
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            fx.model.read_with(cx, |m, _| m.core(&id).is_none()),
            "let go once the turn ended"
        );
        // It's saved, so a device can come back to it.
        let r = call(
            cx,
            &fx,
            "chat.page",
            json!({"chat_id": id, "before": 10, "limit": 10}),
        );
        assert_eq!(
            r.unwrap()["items"][0],
            json!({"kind": "user", "value": "go"})
        );
        assert!(
            fx.model.read_with(cx, |m, _| m.core(&id).is_none()),
            "loaded just for the page"
        );
        fx.stop(cx);
    }

    /// A subscription holds its chat; ending it lets go.
    #[gpui::test]
    fn subscription_holds_chat(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let (id, _session, tx) = working_chat(&fx, cx);
        let rx = fx.client.subscribe(&format!("chat/{id}"), Value::Null);
        snapshot(cx, &rx);
        tx.try_send(ChatEvent::TextDelta { text: "hi".into() })
            .unwrap();
        event(cx, &rx);
        assert!(fx.model.read_with(cx, |m, _| m.core(&id).is_some()));
        drop(rx);
        // The client unsubscribes when its receiver goes (on its next poll).
        tx.try_send(ChatEvent::TextDelta { text: "!".into() })
            .unwrap();
        until(cx, |cx| {
            fx.model.read_with(cx, |m, _| m.core(&id).is_none())
        });
        assert!(tx.is_closed(), "its agent stopped");
        fx.stop(cx);
    }

    /// A device that doesn't name a mode gets `ask`, even when this
    /// desktop runs its own chats in bypass.
    #[gpui::test]
    fn chat_new_defaults_to_ask_even_on_bypass_desktop(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let settings = fx._dir.path().join("settings.toml");
        std::fs::write(
            &settings,
            "[chat]\napprovals = \"bypass\"\nauto_title = false\n",
        )
        .unwrap();
        cx.update(|cx| {
            cx.set_global(AppSettings {
                file: sai_settings::SettingsFile::load(settings),
                keymap_errors: Vec::new(),
            })
        });
        fx.model.update(cx, |m, _| {
            m.start_override = Some(Box::new(|| {
                let (_tx, rx) = async_channel::unbounded();
                (
                    Box::new(ScriptedSession::default()) as Box<dyn sai_chat::Session>,
                    rx,
                )
            }));
        });
        let r = call(
            cx,
            &fx,
            "chat.new",
            json!({"project": fx.root, "provider": "claude"}),
        )
        .unwrap();
        let id = r["chat_id"].as_str().unwrap().to_string();
        call(cx, &fx, "chat.send", json!({"chat_id": id, "text": "hi"})).unwrap();
        fx.model.read_with(cx, |m, _| {
            let c = m.core(&id).unwrap();
            assert_eq!(c.approvals, Some(ApprovalMode::Ask));
            assert_eq!(c.session_mode, ApprovalMode::Ask);
        });
        fx.stop(cx);
    }

    /// Background work alone isn't a running turn: a message goes now,
    /// as from the desktop's composer.
    #[gpui::test]
    fn send_with_background_task_sends_immediately(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let (id, session, tx) = working_chat(&fx, cx);
        let _view = hold(&fx, &id, cx);
        let task = sai_chat::BackgroundTask {
            id: "b1".into(),
            kind: "local_bash".into(),
            description: "sleep".into(),
            tool_id: None,
        };
        tx.try_send(ChatEvent::BackgroundTasks { tasks: vec![task] })
            .unwrap();
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        fx.model.read_with(cx, |m, _| {
            let t = &m.core(&id).unwrap().transcript;
            assert!(!t.busy && t.working());
        });
        let r = call(cx, &fx, "chat.send", json!({"chat_id": id, "text": "next"}));
        assert_eq!(r, Ok(json!({"queued": false})));
        assert_eq!(session.calls(), ["send next"]);
        fx.stop(cx);
    }

    /// Canvas ticks a device message took along come back when it can't
    /// be sent, for the next message.
    #[gpui::test]
    fn failed_send_keeps_canvas_ticks(cx: &mut TestAppContext) {
        use std::sync::atomic::Ordering;
        let fx = setup(cx);
        let (id, session, tx) = working_chat(&fx, cx);
        let _view = hold(&fx, &id, cx);
        // A failed send drops the session; the next one starts it again.
        let s = session.clone();
        fx.model.update(cx, |m, _| {
            m.start_override = Some(Box::new(move || {
                let (_tx, rx) = async_channel::unbounded();
                (Box::new(s.clone()) as Box<dyn sai_chat::Session>, rx)
            }));
        });
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        let tick = |cx: &mut TestAppContext| {
            fx.model.update(cx, |m, _| {
                m.note_canvas_task("Plan".into(), "two".into(), true)
            })
        };
        let ticks = |cx: &mut TestAppContext| fx.model.read_with(cx, |m, _| m.canvas_ticks());
        tick(cx);
        session.broken.store(true, Ordering::SeqCst);
        for op in ["chat.send", "chat.queue"] {
            let r = call(cx, &fx, op, json!({"chat_id": id, "text": "next"}));
            assert!(
                r.as_ref().is_err_and(|e| e.contains("agent exited")),
                "{op}: {r:?}"
            );
            assert_eq!(ticks(cx), 1, "{op}");
        }
        session.broken.store(false, Ordering::SeqCst);
        call(cx, &fx, "chat.send", json!({"chat_id": id, "text": "next"})).unwrap();
        assert_eq!(ticks(cx), 0);
        let last = session.calls().last().cloned().unwrap();
        assert!(
            last.contains("[Canvas update] Plan: checked \"two\""),
            "{last}"
        );

        // Mid-turn, an inject the agent refuses keeps them too.
        tick(cx);
        session.broken.store(true, Ordering::SeqCst);
        let r = call(
            cx,
            &fx,
            "chat.inject",
            json!({"chat_id": id, "text": "also"}),
        );
        assert!(
            r.as_ref().is_err_and(|e| e.contains("agent exited")),
            "{r:?}"
        );
        assert_eq!(ticks(cx), 1);
        fx.stop(cx);
    }

    /// A `chat.new` that finishes after its device left (the project check
    /// is async) doesn't hold the chat forever.
    #[gpui::test]
    fn chat_new_for_a_device_already_gone_holds_nothing(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let st: Shared = cx.update(|cx| {
            Rc::new(RefCell::new(State {
                sources: Sources {
                    chats_dir: fx.root.join("chats"),
                    recent: Vec::new,
                    remember: |_| {},
                },
                ui: LinkUi::global(cx),
                subs: HashMap::new(),
                next: 0,
                work: HashMap::new(),
                watched: HashSet::new(),
                model_subs: Vec::new(),
                projects_sub: None,
                refreshing: false,
                dirty: false,
                files: files::Files::default(),
                terms: term::Terms::default(),
                gits: git::Gits::default(),
                push: push::Push::new(fx.desk.clone(), NO_RELAY.into()),
                agent_prep: HashMap::new(),
            }))
        });
        let gone = Peer {
            public: [9; 32],
            name: "Gone".into(),
            kind: PeerKind::Phone,
            conn: 99,
        };
        let r = cx.update(|cx| {
            chat_new(
                &st,
                &gone,
                fx.root.clone(),
                &json!({"provider": "claude"}),
                cx,
            )
        });
        let id = r.unwrap()["chat_id"].as_str().unwrap().to_string();
        cx.run_until_parked();
        assert!(st.borrow().work.is_empty());
        assert!(fx.model.read_with(cx, |m, _| m.core(&id).is_none()));
        fx.stop(cx);
    }

    /// A chat a device made and never sent to goes when that device does.
    #[gpui::test]
    fn unused_new_chat_goes_with_its_device(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let r = call(
            cx,
            &fx,
            "chat.new",
            json!({"project": fx.root, "provider": "claude"}),
        )
        .unwrap();
        let id = r["chat_id"].as_str().unwrap().to_string();
        cx.run_until_parked();
        assert!(fx.model.read_with(cx, |m, _| m.core(&id).is_some()));
        fx.client.close();
        until(cx, |cx| {
            fx.model.read_with(cx, |m, _| m.core(&id).is_none())
        });
        fx.stop(cx);
    }
}
