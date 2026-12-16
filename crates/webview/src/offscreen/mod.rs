//! Offscreen GTK pages for native Wayland: WebKitGTK renders into a
//! `gtk::OffscreenWindow`, frames are copied into GPUI images, and GPUI input
//! is translated to GDK events.
//!
//! `keys` (which keys the app keeps, the key context) is pure and builds on
//! every platform so the app's keymap can name it; the rest is Linux-only.

#[cfg(target_os = "linux")]
pub mod frame;
#[cfg(target_os = "linux")]
pub(crate) mod gdk_events;
#[cfg(target_os = "linux")]
pub mod input;
pub mod keys;
#[cfg(target_os = "linux")]
pub mod popup;
#[cfg(target_os = "linux")]
pub mod view;

#[cfg(target_os = "linux")]
pub use popup::{ROW_H, menu_height, menu_origin};
#[cfg(target_os = "linux")]
pub use view::{OffscreenView, PageEvent, gtk_scale};
