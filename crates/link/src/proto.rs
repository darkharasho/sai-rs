//! Link protocol v1 messages. See docs/link-protocol.md, which is normative.
//!
//! Every application message after the handshake is one JSON object tagged
//! with `t`. Unknown fields are ignored (serde's default) and an unknown `t`
//! parses as [`Msg::Unknown`], so either side can add to v1 without breaking
//! the other.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The protocol version this build speaks.
pub const VERSION: u32 = 1;
/// The oldest version this build still serves.
pub const MIN_VERSION: u32 = 0;

/// One protocol message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Msg {
    /// First message each way after the handshake.
    Hello {
        version: u32,
        min_version: u32,
        name: String,
        os: String,
        app_version: String,
        #[serde(default)]
        features: Vec<String>,
        /// `phone`, `tablet` or `desktop`; sent by a device when pairing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
    },
    /// The device user tapped **Matches** on the short authentication string.
    PairConfirm,
    /// Request from either side; answered by one `Res` with the same `id`.
    Req {
        id: u64,
        op: String,
        #[serde(default)]
        args: Value,
    },
    Res {
        id: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Subscribe to a topic. The first `Ev` has `snapshot: true`.
    Sub {
        id: u64,
        topic: String,
        #[serde(default)]
        since: Option<u64>,
        #[serde(default)]
        args: Value,
    },
    Ev {
        sub: u64,
        seq: u64,
        #[serde(default)]
        snapshot: bool,
        data: Value,
    },
    Unsub {
        sub: u64,
    },
    /// Any `t` this build doesn't know.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionError {
    /// The desktop's newest version is older than the app's minimum.
    DesktopTooOld,
    /// The app's newest version is older than the desktop's minimum.
    AppTooOld,
}

impl std::fmt::Display for VersionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            VersionError::DesktopTooOld => "the desktop app is too old for this phone app",
            VersionError::AppTooOld => "the phone app is too old for this desktop app",
        })
    }
}

impl std::error::Error for VersionError {}

/// Pick the version both sides speak. Each side is `(version, min_version)`:
/// the newest it speaks and the oldest it still serves. `ours` is the
/// desktop, `theirs` the app. Returns the highest common version.
pub fn negotiate(ours: (u32, u32), theirs: (u32, u32)) -> Result<u32, VersionError> {
    if ours.0 < theirs.1 {
        Err(VersionError::DesktopTooOld)
    } else if theirs.0 < ours.1 {
        Err(VersionError::AppTooOld)
    } else {
        Ok(ours.0.min(theirs.0))
    }
}

/// Request ops.
pub mod ops {
    pub const WORKSPACES_LIST: &str = "workspaces.list";
    pub const PROJECT_OPEN: &str = "project.open";
    pub const CHAT_NEW: &str = "chat.new";
    pub const CHAT_SEND: &str = "chat.send";
    pub const CHAT_QUEUE: &str = "chat.queue";
    pub const CHAT_UNQUEUE: &str = "chat.unqueue";
    pub const CHAT_INJECT: &str = "chat.inject";
    pub const CHAT_INTERRUPT: &str = "chat.interrupt";
    pub const CHAT_RESPOND: &str = "chat.respond";
    pub const CHAT_ANSWER: &str = "chat.answer";
    pub const CHAT_SET_MODE: &str = "chat.set_mode";
    pub const CHAT_PAGE: &str = "chat.page";
    pub const FS_LIST: &str = "fs.list";
    pub const BUFFER_SPANS: &str = "buffer.spans";
    pub const CANVAS_LIST: &str = "canvas.list";
    pub const CANVAS_TOGGLE: &str = "canvas.toggle";
    pub const CHAT_UPLOAD: &str = "chat.upload";
    pub const CHAT_ATTACHMENT: &str = "chat.attachment";
    pub const TERM_LIST: &str = "term.list";
    pub const TERM_CREATE: &str = "term.create";
    pub const TERM_INPUT: &str = "term.input";
    pub const TERM_RESIZE: &str = "term.resize";
    pub const TERM_CLOSE: &str = "term.close";
    pub const BUFFER_EDIT: &str = "buffer.edit";
    pub const BUFFER_SAVE: &str = "buffer.save";
    pub const GIT_DIFF: &str = "git.diff";
    pub const GIT_STAGE: &str = "git.stage";
    pub const GIT_UNSTAGE: &str = "git.unstage";
    pub const GIT_COMMIT: &str = "git.commit";
    pub const GIT_BRANCHES: &str = "git.branches";
    pub const GIT_SWITCH: &str = "git.switch";
    pub const GIT_PULL: &str = "git.pull";
    pub const GIT_PUSH: &str = "git.push";
    pub const BUFFER_REVERT: &str = "buffer.revert";
    pub const PUSH_ENABLE: &str = "push.enable";
    pub const PUSH_DISABLE: &str = "push.disable";
    pub const PUSH_STATE: &str = "push.state";
    /// What this desktop is (OS, hardware, providers, projects) for agents
    /// on paired desktops choosing where to run work.
    pub const PEER_INFO: &str = "peer.info";
    /// Install the newest release and restart, asked by a paired desktop.
    pub const PEER_UPDATE: &str = "peer.update";
    pub const AGENT_START: &str = "agent.start";
    pub const AGENT_READ: &str = "agent.read";
    pub const AGENT_DIFF: &str = "agent.diff";
    pub const AGENT_BUNDLE: &str = "agent.bundle";
}

/// Subscription topics. `project/<root>`, `chat/<id>`,
/// `buffer/<root>/<path>`, `canvas/<root>/<name>`, `term/<id>`,
/// `git/<root>` and `search/<root>` are prefixes.
pub mod topics {
    pub const WORKSPACES: &str = "workspaces";
    pub const NOTIFY: &str = "notify";
    pub const PROJECT_PREFIX: &str = "project/";
    pub const CHAT_PREFIX: &str = "chat/";
    pub const BUFFER_PREFIX: &str = "buffer/";
    pub const CANVAS_PREFIX: &str = "canvas/";
    pub const TERM_PREFIX: &str = "term/";
    pub const GIT_PREFIX: &str = "git/";
    pub const SEARCH_PREFIX: &str = "search/";

    pub fn project(root: &str) -> String {
        format!("{PROJECT_PREFIX}{root}")
    }

    pub fn chat(id: &str) -> String {
        format!("{CHAT_PREFIX}{id}")
    }

    /// `file` is the file's absolute path: the project root, `/`, and
    /// its path inside the project.
    pub fn buffer(file: &str) -> String {
        format!("{BUFFER_PREFIX}{file}")
    }

    pub fn canvas(root: &str, name: &str) -> String {
        format!("{CANVAS_PREFIX}{root}/{name}")
    }

    pub fn term(id: &str) -> String {
        format!("{TERM_PREFIX}{id}")
    }

    pub fn git(root: &str) -> String {
        format!("{GIT_PREFIX}{root}")
    }

    pub fn search(root: &str) -> String {
        format!("{SEARCH_PREFIX}{root}")
    }
}

/// Names for `Hello.features`.
pub mod features {
    pub const CHAT: &str = "chat";
    pub const WORKSPACES: &str = "workspaces";
    pub const NOTIFY: &str = "notify";
    pub const FILES: &str = "files";
    pub const BUFFER: &str = "buffer";
    pub const CANVAS: &str = "canvas";
    /// The desktop serves `chat.unqueue`.
    pub const CHAT_UNQUEUE: &str = "chat_unqueue";
    /// The desktop serves `chat.upload` and `chat.attachment`.
    pub const ATTACHMENTS: &str = "attachments";
    /// The desktop serves the `term.*` ops and `term/<id>` topics.
    pub const TERM: &str = "term";
    /// The desktop serves `buffer.edit` and `buffer.save`.
    pub const BUFFER_EDIT: &str = "buffer_edit";
    /// The desktop serves the `git.*` ops and `git/<root>` topics.
    pub const GIT: &str = "git";
    /// The desktop serves `search/<root>` topics.
    pub const SEARCH: &str = "search";
    /// The desktop serves `buffer.revert`.
    pub const BUFFER_REVERT: &str = "buffer_revert";
    /// The desktop serves `push.enable`, `push.disable` and `push.state`,
    /// and sends notifications through the relay while the device is away.
    pub const PUSH: &str = "push";
    /// The desktop serves `peer.info` and the `agent.*` ops: agents on
    /// paired desktops may start chats here (when its owner allows).
    pub const AGENTS: &str = "agents";
    /// `agent.start` clones a project it doesn't have (`clone_url`), and
    /// `agent.read` reports `preparing` and `error`.
    pub const AGENT_CLONE: &str = "agent_clone";
    /// `agent.start` takes a `base` commit (with a bundle of commits the
    /// desktop may lack), and the desktop serves `agent.bundle`.
    pub const AGENT_BUNDLE: &str = "agent_bundle";
    /// The desktop serves `peer.update` (a copy that can't update itself,
    /// like a Flatpak, leaves this out).
    pub const PEER_UPDATE: &str = "peer_update";
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn fixtures_roundtrip() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/v1");
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap() {
            let path = e.unwrap().path();
            if !path.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let want: Value = serde_json::from_str(&text).unwrap();
            let msg: Msg = serde_json::from_str(&text).unwrap();
            assert!(!matches!(msg, Msg::Unknown), "{path:?}");
            assert_eq!(serde_json::to_value(&msg).unwrap(), want, "{path:?}");
            n += 1;
        }
        assert!(n >= 8, "fixtures missing: {n}");
    }

    #[test]
    fn chat_fixtures_decode_as_chat_types() {
        use sai_chat::{ChatEvent, Item};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/v1");
        let read = |n: &str| -> Value {
            let m: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.join(n)).unwrap()).unwrap();
            m["data"].clone()
        };
        let ev = read("chat_events.json");
        let events: Vec<ChatEvent> = serde_json::from_value(ev["events"].clone()).unwrap();
        assert_eq!(events.len(), 5);
        let snap = read("chat_snapshot.json");
        let items: Vec<Item> = serde_json::from_value(snap["items"].clone()).unwrap();
        assert_eq!(items.len(), 8);
        let header: sai_chat::log::Header = serde_json::from_value(snap["header"].clone()).unwrap();
        assert_eq!(header.origin.as_deref(), Some("Pixel 9"));
    }

    #[test]
    fn plaintext_frame_fixtures() {
        use crate::pairing::*;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/v1/frames/plaintext.json");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let hex = |k: &str| v[k].as_str().unwrap().to_string();
        let enc = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex("mode_qr"), enc(&[MODE_QR]));
        assert_eq!(
            hex("refusal_not_paired"),
            enc(&[REFUSAL, REFUSED_NOT_PAIRED])
        );
        assert_eq!(hex("refusal_busy"), enc(&[REFUSAL, REFUSED_BUSY]));
        assert_eq!(
            hex("refusal_shutting_down"),
            enc(&[REFUSAL, REFUSED_SHUTTING_DOWN])
        );
    }

    #[test]
    fn unknown_fields_and_types_are_ignored() {
        let m: Msg = serde_json::from_str(r#"{"t":"res","id":1,"ok":true,"zzz":1}"#).unwrap();
        assert!(matches!(
            m,
            Msg::Res {
                id: 1,
                ok: true,
                ..
            }
        ));
        let m: Msg = serde_json::from_str(r#"{"t":"future","x":[1]}"#).unwrap();
        assert!(matches!(m, Msg::Unknown));
    }

    #[test]
    fn negotiate_picks_highest_common() {
        assert_eq!(negotiate((1, 0), (2, 1)), Ok(1));
        assert_eq!(negotiate((1, 1), (3, 2)), Err(VersionError::DesktopTooOld));
        assert_eq!(negotiate((3, 2), (1, 1)), Err(VersionError::AppTooOld));
    }
}
