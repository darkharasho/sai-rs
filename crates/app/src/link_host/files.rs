//! Files, buffers and canvases over link (docs/link-protocol.md sections
//! 10-12): browse a project's folders, follow a file with highlight
//! spans, edit and save it ([`edit`]), and read and tick canvases.
//!
//! Every path a device names is canonicalised off the UI thread and must
//! lie inside an open project's root (`Projects`); anything else is
//! refused with `outside project`, symlinks pointing out included.
//!
//! A followed file is a [`Doc`], shared by every subscription to it. Its
//! text comes from the desktop editor that has the file open, if one does
//! (unsaved edits included; each change goes out as the one edit that
//! covers it), else from the buffer a project keeps for devices' edits
//! (see `project_model`), else from the disk, looked at every [`POLL`]
//! the way the editor and canvas tabs watch theirs (a change goes out as
//! a whole replacement). Highlight spans are worked out off the UI thread, with
//! the parsed tree kept per version while the file is followed or was
//! asked for spans in the last [`KEEP`].

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant, SystemTime},
};

use gpui::{App, Entity, Subscription, Task, WeakEntity};
use ropey::Rope;
use sai_link::{EventSink, Peer, proto::ops};
use sai_syntax::Syntax;
use serde_json::{Value, json};

use super::{LinkHostEvent, Reply, Shared, Topic, register, secs, str_arg};
use crate::{
    canvas_view,
    editor_view::{self, Editor},
    project_model::Projects,
};

/// How often followed files and canvases are looked at on disk.
const POLL: Duration = Duration::from_secs(1);
/// Bigger files are followed without their text (`too_large`).
const TEXT_MAX: u64 = 2 << 20;
/// Most lines one `buffer.spans` covers.
const SPANS_MAX: usize = 400;
/// How long a file nobody follows stays parsed after a spans request.
const KEEP: Duration = Duration::from_secs(60);

const OUTSIDE: &str = "outside project";

/// A file's modified time and length, to notice changes.
type Stamp = (SystemTime, u64);

type SubReply = mpsc::Sender<Result<u64, String>>;

/// The last buffer version handed out, by any server this process ran:
/// versions only go up, across files and server restarts.
static LAST_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The files and canvases devices follow or asked about.
pub(super) struct Files {
    docs: HashMap<PathBuf, Doc>,
    canvases: HashMap<PathBuf, Canvas>,
    /// Buffers kept for devices' unsaved edits, by (file, device key).
    holds: HashMap<(PathBuf, [u8; 32]), edit::Hold>,
}

impl Default for Files {
    /// Versions start past the wall clock in milliseconds (and past any
    /// this process handed out), so a device never sees one again after
    /// link or the app restarts, as long as fewer than a thousand versions
    /// a second went out before.
    fn default() -> Self {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        LAST_VERSION.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
        Files {
            docs: HashMap::new(),
            canvases: HashMap::new(),
            holds: HashMap::new(),
        }
    }
}

impl Files {
    fn next_version(&mut self) -> u64 {
        LAST_VERSION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
    }
}

#[derive(Clone)]
enum Text {
    Full(Rope),
    /// Over [`TEXT_MAX`]: only the line count is kept.
    TooLarge {
        lines: usize,
    },
}

impl Text {
    fn lines(&self) -> usize {
        match self {
            Text::Full(r) => r.len_lines(),
            Text::TooLarge { lines } => *lines,
        }
    }

    fn from_rope(rope: Rope) -> Self {
        if rope.len_bytes() as u64 > TEXT_MAX {
            Text::TooLarge {
                lines: rope.len_lines(),
            }
        } else {
            Text::Full(rope)
        }
    }
}

/// A file devices follow (`buffer/...`) or asked spans of.
struct Doc {
    /// The file as desktop editors may name it: its canonical path, then
    /// the same file under each project's root as that was opened.
    aliases: Vec<PathBuf>,
    language: String,
    text: Text,
    version: u64,
    /// The file on disk as last read (`None` while an editor is the source).
    stamp: Option<Stamp>,
    /// The editor the text comes from.
    editor: Option<Attached>,
    /// Else the version of the project's kept buffer it was taken at.
    held: Option<u64>,
    /// The edits that made each version since `floor`, oldest first, to
    /// rebase device edits made against an older version.
    history: VecDeque<(u64, Vec<edit::Span>)>,
    /// The oldest version `history` reaches back to.
    floor: u64,
    /// A sync is running; `dirty`: run another after it.
    syncing: bool,
    dirty: bool,
    /// The last `buffer.spans` for it.
    spans_at: Option<Instant>,
    /// The tree for one version, parsed off the UI thread.
    syntax: Arc<Mutex<Option<(u64, Syntax)>>>,
    _poll: Task<()>,
}

struct Attached {
    editor: WeakEntity<Editor>,
    /// The editor's buffer version the text was taken at.
    version: u64,
    _sub: Subscription,
}

/// A canvas devices follow.
struct Canvas {
    text: String,
    stamp: Option<Stamp>,
    syncing: bool,
    _poll: Task<()>,
}

/// What a sync found: the change, the new text and its disk stamp.
type Found = (Delta, Text, Option<Stamp>);

/// Where a doc's text comes from now.
enum Source {
    /// A desktop editor with the file open: its buffer version and text.
    Editor(Entity<Editor>, u64, Rope),
    /// The buffer a project keeps for devices' edits: version and text.
    Held(u64, Rope),
    Disk,
}

/// What a sync took its text from.
enum Took {
    Editor(Entity<Editor>, u64),
    Held(u64),
    Disk,
}

/// The source of canonical `path` (named `aliases` by editors) now:
/// `prefer`, the editor it came from, if that is still open.
fn source(
    path: &Path,
    aliases: &[PathBuf],
    prefer: Option<&WeakEntity<Editor>>,
    cx: &App,
) -> Source {
    let editor = prefer
        .and_then(|w| w.upgrade())
        .or_else(|| editor_view::open_editor_at(aliases, cx))
        .and_then(|e| {
            let (v, rope) = e.read(cx).text_snapshot()?;
            Some((e, v, rope))
        });
    if let Some((e, v, rope)) = editor {
        return Source::Editor(e, v, rope);
    }
    Projects::held_buffer_model(path, cx)
        .and_then(|m| {
            let h = m.read(cx).held_buffer(path)?;
            Some(Source::Held(h.buffer.version(), h.buffer.rope().clone()))
        })
        .unwrap_or(Source::Disk)
}

/// What changed between two texts of a file.
enum Delta {
    Same,
    /// Replace bytes `start..end` of the old text with this.
    Edit(usize, usize, String),
    /// Too large either side: send a fresh snapshot.
    Snapshot,
}

mod edit;

pub(super) use edit::{peers_changed, release_all};

// ---- Paths ----

/// The open projects' roots (canonical).
pub(super) fn roots(cx: &App) -> Vec<PathBuf> {
    Projects::list(cx)
        .iter()
        .map(|m| Projects::root_of(m, cx).unwrap_or_else(|| m.read(cx).root().to_path_buf()))
        .collect()
}

/// Every name the desktop may use for canonical `path`: itself, and the
/// same file under each project's root as given when it was opened.
fn aliases(path: &Path, cx: &App) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    for m in Projects::list(cx) {
        let Some(key) = Projects::root_of(&m, cx) else {
            continue;
        };
        let raw = m.read(cx).root();
        if let Ok(rel) = path.strip_prefix(&key)
            && raw != key
        {
            out.push(raw.join(rel));
        }
    }
    out
}

/// `target`, canonical, and the (deepest) project root it lies in. Reads
/// the disk: off the UI thread.
pub(super) fn inside(roots: &[PathBuf], target: &Path) -> Result<(PathBuf, PathBuf), String> {
    if !target.is_absolute() {
        return Err(OUTSIDE.into());
    }
    let roots: Vec<PathBuf> = roots
        .iter()
        .filter_map(|r| dunce::canonicalize(r).ok())
        .collect();
    let root_of = |c: &Path| {
        roots
            .iter()
            .filter(|r| c.starts_with(r))
            .max_by_key(|r| r.components().count())
            .cloned()
    };
    match dunce::canonicalize(target) {
        Ok(c) => root_of(&c).map(|r| (c, r)).ok_or_else(|| OUTSIDE.into()),
        // Missing: "no such file" only inside a project, so a device can't
        // learn what exists outside one.
        Err(_) if root_of(&resolve_missing(target)).is_some() => {
            Err(format!("no such file or folder: {}", target.display()))
        }
        Err(_) => Err(OUTSIDE.into()),
    }
}

/// Where a path that doesn't resolve would be: its deepest existing
/// ancestor, canonical (symlinks followed), then the rest. `.` and `..`
/// are taken lexically first.
pub(super) fn resolve_missing(target: &Path) -> PathBuf {
    use std::path::Component;
    let mut norm = PathBuf::new();
    for c in target.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                norm.pop();
            }
            c => norm.push(c),
        }
    }
    let mut rest = Vec::new();
    let mut base = norm.as_path();
    loop {
        if let Ok(mut c) = dunce::canonicalize(base) {
            c.extend(rest.iter().rev());
            return c;
        }
        match (base.parent(), base.file_name()) {
            (Some(p), Some(n)) => {
                rest.push(n.to_os_string());
                base = p;
            }
            _ => return norm,
        }
    }
}

/// A followed path still resolves to itself (nothing on its way became a
/// symlink); `None` if it is missing for now. Off the UI thread.
fn still_there(path: &Path) -> Option<bool> {
    dunce::canonicalize(path).ok().map(|c| c == path)
}

/// `root`, canonical, if it is an open project's root.
pub(super) fn project_of(roots: &[PathBuf], root: &Path) -> Result<PathBuf, String> {
    let (c, r) = inside(roots, root)?;
    if c != r {
        return Err(format!("no such project: {}", root.display()));
    }
    Ok(c)
}

/// `args.root` joined with `args.path` (relative; empty or missing for
/// the root itself).
fn target_arg(args: &Value) -> Result<PathBuf, String> {
    let root = PathBuf::from(str_arg(args, "root")?);
    let path = args.get("path").and_then(Value::as_str).unwrap_or("");
    Ok(if path.is_empty() {
        root
    } else {
        root.join(path)
    })
}

fn usize_arg(args: &Value, key: &str) -> Result<usize, String> {
    args.get(key)
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .ok_or_else(|| format!("missing or bad argument: {key}"))
}

fn stamp_of(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

// ---- Requests ----

pub(super) fn request(
    st: &Shared,
    peer: &Peer,
    op: &str,
    args: &Value,
    reply: Reply,
    cx: &mut App,
) {
    let r = match op {
        ops::FS_LIST => fs_list(args, reply.clone(), cx),
        ops::BUFFER_SPANS => buffer_spans(st, args, reply.clone(), cx),
        ops::BUFFER_EDIT => edit::buffer_edit(st, peer, args, reply.clone(), cx),
        ops::BUFFER_SAVE => edit::buffer_save(st, peer, args, reply.clone(), cx),
        ops::BUFFER_REVERT => edit::buffer_revert(st, peer, args, reply.clone(), cx),
        ops::CANVAS_LIST => canvas_list(args, reply.clone(), cx),
        ops::CANVAS_TOGGLE => canvas_toggle(st, args, reply.clone(), cx),
        _ => Err(format!("unknown op: {op}")),
    };
    if let Err(e) = r {
        let _ = reply.send(Err(e));
    }
}

fn fs_list(args: &Value, reply: Reply, cx: &mut App) -> Result<(), String> {
    let target = target_arg(args)?;
    let roots = roots(cx);
    cx.background_executor()
        .spawn(async move {
            let r = inside(&roots, &target).and_then(|(dir, _)| list_dir(&dir, &roots));
            let _ = reply.send(r);
        })
        .detach();
    Ok(())
}

/// A folder's entries as the desktop's file tree shows them. A symlink
/// to a folder inside a project (in `roots`) is a `dir`, so a device can
/// open it; any other symlink is a `symlink`.
fn list_dir(dir: &Path, roots: &[PathBuf]) -> Result<Value, String> {
    if !dir.is_dir() {
        return Err(format!("not a folder: {}", dir.display()));
    }
    let mut entries: Vec<Value> = crate::file_tree::visible_entries(dir)
        .iter()
        .map(|e| {
            let kind = match e.file_type() {
                Some(t) if t.is_symlink() => match inside(roots, e.path()) {
                    Ok((c, _)) if c.is_dir() => "dir",
                    _ => "symlink",
                },
                Some(t) if t.is_dir() => "dir",
                _ => "file",
            };
            let meta = e.metadata().ok();
            let size = meta
                .as_ref()
                .filter(|_| kind == "file")
                .map_or(0, |m| m.len());
            let modified = meta.and_then(|m| m.modified().ok()).map_or(0, secs);
            json!({
                "name": e.file_name().to_string_lossy(),
                "kind": kind,
                "size": size,
                "modified": modified,
            })
        })
        .collect();
    // Folders first (linked ones too), then by name ignoring case, as the
    // file tree sorts.
    let key = |v: &Value| {
        (
            v["kind"] != "dir",
            v["name"].as_str().unwrap_or("").to_lowercase(),
        )
    };
    entries.sort_by_key(key);
    Ok(json!({ "entries": entries }))
}

// ---- Buffers ----

pub(super) fn subscribe_buffer(
    st: &Shared,
    file: &str,
    sink: EventSink,
    reply: SubReply,
    cx: &mut App,
) {
    let open = open_doc(st, PathBuf::from(file), cx);
    let st = st.clone();
    cx.spawn(async move |cx| {
        let opened = open.await;
        cx.update(|cx| {
            let path = match opened {
                Ok(p) => p,
                Err(e) => {
                    let _ = reply.send(Err(e));
                    return;
                }
            };
            let snap = st
                .borrow()
                .files
                .docs
                .get(&path)
                .map(|d| doc_snapshot(&path, d));
            match snap {
                Some(snap) => {
                    sink.snapshot(snap);
                    register(&st, Topic::Buffer(path), sink, reply, cx);
                }
                None => {
                    let _ = reply.send(Err("couldn't open that file".into()));
                }
            }
        })
    })
    .detach();
}

pub(super) fn buffer_unsubscribed(st: &Shared, path: &Path) {
    if kept(st, path) {
        return;
    }
    let idle = st
        .borrow()
        .files
        .docs
        .get(path)
        .is_some_and(|d| d.spans_at.is_none_or(|t| t.elapsed() > KEEP));
    if idle {
        let doc = st.borrow_mut().files.docs.remove(path);
        drop(doc);
    }
}

fn followed(st: &Shared, path: &Path) -> bool {
    st.borrow()
        .subs
        .values()
        .any(|s| matches!(&s.topic, Topic::Buffer(p) if p == path))
}

/// A doc stays while followed or while a device holds unsaved edits of it
/// (so their versions can still be rebased).
fn kept(st: &Shared, path: &Path) -> bool {
    followed(st, path) || st.borrow().files.holds.keys().any(|(p, _)| p == path)
}

fn buffer_sinks(st: &Shared, path: &Path) -> Vec<EventSink> {
    st.borrow()
        .subs
        .values()
        .filter(|s| matches!(&s.topic, Topic::Buffer(p) if p == path))
        .map(|s| s.sink.clone())
        .collect()
}

fn doc_snapshot(path: &Path, d: &Doc) -> Value {
    let mut v = json!({
        "path": path,
        "version": d.version,
        "lines": d.text.lines(),
        "language": d.language,
    });
    match &d.text {
        Text::Full(r) => v["text"] = json!(r.to_string()),
        Text::TooLarge { .. } => v["too_large"] = json!(true),
    }
    v
}

/// Check the file a device named and make sure it has a [`Doc`]. Returns
/// its canonical path.
fn open_doc(st: &Shared, target: PathBuf, cx: &mut App) -> Task<Result<PathBuf, String>> {
    let roots = roots(cx);
    let st = st.clone();
    cx.spawn(async move |cx| {
        let path = cx
            .background_executor()
            .spawn(async move {
                let (path, _) = inside(&roots, &target)?;
                if !path.is_file() {
                    return Err(format!("not a file: {}", path.display()));
                }
                Ok(path)
            })
            .await?;
        if cx.update(|_| st.borrow().files.docs.contains_key(&path)) {
            return Ok(path);
        }
        // An open editor's text (unsaved edits too), else the kept
        // buffer's, else the file's.
        let (aliases, src) = cx.update(|cx| {
            let aliases = aliases(&path, cx);
            let src = source(&path, &aliases, None, cx);
            (aliases, src)
        });
        let (text, stamp, took) = match src {
            Source::Editor(e, v, rope) => (Text::from_rope(rope), None, Took::Editor(e, v)),
            Source::Held(v, rope) => (Text::from_rope(rope), None, Took::Held(v)),
            Source::Disk => {
                let p = path.clone();
                let (text, stamp) = cx
                    .background_executor()
                    .spawn(async move { read_text(&p) })
                    .await?;
                (text, stamp, Took::Disk)
            }
        };
        cx.update(|cx| insert_doc(&st, &path, aliases, text, stamp, took, cx));
        Ok(path)
    })
}

fn insert_doc(
    st: &Shared,
    path: &Path,
    aliases: Vec<PathBuf>,
    text: Text,
    stamp: Option<Stamp>,
    took: Took,
    cx: &mut App,
) {
    // Opened meanwhile by another request.
    if st.borrow().files.docs.contains_key(path) {
        return;
    }
    let poll = poll_doc(st, path.to_path_buf(), cx);
    let (editor, held) = match took {
        Took::Editor(e, v) => (Some(attach(st, path, &e, v, cx)), None),
        Took::Held(v) => (None, Some(v)),
        Took::Disk => (None, None),
    };
    let mut s = st.borrow_mut();
    let version = s.files.next_version();
    s.files.docs.insert(
        path.to_path_buf(),
        Doc {
            aliases,
            language: sai_syntax::language_name(path),
            text,
            version,
            stamp,
            editor,
            held,
            history: VecDeque::new(),
            floor: version,
            syncing: false,
            dirty: false,
            spans_at: None,
            syntax: Arc::default(),
            _poll: poll,
        },
    );
}

/// Read a file for a [`Doc`]: its text, or only its line count when it is
/// over [`TEXT_MAX`]. Off the UI thread.
fn read_text(path: &Path) -> Result<(Text, Option<Stamp>), String> {
    let fail = |e: std::io::Error| format!("couldn't read {}: {e}", path.display());
    let stamp = stamp_of(path);
    if stamp.is_some_and(|(_, len)| len > TEXT_MAX) {
        return Ok((
            Text::TooLarge {
                lines: count_lines(path).map_err(fail)?,
            },
            stamp,
        ));
    }
    let bytes = std::fs::read(path).map_err(fail)?;
    if bytes.len() as u64 > TEXT_MAX {
        let lines = bytes.iter().filter(|b| **b == b'\n').count() + 1;
        return Ok((Text::TooLarge { lines }, stamp));
    }
    let rope = Rope::from_str(&String::from_utf8_lossy(&bytes));
    Ok((Text::Full(rope), stamp))
}

/// Lines as a rope counts them (line feeds + 1), without keeping the text.
fn count_lines(path: &Path) -> std::io::Result<usize> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 64 << 10];
    let mut n = 1;
    loop {
        let got = f.read(&mut buf)?;
        if got == 0 {
            return Ok(n);
        }
        n += buf[..got].iter().filter(|b| **b == b'\n').count();
    }
}

/// Hear about every edit of `editor` while it is the doc's source.
fn attach(
    st: &Shared,
    path: &Path,
    editor: &Entity<Editor>,
    version: u64,
    cx: &mut App,
) -> Attached {
    let weak = Rc::downgrade(st);
    let path = path.to_path_buf();
    let sub = cx.observe(editor, move |e, cx| {
        let Some(st) = weak.upgrade() else {
            return;
        };
        // Editors notify for cursor moves too: only edits matter.
        let v = e.read(cx).buffer_version();
        let edited = st
            .borrow()
            .files
            .docs
            .get(&path)
            .and_then(|d| d.editor.as_ref())
            .is_some_and(|a| a.version != v);
        if edited {
            sync(&st, &path, cx);
        }
    });
    Attached {
        editor: editor.downgrade(),
        version,
        _sub: sub,
    }
}

/// Look at the file every [`POLL`] while it is followed or recently asked
/// about; then let it go.
fn poll_doc(st: &Shared, path: PathBuf, cx: &mut App) -> Task<()> {
    let weak = Rc::downgrade(st);
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            let more = cx.update(|cx| {
                let Some(st) = weak.upgrade() else {
                    return false;
                };
                let idle = match st.borrow().files.docs.get(&path) {
                    None => return false,
                    Some(d) => d.spans_at.is_none_or(|t| t.elapsed() > KEEP),
                };
                if idle && !kept(&st, &path) {
                    let doc = st.borrow_mut().files.docs.remove(&path);
                    drop(doc);
                    return false;
                }
                edit::check_held_disk(&st, &path, cx);
                sync(&st, &path, cx);
                true
            });
            if !more {
                break;
            }
        }
    })
}

/// Bring a doc's text up to date with its source and tell its
/// subscribers what changed. Syncs asked for while one runs fold into one
/// more after it; one that finds the doc changed meanwhile (a device's
/// edit) throws its result away and runs again.
fn sync(st: &Shared, path: &Path, cx: &mut App) {
    let (aliases, attached, held, old, stamp, base) = {
        let mut s = st.borrow_mut();
        let Some(d) = s.files.docs.get_mut(path) else {
            return;
        };
        if d.syncing {
            d.dirty = true;
            return;
        }
        d.syncing = true;
        let attached = d.editor.as_ref().map(|a| (a.editor.clone(), a.version));
        (
            d.aliases.clone(),
            attached,
            d.held,
            d.text.clone(),
            d.stamp,
            d.version,
        )
    };
    // The source now: the editor it came from, one opened since, the
    // project's kept buffer, or disk.
    let src = source(path, &aliases, attached.as_ref().map(|(w, _)| w), cx);
    let from_buffer = attached.is_some() || held.is_some();
    // `Err`: the path no longer resolves to itself; stop following it.
    let (job, took): (Task<Result<Option<Found>, ()>>, Took) = match src {
        Source::Editor(e, v, rope) => {
            let same = attached
                .as_ref()
                .is_some_and(|(w, av)| w.entity_id() == e.entity_id() && *av == v);
            let job = if same {
                Task::ready(Ok(None))
            } else {
                cx.background_executor().spawn(async move {
                    let new = Text::from_rope(rope);
                    Ok(Some((delta(&old, &new, false), new, None)))
                })
            };
            (job, Took::Editor(e, v))
        }
        Source::Held(v, rope) => {
            let job = if held == Some(v) {
                Task::ready(Ok(None))
            } else {
                cx.background_executor().spawn(async move {
                    let new = Text::from_rope(rope);
                    Ok(Some((delta(&old, &new, false), new, None)))
                })
            };
            (job, Took::Held(v))
        }
        Source::Disk => {
            let p = path.to_path_buf();
            let job = cx.background_executor().spawn(async move {
                // Back from an editor or a kept buffer, the text may hold
                // unsaved edits that were thrown away: compare with the
                // disk whatever its stamp says.
                match still_there(&p) {
                    Some(false) => return Err(()),
                    None => return Ok(None),
                    Some(true) => {}
                }
                if !from_buffer && stamp_of(&p) == stamp {
                    return Ok(None);
                }
                let Ok((new, stamp)) = read_text(&p) else {
                    return Ok(None);
                };
                Ok(Some((delta(&old, &new, true), new, stamp)))
            });
            (job, Took::Disk)
        }
    };
    let st = st.clone();
    let path = path.to_path_buf();
    cx.spawn(async move |cx| {
        let found = job.await;
        cx.update(|cx| match found {
            Ok(found) => finish_sync(&st, &path, base, found, took, cx),
            Err(()) => stop_doc(&st, &path),
        });
    })
    .detach();
}

/// The path of a followed file now leads elsewhere: stop following it and
/// tell its subscribers (`{"error": ...}`; they should unsubscribe).
fn stop_doc(st: &Shared, path: &Path) {
    let doc = st.borrow_mut().files.docs.remove(path);
    drop(doc);
    let data = json!({ "error": OUTSIDE });
    for sink in buffer_sinks(st, path) {
        sink.send(data.clone());
    }
}

fn finish_sync(
    st: &Shared,
    path: &Path,
    base: u64,
    found: Option<Found>,
    took: Took,
    cx: &mut App,
) {
    let (attached_id, changed) = {
        let mut s = st.borrow_mut();
        let Some(d) = s.files.docs.get_mut(path) else {
            return;
        };
        let changed = d.version != base;
        if changed {
            d.syncing = false;
            d.dirty = false;
        }
        (d.editor.as_ref().map(|a| a.editor.entity_id()), changed)
    };
    // Found against a text that has changed since: look again.
    if changed {
        sync(st, path, cx);
        return;
    }
    // A new source editor is watched from now on.
    let fresh = match &took {
        Took::Editor(e, v) if attached_id != Some(e.entity_id()) => {
            Some(attach(st, path, e, *v, cx))
        }
        _ => None,
    };
    let (send, again) = {
        let mut s = st.borrow_mut();
        let Some(d) = s.files.docs.get_mut(path) else {
            return;
        };
        d.syncing = false;
        let from_disk = matches!(took, Took::Disk);
        match (took, fresh) {
            (Took::Disk, _) => {
                d.editor = None;
                d.held = None;
            }
            (Took::Held(v), _) => {
                d.editor = None;
                d.held = Some(v);
            }
            (Took::Editor(..), Some(a)) => {
                d.editor = Some(a);
                d.held = None;
            }
            (Took::Editor(_, v), None) => {
                if let Some(a) = d.editor.as_mut() {
                    a.version = v;
                }
                d.held = None;
            }
        }
        let mut send = None;
        if let Some((delta, text, stamp)) = found {
            d.stamp = stamp;
            send = match delta {
                Delta::Same => None,
                // A whole replacement (from disk) can't be rebased past.
                Delta::Edit(start, end, new) => {
                    Some((text, Some(vec![(start, end, new)]), !from_disk))
                }
                Delta::Snapshot => Some((text, None, false)),
            };
        }
        (send, std::mem::take(&mut d.dirty))
    };
    if let Some((text, edits, rebase)) = send {
        publish(st, path, text, edits, rebase, None);
    }
    if again {
        sync(st, path, cx);
    }
}

/// Give a doc its new `text` and a new version, and tell its subscribers:
/// `edits` (each `(start_byte, end_byte, text)` against the text as the
/// edit before it left it) as an event, or a fresh snapshot without them
/// or when the text is too large. `rebase`: device edits made before this
/// version may be moved past these edits (else they conflict). `edit_id`:
/// the device's tag for its edit, sent along. Returns the version.
fn publish(
    st: &Shared,
    path: &Path,
    text: Text,
    edits: Option<Vec<(usize, usize, String)>>,
    rebase: bool,
    edit_id: Option<&str>,
) -> Option<u64> {
    let (version, data, snapshot) = {
        let mut s = st.borrow_mut();
        let files = &mut s.files;
        let version = files.next_version();
        let d = files.docs.get_mut(path)?;
        d.text = text;
        d.version = version;
        let edits = edits.filter(|_| matches!(d.text, Text::Full(_)));
        let spans = edits
            .as_ref()
            .filter(|_| rebase)
            .map(|e| e.iter().map(|(s, e, t)| (*s, *e, t.len())).collect());
        edit::record(d, version, spans);
        match edits {
            Some(edits) => {
                let edits: Vec<Value> = edits
                    .into_iter()
                    .map(|(s, e, t)| json!({ "range": [s, e], "text": t }))
                    .collect();
                let mut data = json!({ "version": version, "edits": edits });
                if let Some(id) = edit_id {
                    data["edit_id"] = json!(id);
                }
                (version, data, false)
            }
            None => (version, doc_snapshot(path, d), true),
        }
    };
    for sink in buffer_sinks(st, path) {
        if snapshot {
            sink.snapshot(data.clone());
        } else {
            sink.send(data.clone());
        }
    }
    Some(version)
}

/// The change from `old` to `new`: the whole text (`whole`), else the one
/// edit covering what differs. Off the UI thread.
fn delta(old: &Text, new: &Text, whole: bool) -> Delta {
    let (a, b) = match (old, new) {
        (Text::Full(a), Text::Full(b)) => (a, b),
        // Still too large: only a new line count is worth a snapshot.
        (Text::TooLarge { lines: x }, Text::TooLarge { lines: y }) if x == y => {
            return Delta::Same;
        }
        _ => return Delta::Snapshot,
    };
    if a == b {
        return Delta::Same;
    }
    if whole {
        return Delta::Edit(0, a.len_bytes(), b.to_string());
    }
    let (a, b) = (a.to_string(), b.to_string());
    let mut pre = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(pre) || !b.is_char_boundary(pre) {
        pre -= 1;
    }
    let room = a.len().min(b.len()) - pre;
    let mut suf = a
        .bytes()
        .rev()
        .zip(b.bytes().rev())
        .take(room)
        .take_while(|(x, y)| x == y)
        .count();
    while !a.is_char_boundary(a.len() - suf) || !b.is_char_boundary(b.len() - suf) {
        suf -= 1;
    }
    Delta::Edit(pre, a.len() - suf, b[pre..b.len() - suf].to_string())
}

fn buffer_spans(st: &Shared, args: &Value, reply: Reply, cx: &mut App) -> Result<(), String> {
    let from = usize_arg(args, "from")?;
    let to = usize_arg(args, "to")?;
    if to < from {
        return Err("bad range: to is before from".into());
    }
    if to - from > SPANS_MAX {
        return Err(format!("at most {SPANS_MAX} lines per request"));
    }
    let open = open_doc(st, target_arg(args)?, cx);
    let st = st.clone();
    cx.spawn(async move |cx| {
        let path = match open.await {
            Ok(p) => p,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        let got = cx.update(|_| {
            let mut s = st.borrow_mut();
            let d = s
                .files
                .docs
                .get_mut(&path)
                .ok_or("couldn't open that file")?;
            d.spans_at = Some(Instant::now());
            match &d.text {
                Text::Full(r) => Ok((r.clone(), d.version, d.syntax.clone())),
                Text::TooLarge { .. } => Err("too large: the file is over 2 MiB"),
            }
        });
        let (rope, version, cache) = match got {
            Ok(g) => g,
            Err(e) => {
                let _ = reply.send(Err(e.into()));
                return;
            }
        };
        cx.background_executor()
            .spawn(async move {
                let _ = reply.send(Ok(spans(&path, &rope, version, &cache, from, to)));
            })
            .await;
    })
    .detach();
    Ok(())
}

/// Highlight spans for lines `from..to` of version `version`, parsing it
/// first unless `cache` holds that version's tree. Off the UI thread.
fn spans(
    path: &Path,
    rope: &Rope,
    version: u64,
    cache: &Mutex<Option<(u64, Syntax)>>,
    from: usize,
    to: usize,
) -> Value {
    let end = to.min(rope.len_lines());
    let from = from.min(end);
    let mut lines = vec![Vec::new(); end - from];
    if let Some(config) = sai_syntax::language_for(path) {
        let mut c = cache.lock().unwrap_or_else(|p| p.into_inner());
        if c.as_ref().is_none_or(|(v, _)| *v != version) {
            *c = Syntax::new(config, rope).map(|s| (version, s));
        }
        if let Some((_, s)) = c.as_mut() {
            lines = s.highlight_lines(rope, from..end);
        }
    }
    let lines: Vec<Value> = lines
        .iter()
        .map(|l| {
            l.iter()
                .map(|s| json!([s.cols.start, s.cols.end, s.highlight.name()]))
                .collect()
        })
        .collect();
    json!({ "version": version, "lines": lines })
}

// ---- Canvases ----

/// Canvas `name` of the project at `root`: the canonical root and file.
/// The file need not exist. Off the UI thread.
fn canvas_file(roots: &[PathBuf], root: &Path, name: &str) -> Result<(PathBuf, PathBuf), String> {
    if name.is_empty() || canvas_view::sanitize(name) != name {
        return Err(format!("no such canvas: {name}"));
    }
    let root = project_of(roots, root)?;
    let file = canvas_view::canvas_dir(&root).join(format!("{name}.md"));
    // A regular file only, as `canvas.list` lists (no symlinks).
    if !std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_file()) {
        return Err(format!("no such canvas: {name}"));
    }
    let (file, _) = inside(std::slice::from_ref(&root), &file)?;
    if !file.is_file() {
        return Err(format!("no such canvas: {name}"));
    }
    Ok((root, file))
}

fn read_lossy(path: &Path) -> Result<String, String> {
    std::fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .map_err(|e| format!("couldn't read {}: {e}", path.display()))
}

fn canvas_list(args: &Value, reply: Reply, cx: &mut App) -> Result<(), String> {
    let root = PathBuf::from(str_arg(args, "root")?);
    let roots = roots(cx);
    cx.background_executor()
        .spawn(async move {
            let _ = reply.send(list_canvases(&roots, &root));
        })
        .detach();
    Ok(())
}

fn list_canvases(roots: &[PathBuf], root: &Path) -> Result<Value, String> {
    let root = project_of(roots, root)?;
    let dir = canvas_view::canvas_dir(&root);
    if !dir.exists() {
        return Ok(json!({ "canvases": [] }));
    }
    let (dir, _) = inside(std::slice::from_ref(&root), &dir)?;
    let mut found: Vec<(String, u64)> = std::fs::read_dir(&dir)
        .map_err(|e| format!("couldn't read {}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "md") {
                return None;
            }
            let name = p.file_stem()?.to_string_lossy().into_owned();
            // Only names the topic and `canvas.toggle` accept.
            if canvas_view::sanitize(&name) != name {
                return None;
            }
            let modified = e.metadata().ok()?.modified().map_or(0, secs);
            Some((name, modified))
        })
        .collect();
    // Newest first.
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let canvases: Vec<Value> = found
        .into_iter()
        .map(|(name, modified)| json!({ "name": name, "modified": modified }))
        .collect();
    Ok(json!({ "canvases": canvases }))
}

pub(super) fn subscribe_canvas(
    st: &Shared,
    rest: &str,
    sink: EventSink,
    reply: SubReply,
    cx: &mut App,
) {
    let Some((root, name)) = rest.rsplit_once('/') else {
        let _ = reply.send(Err(format!("no such canvas: {rest}")));
        return;
    };
    let (root, name) = (PathBuf::from(root), name.to_string());
    let roots = roots(cx);
    let st = st.clone();
    cx.spawn(async move |cx| {
        let read = cx
            .background_executor()
            .spawn(async move {
                let (_, file) = canvas_file(&roots, &root, &name)?;
                let stamp = stamp_of(&file);
                let text = read_lossy(&file)?;
                Ok::<_, String>((file, text, stamp))
            })
            .await;
        cx.update(|cx| {
            let (file, text, stamp) = match read {
                Ok(r) => r,
                Err(e) => {
                    let _ = reply.send(Err(e));
                    return;
                }
            };
            if !st.borrow().files.canvases.contains_key(&file) {
                let poll = poll_canvas(&st, file.clone(), cx);
                st.borrow_mut().files.canvases.insert(
                    file.clone(),
                    Canvas {
                        text,
                        stamp,
                        syncing: false,
                        _poll: poll,
                    },
                );
            }
            let text = st.borrow().files.canvases[&file].text.clone();
            sink.snapshot(json!({ "text": text }));
            register(&st, Topic::Canvas(file), sink, reply, cx);
        });
    })
    .detach();
}

pub(super) fn canvas_unsubscribed(st: &Shared, path: &Path) {
    if !canvas_sinks(st, path).is_empty() {
        return;
    }
    let canvas = st.borrow_mut().files.canvases.remove(path);
    drop(canvas);
}

fn canvas_sinks(st: &Shared, path: &Path) -> Vec<EventSink> {
    st.borrow()
        .subs
        .values()
        .filter(|s| matches!(&s.topic, Topic::Canvas(p) if p == path))
        .map(|s| s.sink.clone())
        .collect()
}

fn poll_canvas(st: &Shared, path: PathBuf, cx: &mut App) -> Task<()> {
    let weak = Rc::downgrade(st);
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            let job = cx.update(|cx| {
                let st = weak.upgrade()?;
                let stamp = {
                    let mut s = st.borrow_mut();
                    let c = s.files.canvases.get_mut(&path)?;
                    if c.syncing {
                        return Some(None);
                    }
                    c.syncing = true;
                    c.stamp
                };
                let p = path.clone();
                // `Err`: the path leads elsewhere now.
                let read = cx.background_executor().spawn(async move {
                    match still_there(&p) {
                        Some(false) => return Err(()),
                        None => return Ok(None),
                        Some(true) => {}
                    }
                    let now = stamp_of(&p);
                    if now == stamp {
                        return Ok(None);
                    }
                    Ok(Some((read_lossy(&p).ok(), now)))
                });
                Some(Some((st, read)))
            });
            let (st, read) = match job {
                None => break,
                Some(None) => continue,
                Some(Some(j)) => j,
            };
            let found = read.await;
            let stop = cx.update(|_| {
                if let Some(c) = st.borrow_mut().files.canvases.get_mut(&path) {
                    c.syncing = false;
                }
                match found {
                    Ok(Some((text, stamp))) => canvas_changed(&st, &path, text, stamp),
                    Ok(None) => {}
                    Err(()) => {
                        let canvas = st.borrow_mut().files.canvases.remove(&path);
                        drop(canvas);
                        let data = json!({ "error": OUTSIDE });
                        for sink in canvas_sinks(&st, &path) {
                            sink.send(data.clone());
                        }
                        return true;
                    }
                }
                false
            });
            if stop {
                break;
            }
        }
    })
}

/// A canvas's file changed: keep its text and tell its subscribers.
fn canvas_changed(st: &Shared, path: &Path, text: Option<String>, stamp: Option<Stamp>) {
    let changed = {
        let mut s = st.borrow_mut();
        let Some(c) = s.files.canvases.get_mut(path) else {
            return;
        };
        c.stamp = stamp;
        match text {
            Some(t) if t != c.text => {
                c.text = t.clone();
                Some(t)
            }
            _ => None,
        }
    };
    if let Some(text) = changed {
        let data = json!({ "text": text });
        for sink in canvas_sinks(st, path) {
            sink.send(data.clone());
        }
    }
}

fn canvas_toggle(st: &Shared, args: &Value, reply: Reply, cx: &mut App) -> Result<(), String> {
    let root = PathBuf::from(str_arg(args, "root")?);
    let name = str_arg(args, "name")?;
    let line = usize_arg(args, "line")?;
    let checked = args
        .get("checked")
        .and_then(Value::as_bool)
        .ok_or("missing or bad argument: checked")?;
    // The task text the device showed on that line, if it says.
    let expect = match args.get("text") {
        None | Some(Value::Null) => None,
        Some(Value::String(t)) => Some(t.clone()),
        Some(_) => return Err("missing or bad argument: text".into()),
    };
    let roots = roots(cx);
    let st = st.clone();
    let n = name.clone();
    let work = cx.background_executor().spawn(async move {
        let (root, file) = canvas_file(&roots, &root, &n)?;
        let text = read_lossy(&file)?;
        let (new, task, changed) = toggle_task(&text, line, checked, expect.as_deref())?;
        if changed {
            sai_settings::write_atomic(&file, new.as_bytes())
                .map_err(|e| format!("couldn't write {}: {e}", file.display()))?;
        }
        let stamp = stamp_of(&file);
        let title = canvas_view::title_of(&new, &file);
        Ok::<_, String>((root, file, new, stamp, task, title, changed))
    });
    cx.spawn(async move |cx| {
        let (root, file, text, stamp, task, title, changed) = match work.await {
            Ok(w) => w,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        cx.update(|cx| {
            canvas_changed(&st, &file, Some(text), stamp);
            if changed {
                let mut roots = vec![root.clone()];
                for m in Projects::list(cx) {
                    if Projects::root_of(&m, cx).as_ref() != Some(&root) {
                        continue;
                    }
                    // The agent hears of it with the next message to any
                    // chat here, from the desktop or a device.
                    let (c, t) = (title.clone(), task.clone());
                    m.update(cx, |m, _| m.note_canvas_task(c, t, checked));
                    let raw = m.read(cx).root().to_path_buf();
                    if raw != root {
                        roots.push(raw);
                    }
                }
                let ui = st.borrow().ui.clone();
                ui.update(cx, |_, cx| {
                    cx.emit(LinkHostEvent::CanvasTask { roots, name })
                });
            }
        });
        let _ = reply.send(Ok(json!({})));
    })
    .detach();
    Ok(())
}

/// The error `canvas.toggle` answers when the line no longer holds the
/// task the device showed.
pub(crate) const CANVAS_CHANGED: &str = "the canvas changed";

/// Set the task box on line `line` (0-based) of `text` to `checked`.
/// Returns the new text, the task's text, and whether anything changed.
/// With `expect` (the task text the device showed there), a line that
/// isn't that task any more fails with [`CANVAS_CHANGED`].
fn toggle_task(
    text: &str,
    line: usize,
    checked: bool,
    expect: Option<&str>,
) -> Result<(String, String, bool), String> {
    let not_task = || match expect {
        Some(_) => CANVAS_CHANGED.to_string(),
        None => format!("line {line} is not a task"),
    };
    let start = match line {
        0 => 0,
        n => text
            .match_indices('\n')
            .nth(n - 1)
            .map(|(i, _)| i + 1)
            .ok_or_else(not_task)?,
    };
    let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
    let l = &text[start..end];
    let at = task_box(l).ok_or_else(not_task)?;
    let task = l[at + 2..].trim().to_string();
    if expect.is_some_and(|e| e.trim() != task) {
        return Err(CANVAS_CHANGED.into());
    }
    let was = l.as_bytes()[at] != b' ';
    if was == checked {
        return Ok((text.to_string(), task, false));
    }
    let mut new = text.to_string();
    new.replace_range(start + at..start + at + 1, if checked { "x" } else { " " });
    Ok((new, task, true))
}

/// Where the mark inside a task's box is on `line`: a list item (`-`,
/// `*`, `+`, `1.` or `1)`) whose text starts with `[ ]`, `[x]`, `[X]` or
/// `[!]`.
fn task_box(line: &str) -> Option<usize> {
    let lead = line.len() - line.trim_start().len();
    let rest = &line[lead..];
    let after = match rest.strip_prefix(['-', '*', '+']) {
        Some(r) => r,
        None => {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return None;
            }
            rest[digits..].strip_prefix(['.', ')'])?
        }
    };
    let marker = rest.len() - after.len();
    let gap = after.len() - after.trim_start_matches([' ', '\t']).len();
    let b = &after.as_bytes()[gap..];
    let boxed = gap > 0
        && b.len() >= 3
        && b[0] == b'['
        && matches!(b[1], b' ' | b'x' | b'X' | b'!')
        && b[2] == b']'
        && b.get(3).is_none_or(|c| c.is_ascii_whitespace());
    boxed.then_some(lead + marker + gap + 1)
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Instant};

    use gpui::{AppContext, TestAppContext};
    use sai_link::ClientEvent;
    use serde_json::{Value, json};

    use super::super::{
        LinkHostEvent, LinkUi,
        tests::{Fx, T, call, setup, snapshot},
    };

    /// How often the desktop looks at files, as the tests' clock sees it.
    const TICK: std::time::Duration = std::time::Duration::from_secs(1);

    /// Run the app, moving its clock on, until `f` has something.
    fn wait_ticking<R>(cx: &mut TestAppContext, mut f: impl FnMut() -> Option<R>) -> R {
        let end = Instant::now() + T;
        loop {
            cx.run_until_parked();
            if let Some(r) = f() {
                return r;
            }
            assert!(Instant::now() < end, "timed out");
            cx.executor().advance_clock(TICK);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn next_ticking(
        cx: &mut TestAppContext,
        rx: &async_channel::Receiver<ClientEvent>,
    ) -> ClientEvent {
        wait_ticking(cx, || rx.try_recv().ok())
    }

    fn buffer_topic(fx: &Fx, rel: &str) -> String {
        format!("buffer/{}/{rel}", fx.root.display())
    }

    fn names(list: &Value) -> Vec<String> {
        list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_string())
            .collect()
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The protocol's example spans are what the desktop sends for them.
    #[test]
    fn spans_fixture_is_desktop_output() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../link/fixtures/v1");
        let read = |n: &str| -> Value {
            let m: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.join(n)).unwrap()).unwrap();
            m["data"].clone()
        };
        let snap = read("ev_buffer_snapshot.json");
        let rope = ropey::Rope::from_str(snap["text"].as_str().unwrap());
        assert_eq!(snap["lines"], rope.len_lines());
        let path = snap["path"].as_str().unwrap();
        let got = super::spans(Path::new(path), &rope, 12, &Default::default(), 0, 3);
        assert_eq!(got, read("res_buffer_spans.json"));
        // The example edit applies to the example text.
        let ev = read("ev_buffer_edits.json");
        let e = &ev["edits"][0];
        let text = snap["text"].as_str().unwrap();
        let (a, b) = (
            e["range"][0].as_u64().unwrap() as usize,
            e["range"][1].as_u64().unwrap() as usize,
        );
        assert_eq!(&text[a..b], "hi");
    }

    #[test]
    fn task_boxes() {
        use super::{task_box, toggle_task};
        assert_eq!(task_box("- [ ] a"), Some(3));
        assert_eq!(task_box("  * [x] a"), Some(5));
        assert_eq!(task_box("12. [X]"), Some(5));
        assert_eq!(task_box("- [ ]a"), None);
        assert_eq!(task_box("-[ ] a"), None);
        assert_eq!(task_box("[ ] a"), None);
        assert_eq!(task_box("- [?] a"), None);
        let (t, task, changed) = toggle_task("a\n- [x] b\r\n", 1, false, None).unwrap();
        assert_eq!(
            (t.as_str(), task.as_str(), changed),
            ("a\n- [ ] b\r\n", "b", true)
        );
        let (_, _, changed) = toggle_task("- [ ] b", 0, false, None).unwrap();
        assert!(!changed);
        assert!(toggle_task("- [ ] b\n", 1, true, None).is_err());
        assert!(toggle_task("- [ ] b", 5, true, None).is_err());
        // With the text the device showed: it must still be that task.
        let (t, _, _) = toggle_task("- [ ] b \n", 0, true, Some("b")).unwrap();
        assert_eq!(t, "- [x] b \n");
        let changed = |r: Result<(String, String, bool), String>| r.unwrap_err();
        assert_eq!(
            changed(toggle_task("- [ ] c\n", 0, true, Some("b"))),
            "the canvas changed"
        );
        assert_eq!(
            changed(toggle_task("text\n", 0, true, Some("b"))),
            "the canvas changed"
        );
        assert_eq!(
            changed(toggle_task("- [ ] b", 3, true, Some("b"))),
            "the canvas changed"
        );
    }

    /// Versions never repeat, across servers (each makes a new `Files`),
    /// and start past the wall clock.
    #[test]
    fn versions_never_repeat_across_restarts() {
        let start = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let mut a = super::Files::default();
        let first = a.next_version();
        assert!(first > start, "{first} after the clock's {start}");
        let last = (0..5000).map(|_| a.next_version()).last().unwrap();
        // Link restarts right away, after more versions than milliseconds.
        drop(a);
        let mut b = super::Files::default();
        assert!(b.next_version() > last);
    }

    #[test]
    fn deltas_cover_what_changed() {
        use super::{Delta, Text, delta};
        let t = |s: &str| Text::Full(ropey::Rope::from_str(s));
        let d = |a: &str, b: &str| match delta(&t(a), &t(b), false) {
            Delta::Edit(s, e, x) => Some((s, e, x)),
            Delta::Same => None,
            Delta::Snapshot => panic!("snapshot"),
        };
        assert_eq!(d("abc", "abc"), None);
        assert_eq!(
            d("hello world", "hello there"),
            Some((6, 11, "there".into()))
        );
        assert_eq!(d("aaa", "aaaa"), Some((3, 3, "a".into())));
        assert_eq!(d("aé", "aè"), Some((1, 3, "è".into())));
        assert_eq!(d("ab", ""), Some((0, 2, String::new())));
        assert!(matches!(
            delta(&t("a"), &t("b"), true),
            Delta::Edit(0, 1, ref x) if x == "b"
        ));
        assert!(matches!(
            delta(&t("a"), &Text::TooLarge { lines: 9 }, false),
            Delta::Snapshot
        ));
        let big = |lines| Text::TooLarge { lines };
        assert!(matches!(delta(&big(9), &big(9), false), Delta::Same));
        assert!(matches!(delta(&big(9), &big(10), false), Delta::Snapshot));
    }

    #[gpui::test]
    fn fs_lists_dirs_first_and_hides_ignored(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let r = &fx.root;
        write(&r.join(".gitignore"), "target/\n*.log\n");
        write(&r.join("z.rs"), "fn z() {}\n");
        write(&r.join("a.txt"), "hello");
        write(&r.join("x.log"), "noise");
        write(&r.join("src/main.rs"), "fn main() {}\n");
        write(&r.join("target/debug/out"), "");
        write(&r.join(".git/HEAD"), "ref: refs/heads/main\n");
        std::fs::create_dir_all(r.join("B_dir")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(r.join("a.txt"), r.join("link")).unwrap();
            // A link to a folder in the project is a folder; one to a
            // folder outside every project stays a symlink.
            std::os::unix::fs::symlink(r.join("src"), r.join("m_src")).unwrap();
            let out = fx._dir.path().join("elsewhere");
            std::fs::create_dir_all(&out).unwrap();
            std::os::unix::fs::symlink(&out, r.join("out_link")).unwrap();
        }

        let list = call(cx, &fx, "fs.list", json!({"root": r, "path": ""})).unwrap();
        let mut want = if cfg!(unix) {
            vec!["B_dir", "m_src", "src", ".gitignore", "a.txt", "link"]
        } else {
            vec!["B_dir", "src", ".gitignore", "a.txt"]
        };
        if cfg!(unix) {
            want.push("out_link");
        }
        want.push("z.rs");
        assert_eq!(names(&list), want);
        let entries = list["entries"].as_array().unwrap();
        let a = entries.iter().find(|e| e["name"] == "a.txt").unwrap();
        assert_eq!(a["kind"], "file");
        assert_eq!(a["size"], 5);
        assert!(a["modified"].as_u64().unwrap() > 1_600_000_000);
        let d = entries.iter().find(|e| e["name"] == "src").unwrap();
        assert_eq!(d["kind"], "dir");
        if cfg!(unix) {
            let kind = |n: &str| entries.iter().find(|e| e["name"] == n).unwrap()["kind"].clone();
            assert_eq!(kind("link"), "symlink");
            assert_eq!(kind("m_src"), "dir");
            assert_eq!(kind("out_link"), "symlink");
            // And it opens as the folder it points to.
            let list = call(cx, &fx, "fs.list", json!({"root": r, "path": "m_src"})).unwrap();
            assert_eq!(names(&list), ["main.rs"]);
        }
        // A folder inside, by its path in the project.
        let list = call(cx, &fx, "fs.list", json!({"root": r, "path": "src"})).unwrap();
        assert_eq!(names(&list), ["main.rs"]);
        // A file isn't a folder.
        assert!(call(cx, &fx, "fs.list", json!({"root": r, "path": "a.txt"})).is_err());
        fx.stop(cx);
    }

    #[gpui::test]
    fn fs_rejects_paths_outside_projects(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let r = fx.root.clone();
        let outside = r.with_file_name("outside");
        write(&outside.join("secret.txt"), "secret");
        write(&r.join("ok.txt"), "fine");
        let refused = |res: Result<Value, String>| {
            let e = res.expect_err("refused");
            assert!(e.contains("outside project"), "{e}");
        };
        refused(call(
            cx,
            &fx,
            "fs.list",
            json!({"root": r, "path": "../outside"}),
        ));
        refused(call(
            cx,
            &fx,
            "fs.list",
            json!({"root": outside, "path": ""}),
        ));
        // Outside, missing or not, it's the same answer.
        refused(call(
            cx,
            &fx,
            "fs.list",
            json!({"root": r, "path": "../outside/nothing-here"}),
        ));
        let e = call(
            cx,
            &fx,
            "fs.list",
            json!({"root": r, "path": "nothing-here"}),
        )
        .unwrap_err();
        assert!(e.contains("no such file"), "{e}");
        refused(call(
            cx,
            &fx,
            "buffer.spans",
            json!({"root": r, "path": "../outside/secret.txt", "from": 0, "to": 1}),
        ));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, r.join("escape")).unwrap();
            refused(call(
                cx,
                &fx,
                "fs.list",
                json!({"root": r, "path": "escape"}),
            ));
            refused(call(
                cx,
                &fx,
                "buffer.spans",
                json!({"root": r, "path": "escape/secret.txt", "from": 0, "to": 1}),
            ));
            refused(call(
                cx,
                &fx,
                "fs.list",
                json!({"root": r, "path": "escape/nothing-here"}),
            ));
            let rx = fx
                .client
                .subscribe(&buffer_topic(&fx, "escape/secret.txt"), Value::Null);
            assert!(matches!(next_ticking(cx, &rx), ClientEvent::Lost));
        }
        let rx = fx.client.subscribe(
            &format!("buffer/{}", outside.join("secret.txt").display()),
            Value::Null,
        );
        assert!(matches!(next_ticking(cx, &rx), ClientEvent::Lost));
        // Inside is fine.
        let rx = fx
            .client
            .subscribe(&buffer_topic(&fx, "ok.txt"), Value::Null);
        assert_eq!(snapshot(cx, &rx)["text"], "fine");
        fx.stop(cx);
    }

    #[gpui::test]
    fn buffer_snapshot_and_disk_change_event(cx: &mut TestAppContext) {
        let fx = setup(cx);
        // Joined per component: the snapshot's path uses the OS separator.
        let file = fx.root.join("src").join("main.rs");
        write(&file, "fn main() {}\n");
        let rx = fx
            .client
            .subscribe(&buffer_topic(&fx, "src/main.rs"), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(snap["path"], json!(file));
        assert_eq!(snap["text"], "fn main() {}\n");
        assert_eq!(snap["lines"], 2);
        assert_eq!(snap["language"], "Rust");
        assert!(snap.get("too_large").is_none());
        let v0 = snap["version"].as_u64().unwrap();

        // Written by an agent: a whole replacement.
        std::fs::write(&file, "fn main() {\n    run();\n}\n").unwrap();
        let ev = match next_ticking(cx, &rx) {
            ClientEvent::Event(v) => v,
            other => panic!("wanted an event, got {other:?}"),
        };
        let v1 = ev["version"].as_u64().unwrap();
        assert!(v1 > v0);
        assert_eq!(
            ev["edits"],
            json!([{"range": [0, 13], "text": "fn main() {\n    run();\n}\n"}])
        );
        // Spans follow the new version.
        let spans = call(
            cx,
            &fx,
            "buffer.spans",
            json!({"root": fx.root, "path": "src/main.rs", "from": 0, "to": 3}),
        )
        .unwrap();
        assert_eq!(spans["version"], v1);
        assert_eq!(spans["lines"].as_array().unwrap().len(), 3);
        fx.stop(cx);
    }

    #[gpui::test]
    fn buffer_forwards_open_editor_edits(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let file = fx.root.join("notes.txt");
        write(&file, "hello world\n");
        let settings = fx._dir.path().join("settings.toml");
        cx.update(|cx| {
            cx.set_global(crate::app_settings::AppSettings {
                file: sai_settings::SettingsFile::load(settings),
                keymap_errors: Vec::new(),
            })
        });
        let buffer = sai_buffer::Buffer::open(&file).unwrap();
        let editor = cx.new(|cx| crate::editor_view::Editor::new(buffer, false, cx));
        let rx = fx
            .client
            .subscribe(&buffer_topic(&fx, "notes.txt"), Value::Null);
        let v0 = snapshot(cx, &rx)["version"].as_u64().unwrap();
        // Typed on the desktop, not saved: only what changed.
        editor.update(cx, |e, cx| e.edit_for_test(6..11, "there", cx));
        let ev = match next_ticking(cx, &rx) {
            ClientEvent::Event(v) => v,
            other => panic!("wanted an event, got {other:?}"),
        };
        assert!(ev["version"].as_u64().unwrap() > v0);
        assert_eq!(ev["edits"], json!([{"range": [6, 11], "text": "there"}]));
        // Closed without saving: back to what's on disk.
        drop(editor);
        let ev = match next_ticking(cx, &rx) {
            ClientEvent::Event(v) => v,
            other => panic!("wanted an event, got {other:?}"),
        };
        assert_eq!(
            ev["edits"],
            json!([{"range": [0, 12], "text": "hello world\n"}])
        );
        fx.stop(cx);
    }

    /// A followed file whose folder becomes a symlink out of the project
    /// stops being followed: one error event, nothing of the new target.
    #[cfg(unix)]
    #[gpui::test]
    fn buffer_stops_when_its_path_leads_outside(cx: &mut TestAppContext) {
        let fx = setup(cx);
        write(&fx.root.join("sub/f.txt"), "mine");
        let outside = fx.root.with_file_name("outside");
        write(&outside.join("f.txt"), "secret");
        let rx = fx
            .client
            .subscribe(&buffer_topic(&fx, "sub/f.txt"), Value::Null);
        assert_eq!(snapshot(cx, &rx)["text"], "mine");
        std::fs::rename(fx.root.join("sub"), fx.root.join("old")).unwrap();
        std::os::unix::fs::symlink(&outside, fx.root.join("sub")).unwrap();
        let ev = match next_ticking(cx, &rx) {
            ClientEvent::Event(v) => v,
            other => panic!("wanted an event, got {other:?}"),
        };
        assert_eq!(ev, json!({"error": "outside project"}));
        // And nothing after it.
        for _ in 0..3 {
            cx.executor().advance_clock(TICK);
            cx.run_until_parked();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        cx.run_until_parked();
        assert!(rx.try_recv().is_err());
        fx.stop(cx);
    }

    /// A tick from a device reaches the agent with the next message a
    /// device sends, with no desktop window open.
    #[gpui::test]
    fn phone_tick_reaches_next_phone_message_without_window(cx: &mut TestAppContext) {
        use crate::project_model::test_support::ScriptedSession;
        let fx = setup(cx);
        write(
            &fx.root.join(".sai/canvas/plan.md"),
            "# Plan\n- [ ] one\n- [ ] two\n",
        );
        let session = ScriptedSession::default();
        let s = session.clone();
        fx.model.update(cx, |m, _| {
            m.start_override = Some(Box::new(move || {
                let (_tx, rx) = async_channel::unbounded();
                (Box::new(s.clone()) as Box<dyn sai_chat::Session>, rx)
            }));
        });
        let id = call(
            cx,
            &fx,
            "chat.new",
            json!({"project": fx.root, "provider": "claude"}),
        )
        .unwrap()["chat_id"]
            .as_str()
            .unwrap()
            .to_string();
        call(
            cx,
            &fx,
            "canvas.toggle",
            json!({"root": fx.root, "name": "plan", "line": 2, "checked": true}),
        )
        .unwrap();
        assert!(cx.windows().is_empty());
        call(
            cx,
            &fx,
            "chat.send",
            json!({"chat_id": id, "text": "go on"}),
        )
        .unwrap();
        assert_eq!(
            session.calls(),
            ["send go on\n\n[Canvas update] Plan: checked \"two\""]
        );
        // Sent once.
        assert_eq!(fx.model.read_with(cx, |m, _| m.canvas_ticks()), 0);
        fx.stop(cx);
    }

    #[gpui::test]
    fn buffer_spans_are_range_limited(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let text: String = (0..500).map(|i| format!("fn f{i}() {{}}\n")).collect();
        write(&fx.root.join("big.rs"), &text);
        let args = |from: usize, to: usize| json!({"root": fx.root, "path": "big.rs", "from": from, "to": to});
        let e = call(cx, &fx, "buffer.spans", args(0, 401)).unwrap_err();
        assert!(e.contains("400"), "{e}");
        assert!(call(cx, &fx, "buffer.spans", args(5, 2)).is_err());
        let r = call(cx, &fx, "buffer.spans", args(0, 400)).unwrap();
        assert!(r["version"].as_u64().is_some());
        let lines = r["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 400);
        // `fn` is a keyword in char columns 0..2.
        assert!(
            lines[0]
                .as_array()
                .unwrap()
                .contains(&json!([0, 2, "keyword"])),
            "{}",
            lines[0]
        );
        // Past the end: only the lines there are.
        let r = call(cx, &fx, "buffer.spans", args(300, 700)).unwrap();
        assert_eq!(r["lines"].as_array().unwrap().len(), 201);
        fx.stop(cx);
    }

    #[gpui::test]
    fn buffer_too_large_has_no_text(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let line = "x".repeat(1023) + "\n";
        let text = line.repeat(2048) + "y";
        assert!(text.len() > 2 << 20);
        write(&fx.root.join("huge.txt"), &text);
        let rx = fx
            .client
            .subscribe(&buffer_topic(&fx, "huge.txt"), Value::Null);
        let snap = snapshot(cx, &rx);
        assert_eq!(snap["too_large"], true);
        assert!(snap.get("text").is_none());
        assert_eq!(snap["lines"], 2049);
        let e = call(
            cx,
            &fx,
            "buffer.spans",
            json!({"root": fx.root, "path": "huge.txt", "from": 0, "to": 10}),
        )
        .unwrap_err();
        assert!(e.contains("too large"), "{e}");
        fx.stop(cx);
    }

    #[gpui::test]
    fn canvas_toggle_flips_one_task_and_notifies_desktop(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let file = fx.root.join(".sai/canvas/plan.md");
        write(&file, "# Plan\n- [ ] one\n- [ ] two\ntext\n");
        // Names the topic wouldn't take aren't listed.
        write(&fx.root.join(".sai/canvas/odd name.md"), "x");
        type Heard = Vec<(Vec<std::path::PathBuf>, String)>;
        let heard: std::rc::Rc<std::cell::RefCell<Heard>> = Default::default();
        let h = heard.clone();
        let _sub = cx.update(|cx| {
            let ui = LinkUi::global(cx);
            cx.subscribe(&ui, move |_, ev: &LinkHostEvent, _| {
                if let LinkHostEvent::CanvasTask { roots, name } = ev {
                    h.borrow_mut().push((roots.clone(), name.clone()));
                }
            })
        });

        let list = call(cx, &fx, "canvas.list", json!({"root": fx.root})).unwrap();
        assert_eq!(list["canvases"].as_array().unwrap().len(), 1, "{list}");
        let c = &list["canvases"].as_array().unwrap()[0];
        assert_eq!(c["name"], "plan");
        assert!(c["modified"].as_u64().unwrap() > 1_600_000_000);

        let topic = format!("canvas/{}/plan", fx.root.display());
        let rx = fx.client.subscribe(&topic, Value::Null);
        assert_eq!(
            snapshot(cx, &rx)["text"],
            "# Plan\n- [ ] one\n- [ ] two\ntext\n"
        );
        let toggle = |line: usize, checked: bool| json!({"root": fx.root, "name": "plan", "line": line, "checked": checked});
        call(cx, &fx, "canvas.toggle", toggle(2, true)).unwrap();
        let want = "# Plan\n- [ ] one\n- [x] two\ntext\n";
        assert_eq!(std::fs::read_to_string(&file).unwrap(), want);
        let ev = match next_ticking(cx, &rx) {
            ClientEvent::Event(v) => v,
            other => panic!("wanted an event, got {other:?}"),
        };
        assert_eq!(ev, json!({"text": want}));
        assert_eq!(
            *heard.borrow(),
            [(vec![fx.root.clone()], "plan".to_string())]
        );
        // Waiting in the project for the next message to any chat.
        assert_eq!(fx.model.read_with(cx, |m, _| m.canvas_ticks()), 1);
        // Not a task, or no such line: refused, nothing written.
        let e = call(cx, &fx, "canvas.toggle", toggle(3, true)).unwrap_err();
        assert!(e.contains("not a task"), "{e}");
        assert!(call(cx, &fx, "canvas.toggle", toggle(40, true)).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), want);
        assert_eq!(heard.borrow().len(), 1);
        // The device says which task it saw: a different one is refused.
        let mut t = toggle(1, true);
        t["text"] = json!("two");
        let e = call(cx, &fx, "canvas.toggle", t).unwrap_err();
        assert_eq!(e, "the canvas changed");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), want);
        let mut t = toggle(1, true);
        t["text"] = json!("one");
        call(cx, &fx, "canvas.toggle", t).unwrap();
        let want = "# Plan\n- [x] one\n- [x] two\ntext\n";
        assert_eq!(std::fs::read_to_string(&file).unwrap(), want);
        let _ = next_ticking(cx, &rx);
        // A canvas changed on disk reaches the device.
        std::fs::write(&file, "# Plan\n- [x] one\n").unwrap();
        let ev = match next_ticking(cx, &rx) {
            ClientEvent::Event(v) => v,
            other => panic!("wanted an event, got {other:?}"),
        };
        assert_eq!(ev, json!({"text": "# Plan\n- [x] one\n"}));
        fx.stop(cx);
    }
}
