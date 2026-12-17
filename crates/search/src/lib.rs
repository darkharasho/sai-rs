//! Project search on ripgrep's libraries: gitignore-aware walk, literal or
//! regex matching, results streamed per file. Plus replace-all.

use std::{
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::UTF8};
use ignore::WalkBuilder;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineMatch {
    /// 1-based line number.
    pub line: u64,
    /// The line, trimmed of its line ending and cut to 400 chars.
    pub text: String,
    /// Byte ranges of matches within `text`.
    pub ranges: Vec<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMatches {
    pub path: PathBuf,
    pub matches: Vec<LineMatch>,
}

pub const MAX_MATCHES: usize = 20_000;

fn matcher(q: &Query) -> Result<RegexMatcher, String> {
    let mut b = RegexMatcherBuilder::new();
    b.case_insensitive(!q.case_sensitive)
        .word(q.whole_word)
        .line_terminator(Some(b'\n'));
    if !q.case_sensitive && q.text.chars().any(char::is_uppercase) {
        // Smart case: an uppercase letter means the user cares.
        b.case_insensitive(false);
    }
    if q.regex {
        b.build(&q.text)
    } else {
        b.fixed_strings(true).build(&q.text)
    }
    .map_err(|e| e.to_string())
}

/// Search `root`; `on_file` gets each file's matches as they're found.
/// Stops early when `cancel` is set or [`MAX_MATCHES`] is reached.
pub fn search(
    root: &Path,
    q: &Query,
    cancel: Arc<AtomicBool>,
    on_file: impl Fn(FileMatches) + Send + Sync,
) -> Result<usize, String> {
    if q.text.is_empty() {
        return Ok(0);
    }
    let m = matcher(q)?;
    let total = AtomicUsize::new(0);
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build_parallel();
    let on_file = &on_file;
    let m = &m;
    let total_ref = &total;
    let cancel_ref = &cancel;
    walker.run(|| {
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(0))
            .line_number(true)
            .build();
        Box::new(move |entry| {
            if cancel_ref.load(Ordering::Relaxed)
                || total_ref.load(Ordering::Relaxed) >= MAX_MATCHES
            {
                return ignore::WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return ignore::WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                return ignore::WalkState::Continue;
            }
            let mut found = Vec::new();
            let _ = searcher.search_path(
                m,
                entry.path(),
                UTF8(|line_no, line| {
                    let text: String = line
                        .trim_end_matches(['\n', '\r'])
                        .chars()
                        .take(400)
                        .collect();
                    let mut ranges = Vec::new();
                    let _ = m.find_iter(text.as_bytes(), |r| {
                        ranges.push(r.start()..r.end());
                        ranges.len() < 50
                    });
                    found.push(LineMatch {
                        line: line_no,
                        text,
                        ranges,
                    });
                    Ok(found.len() < 1000)
                }),
            );
            if !found.is_empty() {
                total_ref.fetch_add(found.len(), Ordering::Relaxed);
                on_file(FileMatches {
                    path: entry.into_path(),
                    matches: found,
                });
            }
            ignore::WalkState::Continue
        })
    });
    Ok(total.load(Ordering::Relaxed))
}

/// Byte ranges of every match of `q` in `text`.
pub fn match_ranges(text: &str, q: &Query) -> Result<Vec<Range<usize>>, String> {
    let m = matcher(q)?;
    let mut out = Vec::new();
    m.find_iter(text.as_bytes(), |r| {
        // Zero-width regex matches (e.g. `^`) would insert, not replace.
        if !r.is_empty() {
            out.push(r.start()..r.end());
        }
        true
    })
    .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Replace every match in `path`. Returns how many were replaced. The
/// new text goes to a synced temp file beside the original (keeping its
/// name and extension recognisable), then renames over it; symlinks are
/// followed.
pub fn replace_in_file(path: &Path, q: &Query, replacement: &str) -> io::Result<usize> {
    let target = std::fs::canonicalize(path)?;
    let text = std::fs::read_to_string(&target)?;
    let ranges = match_ranges(&text, q).map_err(io::Error::other)?;
    if ranges.is_empty() {
        return Ok(0);
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for r in &ranges {
        out.push_str(&text[last..r.start]);
        out.push_str(replacement);
        last = r.end;
    }
    out.push_str(&text[last..]);
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let tmp = target.with_file_name(format!(".{name}.sai-rs-replace-{}", std::process::id()));
    let write = || -> io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(out.as_bytes())?;
        if let Ok(meta) = std::fs::metadata(&target) {
            f.set_permissions(meta.permissions())?;
        }
        f.sync_all()?;
        std::fs::rename(&tmp, &target)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(ranges.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn fixture() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sai-search-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ignored")).unwrap();
        std::fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
        std::fs::write(dir.join("a.txt"), "Hello world\nhello there\nnothing\n").unwrap();
        std::fs::write(dir.join("ignored/b.txt"), "hello\n").unwrap();
        dir
    }

    #[test]
    fn finds_matches_respecting_gitignore() {
        let dir = fixture();
        let found = Mutex::new(Vec::new());
        let q = Query {
            text: "hello".into(),
            ..Default::default()
        };
        let n = search(&dir, &q, Arc::default(), |f| found.lock().unwrap().push(f)).unwrap();
        assert_eq!(n, 2);
        let found = found.into_inner().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].matches[0].line, 1);
        assert_eq!(found[0].matches[0].ranges, vec![0..5]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn smart_case_and_regex() {
        let dir = fixture();
        let count = |q: Query| search(&dir, &q, Arc::default(), |_| {}).unwrap();
        assert_eq!(
            count(Query {
                text: "Hello".into(),
                ..Default::default()
            }),
            1
        );
        assert_eq!(
            count(Query {
                text: "h.llo".into(),
                regex: true,
                ..Default::default()
            }),
            2
        );
        assert!(
            search(
                &dir,
                &Query {
                    text: "(".into(),
                    regex: true,
                    ..Default::default()
                },
                Arc::default(),
                |_| {}
            )
            .is_err()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replace_all_in_file() {
        let dir = fixture();
        let q = Query {
            text: "hello".into(),
            ..Default::default()
        };
        let n = replace_in_file(&dir.join("a.txt"), &q, "bye").unwrap();
        assert_eq!(n, 2);
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "bye world\nbye there\nnothing\n"
        );
        // No temp files left behind.
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("sai-rs-replace"))
            .collect();
        assert!(left.is_empty());
        assert!(replace_in_file(&dir.join("missing.txt"), &q, "x").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
