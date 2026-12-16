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

    /// How many presses of `key` are being held.
    pub fn held(&self, key: &str) -> usize {
        self.queue.iter().filter(|k| k.key == key).count()
    }
}

/// Pairs key releases with the presses sent to the page, so the page never
/// keeps a key down: a release that arrives while the gate still holds
/// presses of that key goes out after the press it belongs to.
#[derive(Default)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct KeyPairs {
    /// Keys whose press was sent and whose release wasn't: (key, keyval).
    down: Vec<(String, u32)>,
    /// Releases that arrived while the gate held presses of their key: the
    /// key and how many of those held presses are still to be sent. The
    /// release goes out right after the last of them.
    early: Vec<(String, usize)>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl KeyPairs {
    /// A press of `key` was sent. True when its release must follow at once.
    pub fn pressed(&mut self, key: &str, keyval: u32) -> bool {
        let mut release = false;
        self.early.retain_mut(|(k, left)| {
            if k != key {
                return true;
            }
            *left -= 1;
            // Counts differ per entry, so at most one reaches zero.
            release |= *left == 0;
            *left > 0
        });
        if release {
            self.down.retain(|(k, _)| k != key);
        } else if !self.down.iter().any(|(k, _)| k == key) {
            // Auto-repeat sends more presses; one release ends them.
            self.down.push((key.to_string(), keyval));
        }
        release
    }

    /// A release of `key`, with `held` presses of it still in the gate.
    /// Returns the keyval to release now, if any.
    pub fn released(&mut self, key: &str, held: usize) -> Option<u32> {
        if held > 0 {
            // Held presses of this key (a repeat, or a key typed again) are
            // still to come; release after the last of them. A press already
            // sent is continued by those presses rather than released now.
            self.down.retain(|(k, _)| k != key);
            self.early.push((key.to_string(), held));
            return None;
        }
        let i = self.down.iter().position(|(k, _)| k == key)?;
        Some(self.down.remove(i).1)
    }

    /// Every key still down (to release them all); forgets early releases.
    pub fn take_down(&mut self) -> Vec<u32> {
        self.early.clear();
        std::mem::take(&mut self.down)
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }
}

#[cfg(test)]
mod pair_tests {
    use super::*;
    use gpui::Keystroke;
    use std::time::{Duration, Instant};

    enum Ev {
        Down(&'static str),
        Up(&'static str),
        Tick(u64),
    }

    /// Run key events through a gate and `KeyPairs` the way `OffscreenView`
    /// does (after a click at t0); returns what reaches the page, in order,
    /// as ("+l" press / "-l" release), plus the keys still down at the end.
    fn run(evs: &[Ev]) -> (Vec<String>, usize) {
        let t0 = Instant::now();
        let mut gate = KeyGate::new(Duration::from_millis(100));
        let mut pairs = KeyPairs::default();
        let mut sent = Vec::new();
        let forward = |k: Keystroke, pairs: &mut KeyPairs, sent: &mut Vec<String>| {
            sent.push(format!("+{}", k.key));
            if pairs.pressed(&k.key, 1) {
                sent.push(format!("-{}", k.key));
            }
        };
        gate.click(t0);
        let mut now = t0;
        for e in evs {
            match e {
                Ev::Down(k) => {
                    for k in gate.key(Keystroke::parse(k).unwrap(), now) {
                        forward(k, &mut pairs, &mut sent);
                    }
                }
                Ev::Up(k) => {
                    if pairs.released(k, gate.held(k)).is_some() {
                        sent.push(format!("-{k}"));
                    }
                }
                Ev::Tick(ms) => {
                    now = t0 + Duration::from_millis(*ms);
                    for k in gate.tick(now) {
                        forward(k, &mut pairs, &mut sent);
                    }
                }
            }
        }
        (sent, pairs.take_down().len())
    }

    #[test]
    fn idle_press_release() {
        let (sent, down) = run(&[Ev::Tick(200), Ev::Down("a"), Ev::Up("a")]);
        assert_eq!(sent, ["+a", "-a"]);
        assert_eq!(down, 0);
    }

    #[test]
    fn doubled_letter_during_hold_is_released_twice() {
        let (sent, down) = run(&[
            Ev::Down("l"),
            Ev::Up("l"),
            Ev::Down("l"),
            Ev::Up("l"),
            Ev::Tick(101),
        ]);
        assert_eq!(sent, ["+l", "-l", "+l", "-l"]);
        assert_eq!(down, 0);
    }

    #[test]
    fn key_held_across_click_is_released_after_its_repeats() {
        // "l" is down (sent) before the click; it repeats twice while the
        // gate holds keys, then is released, all inside the hold.
        let t0 = Instant::now();
        let mut gate = KeyGate::new(Duration::from_millis(100));
        let mut pairs = KeyPairs::default();
        let mut sent = Vec::new();
        for k in gate.key(Keystroke::parse("l").unwrap(), t0) {
            sent.push(format!("+{}", k.key));
            assert!(!pairs.pressed(&k.key, 1));
        }
        gate.click(t0);
        for _ in 0..2 {
            assert!(gate.key(Keystroke::parse("l").unwrap(), t0).is_empty());
        }
        if pairs.released("l", gate.held("l")).is_some() {
            sent.push("-l".into());
        }
        for k in gate.tick(t0 + Duration::from_millis(101)) {
            sent.push(format!("+{}", k.key));
            if pairs.pressed(&k.key, 1) {
                sent.push(format!("-{}", k.key));
            }
        }
        assert_eq!(sent, ["+l", "+l", "+l", "-l"]);
        assert_eq!(pairs.take_down().len(), 0);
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
