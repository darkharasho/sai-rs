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
    let path = PathBuf::from(rest.strip_suffix(']')?);
    path.is_absolute().then_some(Attachment { path, kind })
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

/// Make an image sendable: one the providers take, within the size
/// limits, is used as is; anything bigger is scaled down and anything in
/// another format converted, into a new file under [`dir`]. Errors are
/// worded for the user.
pub fn prepare_image(path: &Path) -> Result<PathBuf, String> {
    prepare_image_in(path, &dir())
}

fn prepare_image_in(path: &Path, out_dir: &Path) -> Result<PathBuf, String> {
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
}
