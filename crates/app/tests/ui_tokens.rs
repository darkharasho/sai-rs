//! Keeps type consistent: views get fonts, sizes and weights only through
//! `sai_ui::TypeExt` (`.caption/.body/.prose/.title/.strong`), never by
//! hard-coding them. See docs/superpowers/specs/2026-12-20-ui-consistency-design.md.

use std::{fs, path::Path};

const FIX: &str = "use TypeExt (.caption/.body/.prose/.title/.strong)";

/// Files that may set type directly, and why.
const ALLOW: &[&str] = &[
    // The roles themselves.
    "crates/ui/src/text.rs",
    // Builds a `Font` per inline run; sized from the caller's base size.
    "crates/ui/src/markdown.rs",
    // The text grid follows `editor.*` settings, not the UI scale.
    "crates/app/src/editor_view.rs",
    "crates/app/src/editor_view/",
    "crates/app/src/terminal_view.rs",
];

/// Files not swept onto the roles yet. Only ever shrinks; empty when done.
const PENDING: &[&str] = &[
    "crates/app/src/chat_view.rs",
    "crates/app/src/chat_view/attach.rs",
    "crates/app/src/chat_view/cards.rs",
    "crates/app/src/chat_view/footer.rs",
    "crates/app/src/chat_view/messages.rs",
    "crates/app/src/chat_view/no_provider.rs",
    "crates/app/src/chat_view/rail.rs",
    "crates/app/src/chat_view/watch.rs",
    "crates/app/src/chat_view/worktree.rs",
    "crates/app/src/diff_view.rs",
    "crates/app/src/follow_view.rs",
    "crates/app/src/git_panel.rs",
    "crates/app/src/image_view.rs",
    "crates/app/src/onboarding.rs",
    "crates/app/src/palette.rs",
    "crates/app/src/plugins_panel.rs",
    "crates/app/src/prompt.rs",
    "crates/app/src/search_panel.rs",
    "crates/app/src/settings_pane.rs",
    "crates/app/src/shell/panes.rs",
    "crates/app/src/shell/sidebar.rs",
    "crates/app/src/shell/status_bar.rs",
    "crates/app/src/shell/title_bar.rs",
    "crates/app/src/titlebar.rs",
];

/// Why `line` hard-codes type, if it does.
fn offends(line: &str) -> Option<&'static str> {
    let code = line.split("//").next().unwrap_or("");
    let has_literal = |call: &str| {
        code.split(call).skip(1).any(|rest| {
            // The argument up to its closing paren at depth 0.
            let mut depth = 1;
            let arg: String = rest
                .chars()
                .take_while(|&c| {
                    match c {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    depth > 0
                })
                .collect();
            arg.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
                .any(|tok| tok.starts_with(|c: char| c.is_ascii_digit()))
        })
    };
    if code.contains(".font_family(") || code.contains(".font_weight(") {
        return Some(FIX);
    }
    if has_literal(".text_size(") || has_literal(".line_height(") {
        return Some(FIX);
    }
    None
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
}

fn walk(dir: &Path, out: &mut Vec<String>) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            let rel = p
                .strip_prefix(root())
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push(rel);
        }
    }
}

fn listed(list: &[&str], rel: &str) -> bool {
    list.iter().any(|a| {
        if a.ends_with('/') {
            rel.starts_with(a)
        } else {
            rel == *a
        }
    })
}

/// Every offending `path:line` outside ALLOW (and PENDING if `skip_pending`).
fn offenders(skip_pending: bool) -> Vec<String> {
    let mut files = Vec::new();
    walk(&root().join("crates/app/src"), &mut files);
    walk(&root().join("crates/ui/src"), &mut files);
    files.sort();
    let mut bad = Vec::new();
    for rel in files {
        if listed(ALLOW, &rel) || (skip_pending && listed(PENDING, &rel)) {
            continue;
        }
        let text = fs::read_to_string(root().join(&rel)).unwrap();
        // Tests may build styles to assert on.
        let text = text.split("#[cfg(test)]").next().unwrap();
        for (i, line) in text.lines().enumerate() {
            if let Some(why) = offends(line) {
                bad.push(format!("{rel}:{}: {why}: {}", i + 1, line.trim()));
            }
        }
    }
    bad
}

#[test]
fn no_hard_coded_type() {
    let bad = offenders(true);
    assert!(
        bad.is_empty(),
        "{} hard-coded type:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

#[test]
fn pending_is_shrinking() {
    assert!(PENDING.len() <= 24, "PENDING only ever shrinks");
}

#[test]
fn offends_examples() {
    assert!(offends(".text_size(px(11.))").is_some());
    assert!(offends(".text_size(px(font_size * 0.92))").is_some());
    assert!(offends(".line_height(px(20.))").is_some());
    assert!(offends(".font_family(FONT_MONO)").is_some());
    assert!(offends(".font_weight(FontWeight::BOLD)").is_some());
    assert!(offends(".text_size(px(t.ty.sm()))").is_none());
    assert!(offends(".line_height(px(t.ty.body_line()))").is_none());
    assert!(offends("// .text_size(px(11.)) in a comment").is_none());
}
