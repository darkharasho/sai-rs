//! Settings › Devices: the devices paired over sai link, revoking them,
//! pairing a new one (a QR and a 9-digit code, then the owner's Allow), and
//! pairing this computer with another one (typing that one's code), after
//! which agents can hand chats between them (see `crate::swarm`).
//!
//! The switch and the name above the list are ordinary settings rows
//! ([`FIELDS`]); this view is the list and the pairing panel.

use std::{
    collections::HashMap,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::{
    App, Context, Entity, Focusable, FontWeight, HighlightStyle, IntoElement, Render, SharedString,
    StyledText, Subscription, Task, Window, div, prelude::*, px,
};
use sai_github::update::is_newer;
use sai_link::{
    Confirm, ConfirmCancel, Pairing, PairingOffer, PairingRequest, Path, Peer, PeerKind,
};
use sai_theme::{Theme, space};
use sai_ui::{
    Tone, TypeExt, button, label, small_button,
    text_input::{InputEvent, TextInput},
};

use super::fields::{Field, hint, text, toggle};
use crate::{
    link_host::{self, LinkHostEvent, LinkUi, PairingReply},
    swarm::client::{self, Runs},
};

/// The settings rows at the top of the page.
pub static FIELDS: [Field; 3] = [
    hint(
        toggle("link", "enabled", "Allow paired devices to connect", |s| {
            s.link.enabled
        }),
        "Off disconnects every device and stops chats only a device is using. \
         Pairing a device turns it on.",
    ),
    hint(
        text("link", "name", "This computer's name", "hostname", |s| {
            s.link.display_name()
        }),
        "What paired devices call this computer.",
    ),
    hint(
        text("link", "clone_dir", "Clone folder", "~/sai-projects", |s| {
            s.link.clone_dir.clone()
        }),
        "Where this computer clones a project an agent on another computer \
         sends work for, when it has no clone yet.",
    ),
];

/// How long an offer lasts (the server ends it then).
const OFFER_TTL: Duration = Duration::from_secs(10 * 60);
/// Side of one QR module, in px (the brief's minimum is 4).
const MODULE: f32 = 4.;
/// Light modules around the code, as the QR spec asks.
const QUIET: usize = 4;

/// How the last pairing ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Paired(String),
    Failed,
    /// Pairing couldn't start (link didn't start).
    Error(String),
}

/// From the link threads to the page.
enum PairMsg {
    Offer(PairingOffer),
    Ended(Result<Pairing, String>),
}

/// The open "Pair a device" panel.
struct Panel {
    code: Option<String>,
    qr: Option<Qr>,
    opened: Instant,
    /// A device that proved the code, waiting for Allow or Deny.
    prompt: Option<(PairingRequest, PairingReply)>,
    /// Allow was clicked: waiting for the device to confirm too.
    allowed: bool,
    /// Redraws the countdown.
    _tick: Task<()>,
}

/// Where "Pair a computer" is.
enum JoinStage {
    /// Typing the other computer's code.
    Code,
    Connecting,
    /// Both screens show `sas`: Matches or Cancel.
    Check {
        sas: String,
        confirm: Option<Box<Confirm>>,
    },
    /// Matches was clicked: the other computer's owner has to Allow.
    Waiting(ConfirmCancel),
}

/// The open "Pair a computer" panel.
struct Join {
    input: Entity<TextInput>,
    stage: JoinStage,
    error: Option<String>,
    /// Bumped per attempt: news from an older one is ignored.
    attempt: u64,
    _sub: Subscription,
}

enum JoinMsg {
    Offered(Result<(String, Box<Confirm>), String>),
    Done(Result<Pairing, String>),
}

/// Where updating another computer is.
#[derive(Clone, Debug, PartialEq)]
enum Updating {
    Asking,
    Installing(String),
    Done(String),
    Failed(String),
}

impl Updating {
    fn over(&self) -> bool {
        matches!(self, Self::Done(_) | Self::Failed(_))
    }
}

pub struct Devices {
    pairings: Vec<Pairing>,
    /// What the paired computers that are online run.
    runs: Vec<Runs>,
    updating: HashMap<[u8; 32], Updating>,
    peers: Vec<(Peer, Path)>,
    panel: Option<Panel>,
    join: Option<Join>,
    /// Hears the open offer; replacing or dropping it ignores the old one.
    pairing: Option<Task<()>>,
    outcome: Option<Outcome>,
    /// The device whose Revoke is waiting to be confirmed.
    revoking: Option<[u8; 32]>,
    error: Option<SharedString>,
    /// Why link didn't start, while that stands.
    start_error: Option<String>,
    _ui: Subscription,
}

impl Devices {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let ui = LinkUi::global(cx);
        let sub = cx.subscribe(&ui, |this, _, ev: &LinkHostEvent, cx| match ev {
            LinkHostEvent::PeersChanged => this.refresh(cx),
            LinkHostEvent::PairingPrompt(req, reply) => {
                // Only the page that opened the offer asks; elsewhere the
                // reply is dropped, which leaves the answer to that page.
                if let Some(p) = &mut this.panel {
                    p.prompt = Some((req.clone(), reply.clone()));
                    p.allowed = false;
                    cx.notify();
                }
            }
            LinkHostEvent::CanvasTask { .. } => {}
        });
        let mut this = Self {
            pairings: Vec::new(),
            runs: Vec::new(),
            updating: HashMap::new(),
            peers: Vec::new(),
            panel: None,
            join: None,
            pairing: None,
            outcome: None,
            revoking: None,
            error: None,
            start_error: None,
            _ui: sub,
        };
        this.refresh(cx);
        this
    }

    /// The page is shown again: an old result is news no longer.
    pub fn shown(&mut self, cx: &mut Context<Self>) {
        if self.panel.is_none() {
            self.outcome = None;
        }
        self.updating.retain(|_, u| !u.over());
        self.refresh(cx);
        self.look_up_versions(cx);
    }

    /// Ask the paired computers what they run (connecting can take a while).
    fn look_up_versions(&mut self, cx: &mut Context<Self>) {
        if !self.pairings.iter().any(|p| p.kind == PeerKind::Desktop) {
            return;
        }
        let dir = link_host::link_dir(cx);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || tx.send_blocking(client::versions(&dir)));
        cx.spawn(async move |this, cx| {
            if let Ok(runs) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    this.runs = runs;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Have a paired computer install the newest release and restart.
    pub fn update_computer(&mut self, public: [u8; 32], cx: &mut Context<Self>) {
        if self.updating.get(&public).is_some_and(|u| !u.over()) {
            return;
        }
        self.updating.insert(public, Updating::Asking);
        cx.notify();
        let dir = link_host::link_dir(cx);
        let (tx, rx) = async_channel::unbounded();
        std::thread::spawn(move || {
            let on_way = tx.clone();
            let r = client::update(&dir, &public, |v| {
                let _ = on_way.send_blocking(Updating::Installing(v));
            });
            let _ = tx.send_blocking(match r {
                Ok(Some(v)) => Updating::Done(format!("Updated to {v}.")),
                Ok(None) => Updating::Done("Already on the newest release.".into()),
                Err(e) => Updating::Failed(e),
            });
        });
        cx.spawn(async move |this, cx| {
            while let Ok(u) = rx.recv().await {
                let r = this.update(cx, |this, cx| {
                    let over = u.over();
                    this.updating.insert(public, u);
                    if over {
                        this.look_up_versions(cx);
                    }
                    cx.notify();
                });
                if r.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Re-read the pairings and the connected devices.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.pairings = link_host::pairings(cx);
        self.peers = link_host::peers(cx);
        self.start_error = link_host::start_error(cx);
        if let Some(k) = self.revoking
            && !self.pairings.iter().any(|p| p.public == k)
        {
            self.revoking = None;
        }
        cx.notify();
    }

    /// Open (or reopen) the pairing panel with a fresh offer.
    pub fn pair(&mut self, cx: &mut Context<Self>) {
        self.outcome = None;
        self.error = None;
        let (tx, rx) = async_channel::unbounded();
        let tx_end = tx.clone();
        // These run on link threads: just pass the news on.
        let r = link_host::begin_pairing(
            cx,
            move |o| {
                let _ = tx.try_send(PairMsg::Offer(o));
            },
            move |r| {
                let _ = tx_end.try_send(PairMsg::Ended(r));
            },
        );
        if let Err(e) = r {
            self.panel = None;
            self.pairing = None;
            self.outcome = Some(Outcome::Error(e.to_string()));
            cx.notify();
            return;
        }
        self.pairing = Some(cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                if this.update(cx, |this, cx| this.heard(msg, cx)).is_err() {
                    break;
                }
            }
        }));
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        self.panel = Some(Panel {
            code: None,
            qr: None,
            opened: Instant::now(),
            prompt: None,
            allowed: false,
            _tick: tick,
        });
        cx.notify();
    }

    fn heard(&mut self, msg: PairMsg, cx: &mut Context<Self>) {
        match msg {
            PairMsg::Offer(o) => {
                if let Some(p) = &mut self.panel {
                    p.qr = Qr::new(&o.qr);
                    p.code = Some(o.code);
                }
            }
            PairMsg::Ended(r) => {
                // The attempt is over: so is any prompt for it.
                if self.panel.take().is_none() {
                    return;
                }
                self.outcome = match r {
                    Ok(p) => Some(Outcome::Paired(p.name)),
                    // Another window opened a new offer.
                    Err(e) if e.contains("cancelled") => None,
                    Err(_) => Some(Outcome::Failed),
                };
                self.refresh(cx);
            }
        }
        cx.notify();
    }

    /// Close the panel; the code and QR stop working.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.panel.take().is_some() {
            self.pairing = None;
            link_host::cancel_pairing(cx);
        }
        cx.notify();
    }

    pub fn allow(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.panel
            && let Some((_, reply)) = &p.prompt
        {
            reply.answer(true);
            p.allowed = true;
        }
        cx.notify();
    }

    /// Refuse the device and close the panel; the offer ends with it (also
    /// when another offer replaced the prompted one meanwhile).
    pub fn deny(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.panel.take() {
            if let Some((_, reply)) = &p.prompt {
                reply.answer(false);
            }
            self.pairing = None;
            link_host::cancel_pairing(cx);
        }
        cx.notify();
    }

    /// Open "Pair a computer": this computer joins another one with the
    /// code that one shows under Pair a device.
    pub fn open_join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.outcome = None;
        let input = cx.new(|cx| TextInput::new("123 456 789", cx));
        let sub = cx.subscribe(&input, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Submit) {
                this.join_submit(cx);
            }
        });
        window.focus(&input.focus_handle(cx), cx);
        self.join = Some(Join {
            input,
            stage: JoinStage::Code,
            error: None,
            attempt: 0,
            _sub: sub,
        });
        cx.notify();
    }

    /// Dial the other computer's pairing room with the typed code.
    pub fn join_submit(&mut self, cx: &mut Context<Self>) {
        let Some(j) = &mut self.join else { return };
        if !matches!(j.stage, JoinStage::Code) {
            return;
        }
        let code = j.input.read(cx).text().to_string();
        if sai_link::normalize_code(&code).is_err() {
            j.error = Some("Type all 9 digits of the other computer's code.".into());
            cx.notify();
            return;
        }
        j.error = None;
        j.stage = JoinStage::Connecting;
        j.attempt += 1;
        let attempt = j.attempt;
        let dir = link_host::link_dir(cx);
        let name = crate::app_settings::AppSettings::get(cx)
            .link
            .display_name();
        let relay = sai_link::relay_url();
        let (tx, rx) = async_channel::bounded(1);
        let spawned = std::thread::Builder::new()
            .name("link-join".into())
            .spawn(move || {
                let r = sai_link::pair_with_code(&dir, &relay, &code, &name, PeerKind::Desktop)
                    .map(|(_, sas, confirm)| (sas, Box::new(confirm)))
                    .map_err(|e| e.to_string());
                let _ = tx.send_blocking(JoinMsg::Offered(r));
            });
        if let Err(e) = spawned {
            j.stage = JoinStage::Code;
            j.error = Some(e.to_string());
        }
        self.hear_join(rx, attempt, cx);
        cx.notify();
    }

    fn hear_join(
        &mut self,
        rx: async_channel::Receiver<JoinMsg>,
        attempt: u64,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            if let Ok(msg) = rx.recv().await {
                let _ = this.update(cx, |this, cx| this.join_heard(msg, attempt, cx));
            }
        })
        .detach();
    }

    fn join_heard(&mut self, msg: JoinMsg, attempt: u64, cx: &mut Context<Self>) {
        let Some(j) = &mut self.join else {
            // Closed meanwhile: let the other side go.
            if let JoinMsg::Offered(Ok((_, c))) = msg {
                (*c).cancel();
            }
            return;
        };
        if j.attempt != attempt {
            if let JoinMsg::Offered(Ok((_, c))) = msg {
                (*c).cancel();
            }
            return;
        }
        match msg {
            JoinMsg::Offered(Ok((sas, confirm))) => {
                j.stage = JoinStage::Check {
                    sas,
                    confirm: Some(confirm),
                };
            }
            JoinMsg::Offered(Err(e)) | JoinMsg::Done(Err(e)) => {
                j.stage = JoinStage::Code;
                j.error = Some(if e.contains("cancelled") {
                    "Cancelled.".into()
                } else {
                    format!(
                        "That didn't work: {e}. Check the code on the other computer and try again."
                    )
                });
            }
            JoinMsg::Done(Ok(p)) => {
                self.join = None;
                self.outcome = Some(Outcome::Paired(p.name));
                link_host::joined_computer(cx);
                self.refresh(cx);
            }
        }
        cx.notify();
    }

    /// The words match: confirm and wait for the other owner's Allow.
    pub fn join_matches(&mut self, cx: &mut Context<Self>) {
        let Some(j) = &mut self.join else { return };
        let JoinStage::Check { confirm, .. } = &mut j.stage else {
            return;
        };
        let Some(confirm) = confirm.take() else {
            return;
        };
        j.stage = JoinStage::Waiting(confirm.canceller());
        let attempt = j.attempt;
        let (tx, rx) = async_channel::bounded(1);
        let _ = std::thread::Builder::new()
            .name("link-join-confirm".into())
            .spawn(move || {
                let r = (*confirm).matches().map_err(|e| e.to_string());
                let _ = tx.send_blocking(JoinMsg::Done(r));
            });
        self.hear_join(rx, attempt, cx);
        cx.notify();
    }

    /// Close "Pair a computer", ending any attempt.
    pub fn join_cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(j) = self.join.take() {
            match j.stage {
                JoinStage::Check {
                    confirm: Some(c), ..
                } => (*c).cancel(),
                JoinStage::Waiting(c) => c.cancel(),
                _ => {}
            }
        }
        cx.notify();
    }

    pub fn toggle_agents(&mut self, public: [u8; 32], allow: bool, cx: &mut Context<Self>) {
        if let Err(e) = link_host::set_agent_chats(cx, &public, allow) {
            self.error = Some(format!("Couldn't change it: {e}").into());
        }
        self.refresh(cx);
    }

    pub fn ask_revoke(&mut self, public: [u8; 32], cx: &mut Context<Self>) {
        self.revoking = Some(public);
        cx.notify();
    }

    pub fn cancel_revoke(&mut self, cx: &mut Context<Self>) {
        self.revoking = None;
        cx.notify();
    }

    pub fn confirm_revoke(&mut self, cx: &mut Context<Self>) {
        if let Some(k) = self.revoking.take()
            && let Err(e) = link_host::revoke(cx, &k)
        {
            self.error = Some(format!("Couldn't revoke: {e}").into());
        }
        self.refresh(cx);
    }

    #[cfg(test)]
    fn code(&self) -> Option<String> {
        self.panel.as_ref().and_then(|p| p.code.clone())
    }

    #[cfg(test)]
    fn prompt(&self) -> Option<&PairingRequest> {
        self.panel
            .as_ref()
            .and_then(|p| p.prompt.as_ref().map(|(r, _)| r))
    }
}

/// `482913557` → `482 913 557`.
fn group(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    chars
        .chunks(3)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The newest sai-rs known here: this one, or a release it found.
fn newest(cx: &App) -> String {
    let own = env!("CARGO_PKG_VERSION");
    cx.try_global::<crate::updater::UpdateState>()
        .and_then(|u| u.available.as_ref())
        .map(|r| r.version.clone())
        .filter(|v| is_newer(v, own))
        .unwrap_or_else(|| own.into())
}

fn kind_tag(k: PeerKind) -> &'static str {
    match k {
        PeerKind::Phone => "PHONE",
        PeerKind::Tablet => "TABLET",
        PeerKind::Desktop => "DESKTOP",
    }
}

pub(crate) fn path_text(p: Path) -> &'static str {
    match p {
        Path::Lan => "LAN",
        Path::Relay => "relay",
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `5 minutes ago`, `just now`.
fn ago(t: u64) -> String {
    let s = now_secs().saturating_sub(t);
    let plural = |n: u64, unit: &str| {
        if n == 1 {
            format!("1 {unit} ago")
        } else {
            format!("{n} {unit}s ago")
        }
    };
    match s {
        0..60 => "just now".into(),
        60..3600 => plural(s / 60, "minute"),
        3600..86400 => plural(s / 3600, "hour"),
        86400..2_592_000 => plural(s / 86400, "day"),
        2_592_000..31_536_000 => plural(s / 2_592_000, "month"),
        _ => plural(s / 31_536_000, "year"),
    }
}

/// A QR code's modules with the quiet zone around them.
struct Qr {
    width: usize,
    dark: Vec<bool>,
}

impl Qr {
    fn new(text: &str) -> Option<Qr> {
        let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
        let inner = code.width();
        let colors = code.to_colors();
        let width = inner + 2 * QUIET;
        let mut dark = vec![false; width * width];
        for y in 0..inner {
            for x in 0..inner {
                dark[(y + QUIET) * width + x + QUIET] =
                    colors[y * inner + x] == qrcode::Color::Dark;
            }
        }
        Some(Qr { width, dark })
    }

    fn dark(&self, x: usize, y: usize) -> bool {
        self.dark[y * self.width + x]
    }

    /// Rows of square modules in `fg`/`bg`, dark modules in whichever is
    /// darker (some scanners can't read a light-on-dark code). Each run of
    /// dark modules is one div, to keep the element count down.
    fn render(&self, t: &Theme) -> impl IntoElement {
        let m = MODULE;
        let (ink, paper) = if t.is_dark {
            (t.bg, t.fg)
        } else {
            (t.fg, t.bg)
        };
        div()
            .flex_none()
            .bg(paper)
            .flex()
            .flex_col()
            .children((0..self.width).map(|y| {
                let mut runs = Vec::new();
                let mut x = 0;
                while x < self.width {
                    let on = self.dark(x, y);
                    let start = x;
                    while x < self.width && self.dark(x, y) == on {
                        x += 1;
                    }
                    let w = px(m * (x - start) as f32);
                    runs.push(div().flex_none().w(w).h(px(m)).when(on, |d| d.bg(ink)));
                }
                div().flex().h(px(m)).children(runs)
            }))
    }
}

/// `text` with the `bold` parts in bold.
fn emphasised(text: String, bold: &[&str]) -> StyledText {
    let strong = HighlightStyle {
        font_weight: Some(FontWeight::BOLD),
        ..Default::default()
    };
    let mut ranges = Vec::new();
    let mut from = 0;
    for b in bold {
        if let Some(i) = text[from..].find(b) {
            ranges.push((from + i..from + i + b.len(), strong));
            from += i + b.len();
        }
    }
    StyledText::new(text).with_highlights(ranges)
}

impl Devices {
    fn row(&self, t: &Theme, ix: usize, p: &Pairing, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.peers.iter().find(|(peer, _)| peer.public == p.public);
        let mut meta = format!("added {}", ago(p.added));
        match (live, p.last_seen) {
            (Some((_, path)), _) => {
                meta.push_str(" · connected now · ");
                meta.push_str(path_text(*path));
            }
            (None, Some(seen)) => meta.push_str(&format!(" · last seen {}", ago(seen))),
            (None, None) => meta.push_str(" · never connected"),
        }
        let public = p.public;
        let confirming = self.revoking == Some(public);
        let desktop = p.kind == PeerKind::Desktop;
        let agents = p.may_start_agent_chats;
        let runs = self.runs.iter().find(|r| r.public == public);
        let updating = self.updating.get(&public);
        let behind = runs.is_some_and(|r| is_newer(&newest(cx), &r.version));
        if let Some(r) = runs {
            meta.push_str(&format!(" · sai-rs {}", r.version));
            if behind && !r.updates {
                meta.push_str(" (update it there)");
            }
        }
        let can_update =
            behind && runs.is_some_and(|r| r.updates) && updating.is_none_or(Updating::over);
        if desktop {
            meta.push_str(if agents {
                " · its agents may start chats here"
            } else {
                " · its agents can't start chats here"
            });
        }
        div()
            .py(px(space::S))
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::M))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(space::XXS))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(space::S))
                                    .child(div().text_color(t.fg).child(p.name.clone()))
                                    .child(
                                        div()
                                            .px(px(space::XS))
                                            .border_1()
                                            .border_color(t.line_strong)
                                            .rounded(px(space::RADIUS))
                                            .child(label(t, kind_tag(p.kind), t.muted)),
                                    )
                                    .when(live.is_some(), |d| d.child(label(t, "●", t.green))),
                            )
                            .child(div().caption(t).text_color(t.faint).child(meta))
                            .children(updating.map(|u| {
                                let (text, color) = match u {
                                    Updating::Asking => ("Asking it to update…".into(), t.accent),
                                    Updating::Installing(v) => (
                                        format!("Installing {v}; it restarts by itself…"),
                                        t.accent,
                                    ),
                                    Updating::Done(s) => (s.clone(), t.green),
                                    Updating::Failed(s) => (s.clone(), t.red),
                                };
                                div().caption(t).text_color(color).child(text)
                            })),
                    )
                    .when(can_update && !confirming, |d| {
                        d.child(
                            small_button(t, ("device-update", ix), "UPDATE", Tone::Primary)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.update_computer(public, cx)
                                })),
                        )
                    })
                    .when(desktop && !confirming, |d| {
                        d.child(
                            small_button(
                                t,
                                ("device-agents", ix),
                                if agents { "AGENTS ON" } else { "AGENTS OFF" },
                                if agents { Tone::Primary } else { Tone::Normal },
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.toggle_agents(public, !agents, cx),
                            )),
                        )
                    })
                    .when(!confirming, |d| {
                        d.child(
                            small_button(t, ("device-revoke", ix), "REVOKE", Tone::Normal)
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.ask_revoke(public, cx)),
                                ),
                        )
                    }),
            )
            .when(confirming, |d| {
                d.child(
                    div()
                        .p(px(space::S))
                        .flex()
                        .items_center()
                        .gap(px(space::M))
                        .border_1()
                        .border_color(t.red)
                        .child(div().flex_1().text_color(t.fg).child(format!(
                            "Revoke {}? It will be disconnected and must be paired again.",
                            p.name
                        )))
                        .child(
                            small_button(t, ("device-revoke-no", ix), "CANCEL", Tone::Normal)
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_revoke(cx))),
                        )
                        .child(
                            small_button(t, ("device-revoke-yes", ix), "REVOKE", Tone::Primary)
                                .on_click(cx.listener(|this, _, _, cx| this.confirm_revoke(cx))),
                        ),
                )
            })
    }

    fn join_panel(&self, t: &Theme, j: &Join, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &j.stage {
            JoinStage::Code => div()
                .flex()
                .flex_col()
                .gap(px(space::S))
                .child(div().prose(t).text_color(t.muted).child(
                    "On the other computer, open Settings › Devices and click Pair a device. \
                     Type the 9-digit code it shows. Both computers can then hand agent chats \
                     to each other, once each owner turns AGENTS ON for the other.",
                ))
                .child(
                    div()
                        .flex()
                        .gap(px(space::XS))
                        .items_center()
                        .child(
                            div()
                                .w(px(160.))
                                .px(px(space::S))
                                .py(px(space::XXS))
                                .border_1()
                                .border_color(t.line)
                                .bg(t.bg)
                                .text_color(t.fg)
                                .child(j.input.clone()),
                        )
                        .child(
                            button(t, "join-go", "PAIR", Tone::Primary)
                                .on_click(cx.listener(|this, _, _, cx| this.join_submit(cx))),
                        ),
                )
                .into_any_element(),
            JoinStage::Connecting => div()
                .text_color(t.muted)
                .child("Connecting to the other computer…")
                .into_any_element(),
            JoinStage::Check { sas, .. } => div()
                .flex()
                .flex_col()
                .gap(px(space::M))
                .child(div().text_color(t.fg).child(emphasised(
                    format!("Check that the other computer shows {sas}."),
                    &[sas],
                )))
                .child(div().title(t).text_color(t.accent).child(sas.clone()))
                .child(
                    div().flex().child(
                        button(t, "join-matches", "MATCHES", Tone::Primary)
                            .on_click(cx.listener(|this, _, _, cx| this.join_matches(cx))),
                    ),
                )
                .into_any_element(),
            JoinStage::Waiting(_) => div()
                .text_color(t.muted)
                .child("Waiting for the other computer's owner to click Allow…")
                .into_any_element(),
        };
        div()
            .mt(px(space::M))
            .p(px(space::M))
            .flex()
            .flex_col()
            .gap(px(space::M))
            .border_1()
            .border_color(t.line_strong)
            .child(label(t, "pair a computer", t.muted))
            .child(body)
            .children(j.error.clone().map(|e| div().text_color(t.red).child(e)))
            .child(
                div().flex().child(
                    button(t, "join-cancel", "CANCEL", Tone::Normal)
                        .on_click(cx.listener(|this, _, _, cx| this.join_cancel(cx))),
                ),
            )
    }

    fn panel(&self, t: &Theme, p: &Panel, cx: &mut Context<Self>) -> impl IntoElement {
        let left = OFFER_TTL.saturating_sub(p.opened.elapsed()).as_secs();
        let countdown = format!("{}:{:02}", left / 60, left % 60);
        let right = if let Some((req, _)) = &p.prompt {
            let body = if p.allowed {
                div().text_color(t.fg).child(emphasised(
                    format!("Waiting for {} to confirm…", req.name),
                    &[&req.name],
                ))
            } else {
                div().text_color(t.fg).child(emphasised(
                    format!(
                        "{} wants to pair. Check that your device shows {}.",
                        req.name, req.sas
                    ),
                    &[&req.name, &req.sas],
                ))
            };
            div()
                .flex()
                .flex_col()
                .gap(px(space::M))
                .child(label(t, kind_tag(req.kind), t.muted))
                .child(body)
                .child(div().title(t).text_color(t.accent).child(req.sas.clone()))
                .when(!p.allowed, |d| {
                    d.child(
                        div()
                            .flex()
                            .gap(px(space::XS))
                            .child(
                                button(t, "pair-allow", "ALLOW", Tone::Primary)
                                    .on_click(cx.listener(|this, _, _, cx| this.allow(cx))),
                            )
                            .child(
                                button(t, "pair-deny", "DENY", Tone::Normal)
                                    .on_click(cx.listener(|this, _, _, cx| this.deny(cx))),
                            ),
                    )
                })
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(space::S))
                .child(label(t, "code", t.muted))
                .child(
                    div().title(t).text_color(t.fg).child(
                        p.code
                            .as_deref()
                            .map(group)
                            .unwrap_or_else(|| "··· ··· ···".into()),
                    ),
                )
                .child(
                    div()
                        .caption(t)
                        .text_color(t.faint)
                        .child(format!("expires in {countdown}")),
                )
                .child(div().prose(t).text_color(t.muted).child(
                    "On the device, scan the code or type the digits. \
                     Both screens then show the same six characters.",
                ))
        };
        div()
            .mt(px(space::M))
            .p(px(space::M))
            .flex()
            .gap(px(space::L))
            .border_1()
            .border_color(t.line_strong)
            .child(match &p.qr {
                Some(q) => q.render(t).into_any_element(),
                None => div()
                    .flex_none()
                    .size(px(MODULE * 45.))
                    .border_1()
                    .border_color(t.line)
                    .into_any_element(),
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .justify_between()
                    .gap(px(space::M))
                    .child(right)
                    .child(
                        div().flex().child(
                            button(t, "pair-cancel", "CANCEL", Tone::Normal)
                                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                        ),
                    ),
            )
    }
}

impl Render for Devices {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let pairings = self.pairings.clone();
        let rows: Vec<_> = pairings
            .iter()
            .enumerate()
            .map(|(i, p)| self.row(&t, i, p, cx).into_any_element())
            .collect();
        let outcome = self.outcome.clone().map(|o| match o {
            Outcome::Paired(name) => (format!("Paired with {name}."), t.green),
            Outcome::Failed => (
                "That code didn't work. Start again to get a new one.".to_string(),
                t.red,
            ),
            Outcome::Error(e) => (format!("Couldn't start pairing: {e}"), t.red),
        });
        let panel = self
            .panel
            .as_ref()
            .map(|p| self.panel(&t, p, cx).into_any_element());
        let join = self
            .join
            .as_ref()
            .map(|j| self.join_panel(&t, j, cx).into_any_element());
        div()
            .pt(px(space::L))
            .flex()
            .flex_col()
            .child(
                div()
                    .pb(px(space::XS))
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .border_b_1()
                    .border_color(t.line_strong)
                    .child(label(&t, "paired", t.fg))
                    .child(label(&t, self.pairings.len().to_string(), t.faint))
                    .child(div().flex_1())
                    .when(self.panel.is_none() && self.join.is_none(), |d| {
                        d.child(
                            small_button(&t, "pair-computer", "PAIR A COMPUTER", Tone::Normal)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.open_join(window, cx)),
                                ),
                        )
                        .child(
                            small_button(&t, "pair-device", "PAIR A DEVICE", Tone::Primary)
                                .on_click(cx.listener(|this, _, _, cx| this.pair(cx))),
                        )
                    }),
            )
            .children(self.start_error.clone().map(|e| {
                div()
                    .py(px(space::S))
                    .border_b_1()
                    .border_color(t.line)
                    .text_color(t.red)
                    .child(format!("Link isn't running: {e}"))
            }))
            .when(rows.is_empty(), |d| {
                d.child(
                    div()
                        .py(px(space::S))
                        .border_b_1()
                        .border_color(t.line)
                        .text_color(t.faint)
                        .child(
                            "No devices yet. Pair a phone, tablet or computer to use sai from it.",
                        ),
                )
            })
            .children(rows)
            .children(
                self.error
                    .clone()
                    .map(|e| div().pt(px(space::S)).text_color(t.red).child(e)),
            )
            .children(
                outcome.map(|(text, color)| div().pt(px(space::S)).text_color(color).child(text)),
            )
            .children(panel)
            .children(join)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::SocketAddr,
        path::PathBuf,
        sync::mpsc,
        thread::JoinHandle,
        time::{Duration, Instant},
    };

    use gpui::{AppContext, BorrowAppContext, Entity, TestAppContext};
    use sai_link::{LinkClient, PeerKind, lan, pair_with_code_over};

    use super::*;
    use crate::app_settings::AppSettings;

    const T: Duration = Duration::from_secs(15);

    struct Fx {
        dir: tempfile::TempDir,
        port: u16,
        devices: Entity<Devices>,
    }

    /// Link off in settings, a server on LAN loopback (as a pairing would
    /// start it), and the Devices page.
    fn setup(cx: &mut TestAppContext) -> Fx {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.toml");
        std::fs::write(
            &settings,
            "[link]\nenabled = false\nname = \"workstation\"\n",
        )
        .unwrap();
        let desk = dir.path().join("desk");
        let port = cx.update(|cx| {
            cx.set_global(AppSettings {
                file: sai_settings::SettingsFile::load(settings),
                keymap_errors: Vec::new(),
            });
            link_host::start_for_test(cx, desk)
        });
        let devices = cx.new(Devices::new);
        Fx { dir, port, devices }
    }

    fn wait<R>(cx: &mut TestAppContext, mut f: impl FnMut(&mut TestAppContext) -> Option<R>) -> R {
        let end = Instant::now() + T;
        loop {
            cx.run_until_parked();
            if let Some(r) = f(cx) {
                return r;
            }
            assert!(Instant::now() < end, "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn enabled(cx: &mut TestAppContext) -> bool {
        cx.update(|cx| AppSettings::get(cx).link.enabled)
    }

    /// A phone pairing with `code` over LAN loopback: it reports the SAS it
    /// shows, then taps Matches (`true`) or gives up (`false`).
    struct Phone {
        sas: mpsc::Receiver<String>,
        decide: mpsc::Sender<bool>,
        done: JoinHandle<Result<Pairing, String>>,
        dir: PathBuf,
    }

    fn phone(fx: &Fx, code: String) -> Phone {
        let dir = fx.dir.path().join("phone");
        let addr: SocketAddr = format!("127.0.0.1:{}", fx.port).parse().unwrap();
        let (sas_tx, sas) = mpsc::channel();
        let (decide, decide_rx) = mpsc::channel::<bool>();
        let d = dir.clone();
        let done = std::thread::spawn(move || {
            let w = lan::dial(addr, T).map_err(|e| e.to_string())?;
            let (_, s, confirm) = pair_with_code_over(w, &d, &code, "Pixel 9", PeerKind::Phone)
                .map_err(|e| e.to_string())?;
            let _ = sas_tx.send(s);
            if decide_rx.recv().unwrap_or(false) {
                confirm.matches().map_err(|e| e.to_string())
            } else {
                confirm.cancel();
                Err("cancelled on the phone".into())
            }
        });
        Phone {
            sas,
            decide,
            done,
            dir,
        }
    }

    fn open_offer(fx: &Fx, cx: &mut TestAppContext) -> String {
        fx.devices.update(cx, |d, cx| d.pair(cx));
        let devices = fx.devices.clone();
        wait(cx, |cx| devices.read_with(cx, |d, _| d.code()))
    }

    fn prompted(fx: &Fx, cx: &mut TestAppContext) -> PairingRequest {
        let devices = fx.devices.clone();
        wait(cx, |cx| devices.read_with(cx, |d, _| d.prompt().cloned()))
    }

    /// Pair "Pixel 9" all the way (Matches on the phone, Allow here).
    fn pair_phone(fx: &Fx, cx: &mut TestAppContext) -> Pairing {
        let code = open_offer(fx, cx);
        let p = phone(fx, code);
        let req = prompted(fx, cx);
        let sas = wait(cx, |_| p.sas.try_recv().ok());
        assert_eq!(req.sas, sas, "both sides show the same SAS");
        assert_eq!(req.name, "Pixel 9");
        p.decide.send(true).unwrap();
        fx.devices.update(cx, |d, cx| d.allow(cx));
        let devices = fx.devices.clone();
        wait(cx, |cx| {
            devices.read_with(cx, |d, _| {
                (d.outcome == Some(Outcome::Paired("Pixel 9".into()))).then_some(())
            })
        });
        wait(cx, |_| p.done.is_finished().then_some(()));
        p.done.join().unwrap().unwrap()
    }

    #[gpui::test]
    fn pairing_flow_allow_stores_pairing(cx: &mut TestAppContext) {
        let fx = setup(cx);
        assert!(!enabled(cx));
        let desktop = pair_phone(&fx, cx);
        assert_eq!(desktop.name, "workstation");
        fx.devices.read_with(cx, |d, _| {
            assert_eq!(d.pairings.len(), 1);
            assert_eq!(d.pairings[0].name, "Pixel 9");
            assert!(d.panel.is_none(), "the panel closes");
        });
        assert!(enabled(cx), "the first pairing turns link on");
        cx.update(link_host::stop);
    }

    #[gpui::test]
    fn deny_shows_nothing_stored(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let code = open_offer(&fx, cx);
        let p = phone(&fx, code);
        prompted(&fx, cx);
        p.decide.send(true).unwrap();
        fx.devices.update(cx, |d, cx| d.deny(cx));
        let devices = fx.devices.clone();
        wait(cx, |cx| {
            devices.read_with(cx, |d, _| d.panel.is_none().then_some(()))
        });
        wait(cx, |_| p.done.is_finished().then_some(()));
        assert!(p.done.join().unwrap().is_err(), "the phone is refused");
        fx.devices.read_with(cx, |d, _| {
            assert!(d.pairings.is_empty());
            assert_eq!(d.outcome, None, "a denial isn't reported as a bad code");
        });
        assert!(!enabled(cx));
        wait(cx, |cx| {
            cx.update(|cx| (!link_host::running(cx)).then_some(()))
        });
    }

    /// Deny ends the open offer itself, not just the prompt it answers:
    /// its code stops working (here with link on, so the server stays).
    #[gpui::test]
    fn deny_ends_the_open_offer(cx: &mut TestAppContext) {
        let fx = setup(cx);
        cx.update(|cx| {
            cx.update_global::<AppSettings, _>(|s, _| {
                s.file
                    .set("link", "enabled", sai_settings::SettingValue::Bool(true))
                    .unwrap()
            })
        });
        let code = open_offer(&fx, cx);
        fx.devices.update(cx, |d, cx| d.deny(cx));
        cx.run_until_parked();
        let p = phone(&fx, code);
        wait(cx, |_| p.done.is_finished().then_some(()));
        assert!(p.done.join().unwrap().is_err(), "the code no longer works");
        fx.devices
            .read_with(cx, |d, _| assert!(d.prompt().is_none()));
        cx.update(link_host::stop);
    }

    /// A link that couldn't start says why on the page, until it's turned
    /// off (or starts).
    #[gpui::test]
    fn start_error_is_shown(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let why = sai_link::DIR_IN_USE.to_string();
        cx.update(|cx| link_host::set_start_error(Some(why.clone()), cx));
        cx.run_until_parked();
        fx.devices
            .read_with(cx, |d, _| assert_eq!(d.start_error.as_ref(), Some(&why)));
        cx.update(link_host::stop);
        cx.run_until_parked();
        fx.devices
            .read_with(cx, |d, _| assert_eq!(d.start_error, None, "cleared"));
    }

    #[gpui::test]
    fn revoke_removes_row_and_disconnects(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let mut desktop = pair_phone(&fx, cx);
        desktop.lan_addr = Some(format!("127.0.0.1:{}", fx.port));
        desktop.relay = Some("ws://127.0.0.1:1".into());
        let phone_dir = fx.dir.path().join("phone");
        let client = LinkClient::connect(phone_dir, desktop).unwrap();
        let devices = fx.devices.clone();
        wait(cx, |cx| {
            devices.read_with(cx, |d, _| (d.peers.len() == 1).then_some(()))
        });
        let public = fx.devices.read_with(cx, |d, _| d.pairings[0].public);
        fx.devices.update(cx, |d, cx| d.ask_revoke(public, cx));
        fx.devices.read_with(cx, |d, _| {
            assert_eq!(d.revoking, Some(public));
            assert_eq!(d.pairings.len(), 1, "nothing happens before confirming");
        });
        fx.devices.update(cx, |d, cx| d.confirm_revoke(cx));
        wait(cx, |cx| {
            devices.read_with(cx, |d, _| {
                (d.pairings.is_empty() && d.peers.is_empty()).then_some(())
            })
        });
        wait(cx, |_| (!client.is_connected()).then_some(()));
        client.close();
        cx.update(link_host::stop);
    }

    /// A second Pair click replaces the offer; the first one's late
    /// "cancelled" neither stops the server nor reports a failure.
    #[gpui::test]
    fn second_pair_click_replaces_offer(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let first = open_offer(&fx, cx);
        fx.devices.update(cx, |d, cx| d.pair(cx));
        let devices = fx.devices.clone();
        let second = wait(cx, |cx| {
            devices.read_with(cx, |d, _| d.code().filter(|c| *c != first))
        });
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        fx.devices.read_with(cx, |d, _| {
            assert_eq!(d.code(), Some(second.clone()));
            assert_eq!(d.outcome, None);
        });
        assert!(cx.update(|cx| link_host::running(cx)));
        cx.update(link_host::stop);
    }

    /// The phone giving up while the owner is asked takes the prompt away.
    #[gpui::test]
    fn phone_cancel_dismisses_prompt(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let code = open_offer(&fx, cx);
        let p = phone(&fx, code);
        prompted(&fx, cx);
        p.decide.send(false).unwrap();
        let devices = fx.devices.clone();
        wait(cx, |cx| {
            devices.read_with(cx, |d, _| (d.prompt().is_none()).then_some(()))
        });
        fx.devices.read_with(cx, |d, _| {
            assert!(d.panel.is_none());
            assert_eq!(d.outcome, Some(Outcome::Failed));
            assert!(d.pairings.is_empty());
        });
        let _ = p.dir;
        wait(cx, |cx| {
            cx.update(|cx| (!link_host::running(cx)).then_some(()))
        });
    }

    /// The switch follows `link.enabled` changes only: another setting
    /// changing mustn't stop the server a pairing started with link off,
    /// and turning link off stops it.
    #[gpui::test]
    fn switch_acts_on_changes_only(cx: &mut TestAppContext) {
        let _fx = setup(cx);
        cx.update(link_host::init);
        // Observers run once each update ends.
        let set = |cx: &mut TestAppContext, section: &str, key: &str, v| {
            cx.update(|cx| {
                cx.update_global::<AppSettings, _>(|s, _| s.file.set(section, key, v).unwrap())
            });
            cx.update(|cx| link_host::running(cx))
        };
        let float = sai_settings::SettingValue::Float(14.);
        assert!(
            set(cx, "ui", "font_size", float),
            "an unrelated change keeps it"
        );
        let on = sai_settings::SettingValue::Bool(true);
        assert!(set(cx, "link", "enabled", on));
        let off = sai_settings::SettingValue::Bool(false);
        assert!(!set(cx, "link", "enabled", off), "off stops it");
    }

    #[test]
    fn code_is_grouped_in_threes() {
        assert_eq!(group("482913557"), "482 913 557");
    }

    #[test]
    fn qr_has_quiet_zone() {
        let q = Qr::new("sai-link:1?id=abc").unwrap();
        assert!(q.width >= 21 + 8);
        for i in 0..q.width {
            assert!(!q.dark(i, 0) && !q.dark(0, i), "quiet zone is light");
        }
        assert!(q.dark(4, 4), "finder pattern corner inside the quiet zone");
    }
}
