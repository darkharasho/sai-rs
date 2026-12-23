//! `chat.upload` and `chat.attachment`: files and images a device attaches
//! to a message. An upload is saved in the attachments folder (images made
//! sendable as a pasted one is) and its path goes into the message as the
//! desktop's own marker line (`sai_chat::attachments::compose`), so chat
//! logs and providers see nothing new. `chat.attachment` reads one back
//! for a thumbnail, from that folder only.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use gpui::{App, Global};
use sai_chat::attachments::{self, Attachment};
use sai_link::proto::ops;
use serde_json::{Value, json};

use super::{Reply, str_arg};

/// Largest image a device may upload, before it is scaled and converted.
pub(super) const MAX_UPLOAD_IMAGE: usize = 15_000_000;
/// Largest other file a device may upload, or read back.
pub(super) const MAX_UPLOAD_FILE: usize = 25_000_000;

const OUTSIDE: &str = "outside attachments";

/// Where uploads go, when not [`attachments::dir`] (tests).
pub(super) struct AttachmentsDir(pub(super) PathBuf);

impl Global for AttachmentsDir {}

fn dir(cx: &App) -> PathBuf {
    cx.try_global::<AttachmentsDir>()
        .map(|d| d.0.clone())
        .unwrap_or_else(attachments::dir)
}

pub(super) fn request(op: &str, args: Value, reply: Reply, cx: &mut App) {
    let dir = dir(cx);
    let op = op.to_string();
    // Decoding, converting and disk: off the UI thread.
    cx.background_executor()
        .spawn(async move {
            let r = match op.as_str() {
                ops::CHAT_UPLOAD => upload_in(&dir, &args),
                ops::CHAT_ATTACHMENT => read_in(&dir, &args),
                _ => Err(format!("unknown op: {op}")),
            };
            let _ = reply.send(r);
        })
        .detach();
}

fn kind_name(a: &Attachment) -> &'static str {
    if a.is_image() { "image" } else { "file" }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Save an upload in `dir`: `{path, kind, name}` of the file kept.
pub(super) fn upload_in(dir: &Path, args: &Value) -> Result<Value, String> {
    let name = str_arg(args, "name")?;
    let image = match str_arg(args, "kind")?.as_str() {
        "image" => true,
        "file" => false,
        k => return Err(format!("unknown kind: {k}")),
    };
    let data = args
        .get("data")
        .and_then(Value::as_str)
        .ok_or("missing or bad argument: data")?;
    let max = if image {
        MAX_UPLOAD_IMAGE
    } else {
        MAX_UPLOAD_FILE
    };
    let too_large = || {
        format!(
            "too large: {} up to {} MB",
            if image { "images" } else { "files" },
            max / 1_000_000
        )
    };
    // Before decoding: base64 is four characters per three bytes.
    if data.len() / 4 * 3 > max + 3 {
        return Err(too_large());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| "bad argument: data is not base64".to_string())?;
    if bytes.len() > max {
        return Err(too_large());
    }
    let saved = attachments::save_named_in(dir, &name, &bytes)
        .map_err(|e| format!("couldn't save {name}: {e}"))?;
    let kept = if image {
        // As a pasted image: scaled into the limits, converted to a format
        // the providers take. One that can't be read as an image (HEIC,
        // say, which the desktop can't decode) is kept as a file.
        match attachments::prepare_image_in(&saved, dir) {
            Ok(out) => {
                if out != saved {
                    let _ = std::fs::remove_file(&saved);
                }
                Attachment {
                    path: out,
                    kind: attachments::Kind::Image,
                }
            }
            Err(_) => Attachment {
                path: saved,
                kind: attachments::Kind::File,
            },
        }
    } else {
        Attachment {
            path: saved,
            kind: attachments::Kind::File,
        }
    };
    Ok(json!({
        "path": kept.path.display().to_string(),
        "kind": kind_name(&kept),
        "name": file_name(&kept.path),
    }))
}

/// A file in `dir` as `{name, kind, data}`; any other path fails with
/// `outside attachments`, whether or not it exists.
pub(super) fn read_in(dir: &Path, args: &Value) -> Result<Value, String> {
    let path = PathBuf::from(str_arg(args, "path")?);
    let c = inside(dir, &path)?;
    let len = std::fs::metadata(&c)
        .map_err(|e| format!("couldn't read {}: {e}", path.display()))?
        .len();
    if len > MAX_UPLOAD_FILE as u64 {
        return Err(format!(
            "too large: files up to {} MB",
            MAX_UPLOAD_FILE / 1_000_000
        ));
    }
    let bytes = std::fs::read(&c).map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
    let a = Attachment::new(c);
    Ok(json!({
        "name": a.name(),
        "kind": kind_name(&a),
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    }))
}

/// `path`, canonical, if it is a file inside `dir` (symlinks followed).
fn inside(dir: &Path, path: &Path) -> Result<PathBuf, String> {
    use std::path::Component;
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(OUTSIDE.into());
    }
    let root = dunce::canonicalize(dir).map_err(|_| OUTSIDE.to_string())?;
    // Lexically outside: refused before the disk is asked, so a device
    // can't learn what exists elsewhere.
    let lexical = path.starts_with(dir) || path.starts_with(&root);
    if !lexical {
        return Err(OUTSIDE.into());
    }
    let c =
        dunce::canonicalize(path).map_err(|_| format!("no such attachment: {}", path.display()))?;
    if !c.starts_with(&root) || c == root {
        return Err(OUTSIDE.into());
    }
    if !c.is_file() {
        return Err(format!("not a file: {}", path.display()));
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use serde_json::{Value, json};

    use super::super::tests::{call, setup};
    use super::*;

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbImage::new(w, h)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn path_of(v: &Value) -> PathBuf {
        PathBuf::from(v["path"].as_str().unwrap())
    }

    #[gpui::test]
    fn features_include_attachments(cx: &mut TestAppContext) {
        let fx = setup(cx);
        assert!(
            fx.client
                .host_info()
                .features
                .iter()
                .any(|f| f == "attachments")
        );
        fx.stop(cx);
    }

    #[gpui::test]
    fn upload_saves_inside_attachments_dir(cx: &mut TestAppContext) {
        let fx = setup(cx);
        let r = call(
            cx,
            &fx,
            "chat.upload",
            json!({"name": "../../evil name.txt", "kind": "file", "data": b64(b"hello")}),
        )
        .unwrap();
        let p = path_of(&r);
        assert_eq!(p.parent().unwrap(), fx.attachments);
        assert_eq!(std::fs::read(&p).unwrap(), b"hello");
        assert_eq!(r["kind"], "file");
        let name = r["name"].as_str().unwrap();
        assert!(
            name.starts_with("evil-name-") && name.ends_with(".txt"),
            "{name}"
        );
        // Read back as the phone does for a thumbnail.
        let back = call(cx, &fx, "chat.attachment", json!({"path": p})).unwrap();
        assert_eq!(back["data"], b64(b"hello"));
        assert_eq!(back["kind"], "file");
        assert_eq!(back["name"], name);
        // Bad args.
        let e = call(
            cx,
            &fx,
            "chat.upload",
            json!({"name": "a", "kind": "x", "data": ""}),
        )
        .unwrap_err();
        assert!(e.contains("unknown kind"), "{e}");
        let e = call(
            cx,
            &fx,
            "chat.upload",
            json!({"name": "a", "kind": "file", "data": "!!"}),
        )
        .unwrap_err();
        assert!(e.contains("base64"), "{e}");
        fx.stop(cx);
    }

    #[test]
    fn upload_rejects_too_large() {
        let dir = tempfile::tempdir().unwrap();
        let big = b64(&vec![0u8; MAX_UPLOAD_FILE + 1]);
        let e = upload_in(
            dir.path(),
            &json!({"name": "a.bin", "kind": "file", "data": big}),
        )
        .unwrap_err();
        assert!(e.starts_with("too large"), "{e}");
        let big = b64(&vec![0u8; MAX_UPLOAD_IMAGE + 1]);
        let e = upload_in(
            dir.path(),
            &json!({"name": "a.png", "kind": "image", "data": big}),
        )
        .unwrap_err();
        assert!(e.starts_with("too large"), "{e}");
        // Nothing was written.
        assert_eq!(
            std::fs::read_dir(dir.path())
                .map(|d| d.count())
                .unwrap_or(0),
            0
        );
        // A file that size is fine.
        let ok = b64(&vec![0u8; MAX_UPLOAD_IMAGE + 1]);
        assert!(
            upload_in(
                dir.path(),
                &json!({"name": "a.bin", "kind": "file", "data": ok})
            )
            .is_ok()
        );
    }

    #[test]
    fn upload_converts_heic_or_prepares_image() {
        let dir = tempfile::tempdir().unwrap();
        let d = dunce::canonicalize(dir.path()).unwrap();
        // Small PNG: kept as sent.
        let r = upload_in(
            &d,
            &json!({"name": "shot.png", "kind": "image", "data": b64(&png(10, 10))}),
        )
        .unwrap();
        assert_eq!(r["kind"], "image");
        assert_eq!(path_of(&r).extension().unwrap(), "png");
        // Too wide: scaled to the longest side the providers take.
        let r = upload_in(
            &d,
            &json!({"name": "wide.png", "kind": "image", "data": b64(&png(4000, 10))}),
        )
        .unwrap();
        let p = path_of(&r);
        assert_eq!(p.parent().unwrap(), d);
        assert_eq!(image::image_dimensions(&p).unwrap(), (2000, 5));
        // A format the providers don't take: converted, the original gone.
        let mut bmp = Vec::new();
        image::RgbImage::new(8, 8)
            .write_to(&mut std::io::Cursor::new(&mut bmp), image::ImageFormat::Bmp)
            .unwrap();
        let before = std::fs::read_dir(&d).unwrap().count();
        let r = upload_in(
            &d,
            &json!({"name": "scan.bmp", "kind": "image", "data": b64(&bmp)}),
        )
        .unwrap();
        assert_eq!(r["kind"], "image");
        assert_eq!(path_of(&r).extension().unwrap(), "png");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), before + 1);
        // HEIC the desktop can't decode (the phone converts its photos
        // first): kept, as a file.
        let r = upload_in(
            &d,
            &json!({"name": "IMG_1.HEIC", "kind": "image", "data": b64(b"\0\0\0\x18ftypheic")}),
        )
        .unwrap();
        assert_eq!(r["kind"], "file");
        assert_eq!(path_of(&r).extension().unwrap(), "heic");
    }

    #[gpui::test]
    fn attachment_refuses_outside_dir(cx: &mut TestAppContext) {
        let fx = setup(cx);
        std::fs::create_dir_all(&fx.attachments).unwrap();
        let secret = fx.root.join("secret.txt");
        std::fs::write(&secret, "s").unwrap();
        let ask = |cx: &mut TestAppContext, p: &Path| {
            call(cx, &fx, "chat.attachment", json!({"path": p}))
        };
        let outside = |r: Result<Value, String>| {
            assert_eq!(r.unwrap_err(), OUTSIDE);
        };
        outside(ask(cx, &secret));
        outside(ask(cx, &fx.root.join("missing.txt")));
        outside(ask(cx, &fx.attachments.join("../app/secret.txt")));
        outside(ask(cx, Path::new("relative.txt")));
        outside(ask(cx, &fx.attachments));
        #[cfg(unix)]
        {
            let link = fx.attachments.join("link.txt");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            outside(ask(cx, &link));
        }
        let e = ask(cx, &fx.attachments.join("gone.png")).unwrap_err();
        assert!(e.starts_with("no such attachment"), "{e}");
        let shot = fx.attachments.join("shot.png");
        std::fs::write(&shot, png(3, 3)).unwrap();
        let r = ask(cx, &shot).unwrap();
        assert_eq!(r["kind"], "image");
        assert_eq!(r["name"], "shot.png");
        assert_eq!(r["data"], b64(&png(3, 3)));
        fx.stop(cx);
    }
}
