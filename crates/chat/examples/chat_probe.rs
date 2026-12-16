//! Drive a real provider from the terminal and print the events:
//! `cargo run -p sai-chat --example chat_probe -- claude "say hi" [--allow]`
use sai_chat::{ApprovalMode, ChatEvent, ProviderKind, StartOptions, providers};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let kind = ProviderKind::from_id(&args[0]).expect("claude | codex | antigravity");
    let prompt = args[1].clone();
    let allow = args.iter().any(|a| a == "--allow");
    let (tx, rx) = async_channel::unbounded();
    let opts = StartOptions {
        cwd: std::env::current_dir().unwrap(),
        resume: None,
        model: std::env::var("MODEL").ok(),
        approvals: ApprovalMode::Ask,
        extra_args: vec![],
        extra_dirs: vec![],
        env: Vec::new(),
    };
    let mut session = providers::start(kind, opts, tx).expect("start");
    session.send(&prompt).unwrap();
    while let Ok(ev) = rx.recv_blocking() {
        match &ev {
            ChatEvent::TextDelta { .. } | ChatEvent::ThinkingDelta { .. } => {}
            other => println!("{}", serde_json::to_string(other).unwrap()),
        }
        if let ChatEvent::Approval { id, .. } = &ev {
            session.respond(id, allow).unwrap();
        }
        if matches!(ev, ChatEvent::TurnDone { .. } | ChatEvent::Exited { .. }) {
            break;
        }
    }
}
