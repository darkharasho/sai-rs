//! The messages sai-rs sends chats around a restart. The agent reads them
//! as user messages; people see a small card instead.

use crate::transcript::Item;

/// How every version of [`NOTE`] starts (chat logs keep old ones). The
/// phone app matches the same text (`restartNote` in `transcript.dart`).
const START: &str = "sai-rs restarted (it was closed, updated or crashed)";

pub const NOTE: &str = "sai-rs restarted (it was closed, updated or crashed) while you were working, which stopped your last turn partway. Pick up where you left off: check what was already done (files, commands, git state) before redoing anything, then finish the task.";

/// [`NOTE`] for a chat that had paused for the restart.
pub const PLANNED: &str = "sai-rs restarted (it was closed, updated or crashed) as planned, after you paused for it. Carry on from where you stopped: start again anything in the background that the restart ended and you still need. If your work was already finished, just say so in a line.";

/// How every version of [`PAUSE`] starts (`restartPause` on the phone).
const PAUSE_START: &str = "sai-rs is about to restart, and the user wants";

/// Asks a working chat to pause because sai-rs is about to restart.
pub const PAUSE: &str = "sai-rs is about to restart, and the user wants working chats to pause first. Stop now: this comes before your task, and the restart is waiting for you. Don't finish the task first, don't take the next step, and don't start builds, tests, searches or agents. Don't wait for anything that's still running: the restart ends background tasks, so stop any that shouldn't be cut off. The only other tool calls to make are the few it takes to leave files and git in a state you can come back to. Then end your turn right away with a line on where you stopped and what's next. You'll get a message to carry on once sai-rs is back.";

/// Tells a chat that got [`PAUSE`] that there's no restart after all.
pub const CALLED_OFF: &str = "sai-rs isn't restarting after all: the user called it off. Carry on from where you stopped. If your work was already finished, just say so in a line.";

/// What the card for one of these messages says; `None` for any other.
pub fn label(item: &Item) -> Option<&'static str> {
    let Item::User(t) = item else { return None };
    says(t)
}

/// [`label`] for a message still waiting to be read or sent.
pub fn says(t: &str) -> Option<&'static str> {
    if is_pause(t) {
        Some("Asked to pause for a restart")
    } else if t == CALLED_OFF {
        Some("Restart called off")
    } else {
        t.starts_with(START).then_some(LABEL)
    }
}

pub fn is_pause(text: &str) -> bool {
    text.starts_with(PAUSE_START)
}

/// What the card says.
pub const LABEL: &str = "Resumed after a restart";

pub fn is_note(item: &Item) -> bool {
    matches!(item, Item::User(t) if t.starts_with(START))
}

/// Whether item `ix` is a note right after another. The note can go out
/// more than once before the agent does anything; one card stands for all.
pub fn is_repeat(items: &[Item], ix: usize) -> bool {
    ix > 0 && items.get(ix).is_some_and(is_note) && is_note(&items[ix - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_in_a_row_are_one_card() {
        let note = || Item::User(NOTE.into());
        let items = [
            Item::User("build it".into()),
            note(),
            note(),
            note(),
            Item::Assistant("Picking up.".into()),
            note(),
        ];
        let cards: Vec<usize> = (0..items.len())
            .filter(|&i| is_note(&items[i]) && !is_repeat(&items, i))
            .collect();
        assert_eq!(cards, [1, 5]);
        assert!(!is_repeat(&items, 0) && !is_repeat(&items, 9));
        for (text, says) in [
            (PLANNED, LABEL),
            (PAUSE, "Asked to pause for a restart"),
            (CALLED_OFF, "Restart called off"),
        ] {
            assert_eq!(label(&Item::User(text.into())), Some(says));
        }
        assert_eq!(label(&items[0]), None);
        assert!(PAUSE.starts_with(PAUSE_START));
        // Said by the user, about it: an ordinary message.
        assert!(!is_note(&Item::User(format!(
            "why does it say \"{NOTE}\"?"
        ))));
    }
}
