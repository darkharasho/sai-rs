//! Keeps type consistent: views get fonts, sizes and weights only through
//! `sai_ui::TypeExt` (`.caption/.body/.prose/.title/.strong`), never by
//! hard-coding them. See docs/superpowers/specs/2026-12-20-ui-consistency-design.md.

use std::{fs, path::Path};

const FIX: &str = "use TypeExt (.caption/.body/.prose/.title/.strong)";
const FIX_H: &str = "size text-holding boxes from t.ty (row/control/body_line), or end the line with `// fixed: <why>`";

/// Files that may set type directly, and why.
const ALLOW: &[&str] = &[
    // The roles themselves.
    "crates/ui/src/text.rs",
    // Icons: their own font, sized as squares.
    "crates/ui/src/icon.rs",
    // Builds a `Font` per inline run; sized from the caller's base size.
    "crates/ui/src/markdown.rs",
    // The editor's text grid follows `editor.*` settings, not the UI scale.
    "crates/app/src/editor_view.rs",
    "crates/app/src/editor_view/",
];

/// Marks a line whose type follows the `editor.*` settings (code grids in
/// the diff and follow views), not the UI scale.
const EDITOR_MARK: &str = "// type: editor.*";

/// Why `line` hard-codes type, if it does.
fn offends(line: &str) -> Option<&'static str> {
    if line.trim_end().ends_with(EDITOR_MARK) {
        return None;
    }
    // A fixed height in the range text lives in clips it at larger sizes.
    let fixed_h = line.contains("// fixed:");
    if !fixed_h {
        for rest in line.split(".h(px(").skip(1) {
            let n: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            if rest[n.len()..].starts_with("))")
                && n.parse::<f32>().is_ok_and(|v| (14. ..=40.).contains(&v))
            {
                return Some(FIX_H);
            }
        }
    }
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

/// Every offending `path:line` outside ALLOW.
fn offenders() -> Vec<String> {
    let mut files = Vec::new();
    walk(&root().join("crates/app/src"), &mut files);
    walk(&root().join("crates/ui/src"), &mut files);
    files.sort();
    let mut bad = Vec::new();
    for rel in files {
        if listed(ALLOW, &rel) {
            continue;
        }
        let text = fs::read_to_string(root().join(&rel)).unwrap();
        bad.extend(scan(&rel, &text));
    }
    bad
}

/// Offending lines of one file, up to its `#[cfg(test)] mod` (tests may
/// build styles to assert on). An earlier `#[cfg(test)] impl` doesn't stop it.
fn scan(rel: &str, text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let end = (0..lines.len())
        .find(|&i| {
            lines[i].trim() == "#[cfg(test)]"
                && lines[i + 1..]
                    .iter()
                    .find(|l| !l.trim().is_empty())
                    .is_some_and(|l| l.trim_start().starts_with("mod "))
        })
        .unwrap_or(lines.len());
    lines[..end]
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            offends(line).map(|why| format!("{rel}:{}: {why}: {}", i + 1, line.trim()))
        })
        .collect()
}

#[test]
fn no_hard_coded_type() {
    let bad = offenders();
    assert!(
        bad.is_empty(),
        "{} hard-coded type:\n{}",
        bad.len(),
        bad.join("\n")
    );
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
    assert!(offends(".text_size(px(size)) // type: editor.*").is_none());
    assert!(offends(".font_family(FONT_MONO) // type: editor.*").is_none());
    assert!(offends(".h(px(22.))").is_some());
    assert!(offends(".h(px(40.))").is_some());
    assert!(offends(".h(px(1.))").is_none());
    assert!(offends(".h(px(t.ty.row()))").is_none());
    assert!(offends(".h(px(36.)) // fixed: image thumbnail").is_none());
}

#[test]
fn scans_past_an_early_cfg_test_impl() {
    let src = "#[cfg(test)]\nimpl X {}\n\nfn f() { div().text_size(px(11.)) }\n\n#[cfg(test)]\nmod tests {\n    fn g() { div().text_size(px(9.)) }\n}\n";
    let bad = scan("x.rs", src);
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert!(bad[0].starts_with("x.rs:4:"));
}
