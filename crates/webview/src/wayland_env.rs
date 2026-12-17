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
/// valid one (1..=4, clamped), or 1 when there is none to go by (a probe
/// that failed or timed out; the pane then offers a restart if the window
/// turns out sharper).
#[allow(dead_code)]
fn gdk_scale_for(output_scales: &[i32]) -> i32 {
    output_scales
        .iter()
        .copied()
        .filter(|s| *s >= 1)
        .map(|s| s.min(4))
        .max()
        .unwrap_or(1)
}

/// How long startup may wait for the compositor to list its outputs.
#[cfg(target_os = "linux")]
const PROBE_DEADLINE: std::time::Duration = std::time::Duration::from_millis(500);

/// Ask the compositor for every output's integer scale. None on any error,
/// or if it hasn't answered by [`PROBE_DEADLINE`].
#[cfg(target_os = "linux")]
fn probe_output_scales() -> Option<Vec<i32>> {
    use std::os::fd::AsRawFd;
    use std::time::Instant;
    use wayland_client::{
        Connection, Dispatch, EventQueue, QueueHandle,
        protocol::{wl_callback, wl_output, wl_registry},
    };

    #[derive(Default)]
    struct Probe {
        scales: Vec<i32>,
        outputs: Vec<wl_output::WlOutput>,
        synced: u32,
    }
    impl Dispatch<wl_registry::WlRegistry, ()> for Probe {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
                && interface == "wl_output"
                && version >= 2
            {
                state
                    .outputs
                    .push(registry.bind::<wl_output::WlOutput, _, _>(name, version.min(3), qh, ()));
            }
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
    impl Dispatch<wl_callback::WlCallback, ()> for Probe {
        fn event(
            state: &mut Self,
            _: &wl_callback::WlCallback,
            event: wl_callback::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_callback::Event::Done { .. } = event {
                state.synced += 1;
            }
        }
    }

    /// A roundtrip that gives up at `deadline` instead of blocking.
    fn sync(
        conn: &Connection,
        queue: &mut EventQueue<Probe>,
        probe: &mut Probe,
        deadline: Instant,
    ) -> Option<()> {
        let target = probe.synced + 1;
        conn.display().sync(&queue.handle(), ());
        loop {
            queue.dispatch_pending(probe).ok()?;
            if probe.synced >= target {
                return Some(());
            }
            // WouldBlock here just means "try again after the poll".
            let _ = queue.flush();
            let Some(guard) = queue.prepare_read() else {
                continue; // Events already queued: dispatch them.
            };
            let left = deadline.checked_duration_since(Instant::now())?;
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll(2) on one valid fd for at most `left`.
            let ready = unsafe { libc::poll(&mut pfd, 1, left.as_millis().max(1) as libc::c_int) };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return None;
            }
            if ready == 0 {
                return None; // Timed out (the guard cancels the read).
            }
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return None,
            }
        }
    }

    let deadline = Instant::now() + PROBE_DEADLINE;
    let conn = Connection::connect_to_env().ok()?;
    let mut queue = conn.new_event_queue::<Probe>();
    let mut probe = Probe::default();
    let _registry = conn.display().get_registry(&queue.handle(), ());
    // The first roundtrip lists the globals (outputs get bound as they
    // arrive), the second delivers the bound outputs' events.
    sync(&conn, &mut queue, &mut probe, deadline)?;
    sync(&conn, &mut queue, &mut probe, deadline)?;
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
    fn no_outputs_falls_back_to_1() {
        assert_eq!(gdk_scale_for(&[]), 1);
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
        assert_eq!(gdk_scale_for(&[0, -3]), 1);
        assert_eq!(gdk_scale_for(&[9]), 4);
    }

    /// Manual: run under a headless weston, e.g.
    /// `env -u DISPLAY WAYLAND_DISPLAY=sai-wl cargo test -p sai-webview probe_manual -- --ignored --nocapture`
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn probe_manual() {
        let scales = probe_output_scales();
        eprintln!(
            "PROBE {scales:?} -> {}",
            gdk_scale_for(&scales.clone().unwrap_or_default())
        );
    }
}
