//! sai link: machine identity, paired-device storage, Noise handshakes and
//! the encrypted channel. UI-free.

mod channel;
mod dial;
mod identity;
pub mod lan;
pub mod noise;
mod pake;
pub mod proto;
pub mod relay;
mod wire;
mod ws;

pub use channel::SecureChannel;
pub use dial::{Path, dial_any};
pub use identity::{DesktopId, Identity, Pairing, PairingStore, PeerKind};
pub use noise::{Paired, sas};
pub use pake::{Side, code, exchange};
pub use wire::{MemWire, Wire, mem_pair};

pub const DEFAULT_RELAY: &str = "wss://sai-assist-relay.project96.workers.dev";

/// Relay URL, overridable with `SAI_LINK_RELAY`.
pub fn relay_url() -> String {
    std::env::var("SAI_LINK_RELAY")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_RELAY.to_string())
}
