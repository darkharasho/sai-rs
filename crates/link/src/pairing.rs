//! Pairing (docs/link-protocol.md section 4), desktop side, plus what both
//! sides share.
//!
//! Desktop: [`begin`] opens a pairing with a typed code (from the relay's
//! pairing room, or made locally without a relay) and a QR secret. The first
//! device to arrive with either claims it; the other is refused. After the
//! XXpsk3 handshake the device sends `hello` (with `kind`); the owner is
//! asked; the pairing is stored only once the device's `pair_confirm` and
//! the owner's Allow are both in, and then the desktop sends its `hello`.
//!
//! The device side lives in `device.rs`.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use blake2::{Blake2s256, Digest};

use crate::proto::{self, Msg};
use crate::relay::PairRoom;
use crate::server::{Admission, Inner, PairingRequest, Peer, lock, now_secs, version_text};
use crate::session::{self, recv_msg, send_msg};
use crate::wire::{ConnCtl, ConnWire};
use crate::{DesktopId, Pairing, Path, PeerKind, SecureChannel, Wire, noise, pake};

pub use crate::device::{
    CANCEL_POLL, Confirm, ConfirmCancel, QrOffer, normalize_code, pair_with_code,
    pair_with_code_as, pair_with_code_over, pair_with_code_over_as, pair_with_qr, pair_with_qr_as,
    pair_with_qr_over, pair_with_qr_over_as, parse_qr, set_app_version,
};
pub use crate::wire::ModeWire;

/// First-frame mode bytes (section 3).
pub const MODE_IK: u8 = 0x01;
pub const MODE_QR: u8 = 0x02;
pub const MODE_CODE: u8 = 0x03;

/// First byte of the desktop's plaintext refusal frame `[0xFF, reason]`
/// (section 3), sent before it closes an IK connection it won't serve.
pub const REFUSAL: u8 = 0xFF;
/// The device's key isn't paired (or was revoked).
pub const REFUSED_NOT_PAIRED: u8 = 1;
/// Every live slot is taken, or the connection was evicted from the
/// pre-auth gate.
pub const REFUSED_BUSY: u8 = 2;
/// The desktop is stopping link.
pub const REFUSED_SHUTTING_DOWN: u8 = 3;

/// How long a pairing offer (code and QR) stays valid.
pub const PAIRING_TTL: Duration = Duration::from_secs(10 * 60);
/// Both confirmations must be in within this long after the device's hello.
pub const CONFIRM_WINDOW: Duration = Duration::from_secs(120);
/// What a wrong or malformed typed code reports.
pub const BAD_CODE: &str = "That code didn't work";

/// What the desktop shows while pairing: the 9-digit code and the QR text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingOffer {
    pub code: String,
    pub qr: String,
}

pub(crate) fn other(msg: &str) -> io::Error {
    io::Error::other(msg.to_string())
}

pub(crate) fn blake(b: &[u8]) -> [u8; 32] {
    Blake2s256::digest(b).into()
}

fn random32() -> [u8; 32] {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("OS RNG unavailable");
    b
}

fn kind_of(s: Option<&str>) -> PeerKind {
    match s {
        Some("tablet") => PeerKind::Tablet,
        Some("desktop") => PeerKind::Desktop,
        _ => PeerKind::Phone,
    }
}

pub(crate) fn kind_str(k: PeerKind) -> &'static str {
    match k {
        PeerKind::Phone => "phone",
        PeerKind::Tablet => "tablet",
        PeerKind::Desktop => "desktop",
    }
}

// ---------------------------------------------------------------- desktop

/// Wrong typed codes an offer survives; the next one ends it.
pub const WRONG_ATTEMPTS: u32 = 3;

enum Phase {
    Open,
    Claimed(Arc<ConnCtl>),
    Done(Option<Result<Pairing, String>>),
}

/// One open pairing offer.
pub(crate) struct PairCtl {
    /// The typed code, once known (the relay issues it asynchronously).
    code: Mutex<Option<String>>,
    secret: [u8; 32],
    expires: Instant,
    phase: Mutex<Phase>,
    cv: Condvar,
    cancelled: AtomicBool,
    /// Stops the relay pairing room: set on cancel and on claim.
    room_stop: AtomicBool,
    wrong: AtomicU32,
}

impl PairCtl {
    fn code(&self) -> Option<String> {
        lock(&self.code).clone()
    }

    /// Claim the offer for the authenticated connection `ctl`; false if it's
    /// taken, over, expired or cancelled. The losing path (the relay room)
    /// is stopped.
    fn try_claim(&self, ctl: &Arc<ConnCtl>) -> bool {
        let mut p = lock(&self.phase);
        if !matches!(*p, Phase::Open)
            || self.cancelled.load(Ordering::SeqCst)
            || Instant::now() >= self.expires
        {
            return false;
        }
        *p = Phase::Claimed(ctl.clone());
        self.room_stop.store(true, Ordering::SeqCst);
        self.cv.notify_all();
        true
    }

    /// A real wrong guess at the typed code. The offer ends at the budget's end unless
    /// a device has already claimed it.
    fn wrong_attempt(&self) {
        let n = self.wrong.fetch_add(1, Ordering::SeqCst) + 1;
        if n >= WRONG_ATTEMPTS {
            let mut p = lock(&self.phase);
            if matches!(*p, Phase::Open) {
                *p = Phase::Done(Some(Err(format!("{BAD_CODE} ({n} wrong tries)"))));
            }
            self.cv.notify_all();
        }
    }

    fn finish(&self, r: Result<Pairing, String>) {
        let mut p = lock(&self.phase);
        if !matches!(*p, Phase::Done(_)) {
            *p = Phase::Done(Some(r));
        }
        self.cv.notify_all();
    }

    /// Stop the offer; a claimed connection still pairing is dropped.
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.room_stop.store(true, Ordering::SeqCst);
        if let Phase::Claimed(ctl) = &*lock(&self.phase) {
            ctl.kill();
        }
        self.cv.notify_all();
    }

    fn is_open(&self) -> bool {
        matches!(*lock(&self.phase), Phase::Open) && !self.cancelled.load(Ordering::SeqCst)
    }

    /// Block until the pairing ends one way or another.
    fn outcome(&self) -> Result<Pairing, String> {
        let mut p = lock(&self.phase);
        loop {
            match &mut *p {
                Phase::Done(r) => {
                    return r.take().unwrap_or_else(|| Err("pairing ended".into()));
                }
                Phase::Open if self.cancelled.load(Ordering::SeqCst) => {
                    return Err("pairing cancelled".into());
                }
                Phase::Open if Instant::now() >= self.expires => {
                    return Err("pairing code expired".into());
                }
                _ => {}
            }
            let wait = self
                .expires
                .saturating_duration_since(Instant::now())
                .clamp(Duration::from_millis(10), Duration::from_secs(1));
            p = self
                .cv
                .wait_timeout(p, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// How a connection entered the server.
pub(crate) enum Entry {
    /// LAN listener or relay host route: the mode byte decides.
    Any,
    /// A code-pairing room (or the `pair_over` seam): mode `0x03` with this
    /// code. `pc` is the offer to claim, `done` hears the result.
    Code {
        code: String,
        pc: Option<Arc<PairCtl>>,
        done: Option<Sender<io::Result<Pairing>>>,
    },
}

impl Entry {
    /// The connection ended before pairing began. That never ends an offer.
    pub(crate) fn fail(self, msg: &str) {
        if let Entry::Code { done: Some(d), .. } = self {
            let _ = d.send(Err(other(msg)));
        }
    }
}

fn report(pc: Option<&PairCtl>, done: Option<Sender<io::Result<Pairing>>>, r: io::Result<Pairing>) {
    if let Some(pc) = pc {
        pc.finish(r.as_ref().map(Clone::clone).map_err(|e| e.to_string()));
    }
    if let Some(d) = done {
        let _ = d.send(r);
    }
}

pub(crate) fn pct_encode(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

pub(crate) fn pct_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut o = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            o.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            o.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(o).ok()
}

fn qr_text(inner: &Inner, secret: &[u8; 32]) -> String {
    let relay = inner
        .opts
        .relay_url
        .clone()
        .unwrap_or_else(crate::relay_url);
    let mut q = format!(
        "sai-link:1?id={}&pk={}&s={}&r={}",
        DesktopId::of(&inner.id.public).0,
        URL_SAFE_NO_PAD.encode(inner.id.public),
        URL_SAFE_NO_PAD.encode(secret),
        pct_encode(&relay),
    );
    if let Some(l) = inner.lan_hint() {
        q.push_str("&l=");
        q.push_str(&pct_encode(&l));
    }
    q
}

type OnCode = Box<dyn FnOnce(PairingOffer) + Send>;
type OnResult = Box<dyn FnOnce(Result<Pairing, String>) + Send>;

/// `LinkServer::begin_pairing_with`. Returns at once; with a relay the room
/// is opened on its own thread and `on_code` runs there once the code is in
/// (a local code if the room can't be opened).
pub(crate) fn begin(inner: &Arc<Inner>, on_code: OnCode, on_result: OnResult) -> io::Result<()> {
    if inner.stopped() {
        return Err(other("link: server stopped"));
    }
    let secret = random32();
    let pc = Arc::new(PairCtl {
        code: Mutex::new(None),
        secret,
        expires: Instant::now() + PAIRING_TTL,
        phase: Mutex::new(Phase::Open),
        cv: Condvar::new(),
        cancelled: AtomicBool::new(false),
        room_stop: AtomicBool::new(false),
        wrong: AtomicU32::new(0),
    });
    // One lock: a concurrent begin can't leave two offers live.
    let old = lock(&inner.pairing).replace(pc.clone());
    if let Some(old) = old {
        old.cancel();
    }
    let qr = qr_text(inner, &secret);

    let (me, p) = (inner.clone(), pc.clone());
    let watching = inner.spawn("link-pair-watch", move || {
        let r = p.outcome();
        p.cancel();
        {
            let mut cur = lock(&me.pairing);
            if cur.as_ref().is_some_and(|c| Arc::ptr_eq(c, &p)) {
                *cur = None;
            }
        }
        on_result(r);
    });
    if !watching {
        pc.cancel();
        return Err(other("link: server stopped"));
    }
    let Some(url) = inner.opts.relay_url.clone() else {
        let code = pake::code();
        *lock(&pc.code) = Some(code.clone());
        on_code(PairingOffer { code, qr });
        return Ok(());
    };
    let (me, p) = (inner.clone(), pc.clone());
    inner.spawn("link-pair-room", move || {
        let room = match PairRoom::open(&url) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("sai-link: pairing room unavailable, LAN-only code: {e}");
                None
            }
        };
        let code = room
            .as_ref()
            .map(|r| r.code().to_string())
            .unwrap_or_else(pake::code);
        if !p.is_open() {
            return;
        }
        *lock(&p.code) = Some(code.clone());
        on_code(PairingOffer {
            code: code.clone(),
            qr,
        });
        let Some(room) = room else {
            return;
        };
        match room.wait(&p.room_stop) {
            Ok(wire) => {
                let entry = Entry::Code {
                    code,
                    pc: Some(p.clone()),
                    done: None,
                };
                me.handle_conn(wire, Path::Relay, entry);
            }
            // The room is gone (expired, relay dropped, claimed elsewhere,
            // cancelled); the QR and LAN code may still work.
            Err(e) if e.kind() != io::ErrorKind::Interrupted => {
                eprintln!("sai-link: pairing room: {e}");
            }
            Err(_) => {}
        }
    });
    Ok(())
}

fn current(inner: &Inner) -> Option<Arc<PairCtl>> {
    lock(&inner.pairing).clone().filter(|p| p.is_open())
}

/// Mode `0x02` on the LAN or the relay host route. The mode frame is the
/// mode byte alone; the device proves it scanned the QR by completing
/// XXpsk3 with `psk = BLAKE2s(secret)`. A wrong psk fails at message 3 and,
/// like any other QR attempt, never spends the budget: 256 random bits
/// can't be guessed, so counting it would only let anyone end the offer.
pub(crate) fn accept_qr(
    inner: &Arc<Inner>,
    mut w: ConnWire,
    rest: Vec<u8>,
    conn: u64,
    path: Path,
    ctl: &Arc<ConnCtl>,
    adm: &Admission,
) {
    let Some(pc) = current(inner).filter(|_| rest.is_empty()) else {
        w.close();
        return;
    };
    let psk = blake(&pc.secret);
    attempt(
        inner,
        w,
        Psk::Key(psk),
        conn,
        path,
        ctl,
        adm,
        Some(pc),
        None,
    );
}

/// Mode `0x03` on the LAN listener.
pub(crate) fn accept_code(
    inner: &Arc<Inner>,
    mut w: ConnWire,
    conn: u64,
    path: Path,
    ctl: &Arc<ConnCtl>,
    adm: &Admission,
) {
    let Some((pc, code)) = current(inner).and_then(|p| p.code().map(|c| (p, c))) else {
        w.close();
        return;
    };
    attempt(
        inner,
        w,
        Psk::Code(code),
        conn,
        path,
        ctl,
        adm,
        Some(pc),
        None,
    );
}

/// A code-pairing room connection, or `pair_over`.
pub(crate) fn run_code(
    inner: &Arc<Inner>,
    mut w: ConnWire,
    entry: Entry,
    conn: u64,
    path: Path,
    ctl: &Arc<ConnCtl>,
    adm: &Admission,
) {
    let Entry::Code { code, pc, done } = entry else {
        w.close();
        return;
    };
    attempt(inner, w, Psk::Code(code), conn, path, ctl, adm, pc, done);
}

enum Psk {
    Key([u8; 32]),
    Code(String),
}

/// Where a pairing failed: before the device proved the psk (never ends the
/// offer by itself) or after it claimed the offer.
enum Failed {
    /// A real guess at the code that was wrong: the SPAKE2 exchange
    /// completed and Noise message 3 then didn't decrypt.
    WrongCode(io::Error),
    PreAuth(io::Error),
    Claimed(io::Error),
}

/// Counts the frames read through it, so a Noise failure can be pinned to
/// message 3.
struct CountWire {
    inner: ConnWire,
    reads: Arc<AtomicU32>,
}

impl Wire for CountWire {
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        self.inner.send(frame)
    }

    fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
        let r = self.inner.recv(timeout);
        if matches!(r, Ok(Some(_))) {
            self.reads.fetch_add(1, Ordering::SeqCst);
        }
        r
    }

    fn close(&mut self) {
        self.inner.close();
    }
}

#[allow(clippy::too_many_arguments)]
fn attempt(
    inner: &Arc<Inner>,
    w: ConnWire,
    psk: Psk,
    conn: u64,
    path: Path,
    ctl: &Arc<ConnCtl>,
    adm: &Admission,
    pc: Option<Arc<PairCtl>>,
    done: Option<Sender<io::Result<Pairing>>>,
) {
    match run_pairing(inner, w, psk, ctl, adm, pc.as_deref()) {
        Ok((ch, pairing)) => {
            let peer = Peer {
                public: pairing.public,
                name: pairing.name.clone(),
                kind: pairing.kind,
                conn,
            };
            report(pc.as_deref(), done, Ok(pairing));
            // The device's hello came first, so it's live; after pairing the
            // connection carries on like any other.
            if inner.go_live(&peer, path, ctl) {
                session::serve(inner, ch, peer, ctl.clone());
            }
        }
        Err(Failed::WrongCode(e)) => {
            if let Some(p) = &pc {
                p.wrong_attempt();
            }
            if let Some(d) = done {
                let _ = d.send(Err(e));
            }
        }
        // Stalled, closed or malformed before a real guess: just closed.
        Err(Failed::PreAuth(e)) => {
            if let Some(d) = done {
                let _ = d.send(Err(e));
            }
        }
        Err(Failed::Claimed(e)) => report(pc.as_deref(), done, Err(e)),
    }
}

/// The desktop side from the mode frame to our `hello`.
fn run_pairing(
    inner: &Arc<Inner>,
    mut w: ConnWire,
    psk: Psk,
    ctl: &Arc<ConnCtl>,
    adm: &Admission,
    pc: Option<&PairCtl>,
) -> Result<(SecureChannel, Pairing), Failed> {
    let (psk, typed) = match psk {
        Psk::Key(k) => (k, false),
        Psk::Code(c) => (
            pake::exchange(&mut w, &c, pake::Side::Desktop).map_err(Failed::PreAuth)?,
            true,
        ),
    };
    let reads = Arc::new(AtomicU32::new(0));
    let cw = CountWire {
        inner: w,
        reads: reads.clone(),
    };
    let noise::Paired {
        channel: ch,
        sas,
        remote_public,
    } = noise::pair_responder(Box::new(cw), &inner.id, &psk).map_err(|e| {
        // Messages 1 and 3 read; message 3 not decrypting means the psk,
        // so the code, was wrong. (A wrong QR psk is never a guess.)
        if typed && reads.load(Ordering::SeqCst) == 2 && e.kind() == io::ErrorKind::InvalidData {
            Failed::WrongCode(e)
        } else {
            Failed::PreAuth(e)
        }
    })?;
    // Message 3 decrypted: the device knows the psk. Now (and only now) it
    // may take a live slot and claim the offer; a later arrival loses.
    if !adm.promote(ctl) {
        return Err(Failed::PreAuth(other("link: too many connections")));
    }
    if let Some(p) = pc
        && !p.try_claim(ctl)
    {
        return Err(Failed::PreAuth(other("link: pairing already taken")));
    }
    confirm(inner, ch, sas, remote_public, ctl).map_err(Failed::Claimed)
}

/// After the claim: the device's hello, both confirmations, store, our
/// hello.
fn confirm(
    inner: &Arc<Inner>,
    mut ch: SecureChannel,
    sas: String,
    remote_public: [u8; 32],
    ctl: &Arc<ConnCtl>,
) -> io::Result<(SecureChannel, Pairing)> {
    let (name, kind, version, min_version) = loop {
        match recv_msg(&mut ch, None)? {
            Some(Msg::Hello {
                name,
                kind,
                version,
                min_version,
                ..
            }) => break (name, kind_of(kind.as_deref()), version, min_version),
            Some(Msg::Unknown) | None => continue,
            Some(_) => return Err(other("link: protocol error while pairing")),
        }
    };
    // Refused before the owner is asked or anything is stored. Our hello
    // still goes out so the device can tell which side is too old.
    if let Err(e) = proto::negotiate((proto::VERSION, proto::MIN_VERSION), (version, min_version)) {
        let _ = send_msg(&mut ch, &inner.hello());
        ch.close();
        return Err(other(&version_text(e)));
    }
    ctl.set_deadline(Some(Instant::now() + CONFIRM_WINDOW));
    let (atx, arx) = mpsc::channel();
    let host = inner.host.clone();
    let req = PairingRequest {
        name: name.clone(),
        kind,
        sas,
    };
    // Not tracked: it returns when the owner answers (at most 120 s).
    std::thread::Builder::new()
        .name("link-approve".into())
        .spawn(move || {
            let _ = atx.send(host.approve_pairing(req));
        })?;
    let (mut confirmed, mut approved) = (false, false);
    while !(confirmed && approved) {
        match recv_msg(&mut ch, Some(Duration::from_millis(50)))? {
            Some(Msg::PairConfirm) => confirmed = true,
            Some(Msg::Unknown) | None => {}
            Some(_) => return Err(other("link: protocol error while pairing")),
        }
        if !approved {
            match arx.try_recv() {
                Ok(true) => approved = true,
                Ok(false) | Err(TryRecvError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "link: the pairing was not allowed",
                    ));
                }
                Err(TryRecvError::Empty) => {}
            }
        }
    }
    // The device may have cancelled as the owner allowed: a close already
    // here means no pairing. (One still in flight can't be told apart; the
    // device then has no entry and the owner can remove ours.)
    recv_msg(&mut ch, Some(Duration::from_millis(1)))?;
    let now = now_secs();
    let pairing = Pairing {
        name,
        public: remote_public,
        kind,
        added: now,
        last_seen: Some(now),
        relay: None,
        lan_addr: None,
        may_open_workspaces: false,
        may_start_agent_chats: false,
    };
    lock(&inner.store).add(pairing.clone())?;
    send_msg(&mut ch, &inner.hello())?;
    Ok((ch, pairing))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{normalize_code, parse_qr};

    #[test]
    fn codes_normalise() {
        assert_eq!(normalize_code("482 913 557").unwrap(), "482913557");
        assert_eq!(normalize_code("482-913-557").unwrap(), "482913557");
        assert!(normalize_code("48291355").is_err());
    }

    #[test]
    fn qr_roundtrips_and_checks_the_id() {
        let pk = [7u8; 32];
        let id = DesktopId::of(&pk).0;
        let enc = |b: &[u8]| URL_SAFE_NO_PAD.encode(b);
        let uri = format!(
            "sai-link:1?id={id}&pk={}&s={}&r={}&l=10.0.0.2%3A5000",
            enc(&pk),
            enc(&[1u8; 32]),
            pct_encode("wss://relay.example/x?y=1")
        );
        let q = parse_qr(&uri).unwrap();
        assert_eq!(q.public, pk);
        assert_eq!(q.secret, [1u8; 32]);
        assert_eq!(q.relay, "wss://relay.example/x?y=1");
        assert_eq!(q.lan.as_deref(), Some("10.0.0.2:5000"));
        let forged = uri.replace(&id, &DesktopId::of(&[8; 32]).0);
        assert!(parse_qr(&forged).is_err());
        assert!(parse_qr("https://example.com").is_err());
    }
}
