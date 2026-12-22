//! sai link: machine identity and paired-device storage. UI-free.

mod identity;

pub use identity::{DesktopId, Identity, Pairing, PairingStore, PeerKind};

pub const DEFAULT_RELAY: &str = "wss://sai-assist-relay.project96.workers.dev";

/// Relay URL, overridable with `SAI_LINK_RELAY`.
pub fn relay_url() -> String {
    std::env::var("SAI_LINK_RELAY")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_RELAY.to_string())
}
