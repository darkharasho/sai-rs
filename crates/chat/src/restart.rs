//! The message a chat gets when sai-rs restarted while it was working. The
//! agent reads it as a user message; people see a small card instead.

use crate::transcript::Item;

/// How every version of [`NOTE`] starts (chat logs keep old ones). The
/// phone app matches the same text (`restartNote` in `transcript.dart`).
const START: &str = "sai-rs restarted (it was closed, updated or crashed)";

pub const NOTE: &str = "sai-rs restarted (it was closed, updated or crashed) while you were working, which stopped your last turn partway. Pick up where you left off: check what was already done (files, commands, git state) before redoing anything, then finish the task.";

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
        // Said by the user, about it: an ordinary message.
        assert!(!is_note(&Item::User(format!(
            "why does it say \"{NOTE}\"?"
        ))));
    }
}
