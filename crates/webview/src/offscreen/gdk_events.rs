//! Synthesized GDK events delivered to an offscreen window's widgets.
//!
//! Ported from the working Wayland spike: `send_event = 1`, glib monotonic
//! time, root coordinates equal to window coordinates, and the default seat's
//! pointer/keyboard as the source device.
use super::input::PressKind;
use gdk::prelude::SeatExt;
use glib::translate::*;

fn now_ms() -> u32 {
    (glib::monotonic_time() / 1000) as u32
}

/// Deliver `ev` (taking ownership) through GTK's main event dispatch.
fn dispatch(ev: *mut gdk_sys::GdkEvent, keyboard: bool) {
    let dev = gdk::Display::default()
        .and_then(|d| d.default_seat())
        .and_then(|s| if keyboard { s.keyboard() } else { s.pointer() });
    // SAFETY: `ev` is a valid event from gdk_event_new that we own; the device
    // pointer is kept alive by `dev` for the calls (gdk_event_set_device refs
    // it); the event is freed exactly once after dispatch.
    unsafe {
        if let Some(dev) = dev {
            gdk_sys::gdk_event_set_device(ev, dev.to_glib_none().0);
        }
        gtk_sys::gtk_main_do_event(ev);
        gdk_sys::gdk_event_free(ev);
    }
}

pub fn send_button(
    win: &gdk::Window,
    x: f64,
    y: f64,
    button: u32,
    kind: PressKind,
    press: bool,
    state: u32,
) {
    let ty = match (press, kind) {
        (false, _) => gdk_sys::GDK_BUTTON_RELEASE,
        (true, PressKind::Double) => gdk_sys::GDK_DOUBLE_BUTTON_PRESS,
        (true, PressKind::Triple) => gdk_sys::GDK_TRIPLE_BUTTON_PRESS,
        (true, PressKind::Single) => gdk_sys::GDK_BUTTON_PRESS,
    };
    // SAFETY: gdk_event_new returns a zeroed event of the requested type, so
    // casting to GdkEventButton is valid; `window` takes a full reference that
    // the event releases when freed.
    unsafe {
        let ev = gdk_sys::gdk_event_new(ty);
        let b = ev as *mut gdk_sys::GdkEventButton;
        (*b).window = win.to_glib_full();
        (*b).send_event = 1;
        (*b).time = now_ms();
        (*b).x = x;
        (*b).y = y;
        (*b).x_root = x;
        (*b).y_root = y;
        (*b).button = button;
        (*b).state = state;
        dispatch(ev, false);
    }
}

pub fn send_motion(win: &gdk::Window, x: f64, y: f64, state: u32) {
    // SAFETY: as in send_button, for GdkEventMotion.
    unsafe {
        let ev = gdk_sys::gdk_event_new(gdk_sys::GDK_MOTION_NOTIFY);
        let e = ev as *mut gdk_sys::GdkEventMotion;
        (*e).window = win.to_glib_full();
        (*e).send_event = 1;
        (*e).time = now_ms();
        (*e).x = x;
        (*e).y = y;
        (*e).x_root = x;
        (*e).y_root = y;
        (*e).state = state;
        dispatch(ev, false);
    }
}

pub fn send_crossing(win: &gdk::Window, x: f64, y: f64, enter: bool) {
    let ty = if enter {
        gdk_sys::GDK_ENTER_NOTIFY
    } else {
        gdk_sys::GDK_LEAVE_NOTIFY
    };
    // SAFETY: as in send_button, for GdkEventCrossing.
    unsafe {
        let ev = gdk_sys::gdk_event_new(ty);
        let c = ev as *mut gdk_sys::GdkEventCrossing;
        (*c).window = win.to_glib_full();
        (*c).send_event = 1;
        (*c).time = now_ms();
        (*c).x = x;
        (*c).y = y;
        (*c).x_root = x;
        (*c).y_root = y;
        (*c).mode = gdk_sys::GDK_CROSSING_NORMAL;
        (*c).detail = gdk_sys::GDK_NOTIFY_ANCESTOR;
        (*c).focus = 0;
        dispatch(ev, false);
    }
}

pub fn send_scroll(win: &gdk::Window, x: f64, y: f64, dx: f64, dy: f64, state: u32) {
    // SAFETY: as in send_button, for GdkEventScroll.
    unsafe {
        let ev = gdk_sys::gdk_event_new(gdk_sys::GDK_SCROLL);
        let s = ev as *mut gdk_sys::GdkEventScroll;
        (*s).window = win.to_glib_full();
        (*s).send_event = 1;
        (*s).time = now_ms();
        (*s).x = x;
        (*s).y = y;
        (*s).x_root = x;
        (*s).y_root = y;
        (*s).state = state;
        (*s).direction = gdk_sys::GDK_SCROLL_SMOOTH;
        (*s).delta_x = dx;
        (*s).delta_y = dy;
        dispatch(ev, false);
    }
}

#[allow(dead_code)] // keyboard forwarding is not wired yet
pub fn send_focus(toplevel: &gdk::Window, focus_in: bool) {
    // SAFETY: as in send_button, for GdkEventFocus.
    unsafe {
        let ev = gdk_sys::gdk_event_new(gdk_sys::GDK_FOCUS_CHANGE);
        let f = ev as *mut gdk_sys::GdkEventFocus;
        (*f).window = toplevel.to_glib_full();
        (*f).send_event = 1;
        (*f).in_ = if focus_in { 1 } else { 0 };
        dispatch(ev, true);
    }
}

#[allow(dead_code)] // keyboard forwarding is not wired yet
pub fn send_key(win: &gdk::Window, keyval: u32, state: u32, press: bool) {
    let code = gdk::Keymap::for_display(&win.display())
        .and_then(|km| km.entries_for_keyval(keyval.into()).first().map(|k| k.keycode()))
        .unwrap_or(0);
    let ty = if press {
        gdk_sys::GDK_KEY_PRESS
    } else {
        gdk_sys::GDK_KEY_RELEASE
    };
    // SAFETY: as in send_button, for GdkEventKey.
    unsafe {
        let ev = gdk_sys::gdk_event_new(ty);
        let k = ev as *mut gdk_sys::GdkEventKey;
        (*k).window = win.to_glib_full();
        (*k).send_event = 1;
        (*k).time = now_ms();
        (*k).keyval = keyval;
        (*k).state = state;
        (*k).hardware_keycode = code as u16;
        dispatch(ev, true);
    }
}
