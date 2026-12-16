//! Process setup for rendering WebKitGTK offscreen on a native Wayland session.
//!
//! GTK has to know the output scale before it starts (`GDK_SCALE`), and the
//! DMA-BUF renderer is turned off so WebKit paints into shared memory.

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
/// on Wayland. No-op off Linux and when there is no Wayland session (including
/// after the process was switched to X11).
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
                std::env::set_var("GDK_SCALE", scale.to_string());
            }
            if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
                std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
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
