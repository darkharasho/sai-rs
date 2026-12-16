//! Offscreen GTK pages for native Wayland: WebKitGTK renders into a
//! `gtk::OffscreenWindow`, frames are copied into GPUI images, and GPUI input
//! is translated to GDK events.

pub mod frame;
pub(crate) mod gdk_events;
pub mod input;
pub mod view;

pub use view::{OffscreenView, gtk_scale};
