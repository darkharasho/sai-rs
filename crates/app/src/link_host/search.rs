//! Project search over link (docs/link-protocol.md, the `search/<root>`
//! topic): the desktop's project search ([`sai_search`]: gitignore-aware,
//! literal or regex, smart case) over an open project, streamed to the
//! device in batches as files are searched.
//!
//! Each subscription runs its own search on a thread of its own (the
//! search walks the tree on its own threads too). Unsubscribing sets the
//! search's cancel flag, so it stops at the next file. At most
//! [`CAP`] matches go out; then the search stops and says so.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
};

use gpui::App;
use sai_link::EventSink;
use sai_search::{FileMatches, Query};
use serde_json::{Value, json};

use super::{Shared, Topic, files, register, str_arg};

/// Most matches one search sends.
const CAP: usize = 2000;
/// About this many matches per event.
const BATCH: usize = 200;
/// Longest query, in bytes.
const QUERY_MAX: usize = 1000;
/// Longest preview, in chars.
const PREVIEW_MAX: usize = 200;
/// A match further into its line than this starts the preview
/// [`LEAD`] chars before it.
const FAR: usize = 160;
const LEAD: usize = 40;

type SubReply = mpsc::Sender<Result<u64, String>>;

/// What the search thread hands the UI thread.
enum Found {
    File(FileMatches),
    Done(Result<usize, String>),
}

/// Slows each file down and records each search's flags, in tests.
#[cfg(test)]
#[derive(Default)]
pub(super) struct TestProbe {
    pub(super) slow: std::time::Duration,
    /// Each search's cancel flag, and whether its thread finished.
    pub(super) runs: Vec<(Arc<AtomicBool>, Arc<AtomicBool>)>,
}

#[cfg(test)]
impl gpui::Global for TestProbe {}

fn bool_arg(args: &Value, key: &str) -> Result<bool, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("missing or bad argument: {key}")),
    }
}

fn query(args: &Value) -> Result<Query, String> {
    let text = str_arg(args, "query")?;
    if text.len() > QUERY_MAX {
        return Err("missing or bad argument: query".into());
    }
    Ok(Query {
        text,
        case_sensitive: bool_arg(args, "case")?,
        regex: bool_arg(args, "regex")?,
        whole_word: bool_arg(args, "whole_word")?,
    })
}

/// A query the matcher refused, for the device: the line saying what's
/// wrong.
fn bad_query(q: &Query, e: &str) -> String {
    let lines = || e.lines().map(str::trim).filter(|l| !l.is_empty());
    let why = lines()
        .find_map(|l| l.strip_prefix("error: "))
        .or_else(|| lines().next())
        .unwrap_or("invalid");
    let what = if q.regex { "regex" } else { "query" };
    format!("bad {what}: {why}")
}

/// Stop a search (its device unsubscribed, or link stopped).
pub(super) fn stop(flag: &AtomicBool) {
    flag.store(true, Ordering::SeqCst);
}

pub(super) fn subscribe(
    st: &Shared,
    root: &str,
    args: &Value,
    sink: EventSink,
    reply: SubReply,
    cx: &mut App,
) {
    let q = match query(args) {
        Ok(q) => q,
        Err(e) => {
            let _ = reply.send(Err(e));
            return;
        }
    };
    let root = PathBuf::from(root);
    let roots = files::roots(cx);
    let check = cx
        .background_executor()
        .spawn(async move { files::project_of(&roots, &root) });
    let st = st.clone();
    cx.spawn(async move |cx| {
        let root = match check.await {
            Ok(r) => r,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let rx = cx.update(|cx| {
            sink.snapshot(json!({ "matches": [] }));
            register(&st, Topic::Search(cancel.clone()), sink.clone(), reply, cx);
            start(&root, q.clone(), cancel.clone(), cx)
        });
        stream(&root, &q, &cancel, &rx.0, &rx.1, &sink).await;
    })
    .detach();
}

/// Start searching `root` on a thread. Its findings, and whether it
/// stopped at the cap.
fn start(
    root: &Path,
    q: Query,
    cancel: Arc<AtomicBool>,
    cx: &mut App,
) -> (async_channel::Receiver<Found>, Arc<AtomicBool>) {
    let (tx, rx) = async_channel::unbounded();
    let capped = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    #[cfg(test)]
    let slow = match cx.try_global::<TestProbe>() {
        Some(_) => {
            let p = cx.global_mut::<TestProbe>();
            p.runs.push((cancel.clone(), finished.clone()));
            p.slow
        }
        None => std::time::Duration::ZERO,
    };
    let _ = cx;
    let failed = tx.clone();
    let (root, cap) = (root.to_path_buf(), capped.clone());
    let spawned = std::thread::Builder::new()
        .name("link-search".into())
        .spawn(move || {
            let count = AtomicUsize::new(0);
            let flag = cancel.clone();
            let r = sai_search::search(&root, &q, cancel, |mut f| {
                #[cfg(test)]
                if !slow.is_zero() {
                    std::thread::sleep(slow);
                }
                let n = f.matches.len();
                let before = count.fetch_add(n, Ordering::SeqCst);
                if before + n > CAP {
                    // `capped` first: the UI thread reads a set cancel
                    // flag without it as an unsubscribe.
                    cap.store(true, Ordering::SeqCst);
                    flag.store(true, Ordering::SeqCst);
                    if before >= CAP {
                        return;
                    }
                    f.matches.truncate(CAP - before);
                }
                let _ = tx.send_blocking(Found::File(f));
            });
            let _ = tx.send_blocking(Found::Done(r));
            finished.store(true, Ordering::SeqCst);
        });
    if let Err(e) = spawned {
        let _ = failed.try_send(Found::Done(Err(format!("couldn't search: {e}"))));
    }
    (rx, capped)
}

/// Send the search's findings to `sink` in batches, then its end.
async fn stream(
    root: &Path,
    q: &Query,
    cancel: &AtomicBool,
    rx: &async_channel::Receiver<Found>,
    capped: &AtomicBool,
    sink: &EventSink,
) {
    // Set without `capped`: the device unsubscribed.
    let gone = || cancel.load(Ordering::SeqCst) && !capped.load(Ordering::SeqCst);
    let mut sent = 0;
    let mut end = None;
    while end.is_none() {
        let Ok(first) = rx.recv().await else {
            return;
        };
        let mut batch = Vec::new();
        let mut found = Some(first);
        while let Some(f) = found.take() {
            match f {
                Found::File(f) => batch.extend(entries(root, &f)),
                Found::Done(r) => end = Some(r),
            }
            if end.is_none() && batch.len() < BATCH {
                found = rx.try_recv().ok();
            }
        }
        if gone() {
            return;
        }
        if !batch.is_empty() {
            sent += batch.len();
            sink.send(json!({ "matches": batch }));
        }
    }
    let mut done = json!({ "done": true, "total": sent });
    match end {
        Some(Err(e)) => done["error"] = json!(bad_query(q, &e)),
        _ if capped.load(Ordering::SeqCst) => done["capped"] = json!(true),
        _ => {}
    }
    sink.send(done);
}

/// A file's matches as the device gets them.
fn entries(root: &Path, f: &FileMatches) -> Vec<Value> {
    let path = f
        .path
        .strip_prefix(root)
        .unwrap_or(&f.path)
        .to_string_lossy()
        .replace('\\', "/");
    f.matches
        .iter()
        .map(|m| {
            let (preview, ranges, col) = preview(&m.text, &m.ranges);
            json!({
                "path": path,
                "line": m.line,
                "col": col,
                "preview": preview,
                "ranges": ranges,
            })
        })
        .collect()
}

/// Chars of `text` before byte `b`.
fn chars_to(text: &str, b: usize) -> usize {
    let mut b = b.min(text.len());
    while !text.is_char_boundary(b) {
        b -= 1;
    }
    text[..b].chars().count()
}

/// The line as a short preview: leading whitespace gone, starting a
/// little before a match far along it (with `…`), at most
/// [`PREVIEW_MAX`] chars. The matches' char ranges in it, and the first
/// one's 1-based char column in the line.
fn preview(text: &str, ranges: &[Range<usize>]) -> (String, Vec<[usize; 2]>, usize) {
    let col = ranges.first().map_or(0, |r| chars_to(text, r.start)) + 1;
    let chars: Vec<char> = text.chars().collect();
    let indent = chars.iter().take_while(|c| c.is_whitespace()).count();
    let first = col - 1;
    let (start, lead) = if first >= indent + FAR {
        (first - LEAD, "…")
    } else {
        (indent, "")
    };
    let lead_n = lead.chars().count();
    let room = PREVIEW_MAX - lead_n;
    let end = chars.len().min(start + room);
    let cut = end < chars.len();
    let mut out: String = lead.to_string();
    out.extend(&chars[start..end]);
    if cut {
        out.pop();
        out.push('…');
    }
    let shown = end - start - usize::from(cut);
    let ranges = ranges
        .iter()
        .filter_map(|r| {
            let (s, e) = (chars_to(text, r.start), chars_to(text, r.end));
            if s < start || s >= start + shown {
                return None;
            }
            Some([s - start + lead_n, e.min(start + shown) - start + lead_n])
        })
        .collect();
    (out, ranges, col)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui::TestAppContext;
    use sai_link::{ClientEvent, proto::topics};
    use serde_json::{Value, json};

    use super::super::tests::{Fx, T, event, next, setup, snapshot, until};
    use super::*;

    fn root(fx: &Fx) -> String {
        fx.root.to_string_lossy().into_owned()
    }

    fn fixture(name: &str) -> Value {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../link/fixtures/v1");
        let text = std::fs::read_to_string(dir.join(name)).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()["data"].clone()
    }

    /// Every match a search sends, and its end event.
    fn collect(
        cx: &mut TestAppContext,
        rx: &async_channel::Receiver<ClientEvent>,
    ) -> (Vec<Value>, Value) {
        assert_eq!(snapshot(cx, rx), json!({ "matches": [] }));
        let mut all = Vec::new();
        loop {
            let ev = event(cx, rx);
            if ev["done"] == true {
                return (all, ev);
            }
            let batch = ev["matches"].as_array().unwrap();
            assert!(!batch.is_empty());
            all.extend(batch.iter().cloned());
        }
    }

    fn search(fx: &Fx, args: Value) -> async_channel::Receiver<ClientEvent> {
        fx.client.subscribe(&topics::search(&root(fx)), args)
    }

    #[gpui::test]
    fn search_streams_matches(cx: &mut TestAppContext) {
        let fx = setup(cx);
        std::fs::create_dir_all(fx.root.join("src")).unwrap();
        std::fs::create_dir_all(fx.root.join("ignored")).unwrap();
        std::fs::write(fx.root.join(".gitignore"), "ignored/\n").unwrap();
        std::fs::write(
            fx.root.join("a.txt"),
            "  let needle = 1;\nnothing\nNeedle again\n",
        )
        .unwrap();
        std::fs::write(fx.root.join("src/b.rs"), "fn needle() {}\n").unwrap();
        std::fs::write(fx.root.join("ignored/c.txt"), "needle\n").unwrap();

        let (mut all, done) = collect(cx, &search(&fx, json!({"query": "needle"})));
        all.sort_by_key(|m| (m["path"].as_str().unwrap().to_string(), m["line"].as_u64()));
        assert_eq!(
            all,
            vec![
                json!({"path": "a.txt", "line": 1, "col": 7, "preview": "let needle = 1;", "ranges": [[4, 10]]}),
                json!({"path": "a.txt", "line": 3, "col": 1, "preview": "Needle again", "ranges": [[0, 6]]}),
                json!({"path": "src/b.rs", "line": 1, "col": 4, "preview": "fn needle() {}", "ranges": [[3, 9]]}),
            ]
        );
        assert_eq!(done, json!({"done": true, "total": 3}));
        // The fixture's entries are this search's.
        for m in fixture("ev_search_matches.json")["matches"]
            .as_array()
            .unwrap()
        {
            assert!(all.contains(m), "{m}");
        }

        let (all, _) = collect(cx, &search(&fx, json!({"query": "needle", "case": true})));
        assert_eq!(all.len(), 2);
        let (all, _) = collect(
            cx,
            &search(&fx, json!({"query": "ne+dle\\(", "regex": true})),
        );
        assert_eq!(all.len(), 1);
        let (all, done) = collect(
            cx,
            &search(&fx, json!({"query": "needl", "whole_word": true})),
        );
        assert_eq!((all.len(), &done["total"]), (0, &json!(0)));

        // Outside every project: refused.
        let out = fx
            .client
            .subscribe(&topics::search("/"), json!({"query": "x"}));
        assert!(matches!(next(cx, &out), ClientEvent::Lost));
        let bad = search(&fx, json!({"query": 3}));
        assert!(matches!(next(cx, &bad), ClientEvent::Lost));
        fx.stop(cx);
    }

    #[gpui::test]
    fn unsubscribe_cancels(cx: &mut TestAppContext) {
        let fx = setup(cx);
        for i in 0..1000 {
            std::fs::write(fx.root.join(format!("f{i}.txt")), "needle\n").unwrap();
        }
        cx.update(|cx| {
            cx.set_global(TestProbe {
                slow: Duration::from_millis(100),
                ..TestProbe::default()
            })
        });
        let rx = search(&fx, json!({"query": "needle"}));
        snapshot(cx, &rx);
        let first = event(cx, &rx);
        assert!(!first["matches"].as_array().unwrap().is_empty());
        drop(rx);
        let dropped = Instant::now();
        // 1000 files at 100 ms each take seconds on any machine's walk
        // threads; a cancelled search ends after the files in hand.
        until(cx, |cx| {
            cx.read(|cx| {
                let runs = &cx.global::<TestProbe>().runs;
                runs.len() == 1
                    && runs[0].0.load(Ordering::SeqCst)
                    && runs[0].1.load(Ordering::SeqCst)
            })
        });
        assert!(
            dropped.elapsed() < Duration::from_secs(3),
            "{:?}",
            dropped.elapsed()
        );
        assert!(dropped.elapsed() < T);
        fx.stop(cx);
    }

    #[gpui::test]
    fn match_cap(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let body = "needle\n".repeat(100);
        for i in 0..30 {
            std::fs::write(fx.root.join(format!("f{i}.txt")), &body).unwrap();
        }
        let (all, done) = collect(cx, &search(&fx, json!({"query": "needle"})));
        assert_eq!(all.len(), CAP);
        assert_eq!(done, json!({"done": true, "total": CAP, "capped": true}));
        fx.stop(cx);
    }

    #[gpui::test]
    fn bad_regex_error(cx: &mut TestAppContext) {
        let fx = setup(cx);
        std::fs::write(fx.root.join("a.txt"), "x(\n").unwrap();
        let (all, done) = collect(cx, &search(&fx, json!({"query": "(", "regex": true})));
        assert!(all.is_empty());
        assert_eq!(done["done"], true);
        assert_eq!(done["total"], 0);
        assert_eq!(done, fixture("ev_search_error.json"));
        // The same text as a literal is fine.
        let (all, done) = collect(cx, &search(&fx, json!({"query": "("})));
        assert_eq!(all.len(), 1);
        assert!(done.get("error").is_none());
        fx.stop(cx);
    }

    #[gpui::test]
    fn features_include_search(cx: &mut TestAppContext) {
        let fx = setup(cx);
        assert!(fx.client.wait_connected(T));
        let features = fx.client.host_info().features;
        assert!(features.iter().any(|f| f == "search"), "{features:?}");
        fx.stop(cx);
    }

    #[test]
    fn previews() {
        let (p, r, col) = preview("\t\tfoo bar", std::slice::from_ref(&(4..7)));
        assert_eq!((p.as_str(), r, col), ("foo bar", vec![[2, 5]], 5));
        // A match far along: the preview starts a little before it.
        let line = format!("{}needle{}", "x".repeat(300), "y".repeat(10));
        let (p, r, col) = preview(&line, std::slice::from_ref(&(300..306)));
        assert_eq!(col, 301);
        assert!(p.starts_with('…'));
        assert_eq!(r, vec![[LEAD + 1, LEAD + 7]]);
        assert_eq!(
            &p.chars().skip(LEAD + 1).take(6).collect::<String>(),
            "needle"
        );
        // A long line is cut.
        let (p, r, _) = preview(&"é".repeat(400), std::slice::from_ref(&(0..2)));
        assert_eq!(p.chars().count(), PREVIEW_MAX);
        assert!(p.ends_with('…'));
        assert_eq!(r, vec![[0, 1]]);
    }
}
