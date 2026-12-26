//! Image tabs: one image, centred and scaled down to fit, drawn natively.
//! A file's tab follows the file: it's drawn again when it changes on disk.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gpui::{
    App, Context, ImageSource, ImgResourceLoader, ObjectFit, Render, SharedString, Size,
    Subscription, Task, Window, div, img, prelude::*, px, size,
};
use sai_theme::{Theme, space};
use sai_ui::{TypeExt, label, markdown::image_source};

use crate::editor_view::{DiskStamp, disk_stamp};

const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico", "tif", "tiff", "qoi", "avif",
];

fn has_ext(p: &str, exts: &[&str]) -> bool {
    p.rsplit_once('.')
        .is_some_and(|(_, e)| exts.contains(&e.to_ascii_lowercase().as_str()))
}

/// Whether a path or address names an image, going by its extension.
pub fn is_image_path(p: &str) -> bool {
    has_ext(p.split(['?', '#']).next().unwrap_or(p), IMAGE_EXTS)
}

/// Whether the file at `p` opens in an image tab. (`#` and `?` are part of
/// a file's name, unlike in [`is_image_path`].)
pub fn is_image_file(p: &Path) -> bool {
    has_ext(&p.to_string_lossy(), IMAGE_EXTS)
}

fn is_svg(p: &Path) -> bool {
    has_ext(&p.to_string_lossy(), &["svg"])
}

/// Opens a file's text (an SVG's source).
pub type OpenText = Rc<dyn Fn(&Path, &mut Window, &mut App)>;

/// A file shown in an image tab.
struct File {
    path: PathBuf,
    stamp: Option<DiskStamp>,
    open_text: OpenText,
    _watch: Task<()>,
    _release: Subscription,
}

pub struct ImageView {
    source: ImageSource,
    title: SharedString,
    file: Option<File>,
}

/// The size an image is drawn at in `area`: scaled down to fit with its
/// aspect ratio kept, never scaled up. `ObjectFit::ScaleDown` does this at
/// paint time; this is the contract it is held to.
#[cfg_attr(not(test), allow(dead_code))]
pub fn fit_size(image: Size<f32>, area: Size<f32>) -> Size<f32> {
    if image.width <= 0. || image.height <= 0. || area.width <= 0. || area.height <= 0. {
        return size(0., 0.);
    }
    let scale = (area.width / image.width)
        .min(area.height / image.height)
        .min(1.);
    size(image.width * scale, image.height * scale)
}

impl ImageView {
    /// `None` when the source isn't one we load (data: URIs and the like).
    pub fn new(src: &str, base: Option<&Path>) -> Option<Self> {
        let source = image_source(src, base)?;
        let name = src.trim().split(['?', '#']).next().unwrap_or(src);
        let title = name.rsplit(['/', '\\']).next().unwrap_or(name);
        Some(Self {
            source,
            title: title.to_string().into(),
            file: None,
        })
    }

    /// The image file at `path`, followed as it changes.
    pub fn open(path: PathBuf, open_text: OpenText, cx: &mut Context<Self>) -> Self {
        let source: ImageSource = path.clone().into();
        // GPUI keeps a loaded image until told otherwise: this one may be
        // from before the file changed.
        source.remove_asset(cx);
        let watch = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if this.update(cx, |this, cx| this.check_disk(cx)).is_err() {
                    break;
                }
            }
        });
        Self {
            source,
            title: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
                .into(),
            file: Some(File {
                stamp: disk_stamp(&path),
                path,
                open_text,
                _watch: watch,
                // Decoded pixels are big; don't keep them past the tab.
                _release: cx.on_release(|this, cx| this.source.remove_asset(cx)),
            }),
        }
    }

    /// Load the file again if it changed. One that's gone stays as it was.
    fn check_disk(&mut self, cx: &mut Context<Self>) {
        let Some(f) = &mut self.file else { return };
        let now = disk_stamp(&f.path);
        if now.is_some() && now != f.stamp {
            f.stamp = now;
            self.source.remove_asset(cx);
            cx.notify();
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn path(&self) -> Option<&Path> {
        self.file.as_ref().map(|f| f.path.as_path())
    }

    /// `1360 × 820 · 84.0 KB` over a file's image, and the way to an SVG's
    /// text.
    fn info(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let f = self.file.as_ref()?;
        let svg = is_svg(&f.path);
        let ImageSource::Resource(res) = &self.source else {
            return None;
        };
        let mut parts = Vec::new();
        if let Some(Ok(image)) = window.use_asset::<ImgResourceLoader>(res, cx) {
            let s = image.size(0);
            // SVGs are drawn at twice their size, to stay sharp.
            let by = if svg {
                gpui::SMOOTH_SVG_SCALE_FACTOR as i32
            } else {
                1
            };
            parts.push(format!("{} × {}", s.width.0 / by, s.height.0 / by));
        }
        parts.extend(f.stamp.as_ref().map(|s| file_size(s.len)));
        let (path, open_text) = (f.path.clone(), f.open_text.clone());
        Some(
            div()
                .flex_none()
                .h(px(t.ty.row()))
                .px(px(space::M))
                .flex()
                .items_center()
                .gap(px(space::S))
                .border_b_1()
                .border_color(t.line)
                .caption(t)
                .text_color(t.muted)
                .child(parts.join(" · "))
                .child(div().flex_1())
                .when(svg, |d| {
                    d.child(
                        div()
                            .id("image-text")
                            .px(px(space::S))
                            .h(px(t.ty.row() - 4.))
                            .flex()
                            .items_center()
                            .border_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(move |_, window, cx| open_text(&path, window, cx))
                            .child(label(t, "Edit as text", t.muted)),
                    )
                }),
        )
    }
}

fn file_size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

impl Render for ImageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let muted = t.muted;
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .children(self.info(&t, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        img(self.source.clone())
                            .object_fit(ObjectFit::ScaleDown)
                            .max_w_full()
                            .max_h_full()
                            .with_fallback(move || {
                                div()
                                    .body(&t)
                                    .text_color(muted)
                                    .child("can't show this image")
                                    .into_any_element()
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_never_upscales() {
        assert_eq!(fit_size(size(100., 50.), size(800., 600.)), size(100., 50.));
    }
    #[test]
    fn fit_scales_down_keeping_aspect() {
        assert_eq!(
            fit_size(size(1600., 800.), size(800., 600.)),
            size(800., 400.)
        );
    }
    #[test]
    fn fit_tall_image() {
        assert_eq!(
            fit_size(size(500., 1000.), size(800., 600.)),
            size(300., 600.)
        );
    }
    #[test]
    fn fit_zero_area() {
        assert_eq!(fit_size(size(100., 100.), size(0., 0.)), size(0., 0.));
    }
    #[test]
    fn title_is_file_name() {
        // An absolute path on this OS (`/a/b` isn't absolute on Windows).
        let src = if cfg!(windows) {
            r"C:\a\b\shot.png"
        } else {
            "/a/b/shot.png"
        };
        assert_eq!(ImageView::new(src, None).unwrap().title(), "shot.png");
    }
    #[test]
    fn rejects_data_urls() {
        assert!(ImageView::new("data:image/png;base64,xx", None).is_none());
    }
    #[test]
    fn images_are_told_by_extension() {
        assert!(is_image_path("https://x.dev/a.PNG?w=2#top"));
        assert!(!is_image_path("src/png.rs"));
        assert!(is_image_file(Path::new("/a/shot #2.png")));
        assert!(is_image_file(Path::new("/a/logo.SVG")));
        assert!(!is_image_file(Path::new("/a/png")));
    }
    #[test]
    fn sizes_read_short() {
        assert_eq!(file_size(512), "512 B");
        assert_eq!(file_size(86_016), "84.0 KB");
        assert_eq!(file_size(3_145_728), "3.0 MB");
    }
}
