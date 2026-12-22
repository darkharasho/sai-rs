//! Remote assist: lets an agent in sai-rs work on a friend's computer, with
//! the friend's consent, over a relay (see
//! `docs/superpowers/specs/2026-12-21-remote-assist-design.md`).
//!
//! - [`proto`]: the JSON frames both sides speak.
//! - [`exec`]: what the helper runs on the friend's computer.
//! - [`helper`]: the friend's side, driven by a UI through events.
//! - [`tech`]: the agent's side, one process-global session.
//!
//! Everything here blocks and uses plain threads; no UI code, no async runtime.

pub mod exec;
pub mod helper;
mod net;
pub mod proto;
pub mod tech;

/// The relay both sides connect out to.
pub const DEFAULT_RELAY: &str = "wss://sai-assist-relay.project96.workers.dev";

/// Env var that overrides [`DEFAULT_RELAY`] (tests, self-hosting).
pub const RELAY_ENV: &str = "SAI_REMOTE_RELAY";

/// The relay to use: `SAI_REMOTE_RELAY` if set, else [`DEFAULT_RELAY`].
pub fn relay_url() -> String {
    match std::env::var(RELAY_ENV) {
        Ok(v) if !v.trim().is_empty() => v.trim().trim_end_matches('/').to_string(),
        _ => DEFAULT_RELAY.to_string(),
    }
}

/// Turn what a person typed ("482 913-557") into the 9-digit code.
pub fn normalize_code(input: &str) -> Option<String> {
    let code: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '.' | '_'))
        .collect();
    (code.len() == 9 && code.bytes().all(|b| b.is_ascii_digit())).then_some(code)
}

/// "482913557" as "482 913 557", for reading aloud.
pub fn display_code(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    chars
        .chunks(3)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        assert_eq!(normalize_code("482 913 557").as_deref(), Some("482913557"));
        assert_eq!(
            normalize_code(" 482-913-557\n").as_deref(),
            Some("482913557")
        );
        assert_eq!(normalize_code("48291355"), None);
        assert_eq!(normalize_code("4829135571"), None);
        assert_eq!(normalize_code("48291355a"), None);
        assert_eq!(display_code("482913557"), "482 913 557");
    }
}
