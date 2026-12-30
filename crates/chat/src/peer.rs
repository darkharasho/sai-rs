//! Messages between chats on paired computers. The agents read them as
//! user messages; people see which computer is talking instead of "You".
//! The phone app parses the same texts (`PeerMessage` in `transcript.dart`).

/// How what sai-rs says about a job on another computer names it.
const CHAT_ON: &str = "he chat on ";
const NOTE: &str = "[sai-rs] ";
const FROM: &str = "[sai-rs] From the agent on ";

/// `text` as an agent on `machine` sent it to a chat here.
pub fn from_agent(machine: &str, text: &str) -> String {
    format!("{FROM}{machine}:\n\n{text}")
}

/// A message another computer sent, as people see it.
#[derive(Debug, PartialEq, Eq)]
pub struct Message<'a> {
    pub machine: &'a str,
    /// What it is, in a word or two.
    pub says: &'static str,
    /// What it carries, without the parts only the agent needs.
    pub body: &'a str,
}

/// The message in `text`; `None` when the user wrote it.
pub fn parse(text: &str) -> Option<Message<'_>> {
    if let Some(rest) = text.strip_prefix(FROM) {
        let (machine, body) = rest.split_once(":\n\n")?;
        return Some(Message {
            machine,
            says: "Request",
            body,
        });
    }
    let (how, rest) = text.strip_prefix(NOTE)?.split_once(CHAT_ON)?;
    let (machine, rest) = rest.split_once(" (chat_id ")?;
    let (_, rest) = rest.split_once(')')?;
    let rest = rest.trim_start();
    let after = |mark: &str| rest.split_once(mark).map_or("", |(_, b)| b);
    let (says, body) = if how != "T" {
        ("Stopped", "")
    } else if rest.starts_with("finished its turn") {
        ("Finished", after("Its report:\n\n"))
    } else if rest.starts_with("was cut off") {
        ("Cut off by a restart", after("The last it said:\n\n"))
    } else if rest.starts_with("is waiting for its owner") {
        let what = after(": ");
        (
            "Waiting for you there",
            what.rsplit_once(". They answer it on")
                .map_or(what, |(w, _)| w),
        )
    } else if rest.starts_with("couldn't start") {
        ("Couldn't start", after(": "))
    } else if rest.starts_with("is gone") {
        ("Gone", after(": "))
    } else {
        return None;
    };
    // How to follow up is for the agent.
    let body = body
        .rsplit_once("\nFollow up with peer_chat_send {")
        .map_or(body, |(b, _)| b);
    Some(Message {
        machine,
        says,
        body: body.trim(),
    })
}

/// What `text` says, without who sent it.
pub fn body(text: &str) -> &str {
    parse(text).map_or(text, |m| m.body)
}

/// Lines and characters of a message shown until it's opened.
const LINES: usize = 12;
const CHARS: usize = 1000;

/// The start of a long message; `None` when it's short enough to show whole.
pub fn preview(body: &str) -> Option<String> {
    let mut end = body
        .char_indices()
        .nth(CHARS)
        .map_or(body.len(), |(i, _)| i);
    if let Some((i, _)) = body.match_indices('\n').nth(LINES - 1) {
        end = end.min(i);
    }
    (end < body.len()).then(|| format!("{}…", body[..end].trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_names_its_sender() {
        let t = from_agent("studio: Mac mini", "build it:\n\nall of it");
        let m = parse(&t).unwrap();
        assert_eq!(m.machine, "studio: Mac mini");
        assert_eq!((m.says, m.body), ("Request", "build it:\n\nall of it"));
        assert_eq!(body(&t), "build it:\n\nall of it");
    }

    #[test]
    fn job_news_says_what_happened() {
        for (text, says, body) in [
            (
                "[sai-rs] The chat on venus (chat_id c1) couldn't start: no: git",
                "Couldn't start",
                "no: git",
            ),
            (
                "[sai-rs] The chat on venus (chat_id c1) is gone: unknown chat.",
                "Gone",
                "unknown chat.",
            ),
            (
                "[sai-rs] The user stopped the chat on venus (chat_id c1). No result is coming.",
                "Stopped",
                "",
            ),
        ] {
            let m = parse(text).unwrap();
            assert_eq!((m.machine, m.says, m.body), ("venus", says, body));
        }
    }

    #[test]
    fn what_the_user_wrote_is_not_a_peers() {
        for t in ["hi", "why \"[sai-rs] The chat on x\"?", "[sai-rs] is neat"] {
            assert_eq!(parse(t), None);
            assert_eq!(body(t), t);
        }
    }

    #[test]
    fn long_messages_have_a_preview() {
        assert_eq!(preview("short\ntext"), None);
        let long = "é\n".repeat(40);
        assert_eq!(preview(&long).unwrap().lines().count(), LINES);
        assert_eq!(
            preview(&"é".repeat(2000)).unwrap().chars().count(),
            CHARS + 1
        );
    }
}
