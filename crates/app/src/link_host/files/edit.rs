//! Devices editing and saving files (`buffer.edit`, `buffer.save`;
//! docs/link-protocol.md section 10).
//!
//! The desktop is the authority. A device's edit names the version it
//! was made against; edits the doc got since (the desktop typing, other
//! devices) are in its `history`, and the device's ranges are moved past
//! them ([`rebase`]). An edit that overlaps one of them, or is older than
//! the history reaches, is refused with `conflict`: the device re-syncs
//! from the topic. Accepted edits go out to every subscriber as a normal
//! event of the buffer topic (with the device's `edit_id`, if it sent one).
//!
//! Where they go: the desktop editor that has the file open, live, as one
//! undo step of their own (`Editor::apply_remote_edits`); else a buffer the
//! project keeps for devices (`ProjectModel::add_buffer`), read from disk
//! on the first edit. A desktop editor opened later takes that buffer
//! over. The device holds the kept buffer until it saves, or until it has
//! been disconnected for [`PARK_TTL`]; then, if nobody else holds it, it
//! is dropped and the text is the disk's again. Saving uses the desktop
//! editor's guard: a file changed on disk since it was read or written is
//! not overwritten unless the device says `force`.

use std::{
    collections::HashSet,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{App, Entity, Task};
use ropey::Rope;
use sai_buffer::Buffer;
use sai_link::{PARK_TTL, Peer};
use serde_json::{Value, json};

use super::super::peers;
use super::{
    Doc, Reply, Shared, TEXT_MAX, Text, attach, delta, editor_view, open_doc, publish, source,
    sync, target_arg,
};
use crate::{
    editor_view::disk_stamp,
    project_model::{BufferLease, ProjectModel, Projects},
};

/// One edit as history keeps it: `(start_byte, end_byte, new_len_bytes)`.
pub(super) type Span = (usize, usize, usize);
/// One edit as the wire carries it: `(start_byte, end_byte, text)`.
type Wire = (usize, usize, String);

/// Versions a doc remembers the edits of, for rebasing.
const HISTORY: usize = 256;
/// Most edits one `buffer.edit` carries.
const EDITS_MAX: usize = 1000;
/// Longest `edit_id`.
const EDIT_ID_MAX: usize = 128;
const CONFLICT: &str = "conflict";
const TOO_LARGE: &str = "too large: the file is over 2 MiB";

/// A device's hold on the buffer a project keeps for its unsaved edits.
pub(super) struct Hold {
    model: Entity<ProjectModel>,
    lease: BufferLease,
    /// Lets go once the device has been gone for [`PARK_TTL`].
    expiry: Option<Task<()>>,
}

/// Note the edits that made `version` (`None`: it can't be rebased past,
/// so history starts again there).
pub(super) fn record(d: &mut Doc, version: u64, spans: Option<Vec<Span>>) {
    match spans {
        None => {
            d.history.clear();
            d.floor = version;
        }
        Some(spans) => {
            d.history.push_back((version, spans));
            if d.history.len() > HISTORY
                && let Some((v, _)) = d.history.pop_front()
            {
                d.floor = v;
            }
        }
    }
}

/// Move `edits`, made against an older text, past `since`: the edits made
/// to it after that, in order. Both lists are sequential (each edit
/// against the text as the one before it left it). An edit of `since`
/// that ends where a device edit starts goes before it (so two insertions
/// at one place keep the earlier one first); one that starts where it ends
/// goes after it. `None` if any two overlap.
pub(super) fn rebase(edits: &[Wire], since: &[Span]) -> Option<Vec<Wire>> {
    let mut edits = edits.to_vec();
    for &(xs, xe, xl) in since {
        // `x` as it would apply after the device edits looked at so far.
        let (mut xs, mut xe) = (xs, xe);
        for c in edits.iter_mut() {
            let (s, e, l) = (c.0, c.1, c.2.len());
            if xe <= s {
                // Before it: the device edit moves by what `x` changed.
                c.0 = c.0 - (xe - xs) + xl;
                c.1 = c.1 - (xe - xs) + xl;
            } else if xs >= e {
                // After it: `x` moves by what the device edit changed.
                xs = xs - (e - s) + l;
                xe = xe - (e - s) + l;
            } else {
                return None;
            }
        }
    }
    Some(edits)
}

/// `edits` (byte ranges) as char ranges, each against the text as the one
/// before it left it. Ranges must lie in the text and on char boundaries.
fn char_edits(rope: &Rope, edits: &[Wire]) -> Result<Vec<(Range<usize>, String)>, String> {
    let mut r = rope.clone();
    let mut out = Vec::with_capacity(edits.len());
    for (s, e, text) in edits {
        if s > e || *e > r.len_bytes() {
            return Err(format!("bad range: [{s}, {e}] is outside the text"));
        }
        let char_at = |b: usize| {
            let c = r.byte_to_char(b);
            (r.char_to_byte(c) == b)
                .then_some(c)
                .ok_or_else(|| format!("bad range: [{s}, {e}] splits a character"))
        };
        let (cs, ce) = (char_at(*s)?, char_at(*e)?);
        r.remove(cs..ce);
        r.insert(cs, text);
        out.push((cs..ce, text.clone()));
    }
    Ok(out)
}

fn wire_edits(args: &Value) -> Result<Vec<Wire>, String> {
    let bad = || "missing or bad argument: edits".to_string();
    let list = args
        .get("edits")
        .and_then(Value::as_array)
        .ok_or_else(bad)?;
    if list.len() > EDITS_MAX {
        return Err(format!("at most {EDITS_MAX} edits per request"));
    }
    let mut total = 0;
    let mut out = Vec::with_capacity(list.len());
    for e in list {
        let range = e.get("range").and_then(Value::as_array).ok_or_else(bad)?;
        let (Some(s), Some(end), 2) = (
            range.first().and_then(Value::as_u64),
            range.get(1).and_then(Value::as_u64),
            range.len(),
        ) else {
            return Err(bad());
        };
        let text = e.get("text").and_then(Value::as_str).ok_or_else(bad)?;
        total += text.len();
        out.push((s as usize, end as usize, text.to_string()));
    }
    if total as u64 > TEXT_MAX {
        return Err(TOO_LARGE.into());
    }
    Ok(out)
}

// ---- buffer.edit ----

pub(super) fn buffer_edit(
    st: &Shared,
    peer: &Peer,
    args: &Value,
    reply: Reply,
    cx: &mut App,
) -> Result<(), String> {
    let base = args
        .get("base_version")
        .and_then(Value::as_u64)
        .ok_or("missing or bad argument: base_version")?;
    let edits = wire_edits(args)?;
    let edit_id = match args.get("edit_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.len() <= EDIT_ID_MAX => Some(s.clone()),
        Some(_) => return Err("bad argument: edit_id".into()),
    };
    let open = open_doc(st, target_arg(args)?, cx);
    let (st, who) = (st.clone(), peer.public);
    cx.spawn(async move |cx| {
        let r = async {
            let path = open.await?;
            // Something to edit: an open editor, or a kept buffer (read
            // from disk now if need be).
            if cx.update(|cx| needs_buffer(&st, &path, cx))? {
                let p = path.clone();
                let loaded = cx
                    .background_executor()
                    .spawn(async move { Buffer::read(&p) })
                    .await
                    .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
                cx.update(|cx| keep(&st, &path, loaded, cx))?;
            }
            cx.update(|cx| apply(&st, who, &path, base, &edits, edit_id.as_deref(), cx))
        }
        .await;
        let _ = reply.send(r);
    })
    .detach();
    Ok(())
}

/// No editor has the file open and no project keeps a buffer for it.
fn needs_buffer(st: &Shared, path: &Path, cx: &App) -> Result<bool, String> {
    let aliases = {
        let s = st.borrow();
        let d = s.files.docs.get(path).ok_or("couldn't open that file")?;
        if matches!(d.text, Text::TooLarge { .. }) {
            return Err(TOO_LARGE.into());
        }
        d.aliases.clone()
    };
    Ok(editor_view::open_editor_at(&aliases, cx).is_none()
        && Projects::held_buffer_model(path, cx).is_none())
}

/// Keep the file just read for devices to edit, unless something to edit
/// turned up meanwhile.
fn keep(st: &Shared, path: &Path, loaded: sai_buffer::Loaded, cx: &mut App) -> Result<(), String> {
    if !needs_buffer(st, path, cx)? {
        return Ok(());
    }
    let model = Projects::model_for(path, cx).ok_or("no such project")?;
    let disk = loaded.stamp().map(Into::into);
    model.update(cx, |m, _| {
        m.add_buffer(path.to_path_buf(), Buffer::from_loaded(loaded), disk)
    });
    Ok(())
}

/// Hold the buffer `model` keeps for `path` for device `who`.
fn hold(st: &Shared, who: [u8; 32], path: &Path, model: &Entity<ProjectModel>, cx: &mut App) {
    let key = (path.to_path_buf(), who);
    let holding = st
        .borrow()
        .files
        .holds
        .get(&key)
        .is_some_and(|h| h.model == *model && model.read(cx).holds(path, &h.lease));
    if holding {
        return;
    }
    let Some(lease) = model.read(cx).buffer_lease(path) else {
        return;
    };
    let old = st.borrow_mut().files.holds.insert(
        key,
        Hold {
            model: model.clone(),
            lease,
            expiry: None,
        },
    );
    drop(old);
    // The device may have gone while the file was read.
    peers_changed(st, cx);
}

/// Bring the doc up to date with its source at once (a desktop edit not
/// synced yet), so device edits rebase past it.
fn catch_up(st: &Shared, path: &Path, cx: &mut App) {
    let Some((aliases, attached, held, old)) = st.borrow().files.docs.get(path).map(|d| {
        (
            d.aliases.clone(),
            d.editor.as_ref().map(|a| (a.editor.clone(), a.version)),
            d.held,
            d.text.clone(),
        )
    }) else {
        return;
    };
    let new = match source(path, &aliases, attached.as_ref().map(|(w, _)| w), cx) {
        super::Source::Editor(e, v, rope) => {
            let same = attached
                .as_ref()
                .is_some_and(|(w, _)| w.entity_id() == e.entity_id());
            if same && attached.as_ref().is_some_and(|(_, av)| *av == v) {
                return;
            }
            let fresh = (!same).then(|| attach(st, path, &e, v, cx));
            let mut s = st.borrow_mut();
            let Some(d) = s.files.docs.get_mut(path) else {
                return;
            };
            match (fresh, d.editor.as_mut()) {
                (Some(a), _) => d.editor = Some(a),
                (None, Some(a)) => a.version = v,
                (None, None) => {}
            }
            d.held = None;
            rope
        }
        super::Source::Held(v, rope) => {
            if held == Some(v) && attached.is_none() {
                return;
            }
            let mut s = st.borrow_mut();
            let Some(d) = s.files.docs.get_mut(path) else {
                return;
            };
            d.editor = None;
            d.held = Some(v);
            rope
        }
        super::Source::Disk => return,
    };
    let new = Text::from_rope(new);
    match delta(&old, &new, false) {
        super::Delta::Same => {}
        super::Delta::Edit(s, e, t) => {
            publish(st, path, new, Some(vec![(s, e, t)]), true, None);
        }
        super::Delta::Snapshot => {
            publish(st, path, new, None, false, None);
        }
    }
}

fn apply(
    st: &Shared,
    who: [u8; 32],
    path: &Path,
    base: u64,
    edits: &[Wire],
    edit_id: Option<&str>,
    cx: &mut App,
) -> Result<Value, String> {
    // The doc in step with its source; the edits go to that source: the
    // editor it follows, else the kept buffer.
    catch_up(st, path, cx);
    let editor = st
        .borrow()
        .files
        .docs
        .get(path)
        .ok_or("couldn't open that file")?
        .editor
        .as_ref()
        .and_then(|a| a.editor.upgrade());
    let model = match &editor {
        Some(_) => None,
        None => Some(Projects::held_buffer_model(path, cx).ok_or("couldn't open that file")?),
    };
    if let Some(m) = &model {
        hold(st, who, path, m, cx);
    }
    let (rope, current, rebased) = {
        let s = st.borrow();
        let d = s.files.docs.get(path).ok_or("couldn't open that file")?;
        let Text::Full(rope) = &d.text else {
            return Err(TOO_LARGE.into());
        };
        if base > d.version {
            return Err(format!("unknown version: {base}"));
        }
        if base < d.floor {
            return Err(CONFLICT.into());
        }
        let since: Vec<Span> = d
            .history
            .iter()
            .filter(|(v, _)| *v > base)
            .flat_map(|(_, e)| e.iter().copied())
            .collect();
        let rebased = rebase(edits, &since).ok_or(CONFLICT)?;
        (rope.clone(), d.version, rebased)
    };
    let chars = char_edits(&rope, &rebased)?;
    if chars.is_empty() {
        return Ok(json!({ "version": current }));
    }
    let read_only = || "read-only: the file can't be edited here".to_string();
    let (v, new) = match (&editor, &model) {
        (Some(e), _) => e
            .update(cx, |e, cx| {
                if e.apply_remote_edits(&chars, cx) {
                    e.text_snapshot()
                } else {
                    None
                }
            })
            .ok_or_else(read_only)?,
        (None, Some(m)) => m
            .update(cx, |m, cx| {
                let h = m.held_buffer_mut(path)?;
                if h.buffer.is_read_only() {
                    return None;
                }
                h.buffer.begin_batch();
                for (range, text) in &chars {
                    h.buffer.edit(range.clone(), text, range.start, range.start);
                }
                h.buffer.end_batch();
                cx.notify();
                Some((h.buffer.version(), h.buffer.rope().clone()))
            })
            .ok_or_else(read_only)?,
        (None, None) => return Err("couldn't open that file".into()),
    };
    // The doc is at the buffer's new version: no sync needed for it.
    if let Some(d) = st.borrow_mut().files.docs.get_mut(path) {
        match (&editor, d.editor.as_mut()) {
            (Some(_), Some(a)) => a.version = v,
            (Some(_), None) => {}
            (None, _) => d.held = Some(v),
        }
    }
    let version = publish(st, path, Text::from_rope(new), Some(rebased), true, edit_id)
        .ok_or("couldn't open that file")?;
    Ok(json!({ "version": version }))
}

// ---- buffer.save ----

pub(super) fn buffer_save(
    st: &Shared,
    peer: &Peer,
    args: &Value,
    reply: Reply,
    cx: &mut App,
) -> Result<(), String> {
    let version = args
        .get("version")
        .and_then(Value::as_u64)
        .ok_or("missing or bad argument: version")?;
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let open = open_doc(st, target_arg(args)?, cx);
    let (st, who) = (st.clone(), peer.public);
    cx.spawn(async move |cx| {
        let r = match open.await {
            Ok(path) => cx.update(|cx| save(&st, who, &path, version, force, cx)),
            Err(e) => Err(e),
        };
        let _ = reply.send(r);
    })
    .detach();
    Ok(())
}

/// Save the file's text as the doc has it now (`version` or newer).
fn save(
    st: &Shared,
    who: [u8; 32],
    path: &Path,
    version: u64,
    force: bool,
    cx: &mut App,
) -> Result<Value, String> {
    catch_up(st, path, cx);
    let aliases = {
        let s = st.borrow();
        let d = s.files.docs.get(path).ok_or("couldn't open that file")?;
        if version > d.version {
            return Err(format!("unknown version: {version}"));
        }
        d.aliases.clone()
    };
    let saved = if let Some(e) = editor_view::open_editor_at(&aliases, cx) {
        let r = e.update(cx, |e, cx| e.save_for_link(force, cx));
        // Saving may tidy the text (trailing spaces, a final newline).
        catch_up(st, path, cx);
        r?
    } else if let Some(m) = Projects::held_buffer_model(path, cx) {
        let saved = m.update(cx, |m, _| -> Result<bool, String> {
            let h = m.held_buffer_mut(path).ok_or("couldn't open that file")?;
            let on_disk = disk_stamp(path);
            if !force && on_disk.is_some() && on_disk != h.disk {
                h.conflict = true;
                return Ok(false);
            }
            h.buffer
                .save()
                .map_err(|e| format!("couldn't save {}: {e}", path.display()))?;
            h.disk = disk_stamp(path);
            h.conflict = false;
            Ok(true)
        })?;
        // Clean now: nothing left to hold for this device.
        if saved {
            let held = st
                .borrow_mut()
                .files
                .holds
                .remove(&(path.to_path_buf(), who));
            if let Some(h) = held {
                let model = h.model.clone();
                drop(h);
                model.update(cx, |m, _| m.release_buffer(path));
            }
        }
        saved
    } else {
        // Nothing unsaved: the text is the disk's.
        true
    };
    if !saved {
        return Ok(json!({ "saved": false, "conflict": "disk" }));
    }
    let version = st
        .borrow()
        .files
        .docs
        .get(path)
        .map_or(version, |d| d.version);
    Ok(json!({ "saved": true, "version": version }))
}

// ---- Kept buffers and the disk ----

/// Look at the disk under a kept buffer, the way a desktop editor watches
/// its file: changed with no unsaved edits, it is reloaded (and the doc
/// syncs); changed under unsaved edits, it is marked in conflict.
pub(super) fn check_held_disk(st: &Shared, path: &Path, cx: &mut App) {
    let Some(model) = Projects::held_buffer_model(path, cx) else {
        return;
    };
    let Some((disk, dirty)) = model
        .read(cx)
        .held_buffer(path)
        .map(|h| (h.disk, h.buffer.is_dirty()))
    else {
        return;
    };
    let weak = Rc::downgrade(st);
    let path = path.to_path_buf();
    cx.spawn(async move |cx| {
        let p = path.clone();
        let now = cx
            .background_executor()
            .spawn(async move { disk_stamp(&p) })
            .await;
        if now.is_none() || now == disk {
            return;
        }
        let conflict = |cx: &mut gpui::AsyncApp| {
            cx.update(|cx| {
                model.update(cx, |m, _| {
                    if let Some(h) = m.held_buffer_mut(&path) {
                        h.conflict = true;
                    }
                })
            })
        };
        if dirty {
            conflict(cx);
            return;
        }
        let p = path.clone();
        let Ok(loaded) = cx
            .background_executor()
            .spawn(async move { Buffer::read(&p) })
            .await
        else {
            return;
        };
        let reloaded = cx.update(|cx| {
            model.update(cx, |m, _| {
                let Some(h) = m.held_buffer_mut(&path) else {
                    return false;
                };
                if h.disk != disk {
                    return false;
                }
                if h.buffer.is_dirty() {
                    h.conflict = true;
                    return false;
                }
                h.buffer.reload_from(loaded);
                h.disk = now;
                h.conflict = false;
                true
            })
        });
        if reloaded {
            cx.update(|cx| {
                if let Some(st) = weak.upgrade() {
                    sync(&st, &path, cx);
                }
            });
        }
    })
    .detach();
}

// ---- Holding kept buffers for devices ----

/// The connected devices changed: a device's hold ends once it has been
/// gone for [`PARK_TTL`], unless it comes back.
pub(in crate::link_host) fn peers_changed(st: &Shared, cx: &mut App) {
    let connected: HashSet<[u8; 32]> = peers(cx).into_iter().map(|(p, _)| p.public).collect();
    let starting: Vec<(PathBuf, [u8; 32])> = {
        let mut s = st.borrow_mut();
        let mut starting = Vec::new();
        for (key, h) in s.files.holds.iter_mut() {
            if connected.contains(&key.1) {
                h.expiry = None;
            } else if h.expiry.is_none() {
                starting.push(key.clone());
            }
        }
        starting
    };
    for key in starting {
        let weak = Rc::downgrade(st);
        let k = key.clone();
        let task = cx.spawn(async move |cx| {
            cx.background_executor().timer(PARK_TTL).await;
            cx.update(|cx| {
                let Some(st) = weak.upgrade() else {
                    return;
                };
                let held = st.borrow_mut().files.holds.remove(&k);
                if let Some(h) = held {
                    let model = h.model.clone();
                    drop(h);
                    model.update(cx, |m, _| m.release_buffer(&k.0));
                    // Subscribers see the text go back to the disk's.
                    sync(&st, &k.0, cx);
                }
            });
        });
        if let Some(h) = st.borrow_mut().files.holds.get_mut(&key) {
            h.expiry = Some(task);
        }
    }
}

/// The server is gone: let go of every kept buffer it held.
pub(in crate::link_host) fn release_all(st: &Shared, cx: &mut App) {
    let holds = std::mem::take(&mut st.borrow_mut().files.holds);
    for ((path, _), h) in holds {
        let model = h.model.clone();
        drop(h);
        model.update(cx, |m, _| m.release_buffer(&path));
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc, time::Duration};

    use gpui::{AppContext, Entity, TestAppContext};
    use sai_link::{ClientEvent, LinkClient, PARK_TTL};
    use serde_json::{Value, json};

    use super::super::super::{
        peers,
        tests::{Fx, T, call, event, setup, snapshot, until, wait},
    };
    use crate::editor_view::Editor;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn topic(fx: &Fx, rel: &str) -> String {
        format!("buffer/{}/{rel}", fx.root.display())
    }

    fn settings(fx: &Fx, cx: &mut TestAppContext) {
        let file = fx._dir.path().join("settings.toml");
        cx.update(|cx| {
            cx.set_global(crate::app_settings::AppSettings {
                file: sai_settings::SettingsFile::load(file),
                keymap_errors: Vec::new(),
            })
        });
    }

    /// An editor tab on `file`, as the desktop opens one.
    fn open_editor(cx: &mut TestAppContext, file: &Path) -> Entity<Editor> {
        let buffer = sai_buffer::Buffer::open(file).unwrap();
        cx.new(|cx| Editor::new(buffer, false, cx))
    }

    fn editor_text(cx: &mut TestAppContext, e: &Entity<Editor>) -> String {
        e.read_with(cx, |e, _| e.text_snapshot().unwrap().1.to_string())
    }

    fn edit_args(fx: &Fx, rel: &str, base: u64, edits: Value) -> Value {
        json!({"root": fx.root, "path": rel, "base_version": base, "edits": edits})
    }

    fn call_on(
        cx: &mut TestAppContext,
        client: &Arc<LinkClient>,
        op: &str,
        args: Value,
    ) -> Result<Value, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let (c, op) = (client.clone(), op.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(c.request(&op, args, T));
        });
        wait(cx, || rx.try_recv().ok())
    }

    /// A device's copy of a file, kept by applying the topic's events.
    struct Follower {
        text: String,
        version: u64,
    }

    impl Follower {
        fn from(snap: &Value) -> Self {
            Follower {
                text: snap["text"].as_str().unwrap().to_string(),
                version: snap["version"].as_u64().unwrap(),
            }
        }

        fn apply(&mut self, ev: &Value) {
            let v = ev["version"].as_u64().unwrap();
            assert!(v > self.version, "versions go up: {ev}");
            for e in ev["edits"].as_array().unwrap() {
                let s = e["range"][0].as_u64().unwrap() as usize;
                let end = e["range"][1].as_u64().unwrap() as usize;
                self.text.replace_range(s..end, e["text"].as_str().unwrap());
            }
            self.version = v;
        }

        /// Apply events until the copy is at `version`.
        fn reach(
            &mut self,
            cx: &mut TestAppContext,
            rx: &async_channel::Receiver<ClientEvent>,
            version: u64,
        ) {
            while self.version < version {
                let ev = event(cx, rx);
                self.apply(&ev);
            }
        }
    }

    #[gpui::test]
    fn edit_applies_and_bumps_version(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, cx);
        let file = fx.root.join("notes.txt");
        write(&file, "hello world\n");
        let rx = fx.client.subscribe(&topic(&fx, "notes.txt"), Value::Null);
        let mut f = Follower::from(&snapshot(cx, &rx));
        let v0 = f.version;
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v0,
                json!([{"range": [6, 11], "text": "there"}, {"range": [0, 0], "text": "> "}]),
            ),
        )
        .unwrap();
        let v1 = r["version"].as_u64().unwrap();
        assert!(v1 > v0);
        // Subscribers see it as a normal event, the edits as sent.
        let ev = event(cx, &rx);
        assert_eq!(ev["version"], v1);
        assert_eq!(
            ev["edits"],
            json!([{"range": [6, 11], "text": "there"}, {"range": [0, 0], "text": "> "}])
        );
        f.apply(&ev);
        assert_eq!(f.text, "> hello there\n");
        // Unsaved: held by the project, the file untouched.
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello world\n");
        let held = fx.model.read_with(cx, |m, _| {
            m.held_buffer(&file)
                .map(|h| (h.buffer.rope().to_string(), h.buffer.is_dirty()))
        });
        assert_eq!(held, Some(("> hello there\n".to_string(), true)));
        // An edit against the newest version needs no rebase; spans follow.
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v1,
                json!([{"range": [14, 14], "text": "!"}]),
            ),
        )
        .unwrap();
        let v2 = r["version"].as_u64().unwrap();
        assert!(v2 > v1);
        f.reach(cx, &rx, v2);
        assert_eq!(f.text, "> hello there\n!");
        // A desktop editor opened now opens on the same buffer, unsaved
        // device edits and all.
        let editor = cx.new(|cx| Editor::open(file.clone(), cx));
        until(cx, |cx| {
            editor.read_with(cx, |e, _| e.text_snapshot().is_some())
        });
        assert_eq!(editor_text(cx, &editor), "> hello there\n!");
        assert!(editor.read_with(cx, |e, _| e.is_dirty()));
        assert!(
            fx.model
                .read_with(cx, |m, _| m.held_buffer(&file).is_none())
        );
        // From now on device edits go to it.
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(&fx, "notes.txt", v2, json!([{"range": [0, 2], "text": ""}])),
        )
        .unwrap();
        let v3 = r["version"].as_u64().unwrap();
        f.reach(cx, &rx, v3);
        assert_eq!(editor_text(cx, &editor), "hello there\n!");
        assert_eq!(f.text, "hello there\n!");
        // Bad requests.
        let e = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(&fx, "notes.txt", v3 + 1000, json!([])),
        )
        .unwrap_err();
        assert!(e.contains("unknown version"), "{e}");
        let e = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v3,
                json!([{"range": [5, 99], "text": ""}]),
            ),
        )
        .unwrap_err();
        assert!(e.contains("bad range"), "{e}");
        let e = call(
            cx,
            &fx,
            "buffer.edit",
            json!({"root": fx.root, "path": "../x.txt", "base_version": v3, "edits": []}),
        )
        .unwrap_err();
        assert!(e.contains("outside project"), "{e}");
        assert_eq!(editor_text(cx, &editor), "hello there\n!");
        fx.stop(cx);
    }

    /// The desktop types while the phone edits against older versions:
    /// non-overlapping edits are moved past the desktop's, an overlapping
    /// one is refused, and every subscriber ends up with the editor's text.
    #[gpui::test]
    fn concurrent_edits_rebase_or_refuse(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, cx);
        let file = fx.root.join("notes.txt");
        write(&file, "hello world\n");
        let editor = open_editor(cx, &file);
        let rx = fx.client.subscribe(&topic(&fx, "notes.txt"), Value::Null);
        let mut f = Follower::from(&snapshot(cx, &rx));
        let v0 = f.version;

        // The desktop types at the start; the phone hasn't seen it.
        editor.update(cx, |e, cx| e.edit_for_test(0..0, "A", cx));
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v0,
                json!([{"range": [6, 11], "text": "there"}]),
            ),
        )
        .unwrap();
        let v = r["version"].as_u64().unwrap();
        assert_eq!(editor_text(cx, &editor), "Ahello there\n");
        f.reach(cx, &rx, v);
        assert_eq!(f.text, "Ahello there\n");

        // Typed again, and the phone edits the same spot from version v0
        // (before both): it overlaps the phone's own rebased edit.
        editor.update(cx, |e, cx| e.edit_for_test(13..13, "B", cx));
        let e = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v0,
                json!([{"range": [8, 10], "text": "XX"}]),
            ),
        )
        .unwrap_err();
        assert_eq!(e, "conflict");
        assert_eq!(editor_text(cx, &editor), "Ahello there\nB");

        // A phone insertion right where the desktop just typed lands after
        // the desktop's text; one well before it isn't moved.
        editor.update(cx, |e, cx| e.edit_for_test(1..1, "C", cx));
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v,
                json!([{"range": [0, 0], "text": "<"}, {"range": [14, 14], "text": "D"}]),
            ),
        )
        .unwrap();
        let v = r["version"].as_u64().unwrap();
        assert_eq!(editor_text(cx, &editor), "<AChello there\nBD");
        f.reach(cx, &rx, v);
        assert_eq!(f.text, editor_text(cx, &editor));

        // Many interleaved: the follower always matches the editor.
        for i in 0..10 {
            let pos = 1 + i;
            editor.update(cx, |e, cx| e.edit_for_test(pos..pos, "d", cx));
            let r = call(
                cx,
                &fx,
                "buffer.edit",
                edit_args(
                    &fx,
                    "notes.txt",
                    f.version,
                    json!([{"range": [0, 0], "text": "p"}]),
                ),
            )
            .unwrap();
            f.reach(cx, &rx, r["version"].as_u64().unwrap());
        }
        let text = editor_text(cx, &editor);
        assert_eq!(f.text, text);
        assert_eq!(text.matches('p').count(), 10);
        assert_eq!(text.matches('d').count(), 10);
        fx.stop(cx);
    }

    #[gpui::test]
    fn edit_shows_in_open_desktop_editor(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, cx);
        let file = fx.root.join("src/main.rs");
        write(&file, "fn main() {}\n");
        let editor = open_editor(cx, &file);
        let rx = fx.client.subscribe(&topic(&fx, "src/main.rs"), Value::Null);
        let v0 = snapshot(cx, &rx)["version"].as_u64().unwrap();
        let mut args = edit_args(
            &fx,
            "src/main.rs",
            v0,
            json!([{"range": [11, 11], "text": "\n    run();\n"}]),
        );
        args["edit_id"] = json!("e1");
        let r = call(cx, &fx, "buffer.edit", args).unwrap();
        let v1 = r["version"].as_u64().unwrap();
        // Live in the editor, unsaved; nothing held by the project.
        assert_eq!(editor_text(cx, &editor), "fn main() {\n    run();\n}\n");
        assert!(editor.read_with(cx, |e, _| e.is_dirty()));
        assert!(
            fx.model
                .read_with(cx, |m, _| m.held_buffer(&file).is_none())
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "fn main() {}\n",
            "not saved"
        );
        // One event, carrying the device's tag; no echo from the editor.
        let ev = event(cx, &rx);
        assert_eq!(
            ev,
            json!({"version": v1, "edits": [{"range": [11, 11], "text": "\n    run();\n"}], "edit_id": "e1"})
        );
        for _ in 0..3 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
        std::thread::sleep(Duration::from_millis(50));
        cx.run_until_parked();
        assert!(rx.try_recv().is_err());
        // The phone's edit is its own undo step on the desktop.
        editor.update(cx, |e, cx| e.edit_for_test(0..0, "// x\n", cx));
        editor.update(cx, |e, cx| e.undo_for_test(cx));
        assert_eq!(editor_text(cx, &editor), "fn main() {\n    run();\n}\n");
        editor.update(cx, |e, cx| e.undo_for_test(cx));
        assert_eq!(editor_text(cx, &editor), "fn main() {}\n");
        fx.stop(cx);
    }

    #[gpui::test]
    fn save_writes_file(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, cx);
        let file = fx.root.join("notes.txt");
        write(&file, "one\n");
        let rx = fx.client.subscribe(&topic(&fx, "notes.txt"), Value::Null);
        let v0 = snapshot(cx, &rx)["version"].as_u64().unwrap();
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v0,
                json!([{"range": [3, 3], "text": " two"}]),
            ),
        )
        .unwrap();
        let v1 = r["version"].as_u64().unwrap();
        let save = json!({"root": fx.root, "path": "notes.txt", "version": v1});
        let r = call(cx, &fx, "buffer.save", save).unwrap();
        assert_eq!(r["saved"], true, "{r}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one two\n");
        // Saved and clean: nothing left for the project to hold.
        assert!(
            fx.model
                .read_with(cx, |m, _| m.held_buffer(&file).is_none())
        );

        // With a desktop editor open, it saves through the editor.
        let editor = open_editor(cx, &file);
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v1,
                json!([{"range": [0, 3], "text": "1"}]),
            ),
        )
        .unwrap();
        let v2 = r["version"].as_u64().unwrap();
        assert!(editor.read_with(cx, |e, _| e.is_dirty()));
        let save = json!({"root": fx.root, "path": "notes.txt", "version": v2});
        let r = call(cx, &fx, "buffer.save", save).unwrap();
        assert_eq!(r["saved"], true, "{r}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "1 two\n");
        assert!(!editor.read_with(cx, |e, _| e.is_dirty()));
        fx.stop(cx);
    }

    #[gpui::test]
    fn save_detects_disk_change(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, cx);
        let file = fx.root.join("notes.txt");
        write(&file, "one\n");
        let rx = fx.client.subscribe(&topic(&fx, "notes.txt"), Value::Null);
        let v0 = snapshot(cx, &rx)["version"].as_u64().unwrap();
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v0,
                json!([{"range": [3, 3], "text": " two"}]),
            ),
        )
        .unwrap();
        let v1 = r["version"].as_u64().unwrap();
        // An agent writes the file under the unsaved edit.
        std::fs::write(&file, "agent wrote this\n").unwrap();
        let save = json!({"root": fx.root, "path": "notes.txt", "version": v1});
        let r = call(cx, &fx, "buffer.save", save.clone()).unwrap();
        assert_eq!(r, json!({"saved": false, "conflict": "disk"}));
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "agent wrote this\n"
        );
        // The device's edit is still there, unsaved; overwriting is asked
        // for explicitly.
        let mut force = save;
        force["force"] = json!(true);
        let r = call(cx, &fx, "buffer.save", force).unwrap();
        assert_eq!(r["saved"], true, "{r}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one two\n");

        // The same guard through an open editor.
        let editor = open_editor(cx, &file);
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v1,
                json!([{"range": [0, 3], "text": "1"}]),
            ),
        )
        .unwrap();
        let v2 = r["version"].as_u64().unwrap();
        std::fs::write(&file, "agent again, longer\n").unwrap();
        let save = json!({"root": fx.root, "path": "notes.txt", "version": v2});
        let r = call(cx, &fx, "buffer.save", save).unwrap();
        assert_eq!(r, json!({"saved": false, "conflict": "disk"}));
        assert!(editor.read_with(cx, |e, _| e.is_dirty()));
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "agent again, longer\n"
        );
        fx.stop(cx);
    }

    #[gpui::test]
    fn utf8_ranges_with_emoji(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, cx);
        let file = fx.root.join("e.txt");
        write(&file, "a\u{1F600}b\n");
        let rx = fx.client.subscribe(&topic(&fx, "e.txt"), Value::Null);
        let mut f = Follower::from(&snapshot(cx, &rx));
        // Byte ranges: the emoji is bytes 1..5.
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "e.txt",
                f.version,
                json!([{"range": [1, 5], "text": "\u{e9}\u{1F389}"}]),
            ),
        )
        .unwrap();
        f.reach(cx, &rx, r["version"].as_u64().unwrap());
        assert_eq!(f.text, "a\u{e9}\u{1F389}b\n");
        let held = fx.model.read_with(cx, |m, _| {
            m.held_buffer(&file).map(|h| h.buffer.rope().to_string())
        });
        assert_eq!(held.as_deref(), Some("a\u{e9}\u{1F389}b\n"));
        // Inside a char: refused.
        let e = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "e.txt",
                f.version,
                json!([{"range": [4, 5], "text": "x"}]),
            ),
        )
        .unwrap_err();
        assert!(e.contains("bad range"), "{e}");
        // Rebased by bytes past a multi-byte edit made since.
        let old = f.version;
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "e.txt",
                old,
                json!([{"range": [0, 0], "text": "\u{1F680}"}]),
            ),
        )
        .unwrap();
        f.reach(cx, &rx, r["version"].as_u64().unwrap());
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(&fx, "e.txt", old, json!([{"range": [7, 8], "text": "B"}])),
        )
        .unwrap();
        f.reach(cx, &rx, r["version"].as_u64().unwrap());
        assert_eq!(f.text, "\u{1F680}a\u{e9}\u{1F389}B\n");
        fx.stop(cx);
    }

    /// Unsaved device edits outlive a disconnect for `PARK_TTL`; after that
    /// the project lets the buffer go and the text is the disk's again.
    #[gpui::test]
    fn device_edits_survive_reconnect_within_park_ttl(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, cx);
        let file = fx.root.join("notes.txt");
        write(&file, "one\n");
        let rx = fx.client.subscribe(&topic(&fx, "notes.txt"), Value::Null);
        let v0 = snapshot(cx, &rx)["version"].as_u64().unwrap();
        call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v0,
                json!([{"range": [3, 3], "text": " two"}]),
            ),
        )
        .unwrap();
        let held = |cx: &mut TestAppContext| {
            fx.model.read_with(cx, |m, _| {
                m.held_buffer(&file).map(|h| h.buffer.rope().to_string())
            })
        };
        drop(rx);
        fx.client.close();
        until(cx, |cx| cx.update(|cx| peers(cx).is_empty()));
        std::thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
        cx.executor()
            .advance_clock(PARK_TTL - Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(held(cx).as_deref(), Some("one two\n"), "kept for a while");
        // Back in time: kept, and the device sees its edit.
        let client = fx.reconnect();
        until(cx, |cx| cx.update(|cx| !peers(cx).is_empty()));
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(held(cx).as_deref(), Some("one two\n"));
        let rx = client.subscribe(&topic(&fx, "notes.txt"), Value::Null);
        assert_eq!(snapshot(cx, &rx)["text"], "one two\n");
        let r = call_on(
            cx,
            &client,
            "buffer.save",
            json!({"root": fx.root, "path": "notes.txt", "version": 0}),
        )
        .unwrap();
        assert_eq!(r["saved"], true);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one two\n");

        // Gone for good: dropped after PARK_TTL, the disk's text is back.
        let v = snapshot_version(cx, &client, &fx);
        call_on(
            cx,
            &client,
            "buffer.edit",
            edit_args(&fx, "notes.txt", v, json!([{"range": [0, 0], "text": "x"}])),
        )
        .unwrap();
        drop(rx);
        client.close();
        until(cx, |cx| cx.update(|cx| peers(cx).is_empty()));
        std::thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
        cx.executor()
            .advance_clock(PARK_TTL + Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(held(cx), None);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one two\n");
        cx.update(super::super::super::stop);
    }

    fn snapshot_version(cx: &mut TestAppContext, client: &Arc<LinkClient>, fx: &Fx) -> u64 {
        let rx = client.subscribe(&topic(fx, "notes.txt"), Value::Null);
        snapshot(cx, &rx)["version"].as_u64().unwrap()
    }

    /// A desktop editor opened after the device subscribed, typed in
    /// before the doc looked at it: a device edit first takes in the
    /// desktop's edit (as an event of its own), then rebases past it.
    #[gpui::test]
    fn device_edit_catches_up_with_unsynced_desktop_edits(cx: &mut TestAppContext) {
        let fx = setup(cx);
        settings(&fx, cx);
        let file = fx.root.join("notes.txt");
        write(&file, "hello world\n");
        let rx = fx.client.subscribe(&topic(&fx, "notes.txt"), Value::Null);
        let mut f = Follower::from(&snapshot(cx, &rx));
        let v0 = f.version;
        // Opened and typed in; the doc still has the disk's text.
        let editor = open_editor(cx, &file);
        editor.update(cx, |e, cx| e.edit_for_test(0..0, "Hey, ", cx));
        cx.run_until_parked();
        assert!(rx.try_recv().is_err(), "not synced yet");
        let r = call(
            cx,
            &fx,
            "buffer.edit",
            edit_args(
                &fx,
                "notes.txt",
                v0,
                json!([{"range": [6, 11], "text": "there"}]),
            ),
        )
        .unwrap();
        let v = r["version"].as_u64().unwrap();
        assert_eq!(editor_text(cx, &editor), "Hey, hello there\n");
        // Two events: the desktop's edit, then the device's, rebased.
        let ev = event(cx, &rx);
        assert_eq!(ev["edits"], json!([{"range": [0, 0], "text": "Hey, "}]));
        f.apply(&ev);
        let ev = event(cx, &rx);
        assert_eq!(ev["version"], v);
        assert_eq!(ev["edits"], json!([{"range": [11, 16], "text": "there"}]));
        f.apply(&ev);
        assert_eq!(f.text, "Hey, hello there\n");
        fx.stop(cx);
    }

    fn apply_wire(text: &str, edits: &[(usize, usize, String)]) -> String {
        let mut t = text.to_string();
        for (s, e, new) in edits {
            t.replace_range(*s..*e, new);
        }
        t
    }

    fn spans(edits: &[(usize, usize, String)]) -> Vec<super::Span> {
        edits.iter().map(|(s, e, t)| (*s, *e, t.len())).collect()
    }

    fn w(s: usize, e: usize, t: &str) -> (usize, usize, String) {
        (s, e, t.to_string())
    }

    #[test]
    fn rebase_shifts_past_or_refuses() {
        use super::rebase;
        // Before it: shifted. After it: left alone.
        assert_eq!(
            rebase(&[w(5, 6, "x")], &[(1, 3, 0)]),
            Some(vec![w(3, 4, "x")])
        );
        assert_eq!(
            rebase(&[w(1, 2, "x")], &[(5, 6, 3)]),
            Some(vec![w(1, 2, "x")])
        );
        // Two insertions at one place: the one made first stays first.
        assert_eq!(
            rebase(&[w(2, 2, "d")], &[(2, 2, 1)]),
            Some(vec![w(3, 3, "d")])
        );
        // Touching ends aren't overlaps.
        assert_eq!(
            rebase(&[w(2, 5, "")], &[(5, 5, 2)]),
            Some(vec![w(2, 5, "")])
        );
        assert_eq!(
            rebase(&[w(5, 7, "")], &[(2, 5, 0)]),
            Some(vec![w(2, 4, "")])
        );
        // Overlaps, and an insertion inside a replaced range, are refused.
        assert_eq!(rebase(&[w(2, 6, "")], &[(4, 8, 0)]), None);
        assert_eq!(rebase(&[w(4, 4, "x")], &[(2, 6, 1)]), None);
        // Sequential edits on both sides.
        let orig = "0123456789";
        let device = [w(0, 0, "ab"), w(5, 6, "")];
        assert_eq!(apply_wire(orig, &device), "ab012456789");
        let desktop = [w(3, 3, "X")];
        let moved = rebase(&device, &spans(&desktop)).unwrap();
        assert_eq!(moved, vec![w(0, 0, "ab"), w(6, 7, "")]);
        assert_eq!(
            apply_wire(&apply_wire(orig, &desktop), &moved),
            "ab012X456789"
        );
    }

    /// Random edits on text of distinct letters, each side inserting
    /// chars of its own: whenever a rebase goes through, the result keeps
    /// what each side inserted (and didn't take back), drops what either
    /// deleted, and keeps the rest of the original in order.
    #[test]
    fn rebase_keeps_both_sides_edits() {
        let orig: String = ('a'..='z').collect();
        let mut seed = 0x2545_f491_u64;
        let mut rand = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let edits = |rand: &mut dyn FnMut(usize) -> usize, pool: &str| {
            let mut t = orig.clone();
            let mut pool = pool.chars();
            let mut out = Vec::new();
            for _ in 0..1 + rand(3) {
                let s = rand(t.len() + 1);
                let e = s + rand((t.len() - s).min(4) + 1);
                let ins = if rand(3) == 0 {
                    String::new()
                } else {
                    pool.next().unwrap().to_string()
                };
                t.replace_range(s..e, &ins);
                out.push((s, e, ins));
            }
            out
        };
        let mut through = 0;
        for _ in 0..3000 {
            let desktop = edits(&mut rand, "ABC");
            let device = edits(&mut rand, "123");
            let Some(moved) = super::rebase(&device, &spans(&desktop)) else {
                continue;
            };
            through += 1;
            let got = apply_wire(&apply_wire(&orig, &desktop), &moved);
            let by_desktop = apply_wire(&orig, &desktop);
            let by_device = apply_wire(&orig, &device);
            let want: String = got.chars().filter(|c| c.is_ascii_lowercase()).collect();
            let kept: String = orig
                .chars()
                .filter(|c| by_desktop.contains(*c) && by_device.contains(*c))
                .collect();
            let case = format!("{desktop:?} / {device:?} -> {got}");
            assert_eq!(want, kept, "{case}");
            for c in by_desktop.chars().chain(by_device.chars()) {
                if !c.is_ascii_lowercase() {
                    assert_eq!(got.matches(c).count(), 1, "{c}: {case}");
                }
            }
            let inserted = |s: &str| s.chars().filter(|c| !c.is_ascii_lowercase()).count();
            assert_eq!(
                inserted(&got),
                inserted(&by_desktop) + inserted(&by_device),
                "{case}"
            );
            // Each side's own text reads the same within the result.
            for side in [&by_desktop, &by_device] {
                let mine = |s: &str| -> String {
                    s.chars()
                        .filter(|c| {
                            side.contains(*c) && (!c.is_ascii_lowercase() || kept.contains(*c))
                        })
                        .collect()
                };
                assert_eq!(mine(&got), mine(side), "{case}");
            }
        }
        assert!(through > 500, "only {through} went through");
    }

    #[gpui::test]
    fn features_include_buffer_edit(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let features = fx.client.host_info().features;
        assert!(features.iter().any(|f| f == "buffer_edit"), "{features:?}");
        fx.stop(cx);
    }
}
