# Web panes and images on native Wayland — design

## Intent
Rendering mocks is a big part of the user's sai workflow: an agent calls
`render_html` and they look at the result and click around in it. On native
Wayland, sai-rs can't embed web panes today. Every HTML preview, Mermaid
diagram, web page and image tab opens a placeholder offering "open in
browser". The only workaround is running the whole app under XWayland
(`webview.backend = "x11"`), which isn't a Wayland answer. The user wants
both static agent output and live, interactive pages inside sai-rs tabs on
native Wayland.

## Goals
- On native Wayland, web panes show the page inside the tab and are fully
  interactive. That covers `render_html`, `render_mermaid`, `open_url`, chat
  "Preview" blocks and browser tabs. Interactive means clicks, double-clicks,
  hover, scroll, typing, text selection, links, the right cursor shapes,
  `<select>` dropdowns and other popups, and copy/paste.
- Image tabs (`ChatViewEvent::OpenImage`) are drawn natively by GPUI on every
  platform, with no webview.
- Pages stay sharp on HiDPI screens.
- X11, macOS and Windows keep today's native-child embedding unchanged.
- The pane's own UI stays as it is: the address bar, back/forward/reload and
  "open in browser".

## Non-goals
- Replacing wry on other platforms.
- Our own HTML/CSS engine. We looked at it and rejected it: agent mocks need
  JavaScript (Mermaid, charts), and an engine would become most of the app.
- DevTools or an inspector in the offscreen pane.
- Smooth playback of heavy video or WebGL content. It should work, but a
  lower frame rate there is acceptable.

## Anti-goals
- A crash or hang in the page taking down the editor. WebKit's page process
  already runs separately; the in-process GTK side must not panic or block
  GPUI's loop.
- Memory that grows while an animated page sits open (frames must be freed).
- Input landing in the wrong place: keys typed into the editor or chat
  reaching the page, or the reverse.
- A blurry page on HiDPI.
- Popups (dropdowns, context menus, file pickers) opening as stray windows
  in odd places, or silently doing nothing.

## Constraints
- Target setup: the user's machine, KDE Plasma on Wayland with an NVIDIA
  GPU. Offscreen panes use WebKit's shared-memory renderer
  (`WEBKIT_DISABLE_DMABUF_RENDERER=1`, set before GTK starts on Wayland)
  from the start, since frames are copied on the CPU anyway and the DMA-BUF
  path already failed under XWayland. (Our call.)
- WebKitGTK 4.1 / GTK 3 only. It's already a dependency, through wry and the
  `gtk = "0.19"` crate. No new system libraries: WPE WebKit isn't packaged in
  Fedora 44 at all.
- GTK runs on GPUI's main thread and is pumped from GPUI's loop, as
  `ensure_platform` already does (8 ms timer, `main_iteration_do`).
- GTK's scale comes from `GDK_SCALE`, which must be set before `gtk::init`,
  is a whole number, and applies to the whole process.
- Builds happen in the `fedora44-build` distrobox. GUI tests run headless:
  the existing Xvfb script for X11, and headless weston (now installed in the
  distrobox, `--fake-seat --renderer=pixman --scale=N --debug`, screenshots
  via `weston-screenshooter`) for Wayland. Never on the user's desktop.

## Approaches
- **Offscreen WebKitGTK (picked).** Each page lives in a hidden
  `GtkOffscreenWindow`. Its frames are copied into GPUI images, and GPUI input
  is turned into GDK events sent to the page. It needs no new dependency and
  uses the same engine as the X11 path. Two spikes proved it on headless
  native Wayland (below).
- Servo rendered offscreen. Pure Rust and the same on every platform, but a
  very large dependency, slow builds and a much bigger binary, and weaker
  rendering of real-world pages. Rejected for "small and fast".
- A separate native WebKitGTK window next to sai-rs. Simple and fully
  interactive, but Wayland won't let us place or dock it. Kept only as the
  fallback if offscreen rendering had failed.
- WPE WebKit offscreen. The textbook route, but not packaged on Fedora, so
  we'd have to build and ship WebKit ourselves. Rejected.

## What the spikes proved (`~/scratch/osr-spike`, throwaway)
Run on headless weston, with `GdkWaylandDisplay` confirmed:
- Spike 1 (GTK only): frames come out of the offscreen window at 800×600,
  and grabbing one takes about 2 ms. Synthesized button, motion, key, focus
  and smooth-scroll events all reach the page. A CSS animation drives
  `damage-event` at about 60/s.
- Spike 2 (inside a GPUI window, scale 2): frames reach GPUI through
  `RenderImage` + `window.paint_image` at 1800×1200 for a 900×600 area, and
  text is sharp. GPUI `MouseDown/Up/Move`, `Scroll` and `KeyDown` events,
  mapped to element-local coordinates, drive the page correctly. WebKit's
  `mouse-target-changed` gives link/editable hits for GPUI cursor styles.
  Animation ran at about 49 fps on lavapipe, and copying a 1800×1200 frame
  takes about 3.4 ms. RSS stayed flat over 20 s, because GPUI evicts dropped
  `Arc<RenderImage>`s. GTK and GPUI shared the process on Wayland with no
  trouble.
- Found: a key sent 0 ms after a click was lost (the click hadn't reached the
  page process yet). With a 150 ms gap, nothing was lost.
- Not tested: popups (`<select>`, context menu, file chooser, `window.open`),
  IME, clipboard, drag and drop, monitor/scale changes, many panes at once.

## Design

### When the offscreen path is used
`sai-webview` picks a backend per pane when it creates it:
- The window handle is X11, Win32 or AppKit → today's wry child, unchanged.
- The window handle is Wayland → the new offscreen backend. This replaces
  today's `State::Unsupported` for Wayland. The `webview.backend = "x11"`
  setting and `SAI_RS_X11=1` keep working as an escape hatch.
- If offscreen setup fails (GTK init error, etc.) → the existing "open in
  browser" fallback, with the error text.

`can_embed()` returns true on Wayland once this ships, so tool results stop
telling agents the content went to the browser.

### Structure
A new module in `crates/webview` (for example `offscreen.rs`, Linux only)
owns:
- the `gtk::OffscreenWindow` and the webkit2gtk `WebView`. We use the
  `webkit2gtk` crate directly here, since wry can't create offscreen views.
- the frame pump: a `damage-event` handler sets a dirty flag, and the
  existing GTK pump tick copies the surface into a new `Arc<RenderImage>`
  when dirty and calls `cx.notify()`.
- input translation from GPUI events to GDK events (the spike's FFI
  helpers, cleaned up and wrapped in safe functions).
- the cursor shape from `mouse-target-changed`.

`WebPane`'s `State` gains a variant for the offscreen view. The pane's
address bar, navigation, reload, `script()` (`evaluate_javascript`) and the
navigation listener (`load-changed` / `uri` notify) work the same way on both
backends. The rest of the app doesn't care which backend a pane uses.

### Frames
- Copy the offscreen cairo surface into an `ARgb32` image surface at device
  size. On little-endian, cairo ARGB32 is BGRA in memory, which is GPUI's
  `RenderImage` format, so no channel swap is needed. Wrap it in
  `image::Frame` → `RenderImage`, and paint it into the canvas bounds with
  `window.paint_image`. Keep only the latest frame, so dropped frames get
  evicted by GPUI.
- Only copy when the page reported damage, and at most once per pump tick.
- Hidden panes (`set_visible(false)`, an inactive tab or an overlay) stop
  copying frames. The page keeps running.
- Later optimisation, not needed for v1: copy only the damaged region into a
  reused buffer.

### Size and scale
- The offscreen window is resized to the canvas bounds in logical pixels
  whenever they change.
- `GDK_SCALE` must be set before any other thread starts, since changing
  the environment later is unsound (`set_var` is `unsafe` in Rust 2024, and
  GPUI's threads read the environment). So at the very top of `main`, on
  Wayland only, a quick Wayland query reads the scale of every screen and
  sets `GDK_SCALE` to the highest one rounded up, falling back to 2 if the
  query fails. GTK itself still starts lazily, at the first offscreen pane.
  (Our call; the reviewer raised the threading issue.)
- If a window later reports a scale above the GTK scale (moved to a denser
  monitor), the frame is drawn stretched. Accepted for v1: the pane shows a
  small "restart for sharp rendering" hint. Re-rendering at a new scale is
  later work.

### Input
- Mouse: down/up (including double/triple via `click_count`), move with the
  pressed-button state, and enter/leave as GDK crossing events so `:hover`
  clears when the pointer leaves the pane. Coordinates are relative to the
  canvas bounds. Right-click is forwarded.
- Scroll: GPUI `ScrollDelta::Lines` → smooth deltas. `Pixels` → smooth
  deltas divided by the scroll step. The exact factor is tuned by hand to
  feel like the X11 path.
- Keyboard: while the pane is focused, `KeyDown`/`KeyUp` become GDK key
  events. The keyval comes from `key_char`/`key`, or from a name table for
  named keys, with modifier state and a hardware keycode from the GDK
  keymap.
- Which keys the page gets (decided by the user: "like the terminal"). The
  focused pane has its own key context (for example `WebPane`) that binds
  `NoAction` for the app shortcuts pages need: ctrl-a, ctrl-b, ctrl-e,
  ctrl-j, ctrl-n, ctrl-o, ctrl-p, ctrl-, and the rest of the plain
  `secondary-<letter>` Workspace bindings, the same way
  `crates/app/src/actions.rs` does for the terminal. These still go to the
  app: tab switching (ctrl-tab, ctrl-shift-tab, ctrl-pageup/pagedown), the
  command palette (F1, ctrl-shift-p), the `secondary-shift-*` panel
  shortcuts, ctrl-w (close tab), ctrl-l (back to chat, the keyboard way out
  of a page), and quit. Keys not bound by the app go to the page. This only
  applies to the offscreen path, since on X11 the native view takes every
  key. Only Linux needs it, since macOS uses cmd for app shortcuts.
- Focus: clicking the pane focuses it in GPUI and sends a GDK focus-in to the
  offscreen window. Losing GPUI focus sends focus-out.
- Ordering: key events that arrive while a click is still in flight are
  queued and sent once WebKit has processed the click, so a fast click and
  type doesn't lose the first key. How to detect "processed" is left to the
  builder: a short delay, or a round-trip through `evaluate_javascript`, are
  both fine.
- Text input / IME: route GPUI's text input (the `EntityInputHandler` path)
  for composed text so dead keys and IME commit strings reach the page. If
  it's awkward, plain key events are acceptable for v1 and IME is a
  follow-up.

### Popups and other windows (first thing to prove)
Nothing has been tested here, and mocks use dropdowns, so building starts
with a check of how WebKitGTK handles these in an offscreen window:
- `<select>`: WebKitGTK shows a GTK popup menu. If it shows up somewhere
  usable, fine. Otherwise, handle WebKit's `show-option-menu` signal and draw
  the menu ourselves in GPUI at the right spot, then send the choice back
  through the option menu API.
- Context menu: handle `context-menu`. Either draw a small GPUI menu with
  the common items (back, reload, copy, open link in browser) or suppress
  it. Suppressing is acceptable for v1.
- `window.open` / `target=_blank`: handle `create` and open the URL in a new
  sai-rs web tab, or in the browser if that's simpler.
- File chooser (`run-file-chooser`): use the portal file picker GPUI already
  uses, or cancel the request. Either is acceptable for v1.
- JS `alert/confirm/prompt` (`script-dialog`): show them with the app's own
  prompt dialog (`crates/app/src/prompt.rs`), or auto-dismiss.

### Clipboard
Copy/cut/paste inside the page go through GTK's clipboard on its own Wayland
connection. That should just work on a real compositor. Check that copying
from the page and pasting into the editor works, and the reverse. If it
doesn't, bridge it by running the edit commands (`WebView::execute_editing_command`)
on Ctrl+C/V and using GPUI's clipboard.

### Native image tabs
- `ChatViewEvent::OpenImage` opens a new native image tab instead of
  `image_page()` HTML. It's a simple GPUI view: the image centred, scaled
  down to fit and never up, on the theme background, with the file name as
  the tab title.
- Local paths load from disk. http(s) URLs use GPUI's `img()` with the app's
  HTTP client, as markdown images already do (`sai_ui::markdown::image_source`).
- It applies on every platform. `image_page()` is removed once nothing uses
  it.
- Out of scope for now: zoom/pan controls, animated GIF playback beyond
  whatever GPUI's `img()` does by itself.

### Testing
- Unit tests for the pure parts: key → keyval mapping, modifier mapping,
  scroll delta conversion, coordinate mapping, URL handling.
- Headless Wayland integration check (a script like the spike's `run2.sh`):
  open a `render_html` mock in a real sai-rs window on weston at scale 2,
  drive clicks, typing, scrolling and a `<select>`, and read back page state
  through the page title or `evaluate_javascript`. Save a weston screenshot
  for visual review.
- Leak check: an animated page open for about 30 s with flat RSS.
- Regression: an X11 run through `scripts/headless.sh` still uses the wry
  child path.
- Done means: the automated checks above pass, and the user checks it by
  hand on their KDE/NVIDIA desktop with a real mock at their normal scale.
  That covers clicking, typing, a `<select>`, copy/paste between the page
  and the editor in both directions, and app shortcuts versus page keys.
  Clipboard and popup placement can only really be judged there.

## Left to the builder
- Module layout inside `crates/webview` and how much of the backend
  choice sits behind a trait or an enum.
- The exact pump/copy scheduling and the scroll step factor.
- How keys are held back after a click (above).
- Which popup fallbacks to build versus suppress, within the v1 limits above.
- Whether the image tab lives in `sai-webview`, `sai-ui` or the app crate.
