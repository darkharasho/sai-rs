//! Process setup for rendering WebKitGTK offscreen on a native Wayland session.
//!
//! GTK has to know the output scale before it starts (`GDK_SCALE`), and the
//! DMA-BUF renderer is turned off so WebKit paints into shared memory.

/// Variables changed by [`set_own`] / [`remove_own`], with their values
/// before the first change.
static CHANGED: std::sync::Mutex<Vec<(String, Option<std::ffi::OsString>)>> =
    std::sync::Mutex::new(Vec::new());

/// What this process changed in its own environment at startup, with the
/// original values: programs it starts should get those back (see
/// `sai_host::set_child_env`).
pub fn env_changes() -> Vec<(String, Option<std::ffi::OsString>)> {
    CHANGED.lock().map(|c| c.clone()).unwrap_or_default()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn record(name: &str) {
    if let Ok(mut c) = CHANGED.lock()
        && !c.iter().any(|(n, _)| n == name)
    {
        c.push((name.to_string(), std::env::var_os(name)));
    }
}

/// Set `name` for this process only (recorded for [`env_changes`]).
///
/// # Safety
/// Only while the process is single-threaded (the top of `main`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) unsafe fn set_own(name: &str, value: &str) {
    record(name);
    // SAFETY: the caller guarantees no other thread exists.
    unsafe { std::env::set_var(name, value) };
}

/// Unset `name` for this process only (recorded for [`env_changes`]).
///
/// # Safety
/// Only while the process is single-threaded (the top of `main`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) unsafe fn remove_own(name: &str) {
    record(name);
    // SAFETY: the caller guarantees no other thread exists.
    unsafe { std::env::remove_var(name) };
}

/// The integer scale GTK should use for the given output scales: the highest
/// valid one (1..=4, clamped), or 2 when there is none to go by.
#[allow(dead_code)]
fn gdk_scale_for(output_scales: &[i32]) -> i32 {
    output_scales
        .iter()
        .copied()
        .filter(|s| *s >= 1)
        .map(|s| s.min(4))
        .max()
        .unwrap_or(2)
}

/// Ask the compositor for every output's integer scale. None on any error.
#[cfg(target_os = "linux")]
fn probe_output_scales() -> Option<Vec<i32>> {
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{wl_output, wl_registry},
    };

    struct Probe {
        scales: Vec<i32>,
    }
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_output::WlOutput, ()> for Probe {
        fn event(
            state: &mut Self,
            _: &wl_output::WlOutput,
            event: wl_output::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_output::Event::Scale { factor } = event {
                state.scales.push(factor);
            }
        }
    }

    let conn = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<Probe>(&conn).ok()?;
    let qh = queue.handle();
    let mut probe = Probe { scales: Vec::new() };
    let mut outputs = Vec::new();
    for g in globals.contents().clone_list() {
        if g.interface == "wl_output" && g.version >= 2 {
            outputs.push(globals.registry().bind::<wl_output::WlOutput, _, _>(
                g.name,
                g.version.min(3),
                &qh,
                (),
            ));
        }
    }
    // One roundtrip delivers the bound outputs' events, the second catches
    // anything sent in reply to them.
    queue.roundtrip(&mut probe).ok()?;
    queue.roundtrip(&mut probe).ok()?;
    drop(outputs);
    Some(probe.scales)
}

/// Set `GDK_SCALE` and `WEBKIT_DISABLE_DMABUF_RENDERER` for offscreen WebKitGTK
/// on Wayland, for this process only (see [`env_changes`]). No-op off Linux
/// and when there is no Wayland session (including after the process was
/// switched to X11).
///
/// Must run at the very start of `main`, before any threads exist.
pub fn prepare_wayland() {
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        let scale = (std::env::var_os("GDK_SCALE").is_none())
            .then(|| gdk_scale_for(&probe_output_scales().unwrap_or_default()));
        // SAFETY: called first thing in main, single-threaded.
        unsafe {
            if let Some(scale) = scale {
                set_own("GDK_SCALE", &scale.to_string());
            }
            if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
                set_own("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_outputs_falls_back_to_2() {
        assert_eq!(gdk_scale_for(&[]), 2);
    }
    #[test]
    fn single_scale_1() {
        assert_eq!(gdk_scale_for(&[1, 1]), 1);
    }
    #[test]
    fn takes_highest() {
        assert_eq!(gdk_scale_for(&[1, 2]), 2);
    }
    #[test]
    fn clamps_nonsense() {
        assert_eq!(gdk_scale_for(&[0, -3]), 2);
        assert_eq!(gdk_scale_for(&[9]), 4);
    }

    /// Manual: run under a headless weston, e.g.
    /// `env -u DISPLAY WAYLAND_DISPLAY=sai-wl cargo test -p sai-webview probe_manual -- --ignored --nocapture`
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn probe_manual() {
        let scales = probe_output_scales();
        eprintln!("PROBE {scales:?} -> {}", gdk_scale_for(&scales.clone().unwrap_or_default()));
    }
}
