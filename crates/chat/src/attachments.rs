//! Files and images attached to a user message. They travel as marker
//! lines at the end of the message text (`[Attached image: /abs/path]`),
//! like comments do at its top: every provider gets the paths, the chat log
//! keeps them with no format change, and the transcript splits them back
//! out for display. Providers that take images (Claude, Codex) also send
//! each image as real image input.

use std::{
    io,
    path::{Path, PathBuf},
};

const IMAGE: &str = "[Attached image: ";
const FILE: &str = "[Attached file: ";

/// Largest image file sent: base64 makes it a third bigger, and Claude
/// takes at most 5 MB per image.
pub const MAX_IMAGE_BYTES: u64 = 3_750_000;
/// Longest side sent. Claude refuses over 8000 px (2000 px once a chat has
/// many images) and scales anything over ~1568 px down anyway.
pub const MAX_IMAGE_SIDE: u32 = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub path: PathBuf,
    pub kind: Kind,
}

impl Attachment {
    /// An attachment for `path`, an image when its extension is one the
    /// providers take.
    pub fn new(path: PathBuf) -> Self {
        let kind = if media_type(&path).is_some() {
            Kind::Image
        } else {
            Kind::File
        };
        Self { path, kind }
    }

    pub fn is_image(&self) -> bool {
        self.kind == Kind::Image
    }

    /// The image's pixel size from its header, cached by path so a render
    /// doesn't read the file each frame. `None` if it isn't a readable image.
    pub fn image_size(&self) -> Option<(u32, u32)> {
        use std::{collections::HashMap, sync::Mutex};
        type Sizes = HashMap<PathBuf, Option<(u32, u32)>>;
        static SIZES: Mutex<Option<Sizes>> = Mutex::new(None);
        let mut sizes = SIZES.lock().unwrap_or_else(|e| e.into_inner());
        let sizes = sizes.get_or_insert_with(HashMap::new);
        if let Some(&s) = sizes.get(&self.path) {
            return s;
        }
        let s = image::image_dimensions(&self.path).ok();
        // Don't remember a miss: the file may still be being written.
        if s.is_some() {
            sizes.insert(self.path.clone(), s);
        }
        s
    }

    /// The file name, for chips.
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned())
    }
}

/// `size` scaled down to fit inside `max`, keeping its aspect ratio; never
/// scaled up. Thumbnails need an exact size: an image left to `max_w`/`max_h`
/// gets laid out at one height and painted at another (gpui keeps its
/// intrinsic aspect ratio), so it spills over the rows below.
pub fn fit_within(size: (u32, u32), max: (f32, f32)) -> (f32, f32) {
    let (w, h) = (size.0 as f32, size.1 as f32);
    if w <= 0. || h <= 0. {
        return (0., 0.);
    }
    let scale = (max.0 / w).min(max.1 / h).min(1.);
    (w * scale, h * scale)
}

/// The MIME type of an image the providers take, by extension.
pub fn media_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// An image the providers don't take as is, but that can be converted.
pub fn is_convertible_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| matches!(e.as_str(), "bmp" | "tif" | "tiff" | "ico" | "tga" | "qoi"))
}

/// The message carrying `attachments` after `text`.
pub fn compose(text: &str, attachments: &[Attachment]) -> String {
    let text = text.trim_end();
    if attachments.is_empty() {
        return text.to_string();
    }
    let mut out = String::from(text);
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    let lines: Vec<String> = attachments
        .iter()
        .map(|a| {
            let tag = if a.is_image() { IMAGE } else { FILE };
            format!("{tag}{}]", a.path.display())
        })
        .collect();
    out.push_str(&lines.join("\n"));
    out
}

/// Undo [`compose`]: the text without its attachment lines, and the
/// attachments. Lines anywhere in the message count (canvas updates may
/// follow them), but only whole lines with an absolute path.
pub fn split(text: &str) -> (String, Vec<Attachment>) {
    let mut attachments = Vec::new();
    let mut kept: Vec<&str> = Vec::new();
    for line in text.lines() {
        match parse_line(line) {
            Some(a) => attachments.push(a),
            None => kept.push(line),
        }
    }
    if attachments.is_empty() {
        return (text.to_string(), attachments);
    }
    let body = kept.join("\n");
    (body.trim_end().to_string(), attachments)
}

fn parse_line(line: &str) -> Option<Attachment> {
    let (kind, rest) = if let Some(r) = line.strip_prefix(IMAGE) {
        (Kind::Image, r)
    } else {
        (Kind::File, line.strip_prefix(FILE)?)
    };
    let path = rest.strip_suffix(']')?;
    absolute(path).then(|| Attachment {
        path: PathBuf::from(path),
        kind,
    })
}

/// An absolute desktop path on any OS: `/…`, `C:\…` / `C:/…` or `\\server\…`.
/// The same on every desktop (and the device port), so a message splits
/// alike wherever it's read, as `fixtures/attachments.json` has it.
fn absolute(p: &str) -> bool {
    let b = p.as_bytes();
    p.starts_with('/')
        || p.starts_with(r"\\")
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'/' | b'\\'))
}

/// The images attached to `text`, to send as image input.
pub fn images(text: &str) -> Vec<PathBuf> {
    split(text)
        .1
        .into_iter()
        .filter(Attachment::is_image)
        .map(|a| a.path)
        .collect()
}

/// Where pasted and resized images are kept.
pub fn dir() -> PathBuf {
    sai_settings::data_dir().join("attachments")
}

fn new_path(dir: &Path, stem: &str, ext: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    Ok(dir.join(format!("{stem}-{}.{ext}", &id[..8])))
}

/// Save a pasted image (no file of its own) so providers and the
/// transcript can point at it.
pub fn save_pasted(bytes: &[u8], ext: &str) -> io::Result<PathBuf> {
    let path = new_path(&dir(), "pasted", ext)?;
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// `name` (a device's file name) made safe to keep: the last part of any
/// path, only ASCII letters, digits, `.`, `-` and `_` (runs of anything
/// else become one `-`), no leading dots, a stem of at most 60 characters.
/// Returns (stem, extension), the extension lowercased and empty when
/// there is none (or it isn't letters and digits).
pub fn safe_name(name: &str) -> (String, String) {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e))
            if !s.trim_start_matches('.').is_empty()
                && !e.is_empty()
                && e.len() <= 10
                && e.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            (s, e.to_ascii_lowercase())
        }
        _ => (base, String::new()),
    };
    let mut clean = String::new();
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
            clean.push(c);
        } else if !clean.ends_with('-') {
            clean.push('-');
        }
    }
    let clean = clean.trim_start_matches('.').trim_matches('-');
    let clean: String = clean.chars().take(60).collect();
    let clean = clean.trim_end_matches(['-', '.']);
    let stem = if clean.is_empty() { "upload" } else { clean };
    (stem.to_string(), ext)
}

/// Save `bytes` a device sent as `name` in `dir`, under its safe name
/// ([`safe_name`]) with a unique suffix.
pub fn save_named_in(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let (stem, ext) = safe_name(name);
    std::fs::create_dir_all(dir)?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let file = if ext.is_empty() {
        format!("{stem}-{}", &id[..8])
    } else {
        format!("{stem}-{}.{ext}", &id[..8])
    };
    let path = dir.join(file);
    // Never over an existing file, however unlikely the suffix repeats.
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    io::Write::write_all(&mut f, bytes)?;
    Ok(path)
}

/// Make an image sendable: one the providers take, within the size
/// limits, is used as is; anything bigger is scaled down and anything in
/// another format converted, into a new file under [`dir`]. Errors are
/// worded for the user.
pub fn prepare_image(path: &Path) -> Result<PathBuf, String> {
    prepare_image_in(path, &dir())
}

/// [`prepare_image`], writing any new file into `out_dir`.
pub fn prepare_image_in(path: &Path, out_dir: &Path) -> Result<PathBuf, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bytes = std::fs::metadata(path)
        .map_err(|e| format!("Couldn't read {name}: {e}"))?
        .len();
    let reader = image::ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(|e| format!("Couldn't read {name}: {e}"))?;
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("Couldn't read {name} as an image: {e}"))?;
    if media_type(path).is_some() && bytes <= MAX_IMAGE_BYTES && w.max(h) <= MAX_IMAGE_SIDE {
        return Ok(path.to_path_buf());
    }
    let img = image::ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(|e| format!("Couldn't read {name}: {e}"))?
        .decode()
        .map_err(|e| format!("Couldn't read {name} as an image: {e}"))?;
    let img = if w.max(h) > MAX_IMAGE_SIDE {
        img.resize(
            MAX_IMAGE_SIDE,
            MAX_IMAGE_SIDE,
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .map(|s| {
            if s.starts_with("pasted-") {
                "pasted".into()
            } else {
                s
            }
        })
        .unwrap_or_else(|| "image".into());
    // PNG keeps screenshots sharp; photos that stay too big go as JPEG.
    let mut png = Vec::new();
    let img = image::DynamicImage::ImageRgba8(img.to_rgba8());
    img.write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| format!("Couldn't convert {name}: {e}"))?;
    let (data, ext) = if png.len() as u64 <= MAX_IMAGE_BYTES {
        (png, "png")
    } else {
        let mut jpg = Vec::new();
        image::DynamicImage::ImageRgb8(img.to_rgb8())
            .write_to(&mut io::Cursor::new(&mut jpg), image::ImageFormat::Jpeg)
            .map_err(|e| format!("Couldn't convert {name}: {e}"))?;
        if jpg.len() as u64 > MAX_IMAGE_BYTES {
            return Err(format!("{name} is too big to send, even scaled down"));
        }
        (jpg, "jpg")
    };
    let out = new_path(out_dir, &stem, ext).map_err(|e| format!("Couldn't save {name}: {e}"))?;
    std::fs::write(&out, data).map_err(|e| format!("Couldn't save {name}: {e}"))?;
    Ok(out)
}

/// An image file as (media type, base64 data), for providers that take
/// inline images.
pub fn read_base64(path: &Path) -> io::Result<(&'static str, String)> {
    use base64::Engine as _;
    let media = media_type(path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a supported image"))?;
    let bytes = std::fs::read(path)?;
    Ok((
        media,
        base64::engine::general_purpose::STANDARD.encode(bytes),
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn fit_within_scales_down_keeping_aspect() {
        // A tall phone screenshot in a 220×140 box: height-bound.
        let (w, h) = fit_within((600, 1300), (220., 140.));
        assert_eq!(h, 140.);
        assert!((w - 600. * 140. / 1300.).abs() < 0.01);
        // Wide: width-bound.
        assert_eq!(fit_within((1000, 200), (220., 140.)), (220., 44.));
        // Small images keep their size.
        assert_eq!(fit_within((100, 50), (220., 140.)), (100., 50.));
        // Degenerate sizes don't divide by zero.
        assert_eq!(fit_within((0, 0), (220., 140.)), (0., 0.));
    }

    #[test]
    fn image_size_reads_and_caches_the_header() {
        let dir = std::env::temp_dir().join(format!("sai-att-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("tall.png");
        image::RgbImage::new(30, 65).save(&p).unwrap();
        let a = Attachment::new(p.clone());
        assert_eq!(a.image_size(), Some((30, 65)));
        // Cached by path: still known after the file is gone.
        std::fs::remove_file(&p).unwrap();
        assert_eq!(a.image_size(), Some((30, 65)));
        assert_eq!(Attachment::new(dir.join("missing.png")).image_size(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
    use super::*;

    fn abs(p: &str) -> PathBuf {
        std::env::temp_dir().join(p)
    }

    #[test]
    fn compose_then_split_round_trips() {
        let atts = vec![
            Attachment::new(abs("shot.png")),
            Attachment::new(abs("notes.md")),
        ];
        assert!(atts[0].is_image());
        assert!(!atts[1].is_image());
        let text = compose("look at this\n", &atts);
        assert!(text.starts_with("look at this\n\n[Attached image: "));
        let (body, back) = split(&text);
        assert_eq!(body, "look at this");
        assert_eq!(back, atts);
        assert_eq!(images(&text), vec![abs("shot.png")]);
    }

    #[test]
    fn attachments_alone() {
        let atts = vec![Attachment::new(abs("a.jpg"))];
        let text = compose("", &atts);
        assert!(text.starts_with(IMAGE));
        let (body, back) = split(&text);
        assert_eq!(body, "");
        assert_eq!(back, atts);
    }

    #[test]
    fn plain_text_is_untouched() {
        let t = "no attachments\n\n[Attached image: relative.png]\nend";
        let (body, back) = split(t);
        assert_eq!(body, t);
        assert!(back.is_empty());
        assert_eq!(compose("hi", &[]), "hi");
    }

    #[test]
    fn lines_after_attachments_stay_in_the_body() {
        let atts = vec![Attachment::new(abs("x.webp"))];
        let text = format!(
            "{}\n\n[Canvas update] plan: checked \"a\"",
            compose("msg", &atts)
        );
        let (body, back) = split(&text);
        assert_eq!(back, atts);
        assert_eq!(body, "msg\n\n\n[Canvas update] plan: checked \"a\"");
    }

    #[test]
    fn small_images_are_used_as_is_and_big_ones_scaled() {
        let dir = std::env::temp_dir().join(format!("sai-att-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.png");
        image::RgbImage::new(10, 10).save(&small).unwrap();
        assert_eq!(prepare_image_in(&small, &dir).unwrap(), small);

        let big = dir.join("big.bmp");
        image::RgbImage::new(MAX_IMAGE_SIDE * 2, 100)
            .save(&big)
            .unwrap();
        let out = prepare_image_in(&big, &dir).unwrap();
        assert_ne!(out, big);
        assert_eq!(media_type(&out), Some("image/png"));
        let (w, h) = image::image_dimensions(&out).unwrap();
        assert_eq!((w, h), (MAX_IMAGE_SIDE, 50));

        let not_image = dir.join("x.png");
        std::fs::write(&not_image, b"nope").unwrap();
        assert!(prepare_image_in(&not_image, &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64_has_the_media_type() {
        let dir = std::env::temp_dir().join(format!("sai-b64-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.png");
        image::RgbImage::new(2, 2).save(&p).unwrap();
        let (media, data) = read_base64(&p).unwrap();
        assert_eq!(media, "image/png");
        assert!(data.starts_with("iVBOR"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_names_keep_no_folders_or_odd_characters() {
        assert_eq!(safe_name("shot.PNG"), ("shot".into(), "png".into()));
        assert_eq!(
            safe_name("../../etc/pass wd.txt"),
            ("pass-wd".into(), "txt".into())
        );
        assert_eq!(
            safe_name("C:\\Users\\x\\a b.jpeg"),
            ("a-b".into(), "jpeg".into())
        );
        assert_eq!(safe_name(".hidden"), ("hidden".into(), "".into()));
        assert_eq!(safe_name(""), ("upload".into(), "".into()));
        assert_eq!(safe_name("..."), ("upload".into(), "".into()));
        assert_eq!(safe_name("résumé.pdf"), ("r-sum".into(), "pdf".into()));
        assert_eq!(safe_name("a.tar.gz"), ("a.tar".into(), "gz".into()));
        let (stem, _) = safe_name(&"x".repeat(300));
        assert_eq!(stem.len(), 60);
        // An extension that isn't one stays in the stem's place.
        assert_eq!(safe_name("notes.d$ta"), ("notes.d-ta".into(), "".into()));
    }

    #[test]
    fn save_named_stays_in_its_folder() {
        let dir = std::env::temp_dir().join(format!("sai-up-{}", uuid::Uuid::new_v4()));
        let p = save_named_in(&dir, "../../x/report final.pdf", b"%PDF").unwrap();
        assert_eq!(p.parent().unwrap(), dir);
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("report-final-") && name.ends_with(".pdf"),
            "{name}"
        );
        assert_eq!(std::fs::read(&p).unwrap(), b"%PDF");
        // No extension: none added.
        let p = save_named_in(&dir, "Makefile", b"all:").unwrap();
        assert!(p.extension().is_none(), "{p:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The compose/split cases the phone's port checks itself against
    /// (`mobile/test/chat/attachments_test.dart`), written by this code.
    /// `SAI_UPDATE_FIXTURES=1` rewrites the file.
    #[test]
    fn absolute_paths_are_the_same_on_every_os() {
        for p in ["/a", r"C:\a", "c:/a", r"\\server\a"] {
            assert!(absolute(p), "{p}");
        }
        for p in ["a", "./a", "C:", "C:a", r"\a", ""] {
            assert!(!absolute(p), "{p}");
        }
    }

    #[test]
    fn compose_split_fixture_is_current() {
        use serde_json::{Value, json};
        let img = |p: &str| Attachment {
            path: PathBuf::from(p),
            kind: Kind::Image,
        };
        let file = |p: &str| Attachment {
            path: PathBuf::from(p),
            kind: Kind::File,
        };
        let atts_json = |atts: &[Attachment]| -> Value {
            atts.iter()
                .map(|a| {
                    json!({
                        "path": a.path.display().to_string(),
                        "kind": if a.is_image() { "image" } else { "file" },
                    })
                })
                .collect()
        };
        let compose_cases: Vec<(&str, Vec<Attachment>)> = vec![
            (
                "look at this\n",
                vec![
                    img("/home/u/.local/share/sai-rs/attachments/shot-1a2b3c4d.png"),
                    file("/home/u/notes.md"),
                ],
            ),
            ("", vec![img("/home/u/a.jpg")]),
            ("hi", vec![]),
            ("hi  \n\n", vec![]),
            (
                "  two\nlines  \n\n",
                vec![
                    img("/home/u/x.webp"),
                    file("/home/u/My Files/report final.pdf"),
                ],
            ),
            ("   ", vec![file("/home/u/a.txt")]),
        ];
        let compose_json: Vec<Value> = compose_cases
            .iter()
            .map(|(text, atts)| {
                json!({"text": text, "attachments": atts_json(atts), "out": compose(text, atts)})
            })
            .collect();
        let split_cases = [
            "no attachments\n\n[Attached image: relative.png]\nend",
            "look\n\n[Attached image: /home/u/shot.png]\n[Attached file: /home/u/notes.md]",
            "[Attached image: /home/u/a.jpg]",
            "msg\n\n[Attached image: /home/u/x.webp]\n\n[Canvas update] plan: checked \"a\"",
            "a\r\n[Attached file: /home/u/b.txt]\r\n",
            "[Attached image: /home/u/x.png] \n[Attached file: ]\n[Attached file: /y",
            "middle\n[Attached file: /home/u/m.txt]\nafter\n",
            "plain\n\n",
        ];
        let split_json: Vec<Value> = split_cases
            .iter()
            .map(|text| {
                let (body, atts) = split(text);
                json!({"text": text, "body": body, "attachments": atts_json(&atts)})
            })
            .collect();
        // Keys sorted whatever serde_json's features are: a workspace build
        // turns on `preserve_order`, a crate-only one doesn't.
        fn sorted(v: Value) -> Value {
            match v {
                Value::Object(m) => {
                    let mut kv: Vec<(String, Value)> = m.into_iter().collect();
                    kv.sort_by(|a, b| a.0.cmp(&b.0));
                    Value::Object(kv.into_iter().map(|(k, v)| (k, sorted(v))).collect())
                }
                Value::Array(a) => Value::Array(a.into_iter().map(sorted).collect()),
                v => v,
            }
        }
        let want = serde_json::to_string_pretty(&sorted(json!({
            "compose": compose_json,
            "split": split_json,
        })))
        .unwrap()
            + "\n";
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/attachments.json");
        if std::env::var_os("SAI_UPDATE_FIXTURES").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &want).unwrap();
        }
        // A checkout that turned LF into CRLF is still current.
        let have = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert!(
            have == want,
            "crates/chat/fixtures/attachments.json is stale: run \
             SAI_UPDATE_FIXTURES=1 cargo test -p sai-chat compose_split_fixture"
        );
    }
}
