//! Comments on the agent's output, and the one-line summary for a run of
//! tool calls. Comments travel as plain text at the top of the next user
//! message, so every provider understands them and the chat log keeps them.

use crate::transcript::Item;

const HEADER: &str = "Comments on your previous reply:";
const SEP: &str = "\n\n---\n\n";
/// Longest quote sent back with a comment.
const QUOTE_MAX: usize = 600;

/// A comment as sent: the passage it's about and what the user said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub quote: String,
    pub text: String,
}

/// Build the user message carrying `comments` ahead of `message` (which
/// may be empty: comments can go on their own).
pub fn compose(comments: &[Sent], message: &str) -> String {
    if comments.is_empty() {
        return message.to_string();
    }
    let mut out = String::from(HEADER);
    for c in comments {
        out.push_str("\n\n");
        let mut quote: String = c.quote.trim().chars().take(QUOTE_MAX).collect();
        if c.quote.trim().chars().count() > QUOTE_MAX {
            quote.push('…');
        }
        for line in quote.lines() {
            out.push_str("> ");
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(c.text.trim());
    }
    let message = message.trim();
    if !message.is_empty() {
        out.push_str(SEP);
        out.push_str(message);
    }
    out
}

/// Undo [`compose`] for display: the comments and the rest of the message.
pub fn split(user_text: &str) -> (Vec<Sent>, &str) {
    let Some(body) = user_text.strip_prefix(HEADER) else {
        return (Vec::new(), user_text);
    };
    let (body, message) = match body.find(SEP) {
        Some(i) => (&body[..i], &body[i + SEP.len()..]),
        None => (body, ""),
    };
    let mut out: Vec<Sent> = Vec::new();
    let mut in_quote = false;
    for line in body.lines() {
        if let Some(q) = line
            .strip_prefix("> ")
            .or_else(|| (line == ">").then_some(""))
        {
            if !in_quote {
                out.push(Sent {
                    quote: String::new(),
                    text: String::new(),
                });
                in_quote = true;
            }
            let c = out.last_mut().expect("pushed above");
            if !c.quote.is_empty() {
                c.quote.push('\n');
            }
            c.quote.push_str(q);
        } else if let Some(c) = out.last_mut() {
            in_quote = false;
            if line.is_empty() && c.text.is_empty() {
                continue;
            }
            if !c.text.is_empty() {
                c.text.push('\n');
            }
            c.text.push_str(line);
        }
    }
    for c in &mut out {
        c.text = c.text.trim().to_string();
    }
    (out, message)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Read,
    Search,
    Command,
    Edit,
    Web,
    Agent,
    Other,
}

fn kind(tool: &str) -> Kind {
    let n = tool.rsplit("__").next().unwrap_or(tool).to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    if has(&["edit", "write", "patch", "file_change", "replace", "create"]) {
        Kind::Edit
    } else if has(&["read", "view", "cat"]) {
        Kind::Read
    } else if has(&["glob", "grep", "search", "find", "list", "ls"]) && !has(&["web"]) {
        Kind::Search
    } else if has(&["bash", "shell", "command", "exec", "run", "terminal"]) {
        Kind::Command
    } else if has(&["web", "fetch", "browse", "url"]) {
        Kind::Web
    } else if has(&["task", "agent"]) {
        Kind::Agent
    } else {
        Kind::Other
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// "Thought 2 times, read 3 files, ran 1 command" for a run of thinking
/// and tool items.
pub fn activity_summary(items: &[Item]) -> String {
    let mut thought = 0;
    let mut counts = [0usize; 7];
    let order = [
        Kind::Read,
        Kind::Search,
        Kind::Command,
        Kind::Edit,
        Kind::Web,
        Kind::Agent,
        Kind::Other,
    ];
    for item in items {
        match item {
            Item::Thinking(t) if !t.trim().is_empty() => thought += 1,
            Item::Tool { name, .. } => {
                let k = kind(name);
                counts[order
                    .iter()
                    .position(|o| *o == k)
                    .expect("all kinds listed")] += 1;
            }
            _ => {}
        }
    }
    let mut parts = Vec::new();
    match thought {
        0 => {}
        1 => parts.push("thought".to_string()),
        n => parts.push(format!("thought {n} times")),
    }
    for (k, n) in order.iter().zip(counts) {
        if n == 0 {
            continue;
        }
        parts.push(match k {
            Kind::Read => format!("read {}", plural(n, "file", "files")),
            Kind::Search => format!("ran {}", plural(n, "search", "searches")),
            Kind::Command => format!("ran {}", plural(n, "command", "commands")),
            Kind::Edit => format!("made {}", plural(n, "edit", "edits")),
            Kind::Web => format!("made {}", plural(n, "web request", "web requests")),
            Kind::Agent => format!("started {}", plural(n, "agent", "agents")),
            Kind::Other => format!("used {}", plural(n, "tool", "tools")),
        });
    }
    let mut s = parts.join(", ");
    if let Some(first) = s.get(0..1) {
        s = first.to_uppercase() + &s[1..];
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::ToolStatus;

    fn tool(name: &str) -> Item {
        Item::Tool {
            id: "x".into(),
            name: name.into(),
            input: serde_json::Value::Null,
            output: String::new(),
            status: ToolStatus::Done,
        }
    }

    #[test]
    fn round_trip() {
        let comments = vec![
            Sent {
                quote: "Use a rope.\nIt's fast.".into(),
                text: "Why not a gap buffer?".into(),
            },
            Sent {
                quote: "- step two".into(),
                text: "Skip this\nfor now".into(),
            },
        ];
        let msg = compose(&comments, "Also, rename the crate.");
        assert!(msg.starts_with(HEADER));
        let (back, rest) = split(&msg);
        assert_eq!(back, comments);
        assert_eq!(rest, "Also, rename the crate.");
    }

    #[test]
    fn comments_alone_and_plain_messages() {
        let comments = vec![Sent {
            quote: "x".into(),
            text: "y".into(),
        }];
        let msg = compose(&comments, "  ");
        let (back, rest) = split(&msg);
        assert_eq!(back, comments);
        assert_eq!(rest, "");
        assert_eq!(split("hello"), (Vec::new(), "hello"));
        assert_eq!(compose(&[], "hello"), "hello");
    }

    #[test]
    fn summary() {
        let items = vec![
            Item::Thinking("hmm".into()),
            tool("Read"),
            tool("Read"),
            tool("Grep"),
            tool("Bash"),
            Item::Thinking("again".into()),
            tool("Edit"),
            tool("mcp__sai-rs__render_html"),
        ];
        assert_eq!(
            activity_summary(&items),
            "Thought 2 times, read 2 files, ran 1 search, ran 1 command, made 1 edit, used 1 tool"
        );
        assert_eq!(activity_summary(&[tool("shell")]), "Ran 1 command");
    }
}
