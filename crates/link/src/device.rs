//! Pairing, device side (docs/link-protocol.md section 4): [`pair_with_code`]
//! and [`pair_with_qr`] run the handshake and send `hello` (with `kind`),
//! returning the SAS and a [`Confirm`]. `Confirm::matches` sends
//! `pair_confirm` and succeeds only when the desktop's `hello` arrives: an
//! XXpsk3 initiator can't tell a wrong psk any earlier.

use std::io;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::pairing::{
    BAD_CODE, CONFIRM_WINDOW, MODE_CODE, MODE_QR, ModeWire, blake, kind_str, other, pct_decode,
};
use crate::proto::{self, Msg};
use crate::server::{now_secs, version_text};
use crate::session::{recv_msg, send_msg};
use crate::{
    DesktopId, Identity, Pairing, PairingStore, PeerKind, SecureChannel, Wire, lan, noise, pake,
    relay,
};

const DIAL: Duration = Duration::from_secs(15);

/// Strip everything but digits; exactly 9 must remain.
pub fn normalize_code(code: &str) -> io::Result<String> {
    let d: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if d.len() == 9 {
        Ok(d)
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidInput, BAD_CODE))
    }
}

/// A parsed pairing QR (section 4.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrOffer {
    pub id: DesktopId,
    pub public: [u8; 32],
    pub secret: [u8; 32],
    pub relay: String,
    pub lan: Option<String>,
}

/// Parse `sai-link:1?id=..&pk=..&s=..&r=..[&l=..]`, checking that `id` is the
/// hash of `pk`.
pub fn parse_qr(uri: &str) -> io::Result<QrOffer> {
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, "not a sai link pairing code");
    let query = uri.trim().strip_prefix("sai-link:1?").ok_or_else(bad)?;
    let (mut id, mut pk, mut s, mut r, mut l) = (None, None, None, None, None);
    for kv in query.split('&') {
        let (k, v) = kv.split_once('=').ok_or_else(bad)?;
        let v = pct_decode(v).ok_or_else(bad)?;
        match k {
            "id" => id = Some(v),
            "pk" => pk = Some(v),
            "s" => s = Some(v),
            "r" => r = Some(v),
            "l" => l = Some(v),
            _ => {}
        }
    }
    let key = |v: Option<String>| -> io::Result<[u8; 32]> {
        URL_SAFE_NO_PAD
            .decode(v.ok_or_else(bad)?)
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(bad)
    };
    let public = key(pk)?;
    let secret = key(s)?;
    let id = DesktopId(id.ok_or_else(bad)?);
    if DesktopId::of(&public) != id {
        return Err(bad());
    }
    Ok(QrOffer {
        id,
        public,
        secret,
        relay: r.ok_or_else(bad)?,
        lan: l.filter(|l| !l.is_empty()),
    })
}

/// The device's display name in its hello.
pub(crate) fn device_name() -> String {
    ["SAI_LINK_NAME", "HOSTNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "sai link device".into())
}

/// The app version devices send in their hello, set by the app (the phone
/// app passes its own build name, so a version bump doesn't have to change
/// the native library). Unset: [`UNKNOWN_VERSION`] (not this crate's
/// version, which would put the version into the library's bytes).
static APP_VERSION: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());

/// Set the `app_version` this process's device hellos carry (pairing and
/// connect). Empty: back to [`UNKNOWN_VERSION`].
pub fn set_app_version(v: &str) {
    *APP_VERSION.write().unwrap_or_else(|p| p.into_inner()) = v.trim().to_string();
}

/// The hello's `app_version` when the app never set one.
pub const UNKNOWN_VERSION: &str = "unknown";

pub(crate) fn app_version() -> String {
    let v = APP_VERSION.read().unwrap_or_else(|p| p.into_inner());
    if v.is_empty() {
        UNKNOWN_VERSION.to_string()
    } else {
        v.clone()
    }
}

pub(crate) fn device_hello(name: &str, kind: Option<PeerKind>) -> Msg {
    Msg::Hello {
        version: proto::VERSION,
        min_version: proto::MIN_VERSION,
        name: name.to_string(),
        os: std::env::consts::OS.to_string(),
        app_version: app_version(),
        features: vec![],
        kind: kind.map(|k| kind_str(k).to_string()),
    }
}

/// The device's half of a pairing, waiting for the user to compare the SAS.
pub struct Confirm {
    channel: SecureChannel,
    pairing: Pairing,
    dir: PathBuf,
    cancel: Arc<AtomicBool>,
}

/// Stops a [`Confirm`] from another thread, including one blocked in
/// [`Confirm::matches`].
#[derive(Clone, Debug)]
pub struct ConfirmCancel(Arc<AtomicBool>);

impl ConfirmCancel {
    /// A pending or later `matches` closes the connection, stores nothing
    /// and fails with `Interrupted` (within [`CANCEL_POLL`]). The desktop
    /// sees the close and stores nothing either, unless the owner's Allow
    /// was already in: then it stored us a moment before (see
    /// `Confirm::matches`).
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// How often a waiting `matches` checks for a cancel.
pub const CANCEL_POLL: Duration = Duration::from_millis(50);

impl std::fmt::Debug for Confirm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Confirm").finish_non_exhaustive()
    }
}

impl Confirm {
    /// A handle that cancels this pairing from another thread.
    pub fn canceller(&self) -> ConfirmCancel {
        ConfirmCancel(self.cancel.clone())
    }

    /// The user saw the same SAS on both screens. Sends `pair_confirm` and
    /// waits for the desktop's `hello` (the owner has up to 120 s to Allow).
    /// On success the desktop is stored in the device's pairings.
    ///
    /// A cancel while waiting stores nothing here. The desktop stores the
    /// pairing once the owner allows and then sends its hello; a cancel in
    /// the moment between the two leaves the device stored on the desktop
    /// only (the owner can remove it; the device can't connect without its
    /// own entry).
    pub fn matches(mut self) -> io::Result<Pairing> {
        let cancelled = || io::Error::new(io::ErrorKind::Interrupted, "link: pairing cancelled");
        if self.cancel.load(Ordering::SeqCst) {
            self.channel.close();
            return Err(cancelled());
        }
        send_msg(&mut self.channel, &Msg::PairConfirm)?;
        let end = Instant::now() + CONFIRM_WINDOW + Duration::from_secs(10);
        let refused = || {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{BAD_CODE}, or the desktop didn't allow it"),
            )
        };
        loop {
            if self.cancel.load(Ordering::SeqCst) {
                self.channel.close();
                return Err(cancelled());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "link: no answer"));
            }
            match recv_msg(&mut self.channel, Some(left.min(CANCEL_POLL))) {
                Ok(Some(Msg::Hello {
                    version,
                    min_version,
                    name,
                    ..
                })) => {
                    self.channel.close();
                    proto::negotiate((version, min_version), (proto::VERSION, proto::MIN_VERSION))
                        .map_err(|e| other(&version_text(e)))?;
                    self.pairing.name = name;
                    self.pairing.added = now_secs();
                    PairingStore::load(&self.dir)?.add(self.pairing.clone())?;
                    return Ok(self.pairing);
                }
                Ok(Some(Msg::Unknown) | None) => {}
                Ok(Some(_)) => return Err(other("link: protocol error while pairing")),
                Err(_) => return Err(refused()),
            }
        }
    }

    /// The SAS didn't match, or the user gave up: just close.
    pub fn cancel(mut self) {
        self.channel.close();
    }
}

/// After the psk: XXpsk3 as initiator, then our hello.
fn finish_device(
    w: Box<dyn Wire>,
    dir: &FsPath,
    id: &Identity,
    psk: &[u8; 32],
    name: &str,
    kind: PeerKind,
    expect: Option<[u8; 32]>,
) -> io::Result<(Pairing, String, Confirm)> {
    let noise::Paired {
        mut channel,
        sas,
        remote_public,
    } = noise::pair_initiator(w, id, psk)?;
    if expect.is_some_and(|k| k != remote_public) {
        channel.close();
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "link: not the desktop in the pairing code",
        ));
    }
    send_msg(&mut channel, &device_hello(name, Some(kind)))?;
    let pairing = Pairing {
        // Replaced by the desktop's own name from its hello.
        name: DesktopId::of(&remote_public).0,
        public: remote_public,
        kind: PeerKind::Desktop,
        added: now_secs(),
        last_seen: None,
        relay: None,
        lan_addr: None,
        may_open_workspaces: false,
        may_start_agent_chats: false,
    };
    let confirm = Confirm {
        channel,
        pairing: pairing.clone(),
        dir: dir.to_path_buf(),
        cancel: Arc::default(),
    };
    Ok((pairing, sas, confirm))
}

/// Pair with a typed code through the relay's pairing room. Returns the
/// desktop (name filled in on success), the SAS to show, and the
/// confirmation step. A malformed code fails with `InvalidInput` before any
/// network I/O.
pub fn pair_with_code(
    dir: &FsPath,
    relay_url: &str,
    code: &str,
    name: &str,
    kind: PeerKind,
) -> io::Result<(Pairing, String, Confirm)> {
    normalize_code(code)?;
    let id = Identity::load_or_create(dir)?;
    pair_with_code_as(&id, dir, relay_url, code, name, kind)
}

/// [`pair_with_code`] as `id`, a key the caller holds; `dir` only keeps
/// `pairings.json`.
pub fn pair_with_code_as(
    id: &Identity,
    dir: &FsPath,
    relay_url: &str,
    code: &str,
    name: &str,
    kind: PeerKind,
) -> io::Result<(Pairing, String, Confirm)> {
    let code = normalize_code(code)?;
    let w = relay::pair_join(relay_url, &code)?;
    let (mut p, sas, mut c) = pair_with_code_over_as(w, id, dir, &code, name, kind)?;
    p.relay = Some(relay_url.to_string());
    c.pairing.relay = p.relay.clone();
    Ok((p, sas, c))
}

/// [`pair_with_code`] over a wire already connected to the desktop (LAN, or
/// in-memory in tests).
pub fn pair_with_code_over(
    wire: Box<dyn Wire>,
    dir: &FsPath,
    code: &str,
    name: &str,
    kind: PeerKind,
) -> io::Result<(Pairing, String, Confirm)> {
    normalize_code(code)?;
    let id = Identity::load_or_create(dir)?;
    pair_with_code_over_as(wire, &id, dir, code, name, kind)
}

/// [`pair_with_code_over`] as `id`.
pub fn pair_with_code_over_as(
    wire: Box<dyn Wire>,
    id: &Identity,
    dir: &FsPath,
    code: &str,
    name: &str,
    kind: PeerKind,
) -> io::Result<(Pairing, String, Confirm)> {
    let code = normalize_code(code)?;
    let mut w = ModeWire::new(wire, MODE_CODE);
    let psk = pake::exchange(&mut w, &code, pake::Side::Device)?;
    finish_device(Box::new(w), dir, id, &psk, name, kind, None)
}

/// Pair from a scanned QR: the LAN hint first when it has one, else (or
/// then) the relay.
pub fn pair_with_qr(
    dir: &FsPath,
    uri: &str,
    name: &str,
    kind: PeerKind,
) -> io::Result<(Pairing, String, Confirm)> {
    parse_qr(uri)?;
    let id = Identity::load_or_create(dir)?;
    pair_with_qr_as(&id, dir, uri, name, kind, None)
}

/// [`pair_with_qr`] as `id`. `lan_hint` (an address the caller found
/// itself, say by its own mDNS browse) is tried before the QR's.
pub fn pair_with_qr_as(
    id: &Identity,
    dir: &FsPath,
    uri: &str,
    name: &str,
    kind: PeerKind,
    lan_hint: Option<&str>,
) -> io::Result<(Pairing, String, Confirm)> {
    let q = parse_qr(uri)?;
    let mut addrs: Vec<&str> = lan_hint.into_iter().collect();
    if let Some(l) = q.lan.as_deref()
        && Some(l) != lan_hint
    {
        addrs.push(l);
    }
    let lan_wire = addrs
        .iter()
        .filter_map(|l| l.parse().ok())
        .find_map(|a| lan::dial(a, Duration::from_secs(3)).ok());
    let w = match lan_wire {
        Some(w) => w,
        None => relay::dial(&q.relay, &q.id, DIAL)?,
    };
    pair_with_qr_over_as(w, id, dir, uri, name, kind)
}

/// [`pair_with_qr`] over a wire already connected to the desktop.
pub fn pair_with_qr_over(
    wire: Box<dyn Wire>,
    dir: &FsPath,
    uri: &str,
    name: &str,
    kind: PeerKind,
) -> io::Result<(Pairing, String, Confirm)> {
    parse_qr(uri)?;
    let id = Identity::load_or_create(dir)?;
    pair_with_qr_over_as(wire, &id, dir, uri, name, kind)
}

/// [`pair_with_qr_over`] as `id`.
pub fn pair_with_qr_over_as(
    mut wire: Box<dyn Wire>,
    id: &Identity,
    dir: &FsPath,
    uri: &str,
    name: &str,
    kind: PeerKind,
) -> io::Result<(Pairing, String, Confirm)> {
    let q = parse_qr(uri)?;
    // The mode frame is the mode byte alone: the secret never leaves the
    // device; only a handshake keyed with its hash proves we scanned it.
    wire.send(&[MODE_QR])?;
    let psk = blake(&q.secret);
    let (mut p, sas, mut c) = finish_device(wire, dir, id, &psk, name, kind, Some(q.public))?;
    p.relay = Some(q.relay);
    p.lan_addr = q.lan;
    c.pairing.relay = p.relay.clone();
    c.pairing.lan_addr = p.lan_addr.clone();
    Ok((p, sas, c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version_of(m: Msg) -> String {
        match m {
            Msg::Hello { app_version, .. } => app_version,
            other => panic!("not a hello: {other:?}"),
        }
    }

    #[test]
    fn hello_carries_the_apps_version() {
        // The only test touching the process-wide version.
        set_app_version("2.4.0");
        assert_eq!(version_of(device_hello("p", None)), "2.4.0");
        set_app_version("");
        assert_eq!(version_of(device_hello("p", None)), UNKNOWN_VERSION);
    }
}
