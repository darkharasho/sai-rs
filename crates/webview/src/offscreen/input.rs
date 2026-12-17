//! Pure GPUI -> GDK input translation (unit-tested; no GTK needed).
use gdk_sys::{
    GDK_BUTTON1_MASK, GDK_BUTTON2_MASK, GDK_BUTTON3_MASK, GDK_CONTROL_MASK, GDK_MOD1_MASK,
    GDK_SHIFT_MASK, GDK_SUPER_MASK,
};
use gpui::{
    Bounds, Keystroke, Modifiers, MouseButton, NavigationDirection, Pixels, Point, ScrollDelta,
};
use std::ffi::CString;

/// Pixels of trackpad scroll per GTK smooth-scroll step.
pub const PIXELS_PER_STEP: f64 = 40.0;

/// Window-local coordinates of `p`, or None when it is outside `bounds`.
pub fn local_point(bounds: Bounds<Pixels>, p: Point<Pixels>) -> Option<(f64, f64)> {
    bounds.contains(&p).then(|| {
        (
            f32::from(p.x - bounds.origin.x) as f64,
            f32::from(p.y - bounds.origin.y) as f64,
        )
    })
}

/// GDK button number for a GPUI button.
pub fn button_number(b: MouseButton) -> u32 {
    match b {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
        MouseButton::Navigate(NavigationDirection::Back) => 8,
        MouseButton::Navigate(NavigationDirection::Forward) => 9,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressKind {
    Single,
    Double,
    Triple,
}

pub fn press_kind(click_count: usize) -> PressKind {
    match click_count {
        0 | 1 => PressKind::Single,
        2 => PressKind::Double,
        _ => PressKind::Triple,
    }
}

/// GDK modifier/button state bits for the held modifiers and mouse buttons.
pub fn gdk_state(m: &Modifiers, buttons: &[MouseButton]) -> u32 {
    let mut s = 0;
    if m.shift {
        s |= GDK_SHIFT_MASK;
    }
    if m.control {
        s |= GDK_CONTROL_MASK;
    }
    if m.alt {
        s |= GDK_MOD1_MASK;
    }
    if m.platform {
        s |= GDK_SUPER_MASK;
    }
    for b in buttons {
        s |= match b {
            MouseButton::Left => GDK_BUTTON1_MASK,
            MouseButton::Middle => GDK_BUTTON2_MASK,
            MouseButton::Right => GDK_BUTTON3_MASK,
            MouseButton::Navigate(_) => 0,
        };
    }
    s
}

/// GTK smooth-scroll deltas (positive = down/right) for a GPUI scroll delta,
/// whose sign is the opposite.
pub fn scroll_steps(d: &ScrollDelta) -> (f64, f64) {
    match d {
        ScrollDelta::Lines(p) => (-(p.x as f64), -(p.y as f64)),
        ScrollDelta::Pixels(p) => (
            -(f32::from(p.x) as f64) / PIXELS_PER_STEP,
            -(f32::from(p.y) as f64) / PIXELS_PER_STEP,
        ),
    }
}

fn single_char(s: &str) -> Option<char> {
    let mut c = s.chars();
    match (c.next(), c.next()) {
        (Some(ch), None) => Some(ch),
        _ => None,
    }
}

/// GDK keyval for a GPUI keystroke, or None for keys with no mapping.
///
/// A control character in `key_char` ("\r" for enter, "\u{2}" for ctrl-b…)
/// is ignored, so the key name decides.
pub fn keyval_for(ks: &Keystroke) -> Option<u32> {
    let printable = |c: &char| !c.is_control();
    let ch = ks
        .key_char
        .as_deref()
        .and_then(single_char)
        .filter(printable)
        .or_else(|| {
            single_char(&ks.key).map(|c| {
                if ks.modifiers.shift && c.is_ascii_alphabetic() {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
        });
    if let Some(ch) = ch {
        // SAFETY: pure function of its integer argument.
        return Some(unsafe { gdk_sys::gdk_unicode_to_keyval(ch as u32) });
    }
    let name = match ks.key.as_str() {
        "enter" => "Return",
        "backspace" => "BackSpace",
        "tab" => "Tab",
        "escape" => "Escape",
        "left" => "Left",
        "right" => "Right",
        "up" => "Up",
        "down" => "Down",
        "home" => "Home",
        "end" => "End",
        "delete" => "Delete",
        "insert" => "Insert",
        "pageup" => "Page_Up",
        "pagedown" => "Page_Down",
        "space" => "space",
        "f1" => "F1",
        "f2" => "F2",
        "f3" => "F3",
        "f4" => "F4",
        "f5" => "F5",
        "f6" => "F6",
        "f7" => "F7",
        "f8" => "F8",
        "f9" => "F9",
        "f10" => "F10",
        "f11" => "F11",
        "f12" => "F12",
        _ => return None,
    };
    let c = CString::new(name).ok()?;
    // SAFETY: `c` is a valid NUL-terminated string that outlives the call.
    let v = unsafe { gdk_sys::gdk_keyval_from_name(c.as_ptr()) };
    (v != 0).then_some(v)
}

/// `s` as a JavaScript string literal (double-quoted), safe to splice into
/// a script: quotes, backslashes, control characters and the line/paragraph
/// separators are escaped, and `<` too so `</script>` can't appear.
pub fn js_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' | '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};
    #[test]
    fn local_point_offsets_and_rejects_outside() {
        let b = Bounds::new(point(px(10.), px(40.)), size(px(100.), px(50.)));
        assert_eq!(local_point(b, point(px(15.), px(45.))), Some((5., 5.)));
        assert_eq!(local_point(b, point(px(5.), px(45.))), None);
    }
    #[test]
    fn press_kinds() {
        assert!(matches!(press_kind(1), PressKind::Single));
        assert!(matches!(press_kind(2), PressKind::Double));
        assert!(matches!(press_kind(5), PressKind::Triple));
    }
    #[test]
    fn state_bits() {
        let m = Modifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            gdk_state(&m, &[MouseButton::Left]),
            GDK_CONTROL_MASK | GDK_SHIFT_MASK | GDK_BUTTON1_MASK
        );
        assert_eq!(
            gdk_state(
                &Modifiers {
                    alt: true,
                    ..Default::default()
                },
                &[]
            ),
            GDK_MOD1_MASK
        );
    }
    #[test]
    fn scroll_lines_invert() {
        assert_eq!(scroll_steps(&ScrollDelta::Lines(point(0., -5.))), (0., 5.));
    }
    #[test]
    fn scroll_pixels_scaled() {
        assert_eq!(
            scroll_steps(&ScrollDelta::Pixels(point(px(0.), px(-80.)))),
            (0., 2.)
        );
    }
    #[test]
    fn keyvals() {
        fn k(s: &'static str) -> Option<u32> {
            keyval_for(&Keystroke::parse(s).unwrap())
        }
        assert_eq!(k("a"), Some(0x061));
        assert_eq!(k("shift-a"), Some(0x041));
        assert_eq!(k("enter"), Some(0xff0d));
        assert_eq!(k("backspace"), Some(0xff08));
        assert_eq!(k("space"), Some(0x020));
        assert_eq!(k("ctrl-b"), Some(0x062));
        assert_eq!(k("left"), Some(0xff51));
        assert_eq!(k("f5"), Some(0xffc2));
        assert_eq!(k("escape"), Some(0xff1b));
        assert_eq!(k("tab"), Some(0xff09));
    }
    #[test]
    fn js_strings() {
        assert_eq!(js_string("plain"), r#""plain""#);
        assert_eq!(js_string(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(js_string("1\n2\t\r"), r#""1\n2\t\r""#);
        assert_eq!(js_string("</script>"), r#""\u003c/script>""#);
        assert_eq!(js_string("\u{2028}\u{0}é"), r#""\u2028\u0000é""#);
    }
    #[test]
    fn control_key_chars_use_the_name_table() {
        fn k(key: &str, ch: &str, control: bool) -> Option<u32> {
            keyval_for(&Keystroke {
                modifiers: Modifiers {
                    control,
                    ..Default::default()
                },
                key: key.into(),
                key_char: Some(ch.into()),
            })
        }
        assert_eq!(k("enter", "\r", false), Some(0xff0d));
        assert_eq!(k("tab", "\t", false), Some(0xff09));
        assert_eq!(k("backspace", "\u{8}", false), Some(0xff08));
        assert_eq!(k("escape", "\u{1b}", false), Some(0xff1b));
        assert_eq!(k("delete", "\u{7f}", false), Some(0xffff));
        assert_eq!(k("b", "\u{2}", true), Some(0x062));
    }
}
