//! Per-chat view state: what a chat keeps while it's shown or parked
//! (its agent's side is a `ChatCore` in the project model), and the
//! messages held while its worktree is prepared.

use std::collections::{HashMap, HashSet};

use sai_chat::ProviderKind;

use crate::chat_core::{ChatLease, Handoff};

use super::comments::{Comment, Draft};

/// A canvas task the user ticked since the last message:
/// (canvas, task, state before, state now).
type CanvasUpdate = (String, String, bool, bool);

/// `Comment::sent_in` for comments that went with an injected message the
/// agent hasn't taken in yet (it isn't an item until then).
pub(super) const WITH_INJECTED: usize = usize::MAX;

/// What sending does while the agent works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BusySend {
    /// Send it after the turn.
    Queue,
    /// Into the running turn, read at the agent's next step (queues where
    /// the provider can't).
    Inject,
    /// Stop the turn and send it first.
    Interrupt,
}

impl BusySend {
    /// Per `chat.send_while_busy`; `alt` (ctrl/cmd-enter) is the most
    /// useful other one: interrupt, or inject when Enter interrupts.
    pub(super) fn for_setting(setting: &str, alt: bool) -> Self {
        match (setting, alt) {
            ("queue", false) => Self::Queue,
            ("interrupt", false) => Self::Interrupt,
            ("interrupt", true) => Self::Inject,
            (_, true) => Self::Interrupt,
            _ => Self::Inject,
        }
    }

    /// For the key hints: "queues", "injects", "interrupts".
    pub(super) fn verb(self, provider: ProviderKind) -> &'static str {
        match self {
            Self::Inject if provider.can_inject() => "injects",
            Self::Queue | Self::Inject => "queues",
            Self::Interrupt => "interrupts",
        }
    }
}

/// What a view keeps of one chat: unsent work and how it's drawn. The
/// shown chat's lives in `ChatView::chat`. A chat switched away from keeps
/// it in `ChatView::parked` while its agent is still working (the agent
/// keeps running and logging in the project model) or while it holds
/// unsent work (composer text, comments, canvas ticks). Otherwise it's
/// dropped: the log on disk has everything, and reopening resumes the
/// provider session.
pub(super) struct ChatState {
    pub(super) chat_id: String,
    /// Keeps the chat's core in the project model.
    pub(super) lease: ChatLease,
    /// Comments on the agent's output, pending or already sent.
    pub(super) comments: Vec<Comment>,
    /// Files and images to send with the next message.
    pub(super) attachments: Vec<sai_chat::attachments::Attachment>,
    /// Canvas tasks the user ticked since the last message.
    pub(super) canvas_updates: Vec<CanvasUpdate>,
    /// The comment being written, if any.
    pub(super) draft: Option<Draft>,
    /// The composer's text while the chat is out of view.
    pub(super) composer: String,
    pub(super) expanded: HashSet<usize>,
    /// Open activity runs, by their first item (apart from `expanded`,
    /// which is that same item's own output).
    pub(super) open_runs: HashSet<usize>,
    /// Options picked on pending questions: question id → per question.
    pub(super) picks: HashMap<String, Vec<Vec<usize>>>,
}

impl ChatState {
    pub(super) fn new(chat_id: String, lease: ChatLease) -> Self {
        Self {
            chat_id,
            lease,
            comments: Vec::new(),
            attachments: Vec::new(),
            canvas_updates: Vec::new(),
            draft: None,
            composer: String::new(),
            expanded: HashSet::new(),
            open_runs: HashSet::new(),
            picks: HashMap::new(),
        }
    }

    /// Holds work the user hasn't sent yet (worth keeping out of view).
    pub(super) fn has_unsent(&self) -> bool {
        !self.composer.trim().is_empty()
            || self.comments.iter().any(|c| c.sent_in.is_none())
            || !self.canvas_updates.is_empty()
            || self.draft.is_some()
    }

    /// An injected message the agent didn't take, as typed: its comments
    /// are pending again (they go with the next message).
    pub(super) fn uninject(&mut self, text: &str) -> String {
        let (sent, rest) = sai_chat::comments::split(text);
        if sent.is_empty() {
            return text.to_string();
        }
        self.unsend_injected_comments();
        rest.trim_start().to_string()
    }

    fn unsend_injected_comments(&mut self) {
        for c in &mut self.comments {
            if c.sent_in == Some(WITH_INJECTED) {
                c.sent_in = None;
            }
        }
    }

    /// Apply what the chat's core did: comments sent with an injected
    /// message point at it once it lands, or are pending again if it went
    /// back to being typed. Returns the messages for the composer.
    pub(super) fn absorb(&mut self, h: Handoff) -> Vec<String> {
        if let Some(at) = h.landed {
            for c in &mut self.comments {
                if c.sent_in == Some(WITH_INJECTED) {
                    c.sent_in = Some(at);
                }
            }
        }
        if h.comments_unsent {
            self.unsend_injected_comments();
        }
        h.unsent
    }

    /// Put messages that couldn't be sent back ahead of the composer text.
    pub(super) fn restore_unsent(&mut self, texts: Vec<String>) {
        // Attachment lines go back to being chips, sent comments to cards.
        let texts: Vec<String> = texts
            .into_iter()
            .map(|t| {
                let t = self.uninject(&t);
                let (text, atts) = sai_chat::attachments::split(&t);
                for a in atts {
                    if !self.attachments.iter().any(|b| b.path == a.path) {
                        self.attachments.push(a);
                    }
                }
                text
            })
            .filter(|t| !t.trim().is_empty())
            .collect();
        if texts.is_empty() {
            return;
        }
        let mut all = texts.join("\n\n");
        if !self.composer.trim().is_empty() {
            all.push_str("\n\n");
            all.push_str(&self.composer);
        }
        self.composer = all;
    }
}

/// Messages held per chat while its worktree is being created. A chat in
/// `pending` has a prepare in flight; there is never more than one. A
/// prepare that finished while the user was on another chat leaves its
/// messages in `ready`, sent when that chat is opened again.
#[derive(Default)]
pub(super) struct Held {
    pending: HashMap<String, Vec<String>>,
    ready: HashMap<String, Ready>,
}

/// Held messages whose worktree prepare is over.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Ready {
    pub(super) texts: Vec<String>,
    /// The worktree couldn't be made: send in the project folder without
    /// trying again.
    pub(super) failed: bool,
}

impl Held {
    pub(super) fn preparing(&self, chat_id: &str) -> bool {
        self.pending.contains_key(chat_id)
    }

    /// Hold `text` for `chat_id`. True when no prepare is in flight for it
    /// yet (the caller starts one). An empty text (send comments) after
    /// another adds nothing: the comments ride along with the first send.
    pub(super) fn hold(&mut self, chat_id: &str, text: String) -> bool {
        match self.pending.get_mut(chat_id) {
            Some(held) => {
                if !text.is_empty() || held.is_empty() {
                    held.push(text);
                }
                false
            }
            None => {
                self.pending.insert(chat_id.to_string(), vec![text]);
                true
            }
        }
    }

    /// The prepare for `chat_id` finished: its held messages, in order.
    pub(super) fn finish(&mut self, chat_id: &str) -> Vec<String> {
        self.pending.remove(chat_id).unwrap_or_default()
    }

    /// The prepare finished while the user was elsewhere: keep its
    /// messages for when the chat is opened again. False if there were none.
    pub(super) fn finish_away(&mut self, chat_id: &str, failed: bool) -> bool {
        let texts = self.finish(chat_id);
        if texts.is_empty() {
            return false;
        }
        let r = self.ready.entry(chat_id.to_string()).or_default();
        r.texts.extend(texts);
        r.failed |= failed;
        true
    }

    /// Messages waiting for `chat_id` to be opened (each handed out once).
    pub(super) fn take_ready(&mut self, chat_id: &str) -> Option<Ready> {
        self.ready.remove(chat_id)
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    fn chat() -> ChatState {
        ChatState::new("c".into(), ChatLease::new(Rc::default()))
    }

    #[test]
    fn held_messages_start_one_prepare_and_keep_order() {
        let mut h = Held::default();
        assert!(!h.preparing("a"));
        assert!(
            h.hold("a", "one".into()),
            "first message starts the prepare"
        );
        assert!(h.preparing("a"));
        // Away and back (or a second send path): no second prepare.
        assert!(!h.hold("a", "two".into()));
        assert!(h.hold("b", "other".into()), "other chats are independent");
        assert!(!h.hold("a", "three".into()));
        assert_eq!(h.finish("a"), ["one", "two", "three"]);
        assert!(!h.preparing("a"));
        assert!(h.preparing("b"));
        assert!(h.finish("a").is_empty());
    }

    #[test]
    fn held_send_comments_never_replaces_messages() {
        let mut h = Held::default();
        h.hold("a", "msg".into());
        assert!(!h.hold("a", String::new()));
        assert_eq!(h.finish("a"), ["msg"], "comments ride along with msg");
        h.hold("a", String::new());
        h.hold("a", "later".into());
        assert_eq!(h.finish("a"), ["", "later"]);
    }

    #[test]
    fn held_messages_wait_for_reopen_when_user_switched_away() {
        let mut h = Held::default();
        h.hold("a", "one".into());
        h.hold("a", "two".into());
        assert!(h.finish_away("a", false), "kept, not dropped");
        assert!(!h.preparing("a"));
        assert!(h.take_ready("b").is_none());
        assert_eq!(
            h.take_ready("a"),
            Some(Ready {
                texts: vec!["one".into(), "two".into()],
                failed: false,
            })
        );
        assert!(h.take_ready("a").is_none(), "sent exactly once");
    }

    #[test]
    fn held_messages_after_failure_are_ready_and_marked() {
        let mut h = Held::default();
        assert!(!h.finish_away("a", true), "nothing held, nothing kept");
        h.hold("a", "one".into());
        assert!(h.finish_away("a", true));
        let r = h.take_ready("a").unwrap();
        assert_eq!(r.texts, ["one"]);
        assert!(r.failed);
    }

    #[test]
    fn unsent_work_is_per_chat() {
        let mut c = chat();
        assert!(!c.has_unsent());
        c.composer = "  ".into();
        assert!(!c.has_unsent(), "whitespace isn't work");
        c.canvas_updates.push(("c".into(), "t".into(), false, true));
        assert!(c.has_unsent());
        c.canvas_updates.clear();
        c.restore_unsent(vec![String::new(), "msg".into()]);
        assert_eq!(c.composer, "msg");
        assert!(c.has_unsent());
    }

    /// Comments sent with an injected message point at it once it lands.
    #[test]
    fn injected_comments_follow_their_message() {
        let mut c = chat();
        c.comments
            .push(Comment::sent("q", "c", Some(WITH_INJECTED)));
        let unsent = c.absorb(Handoff {
            landed: Some(4),
            ..Handoff::default()
        });
        assert!(unsent.is_empty());
        assert_eq!(c.comments[0].sent_in, Some(4));
    }

    /// A refused or lost injected message: its comments are pending again
    /// and its text goes back to the composer, ahead of what's typed.
    #[test]
    fn unsent_injected_messages_come_back_as_typed() {
        let mut c = chat();
        c.comments
            .push(Comment::sent("q", "c", Some(WITH_INJECTED)));
        c.composer = "typed".into();
        let text = sai_chat::comments::compose(
            &[sai_chat::comments::Sent {
                quote: "q".into(),
                text: "c".into(),
            }],
            "also this",
        );
        let unsent = c.absorb(Handoff {
            unsent: vec![text, "later".into()],
            ..Handoff::default()
        });
        c.restore_unsent(unsent);
        assert_eq!(c.composer, "also this\n\nlater\n\ntyped");
        assert_eq!(c.comments[0].sent_in, None);
        assert!(c.has_unsent());
    }

    #[test]
    fn enter_and_ctrl_enter_while_busy() {
        use BusySend::*;
        let f = BusySend::for_setting;
        assert_eq!((f("queue", false), f("queue", true)), (Queue, Interrupt));
        assert_eq!((f("inject", false), f("inject", true)), (Inject, Interrupt));
        assert_eq!(
            (f("interrupt", false), f("interrupt", true)),
            (Interrupt, Inject)
        );
        assert_eq!(Inject.verb(ProviderKind::Claude), "injects");
        assert_eq!(Inject.verb(ProviderKind::Codex), "injects");
        assert_eq!(Inject.verb(ProviderKind::Antigravity), "queues");
    }
}
