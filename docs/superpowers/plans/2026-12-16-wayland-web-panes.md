# Web panes and images on native Wayland — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On native Wayland, web panes render a live, interactive WebKitGTK page inside the tab. On every platform, image tabs are drawn natively by GPUI.

**Architecture:** When the GPUI window handle is Wayland, `WebPane` hosts an `OffscreenView`: a webkit2gtk `WebView` inside a hidden `gtk::OffscreenWindow`. On damage, its cairo surface is copied into an `Arc<RenderImage>` and painted into the pane's canvas. GPUI mouse, scroll, key and focus events become GDK events sent with `gtk_main_do_event`. X11/macOS/Windows keep the wry child path unchanged. Image tabs become a native `ImageView` tab.

**Tech Stack:** Rust 2024, GPUI 0.3, gtk/gdk 0.19 (+ `-sys`), webkit2gtk 3.1, cairo-rs 0.22, image 0.25, wayland-client 0.31.

**Spec:** `docs/superpowers/specs/2026-12-16-wayland-web-panes-design.md`. The spike code it cites is in `~/scratch/osr-spike/src/bin/gpui.rs` (throwaway; read it for working FFI event code).

## Global Constraints

- Linux offscreen code is `#[cfg(target_os = "linux")]`. Other platforms must build and behave exactly as today.
- No new system libraries. WebKitGTK 4.1 / GTK 3 only. Add only these Rust crates, at the versions already in `Cargo.lock`: `webkit2gtk = "3.1"`, `gdk = "0.19"`, `gdk-sys = "0.19"`, `gtk-sys = "0.19"`, `glib = "0.22"`, `cairo-rs = "0.22"`, `image = "0.25"`, `wayland-client = "0.31"`.
- GTK runs on GPUI's main thread, pumped by the existing `ensure_platform` loop (8 ms). Nothing in GTK callbacks may panic or block.
- Environment changes (`GDK_SCALE`, `WEBKIT_DISABLE_DMABUF_RENDERER`) happen only at the top of `main`, before any thread starts.
- Build in the distrobox: `distrobox enter fedora44-build -- bash -c 'cd ~/Documents/GitHub/sai-rs && cargo build -j 4'`. Tests: `cargo test --workspace` (same wrapper).
- GUI checks only run headless: `scripts/headless.sh` (Xvfb, X11) or `scripts/headless-wayland.sh` (weston, Task 4). Never on the user's desktop, never `xdotool` on `:0`, never kill `sai-rs` by process name.
- Run sai-rs under tests with `env -u APPIMAGE -u APPDIR -u ARGV0` and scratch `XDG_CONFIG_HOME`/`XDG_DATA_HOME`.
- Other sessions commit to `main` in parallel. Stage files by path, never `git commit -a`. Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- After the last task, run `nice -n 19 python3 -I ~/.claude/scripts/cargo-trim.py ~/Documents/GitHub/sai-rs`.

## Review Focus

1. **Typing into the editor or chat must never reach a page, and the reverse.** Expect keys to go only to the GPUI-focused element. Test: selftest `focus_isolation` (Task 5).
2. **Closing a web tab while the page animates.** Expect no panic, the pump task to stop, and the GTK window to be destroyed. Test: selftest `close_while_animating` (Task 4).
3. **A pane resized to 0×0 or tiny, such as a collapsed split.** Expect no zero-size cairo surface panic and no frame copy. Test: `frame::tests::zero_size_is_none` plus selftest `resize_tiny` (Task 4).
4. **Pointer leaving the pane.** Expect `:hover` to clear. Test: selftest `hover_clears_on_leave` (Task 4).
5. **Ctrl-tab over a focused page switches tabs, while ctrl-b reaches the page.** Test: selftest `app_keys_vs_page_keys` (Task 5).

---

### Task 1: Native image tabs

**Files:**
- Create: `crates/app/src/image_view.rs`
- Modify: `crates/app/src/shell.rs` (the `Tab` enum at :31 and its `match`es at :42-80, the `ChatViewEvent::OpenImage` handler at :274, delete `image_page()` at :2409), `crates/app/src/main.rs` (`mod image_view;`)

**Interfaces:**
- Produces: `pub struct ImageView`, `ImageView::new(src: &str, base: Option<&Path>) -> Option<Self>` (None if `sai_ui::markdown::image_source` rejects it), `pub fn title(&self) -> &str`, `pub fn fit_size(image: Size<f32>, area: Size<f32>) -> Size<f32>`, and `Tab::Image(Entity<ImageView>)`.

- [ ] **Step 1: Write the failing tests** in `image_view.rs`:

```rust
#[test] fn fit_never_upscales() { assert_eq!(fit_size(size(100., 50.), size(800., 600.)), size(100., 50.)); }
#[test] fn fit_scales_down_keeping_aspect() { assert_eq!(fit_size(size(1600., 800.), size(800., 600.)), size(800., 400.)); }
#[test] fn fit_tall_image() { assert_eq!(fit_size(size(500., 1000.), size(800., 600.)), size(300., 600.)); }
#[test] fn fit_zero_area() { assert_eq!(fit_size(size(100., 100.), size(0., 0.)), size(0., 0.)); }
#[test] fn title_is_file_name() { assert_eq!(ImageView::new("/a/b/shot.png", None).unwrap().title(), "shot.png"); }
#[test] fn rejects_data_urls() { assert!(ImageView::new("data:image/png;base64,xx", None).is_none()); }
```

- [ ] **Step 2: Run them to make sure they fail.** Run `cargo test -p sai-app image_view`. Expected: compile errors (nothing is defined yet).

- [ ] **Step 3: Implement `ImageView`.** Render the `gpui::img(source)` centred on `t.bg`, with `fit_size` applied from the image's natural size and the element bounds. If GPUI's `img()` with `ObjectFit::ScaleDown` gives the same result, use it and keep `fit_size` only as the tested contract. Show a muted "can't load image" line on load failure. http(s) sources use the app HTTP client already set in `main`.

- [ ] **Step 4: Wire the tab.** Add `Tab::Image` to every `match` in `shell.rs`: title, view, `path` → None, `focus` → none. Replace the `image_page(src)` branch with opening `ImageView::new(src, Some(&self.root))`. If that returns None, set `self.backend` to `"can't open {src}"` as today. Delete `image_page()` and its now-unused imports.

- [ ] **Step 5: Run the tests.** `cargo test -p sai-app image_view` should PASS, and `cargo build` should be clean with no warnings.

- [ ] **Step 6: Visual check (X11 headless).** Use `scripts/headless.sh start <dir with a png>`, open an image from chat if that's easy to reach, and otherwise temporarily open one from the `web` mode path. `shot /tmp/img.png` should show the image centred.

- [ ] **Step 7: Commit** `crates/app/src/image_view.rs crates/app/src/shell.rs crates/app/src/main.rs` with the message "image tabs: draw images natively".

---

### Task 2: Wayland startup preparation

**Files:**
- Create: `crates/webview/src/wayland_env.rs`
- Modify: `crates/webview/Cargo.toml` (Linux deps from Global Constraints), `crates/webview/src/lib.rs` (`mod wayland_env; pub use wayland_env::prepare_wayland;`), `crates/app/src/main.rs:76-79`

**Interfaces:**
- Produces: `pub fn prepare_wayland()` (no-op off Linux and when X11 was forced or `WAYLAND_DISPLAY` is unset), `fn gdk_scale_for(output_scales: &[i32]) -> i32`, and `fn probe_output_scales() -> Option<Vec<i32>>`.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn no_outputs_falls_back_to_2() { assert_eq!(gdk_scale_for(&[]), 2); }
#[test] fn single_scale_1() { assert_eq!(gdk_scale_for(&[1, 1]), 1); }
#[test] fn takes_highest() { assert_eq!(gdk_scale_for(&[1, 2]), 2); }
#[test] fn clamps_nonsense() { assert_eq!(gdk_scale_for(&[0, -3]), 2); assert_eq!(gdk_scale_for(&[9]), 4); }
```

- [ ] **Step 2: Run them to make sure they fail.** Run `cargo test -p sai-webview wayland_env`. Expected: compile error.

- [ ] **Step 3: Implement.**
  - `gdk_scale_for`: take the max of the valid scales (1..=4, clamped to 4), or 2 when there are none.
  - `probe_output_scales`: use `wayland-client` to connect, bind every `wl_output` at version ≥ 2, collect `Scale` events over two roundtrips, then disconnect. Return None on any error.
  - `prepare_wayland`: if `GDK_SCALE` is unset, set it from `gdk_scale_for(probe…unwrap_or_default())`. If `WEBKIT_DISABLE_DMABUF_RENDERER` is unset, set it to `"1"`. Use `unsafe set_var` with a SAFETY comment saying it's single-threaded at the top of `main`.
  - In `main`: call `sai_webview::prepare_wayland()` right after the `prefer_x11_for_webviews()` line, only when `!forced_x11`.

- [ ] **Step 4: Run the tests.** `cargo test -p sai-webview wayland_env` should PASS.

- [ ] **Step 5: Check on headless weston.** Run `weston --backend=headless --socket=sai-wl --scale=2 --fake-seat &`, then a tiny `eprintln!` debug of `GDK_SCALE` (remove it afterwards) under `WAYLAND_DISPLAY=sai-wl`. It should print `2`. With `--scale=1` it should print `1`.

- [ ] **Step 6: Commit** `crates/webview/Cargo.toml crates/webview/src/wayland_env.rs crates/webview/src/lib.rs crates/app/src/main.rs Cargo.lock` with the message "webview: pick GTK scale and renderer at startup on Wayland".

---

### Task 3: Offscreen input translation

**Files:**
- Create: `crates/webview/src/offscreen/mod.rs` (module root, only `pub mod input; pub(crate) mod gdk_events;` for now), `crates/webview/src/offscreen/input.rs`, `crates/webview/src/offscreen/gdk_events.rs`
- Modify: `crates/webview/src/lib.rs` (`#[cfg(target_os = "linux")] mod offscreen;`)

**Interfaces:**
- Produces, in `input.rs` (pure, unit-tested):
  - `pub fn local_point(bounds: Bounds<Pixels>, p: Point<Pixels>) -> Option<(f64, f64)>` returns None outside the bounds.
  - `pub fn button_number(b: MouseButton) -> u32` maps Left=1, Middle=2, Right=3, Navigate(Back)=8, Navigate(Forward)=9.
  - `pub enum PressKind { Single, Double, Triple }` and `pub fn press_kind(click_count: usize) -> PressKind`.
  - `pub fn gdk_state(m: &Modifiers, buttons: &[MouseButton]) -> u32`
  - `pub fn scroll_steps(d: &ScrollDelta) -> (f64, f64)`
  - `pub fn keyval_for(ks: &Keystroke) -> Option<u32>`
- Produces, in `gdk_events.rs` (unsafe FFI, wrapped safe, not unit-tested):
  - `pub fn send_button(win: &gdk::Window, x: f64, y: f64, button: u32, kind: PressKind, press: bool, state: u32)`
  - `pub fn send_motion(win: &gdk::Window, x: f64, y: f64, state: u32)`
  - `pub fn send_crossing(win: &gdk::Window, x: f64, y: f64, enter: bool)`
  - `pub fn send_scroll(win: &gdk::Window, x: f64, y: f64, dx: f64, dy: f64, state: u32)`
  - `pub fn send_focus(toplevel: &gdk::Window, focus_in: bool)`
  - `pub fn send_key(win: &gdk::Window, keyval: u32, state: u32, press: bool)`, which looks up the hardware keycode from `gdk::Keymap`.

- [ ] **Step 1: Write the failing tests** in `input.rs`:

```rust
#[test] fn local_point_offsets_and_rejects_outside() {
    let b = Bounds::new(point(px(10.), px(40.)), size(px(100.), px(50.)));
    assert_eq!(local_point(b, point(px(15.), px(45.))), Some((5., 5.)));
    assert_eq!(local_point(b, point(px(5.), px(45.))), None);
}
#[test] fn press_kinds() { assert!(matches!(press_kind(1), PressKind::Single)); assert!(matches!(press_kind(2), PressKind::Double)); assert!(matches!(press_kind(5), PressKind::Triple)); }
#[test] fn state_bits() {
    let m = Modifiers { control: true, shift: true, ..Default::default() };
    assert_eq!(gdk_state(&m, &[MouseButton::Left]), GDK_CONTROL_MASK | GDK_SHIFT_MASK | GDK_BUTTON1_MASK);
    assert_eq!(gdk_state(&Modifiers { alt: true, ..Default::default() }, &[]), GDK_MOD1_MASK);
}
#[test] fn scroll_lines_invert() { assert_eq!(scroll_steps(&ScrollDelta::Lines(point(0., -5.))), (0., 5.)); }
#[test] fn scroll_pixels_scaled() { assert_eq!(scroll_steps(&ScrollDelta::Pixels(point(px(0.), px(-80.)))), (0., 2.)); }
#[test] fn keyvals() {
    let k = |s: &str| keyval_for(&Keystroke::parse(s).unwrap());
    assert_eq!(k("a"), Some(0x061)); assert_eq!(k("shift-a"), Some(0x041));
    assert_eq!(k("enter"), Some(0xff0d)); assert_eq!(k("backspace"), Some(0xff08));
    assert_eq!(k("space"), Some(0x020)); assert_eq!(k("ctrl-b"), Some(0x062));
    assert_eq!(k("left"), Some(0xff51)); assert_eq!(k("f5"), Some(0xffc2));
    assert_eq!(k("escape"), Some(0xff1b)); assert_eq!(k("tab"), Some(0xff09));
}
```

Use the `gdk_sys::GDK_*_MASK` constants in the tests. The pixel scroll step is `PIXELS_PER_STEP = 40.0`, a constant in `input.rs`.

- [ ] **Step 2: Run them to make sure they fail.** Run `cargo test -p sai-webview offscreen::input`. Expected: compile error.

- [ ] **Step 3: Implement `input.rs`.**
  - `keyval_for`: use `key_char` if it's a single char, otherwise `key` if it's a single char (`shift-a` → `A`), mapped via `gdk_unicode_to_keyval`. Otherwise use a name table covering enter, backspace, tab, escape, arrows, home, end, delete, insert, pageup, pagedown, space and f1–f12, via `gdk_keyval_from_name`. Return None for unknown names.

- [ ] **Step 4: Implement `gdk_events.rs`.** Port the spike's builders (`~/scratch/osr-spike/src/bin/gpui.rs`, `button`/`motion`/`scroll`/`focus_in`/`key`): `send_event = 1`, a monotonic ms time, x/y also as x_root/y_root, and the seat pointer/keyboard device. Crossing uses `GDK_ENTER_NOTIFY`/`GDK_LEAVE_NOTIFY` with mode NORMAL. Every `unsafe` block gets a SAFETY comment.

- [ ] **Step 5: Run the tests.** `cargo test -p sai-webview offscreen::input` should PASS, and `cargo build` should be clean.

- [ ] **Step 6: Commit** `crates/webview/src/offscreen/ crates/webview/src/lib.rs` with the message "webview: GPUI→GDK input translation for offscreen panes".

---

### Task 4: Offscreen view in web panes (frames, mouse, scroll, cursor) + Wayland selftest

**Files:**
- Create: `crates/webview/src/offscreen/frame.rs`, `crates/webview/src/offscreen/view.rs`, `crates/app/src/web_selftest.rs` (`#[cfg(debug_assertions)]`, in the app crate so it can drive the `Shell`: close tabs, count tabs, read the active tab and sidebar state), `scripts/headless-wayland.sh`
- Modify: `crates/webview/src/offscreen/mod.rs`, `crates/webview/src/lib.rs` (State, `create`, `sync`, render, `can_embed`, `set_visible`, navigation helpers), `crates/app/src/main.rs` (`Mode::Web` + selftest)

**Interfaces:**
- Consumes: Task 3's `input` + `gdk_events`, and Task 2's `GDK_SCALE`.
- Produces:
  - `frame.rs`:
    - `pub fn pack_rows(data: &[u8], stride: usize, width_px: usize, height_px: usize) -> Vec<u8>`
    - `pub fn grab(win: &gtk::OffscreenWindow, logical: (i32, i32), scale: i32) -> Option<Arc<RenderImage>>` returns None when either size is < 1 or there's no surface.
  - `view.rs`:
    - `pub struct OffscreenView` with `pub fn new(content: &WebContent, nav_tx: async_channel::Sender<String>) -> Result<Self, String>`
    - `pub fn pump(&mut self) -> bool` (copies a frame if damaged and visible; true when there's a new frame) and `pub fn frame(&self) -> Option<Arc<RenderImage>>`
    - `pub fn set_bounds(&mut self, b: Bounds<Pixels>)`, `pub fn set_visible(&mut self, v: bool)`
    - `pub fn load_url(&self, url: &str)`, `pub fn eval(&self, js: &str)`, `pub fn reload(&self)`, `pub fn title(&self) -> Option<String>`, `pub fn cursor(&self) -> CursorStyle`
    - `pub fn mouse_down(&mut self, e: &MouseDownEvent)`, `pub fn mouse_up(&mut self, e: &MouseUpEvent)`, `pub fn mouse_move(&mut self, e: &MouseMoveEvent)`, `pub fn scroll(&mut self, e: &ScrollWheelEvent)`
    - `pub fn gtk_scale() -> i32` parses `GDK_SCALE`, defaulting to 1.
  - `lib.rs`:
    - `State::Offscreen { view: Box<OffscreenView> }` (Linux only)
    - `pub fn page_bounds(&self) -> Option<Bounds<Pixels>>`
    - `pub fn page_title(&self) -> Option<String>`
    - `pub fn page_eval(&self, js: &str)`
  - `web_selftest.rs`: `pub const PAGE: &str` and `pub fn run(shell: Entity<Shell>, window: AnyWindowHandle, cx: &mut App)`. It finds the web pane through the shell's active `Tab::Web`. Each check prints `selftest: <name> ok` or `selftest: <name> FAIL <detail>`. It ends with `selftest: done <passed>/<total>` and exits with code 1 if anything failed.

- [ ] **Step 1: Write the failing frame tests:**

```rust
#[test] fn pack_strips_stride_padding() {
    let data: Vec<u8> = (0..24).collect(); // 2 rows, stride 12, width 2px (8 bytes)
    assert_eq!(pack_rows(&data, 12, 2, 2), [0,1,2,3,4,5,6,7, 12,13,14,15,16,17,18,19]);
}
#[test] fn pack_tight_is_identity() { let d: Vec<u8> = (0..16).collect(); assert_eq!(pack_rows(&d, 8, 2, 2), d); }
#[test] fn zero_size_is_none() { /* gtk init skipped: call the size guard */ assert!(frame_size((0, 10), 2).is_none()); assert_eq!(frame_size((3, 2), 2), Some((6, 4))); }
```

Add the size guard `fn frame_size(logical: (i32, i32), scale: i32) -> Option<(i32, i32)>`, used by `grab`.

- [ ] **Step 2: Run them to make sure they fail.** Run `cargo test -p sai-webview offscreen::frame`. Expected: compile error.

- [ ] **Step 3: Implement `frame.rs`.** Paint the offscreen surface into an `ImageSurface` (`ARgb32`, device size, `set_device_scale(scale)`), then `with_data` → `pack_rows` → `image::Frame::new(RgbaImage::from_raw(..))` → `RenderImage::new(vec![frame])`. Cairo ARGB32 is BGRA in memory, which is GPUI's format, so no swap is needed.

- [ ] **Step 4: Implement `OffscreenView`.**
  - `new` calls `ensure_platform` (lib.rs), creates the `OffscreenWindow` + webkit2gtk `WebView`, then `show_all`, and loads the HTML or URL.
  - `damage-event` sets a dirty flag. `mouse-target-changed` stores link → `PointingHand`, editable → `IBeam`, otherwise `Arrow`. `load-changed`/`notify::uri` sends the URI on `nav_tx`, matching what wry's handler does today.
  - Mouse events map via `local_point` + `gdk_events`, sent to `webview.window()`.
  - `mouse_move` tracks inside/outside: entering sends `send_crossing(enter)`, leaving sends `send_crossing(leave)` once, then nothing until it comes back.
  - `set_bounds` resizes the offscreen window (`set_size_request` + `resize`) when the logical size changes.
  - `Drop` destroys the `OffscreenWindow`.

- [ ] **Step 5: Wire it into `WebPane`.**
  - In `create`, `RawWindowHandle::Wayland(_)` builds `OffscreenView::new`. An Err becomes today's `State::Unsupported(msg)` with the error appended.
  - The pane spawns a pump task (8 ms timer, `view.pump()` → `cx.notify()`). It stops when the entity is gone.
  - In render, the Offscreen variant does the following:
    - inserts a hitbox in the canvas prepaint
    - `set_cursor_style(view.cursor(), &hitbox)`
    - `paint_image(bounds, bounds, Corners::default(), frame, 0, false)`
    - adds `on_mouse_down/up` (all buttons), `on_mouse_move` and `on_scroll_wheel` listeners on the page div
  - `script`/`reload`/`navigate` dispatch on the variant. `set_visible` forwards to the view.
  - `can_embed()` returns true when `WAYLAND_DISPLAY` is set.
  - Update the module doc comment (lib.rs:1-9) to describe the offscreen path.

- [ ] **Step 6: Write the selftest and script.**
  - `PAGE` is the spike's `src/mock.html` plus a `<select id=sel>` with three options at a known position.
  - `run` waits for the first frame, then drives `window.dispatch_event` at `page_bounds()` offsets (as the spike's driver does) and reads results from `page_title()`. The page writes its state to `document.title`. The checks are:
    - `frame` — a frame exists, and its device size equals the bounds × `gtk_scale()`
    - `click` — two clicks give `n=2`
    - `hover` — `h=1`
    - `hover_clears_on_leave` — moving outside the bounds gives `:hover` off; the page records `mouseleave`
    - `cursor_link` — the cursor over the link is `PointingHand`
    - `scroll` — `y>0`
    - `resize_tiny` — resizing the window to 200×120 logical, then back, causes no panic and a frame afterwards
    - `close_while_animating` — dispatching `CloseTab` on the web tab leaves the app alive and rendering 500 ms later
  - `main.rs`: declare `#[cfg(debug_assertions)] mod web_selftest;`. In `Mode::Web`, if `SAI_RS_WEB_SELFTEST=1` (debug builds only), open `web_selftest::PAGE` and call `web_selftest::run`.
  - `scripts/headless-wayland.sh [scale]`:
    - starts `weston --backend=headless --renderer=pixman --socket=sai-rs-wl --width=2000 --height=1400 --scale=${1:-2} --fake-seat --idle-time=0 --debug`
    - waits for the socket
    - runs `target/debug/sai-rs web` with `WAYLAND_DISPLAY=sai-rs-wl GDK_BACKEND=wayland SAI_RS_WEB_SELFTEST=1 SAI_RS_SKIP_SIGNIN=1`, lavapipe `VK_ICD_FILENAMES`, `env -u DISPLAY -u APPIMAGE -u APPDIR -u ARGV0` and scratch XDG dirs
    - before exit, runs `weston-screenshooter` into `/tmp/sai-wl/`
    - kills only its own weston PID
    - exits with sai-rs's exit code
  - Header comment in the style of `scripts/headless.sh`.

- [ ] **Step 7: Run everything.** `cargo test -p sai-webview` should PASS. `scripts/headless-wayland.sh 2` (inside the distrobox) should end with `selftest: done 8/8` and exit 0. Look at the screenshot in `/tmp/sai-wl/`: the page should be sharp inside the tab.

- [ ] **Step 8: X11 regression.** Run `scripts/headless.sh start web`, then `shot /tmp/x11.png`. It should show the web demo embedded through wry, as before.

- [ ] **Step 9: Commit** the files above plus `Cargo.lock`, with the message "webview: offscreen WebKitGTK panes on native Wayland".

---

### Task 5: Keyboard, focus and app-vs-page keys

**Files:**
- Create: `crates/webview/src/offscreen/keys.rs`
- Modify: `crates/webview/src/offscreen/view.rs`, `crates/webview/src/lib.rs` (key context, focus handle, listeners, `EntityInputHandler`), `crates/app/src/actions.rs` (NoAction bindings), `crates/app/src/web_selftest.rs`

**Interfaces:**
- Consumes: Task 3's `keyval_for`, `send_key` and `send_focus`, and Task 4's `OffscreenView`.
- Produces:
  - `pub const CONTEXT: &str = "WebPane";` (re-exported from `sai_webview`)
  - `pub fn page_shortcut_blocks() -> &'static [&'static str]`
  - `pub fn app_keeps(ks: &Keystroke) -> bool`
  - `pub struct KeyGate` with `new(hold: Duration)`, `click(&mut self, now: Instant)`, `key(&mut self, k: Keystroke, now: Instant) -> Vec<Keystroke>` and `tick(&mut self, now: Instant) -> Vec<Keystroke>`. `HOLD = 100 ms`.
  - `OffscreenView::key_down(&mut self, e: &KeyDownEvent)`, `key_up(&mut self, e: &KeyUpEvent)`, `focus(&mut self, focused: bool)`, `commit_text(&mut self, text: &str)`.

- [ ] **Step 1: Write the failing tests** in `keys.rs`:

```rust
fn ks(s: &str) -> Keystroke { Keystroke::parse(s).unwrap() }
#[test] fn app_keeps_list() {
    for k in ["ctrl-tab", "ctrl-shift-tab", "ctrl-pageup", "ctrl-pagedown", "f1", "ctrl-shift-p",
              "ctrl-shift-e", "ctrl-w", "ctrl-l", "ctrl-q", "ctrl-alt-]"] { assert!(app_keeps(&ks(k)), "{k}"); }
    for k in ["ctrl-a", "ctrl-b", "ctrl-e", "ctrl-j", "ctrl-n", "ctrl-o", "ctrl-p", "ctrl-,", "a", "enter", "escape"] {
        assert!(!app_keeps(&ks(k)), "{k}");
    }
}
#[test] fn blocks_match_spec() {
    assert_eq!(page_shortcut_blocks(), ["ctrl-a","ctrl-b","ctrl-e","ctrl-j","ctrl-n","ctrl-o","ctrl-p","ctrl-,"]);
}
#[test] fn gate_holds_keys_after_click() {
    let t0 = Instant::now(); let mut g = KeyGate::new(Duration::from_millis(100));
    g.click(t0);
    assert!(g.key(ks("h"), t0 + Duration::from_millis(1)).is_empty());
    assert!(g.tick(t0 + Duration::from_millis(50)).is_empty());
    assert_eq!(g.tick(t0 + Duration::from_millis(101)), vec![ks("h")]);
}
#[test] fn gate_passes_keys_when_idle() {
    let t0 = Instant::now(); let mut g = KeyGate::new(Duration::from_millis(100));
    assert_eq!(g.key(ks("x"), t0), vec![ks("x")]);
}
#[test] fn gate_keeps_order() {
    let t0 = Instant::now(); let mut g = KeyGate::new(Duration::from_millis(100));
    g.click(t0); g.key(ks("a"), t0); g.key(ks("b"), t0);
    assert_eq!(g.key(ks("c"), t0 + Duration::from_millis(150)), vec![ks("a"), ks("b"), ks("c")]);
}
```

On Linux, `app_keeps` means: secondary-shift-*, secondary-alt-*, f1, tab switching (ctrl-tab, ctrl-shift-tab, ctrl-pageup, ctrl-pagedown), ctrl-w, ctrl-l and ctrl-q.

- [ ] **Step 2: Run them to make sure they fail.** Run `cargo test -p sai-webview offscreen::keys`. Expected: compile error.

- [ ] **Step 3: Implement `keys.rs`.**

- [ ] **Step 4: Wire the keys.**
  - The Offscreen page div gets `.key_context(CONTEXT)` and `.track_focus(&focus)`.
  - Mouse-down focuses it and calls `view.focus(true)`, which runs `KeyGate::click`. `cx.on_blur` → `view.focus(false)`.
  - `on_key_down`: if `!app_keeps`, pass the key through `KeyGate` → `send_key`, and `cx.stop_propagation()`. Otherwise do nothing, so the app binding runs. If GPUI runs actions before key listeners, the NoAction bindings below are what keep page keys away from Workspace actions.
  - `on_key_up` forwards releases for keys that were forwarded.
  - The pump task calls `gate.tick(now)` each tick.
  - Register an `EntityInputHandler` for the focused page. Committed text (`replace_text_in_range`) goes to `view.commit_text`, which sends each char as a press/release pair via `send_key(gdk_unicode_to_keyval(c))`. Use it only for text that didn't already arrive as a `KeyDown` with a `key_char` (IME/compose), to avoid double input. Preedit is out of scope.
  - In `actions.rs`: on non-macOS, push `(k, NoAction, Some(sai_webview::CONTEXT))` for every `page_shortcut_blocks()` entry, next to the terminal block at :163.

- [ ] **Step 5: Add selftest checks.**
  - `typed` — click the input, type `hello`, `space`, `w`, `x`, `backspace`, `a`, `y` with no wait after the click. Expect `v=hello way`. This proves `KeyGate` works.
  - `app_keys_vs_page_keys` — with the page focused, `ctrl-b` must reach the page: the mock records `keydown` ctrl+b in the title, and the sidebar state is unchanged. Then `ctrl-tab` must change the shell's active tab: open a second tab first, and assert via the title the window reports or by checking the tab is no longer active.
  - `focus_isolation` — focus the chat composer (`FocusChat`, ctrl-l) and type `zz`. The page title must not change.

- [ ] **Step 6: Run everything.** `cargo test -p sai-webview` should PASS. `scripts/headless-wayland.sh 2` should report `selftest: done 11/11`.

- [ ] **Step 7: Commit** `crates/webview/src/offscreen/keys.rs crates/webview/src/offscreen/view.rs crates/webview/src/lib.rs crates/app/src/web_selftest.rs crates/app/src/actions.rs` with the message "webview: keyboard and focus for offscreen panes".

---

### Task 6: Popups and secondary windows

**Files:**
- Create: `crates/webview/src/offscreen/popup.rs` (GPUI option menu)
- Modify: `crates/webview/src/offscreen/view.rs`, `crates/webview/src/lib.rs` (`WebPaneEvent`, `EventEmitter`), `crates/app/src/shell.rs` (subscribe in `open_web`), `crates/app/src/web_selftest.rs`

**Interfaces:**
- Consumes: Task 4/5's `OffscreenView`, `CONTEXT` and the focus handle.
- Produces:
  - `pub enum WebPaneEvent { OpenUrl(String) }` and `impl EventEmitter<WebPaneEvent> for WebPane`
  - `pub struct OptionMenuState { items: Vec<(String, bool /*enabled*/)>, selected: Option<usize>, anchor: Bounds<Pixels> }`
  - `pub fn menu_key(state: &OptionMenuState, highlighted: usize, key: &str) -> MenuAction` with `pub enum MenuAction { Move(usize), Choose(usize), Close, None }`

- [ ] **Step 1: Find out what WebKit does.** Add a selftest check `select_native`: click `#sel`, wait 300 ms, send `down` and `enter`, and check the title for `sel=<second option>`. Run `scripts/headless-wayland.sh 2` and take a weston screenshot while it's open. Write the result in the commit message of Step 6. If it passes and the popup sits correctly over the select in the screenshot, skip Steps 2–3, keep `select_native` as the regression check, and go to Step 4.

- [ ] **Step 2: Write failing tests for `menu_key`** in `popup.rs`:

```rust
fn st() -> OptionMenuState { OptionMenuState { items: vec![("a".into(), true), ("b".into(), false), ("c".into(), true)], selected: Some(0), anchor: Bounds::default() } }
#[test] fn down_skips_disabled() { assert_eq!(menu_key(&st(), 0, "down"), MenuAction::Move(2)); }
#[test] fn up_stops_at_top() { assert_eq!(menu_key(&st(), 0, "up"), MenuAction::Move(0)); }
#[test] fn enter_chooses() { assert_eq!(menu_key(&st(), 2, "enter"), MenuAction::Choose(2)); }
#[test] fn escape_closes() { assert_eq!(menu_key(&st(), 0, "escape"), MenuAction::Close); }
```

- [ ] **Step 3: Implement the GPUI option menu.**
  - Connect `show-option-menu`. Build an `OptionMenuState` from the `OptionMenu` items with the anchor rect (page → window coordinates), keep the `OptionMenu`, and return `true`.
  - `WebPane` draws the list absolutely positioned under the anchor, flipping above it if there's no room, in the app style (hairline border, mono, inverted highlight).
  - A click calls `activate_item(i)` and closes. Keys go through `menu_key` while the menu is open. Clicking outside, or WebKit's `close` signal, closes it.
  - Rename the selftest check to `select_menu` and assert the same title change.

- [ ] **Step 4: Handle the other popups.**
  - `context-menu` → return `true` to suppress it (v1).
  - `create` → emit `WebPaneEvent::OpenUrl(uri)` from the navigation action's request URI and return `None`. Shell subscribes in `open_web` and calls `open_web(WebContent::Url(uri), host, ..)`.
  - `run-file-chooser` → `request.cancel()` and return `true` (v1).
  - `script-dialog`:
    - alert/confirm → `window.prompt` with OK, or OK/Cancel for confirm, using the dialog's async close API. Ref the dialog, then `confirm_set_confirmed` and `close` when answered.
    - prompt and before-unload → dismiss with the default.
  - Add the selftest checks:
    - `blank_link_opens_tab` — clicking an `<a target=_blank href="https://example.invalid/">` raises the shell's tab count by 1
    - `context_menu_suppressed` — a right-click causes no panic and the page still responds to a later click

- [ ] **Step 5: Run everything.** `cargo test -p sai-webview` should PASS. `scripts/headless-wayland.sh 2` should report all checks passing.

- [ ] **Step 6: Commit** the touched files with the message "webview: dropdowns, new windows and dialogs in offscreen panes". The body records what Step 1 found.

---

### Task 7: Scale mismatch hint, leak check, hand check

**Files:**
- Modify: `crates/webview/src/lib.rs` (hint), `crates/app/src/web_selftest.rs` (leak check)

**Interfaces:**
- Consumes: Task 4's `gtk_scale()`.
- Produces: `fn needs_restart_for_scale(window_scale: f32, gtk_scale: i32) -> bool`.

- [ ] **Step 1: Write the failing test:**

```rust
#[test] fn scale_hint() {
    assert!(!needs_restart_for_scale(1.0, 1)); assert!(!needs_restart_for_scale(1.5, 2));
    assert!(needs_restart_for_scale(2.0, 1)); assert!(needs_restart_for_scale(1.25, 1));
}
```

- [ ] **Step 2: Run it to make sure it fails, then implement.** Return true when `window_scale > gtk_scale as f32 + 0.01`. In the Offscreen render, when it's true, show a muted mono line in the pane's bottom-right: `RESTART FOR SHARP RENDERING`.

- [ ] **Step 3: Add the leak check.** Add selftest `leak`: keep the animated page visible for 30 s, sample RSS from `/proc/self/statm` at 5 s and 30 s, and fail if it grew more than 20 MB. Run `scripts/headless-wayland.sh 2` to get all checks passing. Then run `scripts/headless-wayland.sh 1` for all checks passing at scale 1.

- [ ] **Step 4: Commit** with the message "webview: scale hint and leak check for offscreen panes".

- [ ] **Step 5: Hand check (the user, on their KDE/NVIDIA desktop).** Build a release: `cargo build --release` in the distrobox. Ask the user to run `target/release/sai-rs` on their normal Wayland session (no `SAI_RS_X11`), have an agent `render_html` a real mock, and check:
  - clicking, typing and scrolling
  - a `<select>`
  - copy from the page → paste into the editor, and the reverse
  - ctrl-b in a page text field versus ctrl-tab switching tabs
  - an image tab

  If copy/paste fails, add the clipboard bridge from the spec: on ctrl-c/ctrl-x/ctrl-v in a focused page, run `execute_editing_command` plus GPUI's clipboard. That's a follow-up commit with a selftest that copies through `page_eval("document.execCommand('copy')")` where possible.

- [ ] **Step 6: Trim build outputs.** Run `nice -n 19 python3 -I ~/.claude/scripts/cargo-trim.py ~/Documents/GitHub/sai-rs`.
