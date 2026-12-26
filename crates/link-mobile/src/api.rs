//! The Dart-facing API (flutter_rust_bridge 2 scans this module).
//!
//! Threading: functions marked `#[frb(sync)]` are quick (no network, at most
//! a small file) and return directly in Dart. Everything else may block on
//! the network (pairing, connect, requests, close) and is left async: Dart
//! gets a `Future` and frb runs the call on its own Rust thread pool, so the
//! isolate never waits. Subscriptions forward on a Rust thread of their own.
//!
//! The identity key comes in from Dart (it lives in the keychain) on every
//! call and is never written to a file; `Device::dir` holds only
//! `pairings.json`.
//!
//! Errors: every error this API returns reads `[kind] message`, so Dart can
//! tell them apart without matching on wording. The kinds:
//!
//! - `bad_code`: the code or QR is malformed, or the relay has no pairing
//!   room for that code (expired or mistyped).
//! - `refused`: the desktop turned the pairing down (a wrong code shows up
//!   here too: the handshake can't tell any earlier), or it isn't the
//!   desktop in the QR.
//! - `timeout`: nobody answered in time.
//! - `cancelled`: `PairAttempt::cancel` stopped it.
//! - `network`: pairing couldn't reach the relay or the desktop.
//! - `not_paired`: no pairing for that desktop here, or the desktop no
//!   longer knows this device.
//! - `offline`: the desktop can't be reached (connect), or the link is down
//!   (request).
//! - `failed`: the desktop answered the request with an error.
//! - `invalid`: a caller mistake (bad key, kind or args JSON, a finished
//!   attempt) or an unreadable `pairings.json`.

use std::collections::HashMap;
use std::fmt::Display;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flutter_rust_bridge::frb;
use serde_json::Value;

use sai_link::{
    ClientEvent, Confirm, ConfirmCancel, DesktopId, Identity, LinkClient, NOT_PAIRED, Pairing,
    PairingStore, PeerKind,
};

use crate::frb_generated::StreamSink;

/// An error of `kind` (see the module docs): `[kind] message`.
fn kinded(kind: &str, e: impl Display) -> anyhow::Error {
    anyhow!("[{kind}] {e}")
}

fn invalid(e: impl Display) -> anyhow::Error {
    kinded("invalid", e)
}

/// A pairing error's kind. `by_code`: a 404 from the relay means it has no
/// room for the typed code.
fn pair_err(e: io::Error, by_code: bool) -> anyhow::Error {
    use io::ErrorKind as K;
    let kind = match e.kind() {
        K::InvalidInput => "bad_code",
        K::NotFound if by_code => "bad_code",
        K::PermissionDenied | K::InvalidData => "refused",
        K::TimedOut => "timeout",
        K::Interrupted => "cancelled",
        _ => "network",
    };
    kinded(kind, e)
}

/// This device: its private key (32 bytes, from the keychain), the app
/// support directory that keeps `pairings.json`, and the app's version
/// (its build name) for the hello. Empty: `unknown`. Coming
/// from Dart, a version bump never changes the native library, so it
/// doesn't block Shorebird patches.
#[derive(Clone)]
pub struct Device {
    pub private: Vec<u8>,
    pub dir: String,
    pub app_version: String,
}

impl Device {
    /// The hello's `app_version` (process-wide; one app, one version).
    fn announce(&self) {
        sai_link::set_app_version(&self.app_version);
    }

    fn identity(&self) -> Result<Identity> {
        let k: [u8; 32] = self
            .private
            .as_slice()
            .try_into()
            .map_err(|_| invalid("identity key must be 32 bytes"))?;
        Ok(Identity::from_private(&k))
    }

    fn dir(&self) -> Result<PathBuf> {
        if self.dir.is_empty() {
            return Err(invalid("no pairings directory"));
        }
        Ok(PathBuf::from(&self.dir))
    }
}

/// A paired desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingInfo {
    pub desktop_id: String,
    pub name: String,
    pub public_b64: String,
    pub relay: Option<String>,
    pub lan_addr: Option<String>,
}

fn info(p: &Pairing) -> PairingInfo {
    PairingInfo {
        desktop_id: DesktopId::of(&p.public).0,
        name: p.name.clone(),
        public_b64: STANDARD.encode(p.public),
        relay: p.relay.clone(),
        lan_addr: p.lan_addr.clone(),
    }
}

/// What a connected desktop said about itself in its hello. `features`
/// lists what it serves (`files`, `buffer`, `canvas`, `chat_unqueue`, ...;
/// docs/link-protocol.md, `hello`): hide what is missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostInfo {
    pub name: String,
    pub app_version: String,
    pub features: Vec<String>,
}

/// What a subscription delivers. `Snapshot` and `Event` carry JSON text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkEvent {
    /// The topic's full state: replace what you have.
    Snapshot(String),
    Event(String),
    /// The subscription ended for good (link closed, or refused).
    Lost,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// `"phone" | "tablet" | "desktop"`.
pub(crate) fn parse_kind(kind: &str) -> Result<PeerKind> {
    match kind {
        "phone" => Ok(PeerKind::Phone),
        "tablet" => Ok(PeerKind::Tablet),
        "desktop" => Ok(PeerKind::Desktop),
        _ => Err(invalid(format!("unknown device kind {kind:?}"))),
    }
}

/// A fresh identity key (32 private bytes) for Dart to keep in the keychain.
#[frb(sync)]
pub fn new_identity() -> Vec<u8> {
    // Fails only without an OS RNG, where nothing in sai link can work (frb
    // turns the panic into a Dart exception).
    let id = Identity::generate().expect("OS RNG unavailable");
    id.private.to_vec()
}

/// The public key of `private` (32 bytes each).
#[frb(sync)]
pub fn public_of(private: Vec<u8>) -> Result<Vec<u8>> {
    let d = Device {
        private,
        dir: String::new(),
        app_version: String::new(),
    };
    Ok(d.identity()?.public.to_vec())
}

/// A pairing waiting for the user to compare the SAS on both screens.
#[frb(opaque)]
pub struct PairAttempt {
    sas: String,
    confirm: Mutex<Option<Confirm>>,
    cancel: ConfirmCancel,
    cancelled: AtomicBool,
}

impl PairAttempt {
    fn new((_, sas, confirm): (Pairing, String, Confirm)) -> PairAttempt {
        PairAttempt {
            sas,
            cancel: confirm.canceller(),
            confirm: Mutex::new(Some(confirm)),
            cancelled: AtomicBool::new(false),
        }
    }

    /// The six characters to compare with the desktop's.
    #[frb(sync)]
    pub fn sas(&self) -> String {
        self.sas.clone()
    }

    /// They match: confirm, and wait (up to about two minutes) for the
    /// desktop owner to allow it. On success the desktop is stored in
    /// `pairings.json`. Works once; later calls fail.
    pub fn matches(&self) -> Result<PairingInfo> {
        let Some(c) = lock(&self.confirm).take() else {
            return Err(if self.cancelled.load(Ordering::SeqCst) {
                kinded("cancelled", "pairing cancelled")
            } else {
                invalid("pairing already finished")
            });
        };
        let p = c.matches().map_err(|e| pair_err(e, false))?;
        Ok(info(&p))
    }

    /// They don't match, or the user gave up. Also stops a `matches` that
    /// is waiting for the desktop's Allow: it fails within about 50 ms and
    /// nothing is stored on either side (unless the Allow landed in that
    /// same moment; see `sai_link::Confirm::matches`).
    #[frb(sync)]
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.cancel.cancel();
        if let Some(c) = lock(&self.confirm).take() {
            c.cancel();
        }
    }
}

impl Drop for PairAttempt {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Pair with the code the desktop shows, through `relay` (empty: the
/// default relay).
pub fn pair_code(
    dev: Device,
    relay: String,
    code: String,
    name: String,
    kind: String,
) -> Result<PairAttempt> {
    let id = dev.identity()?;
    let dir = dev.dir()?;
    let kind = parse_kind(&kind)?;
    dev.announce();
    let relay = if relay.is_empty() {
        sai_link::relay_url()
    } else {
        relay
    };
    let r = sai_link::pair_with_code_as(&id, &dir, &relay, &code, &name, kind)
        .map_err(|e| pair_err(e, true))?;
    Ok(PairAttempt::new(r))
}

/// [`pair_code`] over a wire already connected to the desktop.
#[cfg(test)]
pub(crate) fn pair_code_over(
    dev: &Device,
    wire: Box<dyn sai_link::Wire>,
    code: &str,
    name: &str,
    kind: &str,
) -> Result<PairAttempt> {
    let id = dev.identity()?;
    let dir = dev.dir()?;
    let kind = parse_kind(kind)?;
    let r = sai_link::pair_with_code_over_as(wire, &id, &dir, code, name, kind)
        .map_err(|e| pair_err(e, true))?;
    Ok(PairAttempt::new(r))
}

/// Pair from a scanned QR. `lan_hint` (`ip:port`, say from the app's own
/// mDNS browse) is tried first, then the QR's LAN address, then the relay.
pub fn pair_qr(
    dev: Device,
    uri: String,
    name: String,
    kind: String,
    lan_hint: Option<String>,
) -> Result<PairAttempt> {
    let id = dev.identity()?;
    let dir = dev.dir()?;
    let kind = parse_kind(&kind)?;
    dev.announce();
    let hint = lan_hint.as_deref().filter(|h| !h.is_empty());
    let r = sai_link::pair_with_qr_as(&id, &dir, &uri, &name, kind, hint)
        .map_err(|e| pair_err(e, false))?;
    Ok(PairAttempt::new(r))
}

fn store(dir: &Path) -> Result<PairingStore> {
    PairingStore::load(dir).map_err(|e| invalid(format!("reading pairings.json: {e}")))
}

fn find(store: &PairingStore, desktop_id: &str) -> Option<Pairing> {
    store
        .list()
        .iter()
        .find(|p| DesktopId::of(&p.public).0 == desktop_id)
        .cloned()
}

/// The paired desktops.
#[frb(sync)]
pub fn pairings(dev: Device) -> Result<Vec<PairingInfo>> {
    let s = store(&dev.dir()?)?;
    Ok(s.list().iter().map(info).collect())
}

/// Forget a desktop (this device only; the desktop keeps its entry until
/// its owner removes it). Forgetting an unknown id is not an error.
#[frb(sync)]
pub fn forget(dev: Device, desktop_id: String) -> Result<()> {
    let mut s = store(&dev.dir()?)?;
    if let Some(p) = find(&s, &desktop_id) {
        s.revoke(&p.public)
            .map_err(|e| invalid(format!("writing pairings.json: {e}")))?;
    }
    Ok(())
}

/// Connect to a paired desktop. `lan_hint` (`ip:port`) replaces the stored
/// LAN address for this link. Fails if the first attempt fails; after that
/// the link reconnects on its own and resumes subscriptions.
pub fn connect(dev: Device, desktop_id: String, lan_hint: Option<String>) -> Result<Link> {
    let id = dev.identity()?;
    let dir = dev.dir()?;
    let mut p = find(&store(&dir)?, &desktop_id)
        .ok_or_else(|| kinded("not_paired", format!("not paired with {desktop_id}")))?;
    if let Some(h) = lan_hint.filter(|h| !h.is_empty()) {
        p.lan_addr = Some(h);
    }
    dev.announce();
    let (public, known_as) = (p.public, p.name.clone());
    let client = LinkClient::connect_with(id, p).map_err(|e| {
        let kind = if e.kind() == io::ErrorKind::PermissionDenied {
            "not_paired"
        } else {
            "offline"
        };
        kinded(kind, e)
    })?;
    // Renamed since they were paired: remember it, to show while offline.
    let name = client.host_info().name;
    if !name.is_empty() && name != known_as {
        let saved = store(&dir).and_then(|mut s| Ok(s.update(&public, |p| p.name = name)?));
        if let Err(e) = saved {
            eprintln!("sai link: couldn't save the computer's new name: {e}");
        }
    }
    Ok(Link {
        client,
        subs: Arc::default(),
        next_sub: AtomicU64::new(0),
    })
}

/// `LinkClient::request`'s own failures are the link's state; anything
/// else is the desktop's answer.
fn request_err(e: String) -> anyhow::Error {
    let kind = match e.as_str() {
        NOT_PAIRED => "not_paired",
        "not connected" | "connection lost" | "client closed" => "offline",
        "timed out" => "timeout",
        _ => "failed",
    };
    kinded(kind, e)
}

/// One subscription per topic: (generation, receiver). Closing the
/// receiver ends the subscription.
type Subs = Arc<Mutex<HashMap<String, (u64, async_channel::Receiver<ClientEvent>)>>>;

/// A live link to one desktop. Closed by `close()`, or when Dart drops it
/// (that never blocks: see `Drop`).
#[frb(opaque)]
pub struct Link {
    client: LinkClient,
    subs: Subs,
    next_sub: AtomicU64,
}

impl Drop for Link {
    /// frb drops opaque handles synchronously on the Dart side (dispose,
    /// GC, isolate shutdown), so this must not wait for the I/O thread,
    /// which may be in the middle of a connect attempt.
    fn drop(&mut self) {
        self.client.close_nowait();
    }
}

fn parse_args(args_json: &str) -> Result<Value> {
    if args_json.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(args_json).map_err(|e| invalid(format!("args are not JSON: {e}")))
}

impl Link {
    /// Send `op` with `args_json` (empty: null) and wait up to `timeout_ms`
    /// for the answer, as JSON text.
    pub fn request(&self, op: String, args_json: String, timeout_ms: u32) -> Result<String> {
        let args = parse_args(&args_json)?;
        let t = Duration::from_millis(timeout_ms.into());
        let v = self.client.request(&op, args, t).map_err(request_err)?;
        Ok(v.to_string())
    }

    /// Subscribe to `topic`; the first event is a snapshot. Subscribing to
    /// a topic again replaces the earlier subscription.
    pub fn subscribe(
        &self,
        topic: String,
        args_json: String,
        sink: StreamSink<LinkEvent>,
    ) -> Result<()> {
        self.subscribe_with(topic, args_json, move |e| sink.add(e).is_ok())
    }

    /// `subscribe` delivering to `f`; `f` returning false stops delivery.
    #[frb(ignore)]
    pub(crate) fn subscribe_with(
        &self,
        topic: String,
        args_json: String,
        mut f: impl FnMut(LinkEvent) -> bool + Send + 'static,
    ) -> Result<()> {
        let args = parse_args(&args_json)?;
        let rx = self.client.subscribe(&topic, args);
        let generation = self.next_sub.fetch_add(1, Ordering::SeqCst);
        let old = lock(&self.subs).insert(topic.clone(), (generation, rx.clone()));
        if let Some((_, old)) = old {
            old.close();
        }
        let subs = self.subs.clone();
        std::thread::Builder::new()
            .name(format!("link-sub {topic}"))
            .spawn(move || {
                // Ends when the subscription is lost, `unsubscribe` (or a
                // newer subscription to the topic) closes the channel, or
                // `f` stops. Every end but the last says `Lost`, so the Dart
                // stream always hears it ended.
                loop {
                    let ev = match rx.recv_blocking() {
                        Ok(ClientEvent::Snapshot(v)) => LinkEvent::Snapshot(v.to_string()),
                        Ok(ClientEvent::Event(v)) => LinkEvent::Event(v.to_string()),
                        Ok(ClientEvent::Lost) | Err(_) => {
                            f(LinkEvent::Lost);
                            break;
                        }
                    };
                    if !f(ev) {
                        break;
                    }
                }
                // Closing our receiver makes the client unsubscribe on the
                // desktop.
                rx.close();
                let mut subs = lock(&subs);
                if subs.get(&topic).is_some_and(|(g, _)| *g == generation) {
                    subs.remove(&topic);
                }
            })?;
        Ok(())
    }

    /// End the subscription to `topic`, if any; its stream gets `Lost`.
    #[frb(sync)]
    pub fn unsubscribe(&self, topic: String) {
        if let Some((_, rx)) = lock(&self.subs).remove(&topic) {
            rx.close();
        }
    }

    /// Live subscriptions (tests).
    #[cfg(test)]
    pub(crate) fn sub_count(&self) -> usize {
        lock(&self.subs).len()
    }

    /// Connected right now (the link reconnects on its own while not).
    #[frb(sync)]
    pub fn is_connected(&self) -> bool {
        self.client.is_connected()
    }

    /// What the desktop said about itself on the latest connect (it may
    /// have been updated while the link was down).
    #[frb(sync)]
    pub fn host_info(&self) -> HostInfo {
        let h = self.client.host_info();
        HostInfo {
            name: h.name,
            app_version: h.app_version,
            features: h.features,
        }
    }

    /// `"lan"` or `"relay"`: the transport in use (or last used).
    #[frb(sync)]
    pub fn path(&self) -> String {
        match self.client.path() {
            sai_link::Path::Lan => "lan",
            sai_link::Path::Relay => "relay",
        }
        .into()
    }

    /// The desktop keeps refusing this device (it was removed there); the
    /// link stopped reconnecting.
    #[frb(sync)]
    pub fn is_refused(&self) -> bool {
        self.client.is_refused()
    }

    /// Start reconnecting again after a refusal.
    #[frb(sync)]
    pub fn retry(&self) {
        self.client.retry();
    }

    /// Disconnect for good; subscriptions get `Lost`.
    pub fn close(&self) {
        self.client.close();
    }
}

/// frb hands opaque handles to Dart across threads.
const _: () = {
    const fn send_sync<T: Send + Sync + 'static>() {}
    send_sync::<Link>();
    send_sync::<PairAttempt>();
};
