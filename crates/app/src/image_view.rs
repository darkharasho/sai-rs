//! Image tabs: one image, centred and scaled down to fit, drawn natively.

use std::path::Path;

use gpui::{
    Context, ImageSource, ObjectFit, Render, SharedString, Size, Window, div, img, prelude::*, px,
    size,
};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::markdown::image_source;

pub struct ImageView {
    source: ImageSource,
    title: SharedString,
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
        })
    }

    pub fn title(&self) -> &str {
        &self.title
    }
}

impl Render for ImageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let muted = t.muted;
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(t.bg)
            .child(
                img(self.source.clone())
                    .object_fit(ObjectFit::ScaleDown)
                    .max_w_full()
                    .max_h_full()
                    .with_fallback(move || {
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(12.))
                            .text_color(muted)
                            .child("can't load image")
                            .into_any_element()
                    }),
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
}
