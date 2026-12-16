//! Which keys a focused offscreen page gets, and holding keys back while a
//! click is still reaching the page.
//!
//! Pure (no GTK), so it builds everywhere: the app's keymap names
//! [`CONTEXT`] and [`page_shortcut_blocks`] on every non-macOS platform.
use gpui::Keystroke;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Key context of a focused offscreen page. The app binds `NoAction` here
/// for the [`page_shortcut_blocks`] so those keys reach the page.
pub const CONTEXT: &str = "WebPane";

/// How long keys are held after a click on the page. WebKit handles the click
/// in its web process, so a key sent right behind it can land before focus
/// moves (the spike lost a key sent 0 ms after a click; 150 ms was fine).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const HOLD: Duration = Duration::from_millis(100);

/// App shortcuts a focused page takes over on Linux (ctrl is the app's
/// modifier there), like the terminal does.
pub fn page_shortcut_blocks() -> &'static [&'static str] {
    &[
        "ctrl-a", "ctrl-b", "ctrl-e", "ctrl-j", "ctrl-n", "ctrl-o", "ctrl-p", "ctrl-,",
    ]
}

/// Keys that stay with the app while a page is focused: secondary-shift-*
/// and secondary-alt-* shortcuts, F1, tab switching, ctrl-w (close tab),
/// ctrl-l (back to chat) and ctrl-q (quit). Everything else goes to the page.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn app_keeps(ks: &Keystroke) -> bool {
    let m = &ks.modifiers;
    // The app's modifier: cmd on macOS, ctrl elsewhere.
    let secondary = if cfg!(target_os = "macos") {
        m.platform
    } else {
        m.control
    };
    if secondary && (m.shift || m.alt) {
        return true;
    }
    let key = ks.key.as_str();
    if key == "f1" {
        return true;
    }
    if m.control && !m.alt && !m.platform && matches!(key, "tab" | "pageup" | "pagedown") {
        return true;
    }
    secondary && matches!(key, "w" | "l" | "q")
}

/// Holds keys typed right after a click until the click has had `hold` to
/// reach the page, then lets them through in order.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct KeyGate {
    hold: Duration,
    until: Option<Instant>,
    queue: VecDeque<Keystroke>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl KeyGate {
    pub fn new(hold: Duration) -> Self {
        Self {
            hold,
            until: None,
            queue: VecDeque::new(),
        }
    }

    /// A click on the page: hold keys for `hold` from `now`.
    pub fn click(&mut self, now: Instant) {
        self.until = Some(now + self.hold);
    }

    /// A key for the page. Returns the keys to send now, oldest first: none
    /// while holding, else any held keys followed by `k`.
    pub fn key(&mut self, k: Keystroke, now: Instant) -> Vec<Keystroke> {
        self.queue.push_back(k);
        self.tick(now)
    }

    /// Called regularly: the held keys, once the hold is over.
    pub fn tick(&mut self, now: Instant) -> Vec<Keystroke> {
        if self.until.is_some_and(|u| now < u) {
            return Vec::new();
        }
        self.until = None;
        self.queue.drain(..).collect()
    }

    /// Everything held, at once (the page is losing focus).
    pub fn flush(&mut self) -> Vec<Keystroke> {
        self.until = None;
        self.queue.drain(..).collect()
    }

    /// Whether a press of `key` is still being held.
    pub fn holds(&self, key: &str) -> bool {
        self.queue.iter().any(|k| k.key == key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Keystroke;
    use std::time::{Duration, Instant};

    fn ks(s: &'static str) -> Keystroke {
        Keystroke::parse(s).unwrap()
    }
    #[test]
    fn app_keeps_list() {
        for k in [
            "ctrl-tab",
            "ctrl-shift-tab",
            "ctrl-pageup",
            "ctrl-pagedown",
            "f1",
            "ctrl-shift-p",
            "ctrl-shift-e",
            "ctrl-w",
            "ctrl-l",
            "ctrl-q",
            "ctrl-alt-]",
        ] {
            assert!(app_keeps(&ks(k)), "{k}");
        }
        for k in [
            "ctrl-a", "ctrl-b", "ctrl-e", "ctrl-j", "ctrl-n", "ctrl-o", "ctrl-p", "ctrl-,", "a",
            "enter", "escape",
        ] {
            assert!(!app_keeps(&ks(k)), "{k}");
        }
    }
    #[test]
    fn blocks_match_spec() {
        assert_eq!(
            page_shortcut_blocks(),
            [
                "ctrl-a", "ctrl-b", "ctrl-e", "ctrl-j", "ctrl-n", "ctrl-o", "ctrl-p", "ctrl-,"
            ]
        );
    }
    #[test]
    fn gate_holds_keys_after_click() {
        let t0 = Instant::now();
        let mut g = KeyGate::new(Duration::from_millis(100));
        g.click(t0);
        assert!(g.key(ks("h"), t0 + Duration::from_millis(1)).is_empty());
        assert!(g.tick(t0 + Duration::from_millis(50)).is_empty());
        assert_eq!(g.tick(t0 + Duration::from_millis(101)), vec![ks("h")]);
    }
    #[test]
    fn gate_passes_keys_when_idle() {
        let t0 = Instant::now();
        let mut g = KeyGate::new(Duration::from_millis(100));
        assert_eq!(g.key(ks("x"), t0), vec![ks("x")]);
    }
    #[test]
    fn gate_keeps_order() {
        let t0 = Instant::now();
        let mut g = KeyGate::new(Duration::from_millis(100));
        g.click(t0);
        g.key(ks("a"), t0);
        g.key(ks("b"), t0);
        assert_eq!(
            g.key(ks("c"), t0 + Duration::from_millis(150)),
            vec![ks("a"), ks("b"), ks("c")]
        );
    }
}
