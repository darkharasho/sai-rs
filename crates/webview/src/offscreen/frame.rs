//! Copying an offscreen GTK window's pixels into a GPUI image, and where to
//! draw it so each frame pixel lands on one device pixel.
use gpui::{Bounds, Pixels, RenderImage, point, px, size};
use gtk::prelude::*;
use std::sync::Arc;

/// `bounds` in device pixels as GPUI draws an image there: each edge is
/// rounded on its own, half toward zero (gpui `Window::snap_bounds`).
/// Returns (left, top, right, bottom).
pub fn snap_to_device(bounds: Bounds<Pixels>, scale: f32) -> (i32, i32, i32, i32) {
    let round = |v: f32| (v.abs() - 0.5).ceil().copysign(v);
    let left = round(f32::from(bounds.left()) * scale);
    let top = round(f32::from(bounds.top()) * scale);
    let right = round(f32::from(bounds.right()) * scale).max(left);
    let bottom = round(f32::from(bounds.bottom()) * scale).max(top);
    (left as i32, top as i32, right as i32, bottom as i32)
}

/// Where an offscreen page is drawn (window coordinates) and the logical
/// size its GTK window gets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageRect {
    pub paint: Bounds<Pixels>,
    pub logical: (i32, i32),
}

/// The page rect for a pane laid out at `bounds`. When the window's scale is
/// GTK's, the rect is snapped to device pixels first and the GTK window is
/// sized from it, so a frame (logical × GTK scale) covers exactly the device
/// pixels it's drawn on: no resampling, sharp text. Fractional origins and
/// widths would otherwise stretch, e.g., 799 frame pixels over 800. The rect
/// stays inside `bounds`' snapped rect (an odd device width at scale 2 leaves
/// the last device pixel to the pane). At any other window scale the frame
/// is stretched anyway, so the page simply fills `bounds`.
pub fn page_rect(bounds: Bounds<Pixels>, window_scale: f32, gtk_scale: i32) -> PageRect {
    let gtk = gtk_scale.max(1);
    if (window_scale - gtk as f32).abs() > 0.01 {
        return PageRect {
            paint: bounds,
            logical: (
                f32::from(bounds.size.width).round() as i32,
                f32::from(bounds.size.height).round() as i32,
            ),
        };
    }
    let s = gtk as f32;
    let (left, top, right, bottom) = snap_to_device(bounds, s);
    let logical = ((right - left) / gtk, (bottom - top) / gtk);
    PageRect {
        paint: Bounds::new(
            point(px(left as f32 / s), px(top as f32 / s)),
            size(px(logical.0 as f32), px(logical.1 as f32)),
        ),
        logical,
    }
}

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
///
/// Cairo paints straight into the buffer the frame keeps: one allocation
/// and one copy per frame. (GPUI images are immutable, so each frame needs
/// a buffer of its own; reusing one or copying only the damaged rect
/// wouldn't save that.)
pub fn grab(
    win: &gtk::OffscreenWindow,
    logical: (i32, i32),
    scale: i32,
) -> Option<Arc<RenderImage>> {
    let (pw, ph) = frame_size(logical, scale)?;
    let src = win.surface()?;
    let stride = cairo::Format::ARgb32.stride_for_width(pw as u32).ok()?;
    let (w, h) = (pw as usize, ph as usize);
    let mut buf = vec![0u8; stride as usize * h];
    {
        // SAFETY: `buf` outlives the surface: the surface is finished and
        // dropped (with the context, its only other user) before `buf` is
        // touched again, and `buf` holds `stride * ph` bytes.
        let img = unsafe {
            cairo::ImageSurface::from_raw_full(cairo::ffi::cairo_image_surface_create_for_data(
                buf.as_mut_ptr(),
                cairo::Format::ARgb32.into(),
                pw,
                ph,
                stride,
            ))
        }
        .ok()?;
        img.set_device_scale(scale.max(1) as f64, scale.max(1) as f64);
        let painted = (|| {
            let ctx = cairo::Context::new(&img).ok()?;
            ctx.set_source_surface(&src, 0.0, 0.0).ok()?;
            ctx.paint().ok()
        })();
        img.flush();
        img.finish();
        painted?;
    }
    // ARGB32 rows are 4-byte pixels, so the stride is the row; pack anyway
    // in case cairo ever pads.
    if stride as usize != w * 4 {
        buf = pack_rows(&buf, stride as usize, w, h);
    }
    // Cairo ARGB32 is BGRA in memory on little-endian, which is GPUI's format.
    let rgba = image::RgbaImage::from_raw(pw as u32, ph as u32, buf)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn snap_rounds_each_edge() {
        assert_eq!(
            snap_to_device(b(100.4, 0.5, 799.4, 10.), 1.),
            (100, 0, 900, 10)
        );
        assert_eq!(snap_to_device(b(10.25, 3., 5.5, 2.), 2.), (20, 6, 31, 10));
    }

    #[test]
    fn page_rect_fractional_scale_1() {
        // The review's example: 799.4 wide at x 100.4 is drawn over 800
        // device pixels, so the page must be 800 wide.
        let r = page_rect(b(100.4, 20.2, 799.4, 600.6), 1., 1);
        assert_eq!(r.logical, (800, 601));
        assert_eq!(snap_to_device(r.paint, 1.), (100, 20, 900, 621));
    }

    #[test]
    fn frame_pixels_match_device_pixels() {
        for gtk in [1, 2, 3] {
            let s = gtk as f32;
            for i in 0..40 {
                let f = i as f32 * 0.137;
                let bounds = b(37. + f, 61. + 2. * f, 500. + 3. * f, 300. + f);
                let r = page_rect(bounds, s, gtk);
                let (l, t, rr, bb) = snap_to_device(r.paint, s);
                assert_eq!(
                    (rr - l, bb - t),
                    (r.logical.0 * gtk, r.logical.1 * gtk),
                    "scale {gtk} bounds {bounds:?} -> {r:?}"
                );
                // Inside the pane's own device rect, at most a device pixel
                // per scale step short of it.
                let (pl, pt, pr, pb) = snap_to_device(bounds, s);
                assert!(
                    l == pl && t == pt && rr <= pr && bb <= pb,
                    "{bounds:?} {r:?}"
                );
                assert!(pr - rr < gtk && pb - bb < gtk, "{bounds:?} {r:?}");
            }
        }
    }

    #[test]
    fn page_rect_other_scale_fills_bounds() {
        let bounds = b(10.5, 20., 300.4, 200.6);
        let r = page_rect(bounds, 1.5, 2);
        assert_eq!(r.paint, bounds);
        assert_eq!(r.logical, (300, 201));
    }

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
