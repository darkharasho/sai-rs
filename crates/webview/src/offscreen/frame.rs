//! Copying an offscreen GTK window's pixels into a GPUI image.
use gpui::RenderImage;
use gtk::prelude::*;
use std::sync::Arc;

/// Drop the padding at the end of each row: `height_px` rows of
/// `width_px` 4-byte pixels, read from rows `stride` bytes apart.
pub fn pack_rows(data: &[u8], stride: usize, width_px: usize, height_px: usize) -> Vec<u8> {
    let row = width_px * 4;
    let mut out = Vec::with_capacity(row * height_px);
    for y in 0..height_px {
        let start = y * stride;
        match data.get(start..start + row) {
            Some(r) => out.extend_from_slice(r),
            None => break,
        }
    }
    out
}

/// Device-pixel size for a logical size at `scale`, or None if empty.
fn frame_size(logical: (i32, i32), scale: i32) -> Option<(i32, i32)> {
    let (w, h) = logical;
    let s = scale.max(1);
    (w >= 1 && h >= 1).then(|| (w.saturating_mul(s), h.saturating_mul(s)))
}

/// The window's current contents at device resolution. None when the size
/// is empty, the window has no surface yet, or cairo fails.
pub fn grab(
    win: &gtk::OffscreenWindow,
    logical: (i32, i32),
    scale: i32,
) -> Option<Arc<RenderImage>> {
    let (pw, ph) = frame_size(logical, scale)?;
    let src = win.surface()?;
    let img = cairo::ImageSurface::create(cairo::Format::ARgb32, pw, ph).ok()?;
    img.set_device_scale(scale.max(1) as f64, scale.max(1) as f64);
    {
        let ctx = cairo::Context::new(&img).ok()?;
        ctx.set_source_surface(&src, 0.0, 0.0).ok()?;
        ctx.paint().ok()?;
    }
    img.flush();
    let stride = img.stride() as usize;
    let (w, h) = (pw as usize, ph as usize);
    let mut buf = Vec::new();
    img.with_data(|d| buf = pack_rows(d, stride, w, h)).ok()?;
    // Cairo ARGB32 is BGRA in memory on little-endian, which is GPUI's format.
    let rgba = image::RgbaImage::from_raw(pw as u32, ph as u32, buf)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_strips_stride_padding() {
        let data: Vec<u8> = (0..24).collect(); // 2 rows, stride 12, width 2px (8 bytes)
        assert_eq!(
            pack_rows(&data, 12, 2, 2),
            [0, 1, 2, 3, 4, 5, 6, 7, 12, 13, 14, 15, 16, 17, 18, 19]
        );
    }
    #[test]
    fn pack_tight_is_identity() {
        let d: Vec<u8> = (0..16).collect();
        assert_eq!(pack_rows(&d, 8, 2, 2), d);
    }
    #[test]
    fn zero_size_is_none() {
        // gtk init skipped: call the size guard
        assert!(frame_size((0, 10), 2).is_none());
        assert_eq!(frame_size((3, 2), 2), Some((6, 4)));
    }
}
