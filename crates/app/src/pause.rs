//! A restart (or quit) that lets working chats stop first. Each is asked to
//! pause at a safe point (`sai_chat::restart::PAUSE`) and its queued
//! messages wait. Once every turn is over sai-rs goes, and the next start
//! tells the chats to carry on (`resume`). Until then the user can go ahead
//! at once, or call it off, which tells the chats to carry on now.

use std::{collections::HashMap, time::Duration};

use gpui::{App, Entity, Global, PromptLevel, SharedString, Task};
use sai_chat::restart::{CALLED_OFF, PAUSE};

use crate::{
    chat_core::ChatLease,
    project_model::{ProjectModel, Projects},
};

const TICK: Duration = Duration::from_millis(500);

struct Asked {
    model: Entity<ProjectModel>,
    /// Keeps the chat open, whatever window lets go of it.
    lease: Option<ChatLease>,
    /// It was sent the request (not all agents take messages mid-turn).
    told: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Waiting,
    /// Go now, whoever still works.
    Go,
    Off,
    /// The restart is underway.
    Done,
}

struct Pause {
    asked: HashMap<String, Asked>,
    stage: Stage,
    /// "Restart" or "Quit".
    verb: &'static str,
    /// Chats still working, and those of them waiting for the user.
    left: (usize, usize),
}

#[derive(Default)]
struct Pausing(Option<Pause>);

impl Global for Pausing {}

fn pause(cx: &App) -> Option<&Pause> {
    cx.try_global::<Pausing>()?.0.as_ref()
}

/// Chats are pausing for a restart now.
pub fn active(cx: &App) -> bool {
    pause(cx).is_some_and(|p| p.stage != Stage::Done)
}

/// Chat `id` was told to pause (and may have by now), so it isn't finished
/// even when it's idle.
pub fn told(id: &str, cx: &App) -> bool {
    pause(cx).is_some_and(|p| p.asked.get(id).is_some_and(|a| a.told))
}

fn asked(id: &str, cx: &App) -> bool {
    pause(cx).is_some_and(|p| p.asked.contains_key(id))
}

/// What the status bar says while chats pause.
pub fn chip(cx: &App) -> Option<SharedString> {
    let p = pause(cx).filter(|p| p.stage != Stage::Done)?;
    Some(chip_text(p.left, p.verb).into())
}

fn chip_text((working, needs): (usize, usize), verb: &str) -> String {
    let chats = |n| {
        if n == 1 {
            "1 chat".to_string()
        } else {
            format!("{n} chats")
        }
    };
    if needs > 0 && needs == working {
        let need = if needs == 1 { "needs" } else { "need" };
        format!(
            "{} {need} you before the {}",
            chats(needs),
            verb.to_lowercase()
        )
    } else {
        format!("pausing {}…", chats(working.max(1)))
    }
}

/// Ask every working chat to pause and wait until they have. True to go
/// ahead, false when it was called off. `verb` is what follows.
pub fn wait(verb: &'static str, cx: &mut App) -> Task<bool> {
    if pause(cx).is_some() {
        return Task::ready(false);
    }
    cx.set_global(Pausing(Some(Pause {
        asked: HashMap::new(),
        stage: Stage::Waiting,
        verb,
        left: (0, 0),
    })));
    cx.spawn(async move |cx| {
        loop {
            match cx.update(step) {
                Stage::Waiting => cx.background_executor().timer(TICK).await,
                Stage::Off => return false,
                Stage::Go | Stage::Done => return true,
            }
        }
    })
}

/// Ask chats that started working since, and see who still is.
fn step(cx: &mut App) -> Stage {
    let Some(stage) = pause(cx).map(|p| p.stage) else {
        return Stage::Off;
    };
    if stage == Stage::Off {
        return stage;
    }
    if stage == Stage::Waiting {
        for model in Projects::list(cx) {
            let new: Vec<String> = {
                let m = model.read(cx);
                m.chat_ids()
                    .filter(|id| m.core(id).is_some_and(|c| c.live()) && !asked(id, cx))
                    .map(str::to_string)
                    .collect()
            };
            for id in new {
                let lease = model.read(cx).lease(&id);
                let told = model.update(cx, |m, cx| m.ask_to_pause(&id, PAUSE, cx));
                if let Some(p) = cx.global_mut::<Pausing>().0.as_mut() {
                    let model = model.clone();
                    p.asked.insert(id, Asked { model, lease, told });
                }
            }
        }
    }
    let mut left = (0, 0);
    if let Some(p) = pause(cx) {
        for (id, a) in &p.asked {
            let Some(c) = a.model.read(cx).core(id) else {
                continue;
            };
            let t = &c.transcript;
            if c.session.is_some() && (t.busy || !t.injected.is_empty()) {
                left.0 += 1;
                left.1 += usize::from(t.waiting_on_user());
            }
        }
    }
    let go = stage == Stage::Go || left.0 == 0;
    let mut redraw = go;
    if let Some(p) = cx.global_mut::<Pausing>().0.as_mut() {
        redraw |= p.left != left;
        p.left = left;
        if go {
            p.stage = Stage::Done;
        }
    }
    if redraw {
        cx.refresh_windows();
    }
    if go { Stage::Done } else { Stage::Waiting }
}

/// No restart after all: chats that paused carry on, and queued messages
/// go out again.
pub fn call_off(cx: &mut App) {
    if pause(cx).is_none() {
        return;
    }
    let Some(p) = cx.global_mut::<Pausing>().0.take() else {
        return;
    };
    for (id, a) in p.asked {
        let next = a.model.update(cx, |m, cx| {
            m.pause_over(&id, a.told.then_some(CALLED_OFF), cx)
        });
        if let Some(text) = next {
            crate::resume::send_now(&a.model, &id, text, cx);
        }
        drop(a.lease);
        a.model.update(cx, |m, cx| m.release(&id, cx));
    }
    cx.refresh_windows();
}

/// The user clicked the status bar, or asked to restart again: go now, call
/// it off, or keep waiting.
pub fn ask(cx: &mut App) {
    let Some((verb, (working, needs))) = pause(cx).map(|p| (p.verb, p.left)) else {
        return;
    };
    let Some(window) = cx
        .active_window()
        .or_else(|| cx.windows().into_iter().next())
    else {
        return;
    };
    let mut detail = if working == 1 {
        "1 chat is still getting to a stopping point.".to_string()
    } else {
        format!("{working} chats are still getting to a stopping point.")
    };
    if needs > 0 {
        detail.push_str(&if working == 1 {
            " It can't until you answer it.".to_string()
        } else {
            format!(" {needs} of them can't until you answer.")
        });
    }
    detail.push_str(&format!(
        " {verb} Now cuts {} afterwards.",
        if working == 1 {
            "it off where it is; it picks up again"
        } else {
            "them off where they are; they pick up again"
        }
    ));
    let (off, now) = (format!("Call Off {verb}"), format!("{verb} Now"));
    let title = format!("Waiting to {}", verb.to_lowercase());
    // Escape answers with the last one, Enter with the first.
    let buttons = [now.as_str(), off.as_str(), "Keep Waiting"];
    let Ok(answer) = window.update(cx, |_, window, cx| {
        window.prompt(PromptLevel::Info, &title, Some(&detail), &buttons, cx)
    }) else {
        return;
    };
    cx.spawn(async move |cx| {
        let answer = answer.await;
        cx.update(|cx| {
            if !active(cx) {
                return;
            }
            match answer {
                Ok(0) => {
                    if let Some(p) = cx.global_mut::<Pausing>().0.as_mut() {
                        p.stage = Stage::Go;
                    }
                }
                Ok(1) => call_off(cx),
                _ => {}
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui::TestAppContext;
    use sai_chat::{ChatEvent, ProviderKind, Session};

    use super::*;
    use crate::project_model::test_support::ScriptedSession;

    type Agent = Rc<RefCell<Option<async_channel::Sender<ChatEvent>>>>;

    struct Setup {
        _dir: tempfile::TempDir,
        base: std::path::PathBuf,
        _lease: ChatLease,
        journal: std::path::PathBuf,
        model: Entity<ProjectModel>,
        id: String,
        session: ScriptedSession,
        agent: Agent,
    }

    /// sai-rs starting, with the project at `base` and its scripted agent.
    fn app(
        base: &std::path::Path,
        session: &ScriptedSession,
        agent: &Agent,
        cx: &mut TestAppContext,
    ) -> Entity<ProjectModel> {
        cx.update(|cx| {
            cx.set_global(Pausing::default());
            cx.set_global(Projects::default());
            crate::resume::init_at(base.join("resume.json"), Duration::ZERO, cx);
            let model = Projects::get_or_create(base, cx);
            model.update(cx, |m, _| {
                m.chats_dir = base.join("chats");
                let (s, a) = (session.clone(), agent.clone());
                m.start_override = Some(Box::new(move || {
                    let (tx, rx) = async_channel::unbounded();
                    *a.borrow_mut() = Some(tx);
                    (Box::new(s.clone()) as Box<dyn Session>, rx)
                }));
            });
            model
        })
    }

    /// A chat mid-turn with a queued message, held as by a paired device.
    fn setup(cx: &mut TestAppContext) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let journal = base.join("resume.json");
        let (session, agent) = (ScriptedSession::default(), Agent::default());
        let model = app(&base, &session, &agent, cx);
        let id = model.update(cx, |m, cx| {
            let id = m.new_chat(ProviderKind::Claude, None, cx);
            m.send(&id, "build it".into(), None, cx).unwrap();
            m.queue(&id, "then test it".into(), cx);
            id
        });
        cx.run_until_parked();
        let lease = model.read_with(cx, |m, _| m.lease(&id).unwrap());
        Setup {
            _dir: dir,
            base,
            _lease: lease,
            journal,
            model,
            id,
            session,
            agent,
        }
    }

    fn start(cx: &mut TestAppContext) -> Rc<RefCell<Option<bool>>> {
        let out = Rc::new(RefCell::new(None));
        let o = out.clone();
        cx.update(|cx| {
            let wait = wait("Restart", cx);
            cx.spawn(async move |_| *o.borrow_mut() = Some(wait.await))
                .detach();
        });
        cx.run_until_parked();
        out
    }

    fn tick(cx: &mut TestAppContext) {
        cx.executor().advance_clock(TICK);
        cx.run_until_parked();
    }

    /// The agent reads the request and ends its turn.
    fn pauses(s: &Setup, cx: &mut TestAppContext) {
        let tx = s.agent.borrow().clone().unwrap();
        for ev in [
            ChatEvent::InjectDelivered { text: PAUSE.into() },
            ChatEvent::TurnDone {
                usage: None,
                stop_reason: None,
            },
        ] {
            tx.try_send(ev).unwrap();
        }
        cx.run_until_parked();
        tick(cx);
    }

    #[gpui::test]
    fn a_working_chat_pauses_then_resumes_after_the_restart(cx: &mut TestAppContext) {
        let s = setup(cx);
        let go = start(cx);
        assert_eq!(
            s.session.calls(),
            ["send build it".to_string(), format!("inject {PAUSE}")]
        );
        tick(cx);
        assert_eq!(*go.borrow(), None, "still working");
        assert_eq!(cx.update(|cx| chip(cx)).unwrap(), "pausing 1 chat…");
        pauses(&s, cx);
        assert_eq!(*go.borrow(), Some(true));
        assert_eq!(s.session.calls().len(), 2, "the queue waits");
        // What the next start finds: it paused, with its queue.
        cx.update(crate::resume::freeze);
        let j = crate::resume::read(&s.journal);
        assert_eq!(j.len(), 1);
        assert!(j[0].paused);
        assert_eq!(j[0].queued, ["then test it"]);
        // For a computer waiting on it, it isn't finished.
        assert!(cx.update(|cx| crate::resume::cut(&s.id, cx)).is_some());

        let _model = app(&s.base, &s.session, &s.agent, cx);
        cx.run_until_parked();
        assert_eq!(
            s.session.calls().last().unwrap(),
            &format!("send {}", sai_chat::restart::PLANNED)
        );
    }

    #[gpui::test]
    fn calling_it_off_sends_chats_back_to_work(cx: &mut TestAppContext) {
        let s = setup(cx);
        let go = start(cx);
        // One still working hears it after its turn, before the queue.
        cx.update(call_off);
        tick(cx);
        assert_eq!(*go.borrow(), Some(false));
        s.model.read_with(cx, |m, _| {
            assert_eq!(m.core(&s.id).unwrap().queued, [CALLED_OFF, "then test it"]);
        });
        pauses(&s, cx);
        assert_eq!(
            s.session.calls().last().unwrap(),
            &format!("send {CALLED_OFF}")
        );
    }

    #[gpui::test]
    fn calling_it_off_wakes_a_paused_chat(cx: &mut TestAppContext) {
        let s = setup(cx);
        let _go = start(cx);
        pauses(&s, cx);
        cx.update(call_off);
        cx.run_until_parked();
        assert_eq!(
            s.session.calls().last().unwrap(),
            &format!("send {CALLED_OFF}")
        );
        s.model.read_with(cx, |m, _| {
            let c = m.core(&s.id).unwrap();
            assert!(c.transcript.busy && !c.pausing);
            assert_eq!(c.queued, ["then test it"]);
        });
    }

    #[gpui::test]
    fn restarting_now_doesnt_wait(cx: &mut TestAppContext) {
        let s = setup(cx);
        let go = start(cx);
        cx.update(|cx| cx.global_mut::<Pausing>().0.as_mut().unwrap().stage = Stage::Go);
        tick(cx);
        assert_eq!(*go.borrow(), Some(true));
        cx.update(crate::resume::freeze);
        let j = crate::resume::read(&s.journal);
        assert!(!j[0].paused, "it's cut off mid-turn");
        assert_eq!(j[0].queued, ["then test it"], "not the unread request");
    }

    #[test]
    fn the_chip_says_who_it_waits_for() {
        assert_eq!(chip_text((2, 1), "Restart"), "pausing 2 chats…");
        assert_eq!(
            chip_text((1, 1), "Quit"),
            "1 chat needs you before the quit"
        );
        assert_eq!(
            chip_text((2, 2), "Restart"),
            "2 chats need you before the restart"
        );
    }
}
