//! Chats pick up where they left off after sai-rs restarts.
//!
//! A journal (`<data>/resume.json`) always lists the chats whose agent is
//! working, with their queued messages. It's rewritten whenever a chat
//! starts or stops working, so it's right however sai-rs ends: a quit, a
//! restart into an update, a crash or the machine shutting down. Quitting
//! freezes it first, so the teardown (which stops every agent) doesn't
//! empty it.
//!
//! On the next start each listed chat is opened from its log and sent a
//! note saying sai-rs restarted mid-turn and to carry on (drawn as a small
//! card, `sai_chat::restart`); its provider
//! session resumes, so it keeps its context (and its worktree). Its queued
//! messages follow. A resumed chat is held until its work is over, like a
//! chat a paired device started, so it runs without a window showing it.
//!
//! `chat.resume_after_restart` (on by default) turns this off.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gpui::{App, Entity, EntityId, Global, Subscription};
use sai_chat::restart::{CALLED_OFF, NOTE, PLANNED, is_pause};
use serde::{Deserialize, Serialize};

use crate::{
    app_settings::AppSettings,
    chat_core::{ChatLease, from_agent},
    project_model::{ProjectEvent, ProjectModel, Projects},
};

/// How long after start chats resume: windows open first, so a resumed
/// chat shows in its window and its tool calls have somewhere to go.
const DELAY: Duration = Duration::from_millis(1500);

/// A chat that was working.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub chat_id: String,
    pub project: PathBuf,
    /// Its log, to open it from.
    pub log: PathBuf,
    /// Messages waiting for its turn to end, oldest first.
    #[serde(default)]
    pub queued: Vec<String>,
    /// A paired computer's agent started it, and waits to hear.
    #[serde(default)]
    pub agent: bool,
    /// It was cut off and won't resume; kept so that agent is told.
    #[serde(default)]
    pub stopped: bool,
    /// It had paused for the restart (`crate::pause`).
    #[serde(default)]
    pub paused: bool,
}

/// What a restart did to a chat that was working.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// It carries on in a moment.
    Resuming,
    /// It stays where it was cut off.
    Stopped,
}

#[derive(Default)]
struct State {
    path: PathBuf,
    /// Chats of the last run that haven't resumed yet.
    pending: Vec<Entry>,
    /// Agents' chats that were cut off for good, until they work again.
    stopped: Vec<Entry>,
    /// Quitting: the journal stays as it was.
    frozen: bool,
    watched: HashSet<EntityId>,
    subs: Vec<Subscription>,
    /// Resumed chats held until their work is over.
    held: HashMap<String, (Entity<ProjectModel>, ChatLease)>,
    /// The last journal written, to skip writing the same again.
    last: Option<Vec<Entry>>,
    /// Resumed chats until their first real turn: where the note landed
    /// in the transcript, and whether it was sent again already.
    resumed: HashMap<String, (usize, bool)>,
}

#[derive(Clone, Default)]
struct Resume(Rc<RefCell<State>>);

impl Global for Resume {}

fn journal_path() -> PathBuf {
    sai_settings::data_dir().join("resume.json")
}

/// Read a journal; missing or unreadable is empty.
pub fn read(path: &Path) -> Vec<Entry> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write(path: &Path, entries: &[Entry]) {
    let r = if entries.is_empty() {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    } else {
        serde_json::to_vec_pretty(entries)
            .map_err(std::io::Error::other)
            .and_then(|b| sai_settings::write_atomic(path, &b))
    };
    if let Err(e) = r {
        eprintln!("sai-rs: couldn't write {}: {e}", path.display());
    }
}

fn enabled(cx: &App) -> bool {
    cx.try_global::<AppSettings>()
        .is_none_or(|s| s.file.settings.chat.resume_after_restart)
}

/// Every chat working now that has a log to come back to.
pub fn working(cx: &App) -> Vec<Entry> {
    let mut out = Vec::new();
    for model in Projects::list(cx) {
        let m = model.read(cx);
        for id in m.chat_ids() {
            let Some(core) = m.core(id) else { continue };
            let Some(log) = core.log_path.clone() else {
                continue;
            };
            let told = crate::pause::told(id, cx);
            if !core.live() && !told {
                continue;
            }
            let mut queued = core.transcript.injected.clone();
            queued.extend(core.queued.iter().cloned());
            // About this restart, or one that didn't happen.
            queued.retain(|t| !is_pause(t) && t != CALLED_OFF);
            out.push(Entry {
                chat_id: core.chat_id.clone(),
                project: core.project.clone(),
                log,
                queued,
                agent: from_agent(core.origin.as_deref()),
                stopped: false,
                paused: told && !core.transcript.busy,
            });
        }
    }
    out.sort_by(|a, b| a.chat_id.cmp(&b.chat_id));
    out
}

/// Start keeping the journal and resume what the last run left. Call once,
/// after `Projects` exists.
pub fn init(cx: &mut App) {
    init_at(journal_path(), DELAY, cx);
}

pub(crate) fn init_at(path: PathBuf, delay: Duration, cx: &mut App) {
    let left = read(&path);
    let r = Resume::default();
    r.0.borrow_mut().path = path;
    cx.set_global(r.clone());
    watch_new(&r, cx);
    let weak = Rc::downgrade(&r.0);
    cx.observe_global::<Projects>(move |cx| {
        if let Some(st) = weak.upgrade() {
            watch_new(&Resume(st), cx);
        }
    })
    .detach();
    let on = enabled(cx);
    let (go, stay): (Vec<_>, Vec<_>) = left.iter().cloned().partition(|e| on && !e.stopped);
    {
        let mut st = r.0.borrow_mut();
        st.last = Some(left);
        // Until they resume, the chats stay in the journal (a crash before
        // then loses nothing).
        st.pending = go.clone();
        st.stopped = stay
            .into_iter()
            .filter(|e| e.agent && e.log.exists())
            .map(|e| Entry { stopped: true, ..e })
            .collect();
    }
    save(&r, cx);
    if go.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(|cx| resume_all(go, cx));
    })
    .detach();
}

/// What the restart did to chat `id`, if it was working then and nothing
/// has happened in it since. For the computer waiting on it: until it
/// works again its last turn looks finished, and isn't.
pub fn cut(id: &str, cx: &App) -> Option<Cut> {
    let r = cx.try_global::<Resume>()?;
    let st = r.0.borrow();
    let has = |l: &[Entry]| l.iter().any(|e| e.chat_id == id);
    // While quitting, the journal is what the next start resumes.
    if crate::pause::told(id, cx)
        || has(&st.pending)
        || (st.frozen && st.last.as_deref().is_some_and(has))
    {
        return Some(Cut::Resuming);
    }
    has(&st.stopped).then_some(Cut::Stopped)
}

/// `e` was dealt with: it works again, or it can't.
fn settled(r: &Resume, e: &Entry, resumed: bool, cx: &App) {
    {
        let mut st = r.0.borrow_mut();
        st.pending.retain(|p| p.chat_id != e.chat_id);
        if !resumed && e.agent {
            st.stopped.push(Entry {
                stopped: true,
                ..e.clone()
            });
        }
    }
    save(r, cx);
}

fn watch_new(r: &Resume, cx: &mut App) {
    for model in Projects::list(cx) {
        if !r.0.borrow_mut().watched.insert(model.entity_id()) {
            continue;
        }
        let weak = Rc::downgrade(&r.0);
        let sub = cx.subscribe(&model, move |model, ev: &ProjectEvent, cx| {
            let Some(st) = weak.upgrade() else { return };
            let r = Resume(st);
            match ev {
                ProjectEvent::Status { chat_id } => {
                    let_go_if_done(&r, &model, chat_id, cx);
                    save(&r, cx);
                }
                ProjectEvent::Queued { .. } | ProjectEvent::ChatsChanged => save(&r, cx),
                _ => {}
            }
        });
        r.0.borrow_mut().subs.push(sub);
    }
}

/// Write the journal (unless frozen or unchanged).
fn save(r: &Resume, cx: &App) {
    if r.0.borrow().frozen {
        return;
    }
    let on = enabled(cx);
    let mut now = working(cx);
    let mut st = r.0.borrow_mut();
    let working: HashSet<String> = now.iter().map(|e| e.chat_id.clone()).collect();
    // Off, only agents' chats are listed: someone waits to hear of them.
    now.retain(|e| on || e.agent);
    st.stopped.retain(|e| !working.contains(&e.chat_id));
    now.extend(
        st.pending
            .iter()
            .chain(&st.stopped)
            .filter(|e| !working.contains(&e.chat_id))
            .cloned(),
    );
    now.sort_by(|a, b| a.chat_id.cmp(&b.chat_id));
    if st.last.as_ref() == Some(&now) {
        return;
    }
    write(&st.path, &now);
    st.last = Some(now);
}

/// sai-rs is quitting: write the journal one last time (the chats working
/// right now) and keep it from changing while everything stops.
pub fn freeze(cx: &mut App) {
    let Some(r) = cx.try_global::<Resume>().cloned() else {
        return;
    };
    save(&r, cx);
    r.0.borrow_mut().frozen = true;
}

/// Quitting didn't happen after all: keep the journal again.
pub fn unfreeze(cx: &mut App) {
    if let Some(r) = cx.try_global::<Resume>().cloned() {
        r.0.borrow_mut().frozen = false;
        save(&r, cx);
    }
}

/// Send `text` to idle chat `id` of `model`, held until that turn is over.
pub fn send_now(model: &Entity<ProjectModel>, id: &str, text: String, cx: &mut App) {
    match cx.try_global::<Resume>().cloned() {
        Some(r) => send_held(&r, model, id, text, cx),
        None => {
            let _ = model.update(cx, |m, cx| m.send(id, text, None, cx));
        }
    }
}

/// Keep every working chat running whatever lets go of it (windows
/// closing to the tray), until its work is over.
pub fn hold_live(cx: &mut App) {
    let Some(r) = cx.try_global::<Resume>().cloned() else {
        return;
    };
    for model in Projects::list(cx) {
        let ids: Vec<String> = {
            let m = model.read(cx);
            m.chat_ids()
                .filter(|id| m.core(id).is_some_and(|c| c.live()))
                .map(str::to_string)
                .collect()
        };
        for id in ids {
            if r.0.borrow().held.contains_key(&id) {
                continue;
            }
            if let Some(lease) = model.read(cx).lease(&id) {
                r.0.borrow_mut().held.insert(id, (model.clone(), lease));
            }
        }
    }
}

/// Hand `text` to chat `chat_id` of `project` as its next message: queued
/// after its turn if it's working, else sent now (opening it from its log
/// first if no window has it), and held until that turn is over. How a
/// peer chat's result reaches the chat that asked for it.
pub fn deliver(project: PathBuf, chat_id: String, text: String, cx: &mut App) {
    let Some(r) = cx.try_global::<Resume>().cloned() else {
        return;
    };
    let found = Projects::list(cx)
        .into_iter()
        .find(|m| m.read(cx).core(&chat_id).is_some());
    if let Some(model) = found {
        if model.read(cx).core(&chat_id).is_some_and(|c| c.live()) {
            model.update(cx, |m, cx| m.queue(&chat_id, text, cx));
        } else {
            send_held(&r, &model, &chat_id, text, cx);
        }
        return;
    }
    let log = sai_chat::log::chats_dir().join(format!("{chat_id}.jsonl"));
    if !log.exists() || !project.is_dir() {
        return;
    }
    let model = Projects::get_or_create(&project, cx);
    watch_new(&r, cx);
    let open = model.update(cx, |m, cx| m.open_chat(&log, cx));
    cx.spawn(async move |cx| {
        if let Ok(id) = open.await
            && id == chat_id
        {
            cx.update(|cx| send_held(&r, &model, &id, text, cx));
        }
    })
    .detach();
}

/// Send `text` to idle chat `id`, holding it until the turn is over.
fn send_held(r: &Resume, model: &Entity<ProjectModel>, id: &str, text: String, cx: &mut App) {
    if !r.0.borrow().held.contains_key(id)
        && let Some(lease) = model.read(cx).lease(id)
    {
        r.0.borrow_mut()
            .held
            .insert(id.to_string(), (model.clone(), lease));
    }
    let _ = model.update(cx, |m, cx| m.send(id, text, None, cx));
    let_go_if_done(r, model, id, cx);
    save(r, cx);
}

/// Whether quitting now would resume chats next time (for the quit
/// dialog's wording).
pub fn will_resume(cx: &App) -> bool {
    cx.has_global::<Resume>() && enabled(cx)
}

/// Whether the agent said or did anything in `id` from item `from` on.
fn answered(model: &Entity<ProjectModel>, id: &str, from: usize, cx: &App) -> bool {
    use sai_chat::Item;
    model.read(cx).core(id).is_some_and(|c| {
        c.transcript.items.iter().skip(from).any(|i| {
            matches!(
                i,
                Item::Assistant(_)
                    | Item::Thinking(_)
                    | Item::Tool { .. }
                    | Item::Approval { .. }
                    | Item::Question { .. }
            )
        })
    })
}

fn let_go_if_done(r: &Resume, model: &Entity<ProjectModel>, id: &str, cx: &mut App) {
    let done = model.read(cx).core(id).is_none_or(|c| !c.live());
    if !done {
        return;
    }
    // Claude can swallow the note: a resumed session first runs its own
    // notice that a background task didn't finish, ends that turn empty,
    // and keeps the note queued until more input arrives. Send it again,
    // once, on the same session.
    let pending = r.0.borrow().resumed.get(id).copied();
    if let Some((from, nudged)) = pending {
        let alive = model.read(cx).core(id).is_some();
        if !nudged && alive && !answered(model, id, from, cx) {
            let at = model
                .read(cx)
                .core(id)
                .map_or(from, |c| c.transcript.items.len());
            r.0.borrow_mut().resumed.insert(id.to_string(), (at, true));
            let sent = model.update(cx, |m, cx| m.send(id, NOTE.to_string(), None, cx));
            if sent.is_ok() && model.read(cx).core(id).is_some_and(|c| c.live()) {
                return;
            }
        }
        r.0.borrow_mut().resumed.remove(id);
    }
    let held = r.0.borrow_mut().held.remove(id);
    if let Some((model, lease)) = held {
        drop(lease);
        model.update(cx, |m, cx| m.release(id, cx));
    }
}

fn resume_all(entries: Vec<Entry>, cx: &mut App) {
    let Some(r) = cx.try_global::<Resume>().cloned() else {
        return;
    };
    for e in entries {
        resume_one(&r, e, cx);
    }
}

fn resume_one(r: &Resume, e: Entry, cx: &mut App) {
    if !e.log.exists() || !e.project.is_dir() {
        settled(r, &e, false, cx);
        return;
    }
    let model = Projects::get_or_create(&e.project, cx);
    watch_new(r, cx);
    let open = model.update(cx, |m, cx| m.open_chat(&e.log, cx));
    let r = r.clone();
    cx.spawn(async move |cx| {
        let id = match open.await {
            Ok(id) if id == e.chat_id => id,
            Ok(_) | Err(_) => {
                cx.update(|cx| settled(&r, &e, false, cx));
                return;
            }
        };
        cx.update(|cx| {
            // Running again already (a window or a device sent it something).
            if model.read(cx).core(&id).is_some_and(|c| c.live()) {
                settled(&r, &e, true, cx);
                return;
            }
            let Some(lease) = model.read(cx).lease(&id) else {
                settled(&r, &e, false, cx);
                return;
            };
            r.0.borrow_mut()
                .held
                .insert(id.clone(), (model.clone(), lease));
            let note = if e.paused { PLANNED } else { NOTE };
            let sent = model.update(cx, |m, cx| m.send(&id, note.to_string(), None, cx));
            if sent.is_ok() {
                let at = model
                    .read(cx)
                    .core(&id)
                    .map_or(0, |c| c.transcript.items.len());
                r.0.borrow_mut().resumed.insert(id.clone(), (at, false));
                model.update(cx, |m, cx| {
                    for q in &e.queued {
                        m.queue(&id, q.clone(), cx);
                    }
                });
            }
            settled(&r, &e, sent.is_ok(), cx);
            let_go_if_done(&r, &model, &id, cx);
            save(&r, cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui::TestAppContext;
    use sai_chat::{ChatEvent, ProviderKind};

    use super::*;
    use crate::project_model::test_support::ScriptedSession;

    #[test]
    fn journal_roundtrips_and_empty_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resume.json");
        assert!(read(&path).is_empty());
        let e = Entry {
            chat_id: "c1".into(),
            project: "/p".into(),
            log: "/p/c1.jsonl".into(),
            queued: vec!["next".into()],
            agent: false,
            stopped: false,
            paused: false,
        };
        write(&path, std::slice::from_ref(&e));
        assert_eq!(read(&path), vec![e]);
        write(&path, &[]);
        assert!(!path.exists());
        std::fs::write(&path, "{").unwrap();
        assert!(read(&path).is_empty(), "a corrupt journal is empty");
    }

    /// The latest scripted agent's event sender.
    type Agent = Rc<RefCell<Option<async_channel::Sender<ChatEvent>>>>;

    /// A project model whose agents are scripted; returns it and the
    /// latest agent's event sender.
    fn project(root: &Path, cx: &mut TestAppContext) -> (Entity<ProjectModel>, Agent) {
        let agent: Agent = Rc::default();
        let a = agent.clone();
        let chats = root.join("chats");
        let root = root.to_path_buf();
        let model = cx.update(|cx| {
            let model = Projects::get_or_create(&root, cx);
            model.update(cx, |m, _| {
                m.chats_dir = chats;
                m.start_override = Some(Box::new(move || {
                    let (tx, rx) = async_channel::unbounded();
                    *a.borrow_mut() = Some(tx);
                    (
                        Box::new(ScriptedSession::default()) as Box<dyn sai_chat::Session>,
                        rx,
                    )
                }));
            });
            model
        });
        (model, agent)
    }

    #[gpui::test]
    fn a_working_chat_is_journaled_and_resumed(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let root = base.join("app");
        std::fs::create_dir_all(&root).unwrap();
        let journal = base.join("resume.json");
        cx.update(|cx| {
            cx.set_global(Projects::default());
            init_at(journal.clone(), Duration::ZERO, cx);
        });
        let (model, agent) = project(&root, cx);
        let id = model.update(cx, |m, cx| {
            let id = m.new_chat(ProviderKind::Claude, None, cx);
            m.send(&id, "build it".into(), None, cx).unwrap();
            m.queue(&id, "then test it".into(), cx);
            id
        });
        // Something has to hold it, as a window would.
        let lease = model.read_with(cx, |m, _| m.lease(&id).unwrap());
        cx.run_until_parked();
        let j = read(&journal);
        assert_eq!(j.len(), 1, "{j:?}");
        assert_eq!(j[0].chat_id, id);
        assert_eq!(j[0].project, root);
        assert_eq!(j[0].queued, vec!["then test it".to_string()]);
        // Quitting freezes it: stopping the agent leaves it listed.
        cx.update(freeze);
        drop(lease);
        model.update(cx, |m, cx| m.release(&id, cx));
        cx.run_until_parked();
        assert_eq!(read(&journal).len(), 1, "kept for the next start");
        drop(agent.borrow_mut().take());

        // The next start: a fresh app state resumes it.
        cx.update(|cx| {
            cx.set_global(Projects::default());
            init_at(journal.clone(), Duration::ZERO, cx);
        });
        let (model, _agent) = project(&root, cx);
        cx.run_until_parked();
        model.read_with(cx, |m, _| {
            let c = m.core(&id).expect("reopened and held");
            assert!(c.transcript.busy, "working again");
            let users: Vec<&str> = c
                .transcript
                .items
                .iter()
                .filter_map(|i| match i {
                    sai_chat::Item::User(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(users.last().copied(), Some(NOTE), "{users:?}");
            assert_eq!(c.queued, vec!["then test it".to_string()]);
        });
        // Still listed while it works.
        assert_eq!(read(&journal).len(), 1);
    }

    /// A computer waiting on a chat here must not take it for finished
    /// between the restart and the chat working again, nor when it won't.
    #[gpui::test]
    fn a_cut_off_agents_chat_says_so(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let root = base.join("app");
        std::fs::create_dir_all(&root).unwrap();
        let journal = base.join("resume.json");
        let settings = base.join("settings.toml");
        let start = |on: bool, cx: &mut TestAppContext| {
            std::fs::write(&settings, format!("[chat]\nresume_after_restart = {on}\n")).unwrap();
            cx.update(|cx| {
                cx.set_global(AppSettings {
                    file: sai_settings::SettingsFile::load(settings.clone()),
                    keymap_errors: Vec::new(),
                });
                cx.set_global(Projects::default());
                init_at(journal.clone(), Duration::from_secs(1), cx);
            });
            project(&root, cx).0
        };
        let cut = |id: &str, cx: &mut TestAppContext| cx.update(|cx| super::cut(id, cx));
        let model = start(true, cx);
        let id = model.update(cx, |m, cx| {
            let id = m.new_chat(ProviderKind::Claude, Some("titan · agent".into()), cx);
            m.send(&id, "build it".into(), None, cx).unwrap();
            id
        });
        cx.run_until_parked();
        assert_eq!(cut(&id, cx), None);
        cx.update(freeze);
        assert_eq!(cut(&id, cx), Some(Cut::Resuming), "while quitting");

        let model = start(true, cx);
        cx.run_until_parked();
        assert_eq!(cut(&id, cx), Some(Cut::Resuming), "before it works again");
        assert_eq!(read(&journal).len(), 1);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(cut(&id, cx), None);
        assert!(model.read_with(cx, |m, _| m.core(&id).unwrap().transcript.busy));

        // Resuming is off: it stays cut off, also after another restart,
        // until someone sends it something.
        cx.update(freeze);
        start(false, cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(cut(&id, cx), Some(Cut::Stopped));
        let model = start(true, cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(cut(&id, cx), Some(Cut::Stopped));
        let log = read(&journal)[0].log.clone();
        let open = model.update(cx, |m, cx| m.open_chat(&log, cx));
        cx.run_until_parked();
        drop(open);
        model.update(cx, |m, cx| m.send(&id, "go on".into(), None, cx).unwrap());
        cx.run_until_parked();
        assert_eq!(cut(&id, cx), None);
    }

    #[gpui::test]
    fn off_means_nothing_resumes(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let journal = base.join("resume.json");
        let settings = base.join("settings.toml");
        std::fs::write(&settings, "[chat]\nresume_after_restart = false\n").unwrap();
        write(
            &journal,
            &[Entry {
                chat_id: "c1".into(),
                project: base.clone(),
                log: base.join("c1.jsonl"),
                queued: Vec::new(),
                agent: false,
                stopped: false,
                paused: false,
            }],
        );
        cx.update(|cx| {
            cx.set_global(AppSettings {
                file: sai_settings::SettingsFile::load(settings),
                keymap_errors: Vec::new(),
            });
            cx.set_global(Projects::default());
            init_at(journal.clone(), Duration::ZERO, cx);
        });
        cx.run_until_parked();
        assert!(!journal.exists());
    }

    /// Closing windows to the tray: a working chat outlives its window's
    /// hold, and is let go once its turn ends.
    #[gpui::test]
    fn held_live_chats_outlive_their_window(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let root = base.join("app");
        std::fs::create_dir_all(&root).unwrap();
        cx.update(|cx| {
            cx.set_global(Projects::default());
            init_at(base.join("resume.json"), Duration::ZERO, cx);
        });
        let (model, agent) = project(&root, cx);
        let id = model.update(cx, |m, cx| {
            let id = m.new_chat(ProviderKind::Claude, None, cx);
            m.send(&id, "work".into(), None, cx).unwrap();
            id
        });
        let window = model.read_with(cx, |m, _| m.lease(&id).unwrap());
        cx.update(hold_live);
        // The window goes.
        drop(window);
        model.update(cx, |m, cx| m.release(&id, cx));
        cx.run_until_parked();
        assert!(
            model.read_with(cx, |m, _| m.core(&id).is_some_and(|c| c.live())),
            "still working"
        );
        // Its turn ends: nothing holds it any more.
        let tx = agent.borrow().clone().unwrap();
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        assert!(model.read_with(cx, |m, _| m.core(&id).is_none()), "let go");
    }

    /// Claude can swallow the note: a resumed session first runs its own
    /// "background task didn't finish" notice, ends that turn empty, and
    /// leaves the note queued until something else arrives. An empty first
    /// turn gets the note once more.
    #[gpui::test]
    fn an_empty_first_turn_gets_the_note_again(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let root = base.join("app");
        std::fs::create_dir_all(&root).unwrap();
        let journal = base.join("resume.json");
        // A chat that was working, with a log to come back to.
        cx.update(|cx| {
            cx.set_global(Projects::default());
            init_at(base.join("unused.json"), Duration::ZERO, cx);
        });
        let (model, _agent, _session) = project_calls(&root, cx);
        let id = model.update(cx, |m, cx| {
            let id = m.new_chat(ProviderKind::Claude, None, cx);
            m.send(&id, "build it".into(), None, cx).unwrap();
            id
        });
        let log = model.read_with(cx, |m, _| m.core(&id).unwrap().log_path.clone().unwrap());
        write(
            &journal,
            &[Entry {
                chat_id: id.clone(),
                project: root.clone(),
                log,
                queued: Vec::new(),
                agent: false,
                stopped: false,
                paused: false,
            }],
        );
        // The next start.
        cx.update(|cx| {
            cx.set_global(Projects::default());
            init_at(journal.clone(), Duration::ZERO, cx);
        });
        let (model, agent, session) = project_calls(&root, cx);
        cx.run_until_parked();
        // Across every agent session (a turn that ends may end its session).
        let notes = |s: &Rc<RefCell<Vec<ScriptedSession>>>| {
            s.borrow()
                .iter()
                .flat_map(|s| s.calls())
                .filter(|c| c.as_str() == format!("send {NOTE}"))
                .count()
        };
        assert_eq!(notes(&session), 1);
        // The swallowed turn: over at once, nothing said or done.
        let tx = agent.borrow().clone().unwrap();
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(notes(&session), 2, "the note went again");
        assert!(model.read_with(cx, |m, _| m.core(&id).is_some_and(|c| c.live())));
        // A real turn this time (from the agent now running): then it's
        // let go.
        let tx = agent.borrow().clone().unwrap();
        tx.try_send(ChatEvent::TextDelta {
            text: "Picking up.".into(),
        })
        .unwrap();
        tx.try_send(ChatEvent::TurnDone {
            usage: None,
            stop_reason: None,
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(notes(&session), 2, "only once more");
        assert!(model.read_with(cx, |m, _| m.core(&id).is_none()), "let go");
    }

    /// `project`, also handing back the latest scripted session.
    fn project_calls(
        root: &Path,
        cx: &mut TestAppContext,
    ) -> (
        Entity<ProjectModel>,
        Agent,
        Rc<RefCell<Vec<ScriptedSession>>>,
    ) {
        let agent: Agent = Rc::default();
        let session: Rc<RefCell<Vec<ScriptedSession>>> = Rc::default();
        let (a, s) = (agent.clone(), session.clone());
        let chats = root.join("chats");
        let root = root.to_path_buf();
        let model = cx.update(|cx| {
            let model = Projects::get_or_create(&root, cx);
            model.update(cx, |m, _| {
                m.chats_dir = chats;
                m.start_override = Some(Box::new(move || {
                    let (tx, rx) = async_channel::unbounded();
                    *a.borrow_mut() = Some(tx);
                    let fresh = ScriptedSession::default();
                    s.borrow_mut().push(fresh.clone());
                    (Box::new(fresh) as Box<dyn sai_chat::Session>, rx)
                }));
            });
            model
        });
        (model, agent, session)
    }
}
