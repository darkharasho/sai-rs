//! sai link: machine identity, paired-device storage, Noise handshakes, the
//! encrypted channel, and the desktop server / device client on top. UI-free.

mod channel;
mod client;
mod device;
mod dial;
mod identity;
pub mod lan;
pub mod noise;
mod pairing;
mod pake;
pub mod proto;
pub mod relay;
mod server;
mod session;
#[cfg(test)]
mod testkit;
mod wire;
mod ws;

pub use channel::SecureChannel;
pub use client::{ClientEvent, LinkClient, NOT_PAIRED};
pub use dial::{Path, dial_any};
pub use identity::{DesktopId, Identity, Pairing, PairingStore, PeerKind};
pub use noise::{Paired, sas};
pub use pairing::{
    BAD_CODE, CANCEL_POLL, Confirm, ConfirmCancel, MODE_CODE, MODE_IK, MODE_QR, ModeWire,
    PairingOffer, QrOffer, REFUSAL, REFUSED_BUSY, REFUSED_NOT_PAIRED, REFUSED_SHUTTING_DOWN,
    normalize_code, pair_with_code, pair_with_code_as, pair_with_code_over, pair_with_code_over_as,
    pair_with_qr, pair_with_qr_as, pair_with_qr_over, pair_with_qr_over_as, parse_qr,
    set_app_version,
};
pub use pake::{Side, code, exchange};
pub use server::{
    DIR_IN_USE, EventSink, HANDSHAKE_DEADLINE, Host, HostInfo, LinkServer, MAX_PREAUTH,
    MAX_SESSIONS, PARK_TTL, PREAUTH_DEADLINE, PairingRequest, Peer, RESUME_BYTES, RESUME_EVENTS,
    ServerOptions, SubGuard,
};
pub use wire::{MemWire, Wire, mem_pair};

pub const DEFAULT_RELAY: &str = "wss://sai-assist-relay.project96.workers.dev";

/// Relay URL, overridable with `SAI_LINK_RELAY`.
pub fn relay_url() -> String {
    std::env::var("SAI_LINK_RELAY")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_RELAY.to_string())
}
