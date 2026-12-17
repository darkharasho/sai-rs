//! Debug-only selftest for web panes (`SAI_RS_WEB_SELFTEST=1 sai-rs web`).
//!
//! Drives real GPUI input through `Window::dispatch_event` at offsets inside
//! the active web tab's page and reads the results back from the page's
//! `document.title`, where `PAGE` writes its state. Each check prints
//! `selftest: <name> ok` or `selftest: <name> FAIL <detail>`; the run ends
//! with `selftest: done <passed>/<total>` and exits 1 if anything failed.
//! Run it headless with `scripts/headless-wayland.sh`. If
//! `SAI_RS_SELFTEST_SHOT` is set, it runs that shell command once mid-run,
//! while the page is showing (the script takes a screenshot with it).
use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, AppContext, AsyncApp, Bounds, ClipboardItem, CursorStyle, Entity,
    Focusable, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent, point,
    px, size,
};
use sai_webview::{TestClipboard, WebContent, WebPane};

use crate::{
    actions::{CloseTab, PrevTab},
    shell::Shell,
};

/// The test page (the Wayland spike's mock page, laid out to fit a ~500 px
/// wide pane, plus a select). Positions are CSS pixels from the top-left.
/// Title: `n` clicks, `h` hovered once, `l` mouseleave seen, `m` `#hov`
/// matches `:hover`, `v` the input's value, `y` scroll offset, `sel` the
/// select's value, `k` the last ctrl key pressed (`ctrl+b`), `d` how many
/// keys the page sees held (keydown without keyup). `#anim` spins forever
/// and is fixed in place, so the page keeps painting after it's scrolled
/// (the leak check needs frames).
pub const PAGE: &str = r##"<!doctype html><html><head><style>
body{font:16px sans-serif;margin:20px;background:#fff}
#btn{position:absolute;left:40px;top:60px;width:160px;height:50px;background:#c8943e;border:0;font-size:18px}
#hov{position:absolute;left:260px;top:60px;width:160px;height:50px;background:#ddd}
#hov:hover{background:#2a7}
#inp{position:absolute;left:40px;top:160px;width:300px;height:36px;font-size:18px}
#sel{position:absolute;left:40px;top:220px;width:160px;height:30px;font-size:16px}
#tall{position:absolute;top:0;left:0;height:3000px;width:1px}
#anim{position:fixed;left:260px;top:220px;width:50px;height:50px;background:#36c;animation:spin 1s linear infinite}
@keyframes spin{to{transform:rotate(360deg)}}
</style></head><body>
<div id=tall></div>
<button id=btn onclick="n++;upd()">clicks: 0</button>
<div id=hov onmouseenter="h=1;upd()" onmouseleave="l=1;upd()">hover me</div>
<input id=inp oninput="upd()" placeholder="type here">
<select id=sel onchange="upd()"><option>one</option><option>two</option><option>three</option></select>
<div id=anim></div><a id=lnk href="#x" style="position:absolute;left:450px;top:75px">a link</a>
<a id=blank target=_blank href="https://example.invalid/" style="position:absolute;left:450px;top:170px">new tab</a>
<script>let n=0,h=0,l=0,k='';const held=new Set();function upd(){btn.textContent='clicks: '+n;
document.title=`n=${n};h=${h};l=${l};m=${hov.matches(':hover')?1:0};v=${inp.value};y=${scrollY};sel=${sel.value};k=${k};d=${held.size}`}
addEventListener('keydown',e=>{held.add(e.key.toLowerCase());if(e.ctrlKey)k='ctrl+'+e.key;upd()},true);
addEventListener('keyup',e=>{held.delete(e.key.toLowerCase());upd()},true);
addEventListener('scroll',upd);upd();</script></body></html>"##;

// Page offsets (CSS px) of the targets above.
const BUTTON: (f32, f32) = (120., 85.);
const HOVER: (f32, f32) = (330., 85.);
const LINK: (f32, f32) = (465., 84.);
const INPUT: (f32, f32) = (190., 178.);
const SELECT: (f32, f32) = (120., 235.);
const BLANK: (f32, f32) = (470., 179.);

/// The leak check's limits over its 25 s window: the animation must have
/// produced at least this many frames, and RSS may grow at most this much.
const LEAK_MIN_FRAMES: u64 = 500;
const LEAK_MAX_GROWTH_MB: f64 = 5.;

struct Run {
    shell: Entity<Shell>,
    window: AnyWindowHandle,
    passed: usize,
    total: usize,
}

impl Run {
    fn check(&mut self, name: &str, result: Result<(), String>) {
        self.total += 1;
        match result {
            Ok(()) => {
                self.passed += 1;
                println!("selftest: {name} ok");
            }
            Err(detail) => println!("selftest: {name} FAIL {detail}"),
        }
    }

    fn pane(&self, cx: &mut AsyncApp) -> Option<Entity<WebPane>> {
        cx.update(|cx| self.shell.read(cx).active_web())
    }

    fn read<T>(&self, cx: &mut AsyncApp, f: impl FnOnce(&WebPane) -> Option<T>) -> Option<T> {
        let pane = self.pane(cx)?;
        cx.update(|cx| f(pane.read(cx)))
    }

    fn bounds(&self, cx: &mut AsyncApp) -> Option<Bounds<Pixels>> {
        self.read(cx, |p| p.page_bounds())
    }

    fn title(&self, cx: &mut AsyncApp) -> String {
        self.read(cx, |p| p.page_title()).unwrap_or_default()
    }

    fn send(&self, cx: &mut AsyncApp, e: PlatformInput) {
        let _ = cx.update_window(self.window, |_, w, cx| {
            w.dispatch_event(e, cx);
        });
    }

    /// Window coordinates of a page offset.
    fn at(&self, cx: &mut AsyncApp, (x, y): (f32, f32)) -> Option<Point<Pixels>> {
        let b = self.bounds(cx)?;
        Some(point(b.origin.x + px(x), b.origin.y + px(y)))
    }

    fn move_to(&self, cx: &mut AsyncApp, p: Point<Pixels>) {
        self.send(
            cx,
            PlatformInput::MouseMove(MouseMoveEvent {
                position: p,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
        );
    }

    fn click(&self, cx: &mut AsyncApp, p: Point<Pixels>, click_count: usize) {
        self.click_with(cx, p, MouseButton::Left, click_count);
    }

    fn click_with(
        &self,
        cx: &mut AsyncApp,
        p: Point<Pixels>,
        button: MouseButton,
        click_count: usize,
    ) {
        let modifiers = Modifiers::default();
        self.move_to(cx, p);
        self.send(
            cx,
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position: p,
                modifiers,
                click_count,
                first_mouse: false,
            }),
        );
        self.send(
            cx,
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position: p,
                modifiers,
                click_count,
            }),
        );
    }
}

impl Run {
    /// Press and release `keys` (GPUI keystroke syntax, e.g. "ctrl-b").
    fn key(&self, cx: &mut AsyncApp, keys: &'static str) {
        let Ok(mut keystroke) = Keystroke::parse(keys) else {
            return;
        };
        // What the platform reports for printable keys.
        if !keystroke.modifiers.modified() {
            keystroke.key_char = match keystroke.key.as_str() {
                "space" => Some(" ".into()),
                k if k.chars().count() == 1 => Some(k.into()),
                _ => None,
            };
        }
        self.send(
            cx,
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }),
        );
        self.send(cx, PlatformInput::KeyUp(KeyUpEvent { keystroke }));
    }

    fn dispatch(&self, cx: &mut AsyncApp, action: &dyn gpui::Action) {
        let focus = cx.update(|cx| self.shell.read(cx).focus_handle(cx));
        let _ = cx.update_window(self.window, |_, w, cx| {
            focus.dispatch_action(action, w, cx);
        });
    }

    /// Run the runner's screenshot command (`SAI_RS_SELFTEST_SHOT`), naming
    /// the file `name` (see scripts/headless-wayland.sh).
    fn shot(&self, name: &str) {
        if let Some(cmd) = std::env::var_os("SAI_RS_SELFTEST_SHOT") {
            let _ = std::process::Command::new("sh")
                .arg("-c")
                .arg(cmd)
                .env("SAI_RS_SHOT_NAME", name)
                .status();
        }
    }

    /// The frame fits the page rect: paint size × GTK scale and, when the
    /// window's scale is GTK's, exactly the device pixels it's drawn on (no
    /// resampling).
    fn frame_fits(&self, cx: &mut AsyncApp, gtk_scale: i32) -> Result<(), String> {
        let paint = self.read(cx, |p| p.page_paint_bounds());
        let frame = self.read(cx, |p| p.page_frame_size());
        let window_scale = cx
            .update_window(self.window, |_, w, _| w.scale_factor())
            .unwrap_or(0.);
        let (Some(paint), Some((w, h))) = (paint, frame) else {
            return Err(format!("paint {paint:?} frame {frame:?}"));
        };
        let want = (
            (f32::from(paint.size.width).round() as i32 * gtk_scale) as u32,
            (f32::from(paint.size.height).round() as i32 * gtk_scale) as u32,
        );
        if (w, h) != want {
            return Err(format!(
                "frame {w}x{h}, want {}x{} ({paint:?})",
                want.0, want.1
            ));
        }
        if (window_scale - gtk_scale as f32).abs() < 0.01 {
            let (l, t, r, b) = sai_webview::snap_to_device(paint, window_scale);
            if ((r - l) as u32, (b - t) as u32) != (w, h) {
                return Err(format!(
                    "frame {w}x{h} drawn over {}x{} device px",
                    r - l,
                    b - t
                ));
            }
        }
        Ok(())
    }

    fn eval(&self, cx: &mut AsyncApp, js: &str) {
        if let Some(p) = self.pane(cx) {
            cx.update(|cx| p.read(cx).page_eval(js));
        }
    }

    fn page_focused(&self, cx: &mut AsyncApp) -> bool {
        let Some(pane) = self.pane(cx) else {
            return false;
        };
        cx.update_window(self.window, |_, w, cx| pane.read(cx).page_focused(w))
            .unwrap_or(false)
    }
}

/// Use the platform clipboard if it works here, else the webview's test
/// clipboard (headless weston gives synthesized input no serial, so GPUI
/// can't own the Wayland selection). Returns which one is used.
fn pick_clipboard(cx: &mut AsyncApp) -> &'static str {
    let probe = format!("sai-rs selftest {}", std::process::id());
    let works = cx.update(|cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(probe.clone()));
        cx.read_from_clipboard().and_then(|c| c.text()) == Some(probe)
    });
    if works {
        "platform"
    } else {
        cx.update(|cx| cx.set_global(TestClipboard::default()));
        "test (platform clipboard unavailable)"
    }
}

fn clip_read(cx: &mut AsyncApp) -> Option<String> {
    cx.update(|cx| match cx.try_global::<TestClipboard>() {
        Some(c) => c.0.clone(),
        None => cx.read_from_clipboard().and_then(|c| c.text()),
    })
}

fn clip_write(cx: &mut AsyncApp, text: &str) {
    cx.update(|cx| match cx.try_global::<TestClipboard>() {
        Some(_) => cx.global_mut::<TestClipboard>().0 = Some(text.into()),
        None => cx.write_to_clipboard(ClipboardItem::new_string(text.into())),
    })
}

/// A `key=value` field of the page title.
fn field<'a>(title: &'a str, key: &str) -> Option<&'a str> {
    title
        .split(';')
        .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
}

/// Resident set size of this process in MB: `VmRSS` from /proc/self/status,
/// which the kernel reports in kB (so no page size is needed). None when it
/// can't be read.
fn rss_mb() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    vm_rss_mb(&status)
}

fn vm_rss_mb(status: &str) -> Option<f64> {
    let kb = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse::<f64>()
        .ok()?;
    (kb > 0.).then(|| kb / 1024.)
}

async fn wait(cx: &mut AsyncApp, ms: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}

/// Wait up to `timeout_ms` for `f` to hold.
async fn wait_for(
    cx: &mut AsyncApp,
    timeout_ms: u64,
    mut f: impl FnMut(&mut AsyncApp) -> bool,
) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(timeout_ms) {
        if f(cx) {
            return true;
        }
        wait(cx, 50).await;
    }
    f(cx)
}

pub fn run(shell: Entity<Shell>, window: AnyWindowHandle, cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut r = Run {
            shell,
            window,
            passed: 0,
            total: 0,
        };
        let scale = sai_webview::gtk_scale();

        // The first frame of the loaded page.
        let ready = wait_for(cx, 20_000, |cx| {
            r.read(cx, |p| p.page_frame_size()).is_some() && r.title(cx).starts_with("n=")
        })
        .await;
        wait(cx, 300).await;
        let bounds = r.bounds(cx);
        println!("selftest: page bounds {bounds:?}, gtk scale {scale}");

        // frame
        let res = if ready {
            r.frame_fits(cx, scale)
        } else {
            Err(format!(
                "no loaded frame after 20 s (title {:?})",
                r.title(cx)
            ))
        };
        r.check("frame", res);

        // child_env_restored: sai-rs set GDK_SCALE and
        // WEBKIT_DISABLE_DMABUF_RENDERER for its own WebKit (the runner sets
        // neither); programs it starts, through `command` (agents) or `wrap`
        // (the terminal's shell), must not see them.
        let probe = r#"printf %s "${GDK_SCALE-unset}:${WEBKIT_DISABLE_DMABUF_RENDERER-unset}""#;
        let via_command = sai_host::command("sh", &[])
            .args(["-c", probe])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        let (program, args) = sai_host::wrap(std::ffi::OsStr::new("sh"), &[]);
        let via_wrap = std::process::Command::new(program)
            .args(args)
            .args(["-c", probe])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        let own = std::env::var_os("GDK_SCALE").is_some()
            && std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_some();
        r.check(
            "child_env_restored",
            match (&via_command, &via_wrap) {
                (Ok(a), Ok(b)) if own && a == "unset:unset" && b == "unset:unset" => Ok(()),
                _ => Err(format!(
                    "own vars set {own}, command child {via_command:?}, wrapped child {via_wrap:?}"
                )),
            },
        );

        // click: a single then a double click on the button.
        if let Some(p) = r.at(cx, BUTTON) {
            r.click(cx, p, 1);
            r.click(cx, p, 2);
        }
        let ok = wait_for(cx, 1500, |cx| field(&r.title(cx), "n") == Some("2")).await;
        let t = r.title(cx);
        r.check(
            "click",
            if ok {
                Ok(())
            } else {
                Err(format!("title {t:?}"))
            },
        );

        // hover
        if let Some(p) = r.at(cx, HOVER) {
            r.move_to(cx, p);
        }
        let ok = wait_for(cx, 1500, |cx| field(&r.title(cx), "h") == Some("1")).await;
        let t = r.title(cx);
        r.check(
            "hover",
            if ok {
                Ok(())
            } else {
                Err(format!("title {t:?}"))
            },
        );

        // hover_clears_on_leave: move above the page (into the address bar).
        if let Some(b) = r.bounds(cx) {
            r.move_to(cx, point(b.origin.x + px(HOVER.0), b.origin.y - px(10.)));
        }
        let ok = wait_for(cx, 1500, |cx| {
            if let Some(p) = r.pane(cx) {
                cx.update(|cx| p.read(cx).page_eval("upd()"));
            }
            let t = r.title(cx);
            field(&t, "l") == Some("1") && field(&t, "m") == Some("0")
        })
        .await;
        let t = r.title(cx);
        r.check(
            "hover_clears_on_leave",
            if ok {
                Ok(())
            } else {
                Err(format!("title {t:?}"))
            },
        );

        // cursor_link
        if let Some(p) = r.at(cx, LINK) {
            r.move_to(cx, p);
        }
        let ok = wait_for(cx, 1500, |cx| {
            r.read(cx, |p| p.page_cursor()) == Some(CursorStyle::PointingHand)
        })
        .await;
        let c = r.read(cx, |p| p.page_cursor());
        r.check(
            "cursor_link",
            if ok {
                Ok(())
            } else {
                Err(format!("cursor {c:?}"))
            },
        );

        // typed: click the input and type straight away (no wait after the
        // click), so the first keys arrive while the click is in flight and
        // the key gate has to hold them. Every key must also be released in
        // the page ("ll" is pressed and released twice while held).
        if let Some(p) = r.at(cx, INPUT) {
            r.click(cx, p, 1);
        }
        for k in ["h", "e", "l", "l", "o", "space", "w", "x", "backspace", "a", "y"] {
            r.key(cx, k);
        }
        let ok = wait_for(cx, 2000, |cx| {
            let t = r.title(cx);
            field(&t, "v") == Some("hello way") && field(&t, "d") == Some("0")
        })
        .await;
        let t = r.title(cx);
        r.check(
            "typed",
            if ok {
                Ok(())
            } else {
                Err(format!("title {t:?}"))
            },
        );

        // clipboard_copy / clipboard_paste / clipboard_cut: ctrl-c, ctrl-v and
        // ctrl-x in the input go through the app's clipboard (and never
        // reach the page as keys, or the paste would land twice).
        let which = pick_clipboard(cx);
        println!("selftest: clipboard {which}");
        clip_write(cx, "before");
        if let Some(p) = r.at(cx, INPUT) {
            r.click(cx, p, 1);
        }
        wait(cx, 200).await;
        r.key(cx, "ctrl-a");
        r.key(cx, "ctrl-c");
        let ok = wait_for(cx, 1500, |cx| clip_read(cx).as_deref() == Some("hello way")).await;
        let got = clip_read(cx);
        r.check(
            "clipboard_copy",
            if ok {
                Ok(())
            } else {
                Err(format!("clipboard {got:?}, title {:?}", r.title(cx)))
            },
        );
        clip_write(cx, " +pasted");
        r.key(cx, "end");
        r.key(cx, "ctrl-v");
        let ok = wait_for(cx, 1500, |cx| field(&r.title(cx), "v") == Some("hello way +pasted"))
            .await;
        wait(cx, 200).await;
        let t = r.title(cx);
        r.check(
            "clipboard_paste",
            if ok && field(&t, "v") == Some("hello way +pasted") {
                Ok(())
            } else {
                Err(format!("title {t:?}"))
            },
        );
        r.key(cx, "ctrl-a");
        r.key(cx, "ctrl-x");
        let ok = wait_for(cx, 1500, |cx| {
            field(&r.title(cx), "v") == Some("")
                && clip_read(cx).as_deref() == Some("hello way +pasted")
        })
        .await;
        let got = clip_read(cx);
        let t = r.title(cx);
        r.check(
            "clipboard_cut",
            if ok {
                Ok(())
            } else {
                Err(format!("clipboard {got:?}, title {t:?}"))
            },
        );

        // app_keys_vs_page_keys: with the page focused, ctrl-b (ToggleSidebar
        // elsewhere) goes to the page, and ctrl-tab still switches tabs.
        let res = async {
            let page = r.pane(cx).ok_or("no web tab")?;
            let _ = cx.update_window(r.window, |_, w, cx| {
                r.shell.update(cx, |s, cx| {
                    s.open_web(WebContent::Html("<p>second</p>".into()), "Second", w, cx)
                })
            });
            r.dispatch(cx, &PrevTab);
            wait(cx, 300).await;
            if r.pane(cx).as_ref() != Some(&page) {
                return Err("couldn't get back to the selftest tab".to_string());
            }
            if let Some(p) = r.at(cx, INPUT) {
                r.click(cx, p, 1);
            }
            wait(cx, 200).await;
            if !r.page_focused(cx) {
                return Err("page not focused after a click".into());
            }
            let sidebar = cx.update(|cx| r.shell.read(cx).sidebar_shown());
            r.key(cx, "ctrl-b");
            let got = wait_for(cx, 1500, |cx| field(&r.title(cx), "k") == Some("ctrl+b")).await;
            let t = r.title(cx);
            if !got {
                return Err(format!("ctrl-b didn't reach the page (title {t:?})"));
            }
            if cx.update(|cx| r.shell.read(cx).sidebar_shown()) != sidebar {
                return Err("ctrl-b toggled the sidebar".into());
            }
            r.key(cx, "ctrl-tab");
            wait(cx, 200).await;
            if r.pane(cx).as_ref() == Some(&page) {
                return Err("ctrl-tab didn't switch tabs".into());
            }
            r.key(cx, "ctrl-shift-tab");
            wait(cx, 300).await;
            if r.pane(cx).as_ref() != Some(&page) {
                return Err("ctrl-shift-tab didn't switch back".into());
            }
            Ok(())
        }
        .await;
        r.check("app_keys_vs_page_keys", res);

        // page_gets_unbound_ctrl_shift: ctrl-shift-z (redo) and
        // ctrl-shift-left (select a word) aren't app shortcuts, so a focused
        // page gets them.
        if let Some(p) = r.at(cx, INPUT) {
            r.click(cx, p, 1);
        }
        wait(cx, 200).await;
        let mut seen = Vec::new();
        for (keys, want) in [
            ("ctrl-shift-z", "ctrl+Z"),
            ("ctrl-shift-left", "ctrl+ArrowLeft"),
        ] {
            r.key(cx, keys);
            wait_for(cx, 1000, |cx| field(&r.title(cx), "k") == Some(want)).await;
            seen.push(field(&r.title(cx), "k").unwrap_or("").to_string());
        }
        r.check(
            "page_gets_unbound_ctrl_shift",
            if seen == ["ctrl+Z", "ctrl+ArrowLeft"] {
                Ok(())
            } else {
                Err(format!("page saw {seen:?}"))
            },
        );

        // focus_isolation: ctrl-l from the page focuses the chat composer;
        // what's typed next must not reach the page.
        if let Some(p) = r.at(cx, INPUT) {
            r.click(cx, p, 1);
        }
        wait(cx, 300).await;
        let focused_before = r.page_focused(cx);
        let before = r.title(cx);
        r.key(cx, "ctrl-l");
        r.key(cx, "z");
        r.key(cx, "z");
        wait(cx, 500).await;
        let after = r.title(cx);
        let focused_after = r.page_focused(cx);
        r.check(
            "focus_isolation",
            if focused_before && !focused_after && after == before {
                Ok(())
            } else {
                Err(format!(
                    "page focused {focused_before} -> {focused_after}, title {before:?} -> {after:?}"
                ))
            },
        );

        // select_escape_cancels: open the select, move down, press Escape:
        // the menu closes and the value doesn't change.
        if let Some(p) = r.at(cx, SELECT) {
            r.click(cx, p, 1);
        }
        wait(cx, 300).await;
        let opened = r.read(cx, |p| Some(p.page_menu_open())) == Some(true);
        r.key(cx, "down");
        r.key(cx, "escape");
        wait(cx, 500).await;
        let closed = r.read(cx, |p| Some(p.page_menu_open())) == Some(false);
        if let Some(p) = r.pane(cx) {
            cx.update(|cx| p.read(cx).page_eval("upd()"));
        }
        wait(cx, 200).await;
        let t = r.title(cx);
        r.check(
            "select_escape_cancels",
            if opened && closed && field(&t, "sel") == Some("one") {
                Ok(())
            } else {
                Err(format!("menu opened {opened}, closed {closed}, title {t:?}"))
            },
        );

        // select_menu: open the select (the app draws its menu), pick the
        // next option with the keyboard. A screenshot is taken while it's open.
        if let Some(p) = r.at(cx, SELECT) {
            r.click(cx, p, 1);
        }
        wait(cx, 300).await;
        let opened = r.read(cx, |p| Some(p.page_menu_open())) == Some(true);
        r.shot("select");
        r.key(cx, "down");
        r.key(cx, "enter");
        let ok = wait_for(cx, 1500, |cx| field(&r.title(cx), "sel") == Some("two")).await;
        let closed = r.read(cx, |p| Some(p.page_menu_open())) == Some(false);
        let t = r.title(cx);
        r.check(
            "select_menu",
            if opened && ok && closed {
                Ok(())
            } else {
                Err(format!("menu opened {opened}, closed {closed}, title {t:?}"))
            },
        );

        // blank_link_opens_tab: a target=_blank link opens a new tab (its
        // URL doesn't resolve; only the tab count matters). Then close it
        // and go back to the selftest tab.
        let res = async {
            let page = r.pane(cx).ok_or("no web tab")?;
            let tabs = cx.update(|cx| r.shell.read(cx).tab_count());
            if let Some(p) = r.at(cx, BLANK) {
                r.click(cx, p, 1);
            }
            let opened = wait_for(cx, 2000, |cx| {
                cx.update(|cx| r.shell.read(cx).tab_count()) == tabs + 1
            })
            .await;
            let after = cx.update(|cx| r.shell.read(cx).tab_count());
            if opened {
                r.dispatch(cx, &CloseTab);
                for _ in 0..after {
                    wait(cx, 100).await;
                    if r.pane(cx).as_ref() == Some(&page) {
                        break;
                    }
                    r.dispatch(cx, &PrevTab);
                }
                wait(cx, 300).await;
            }
            match (opened, r.pane(cx).as_ref() == Some(&page)) {
                (false, _) => Err(format!("tabs {tabs} -> {after}")),
                (true, false) => Err("couldn't get back to the selftest tab".to_string()),
                (true, true) => Ok(()),
            }
        }
        .await;
        r.check("blank_link_opens_tab", res);

        // context_menu_suppressed: after a right-click the page still takes
        // a plain click (a GTK context menu would grab and eat it).
        let before = field(&r.title(cx), "n").and_then(|n| n.parse::<u32>().ok());
        if let Some(p) = r.at(cx, HOVER) {
            r.click_with(cx, p, MouseButton::Right, 1);
        }
        wait(cx, 300).await;
        if let Some(p) = r.at(cx, BUTTON) {
            r.click(cx, p, 1);
        }
        let want = before.map(|n| (n + 1).to_string());
        let ok = wait_for(cx, 1500, |cx| {
            field(&r.title(cx), "n").map(str::to_string) == want
        })
        .await;
        let t = r.title(cx);
        r.check(
            "context_menu_suppressed",
            if ok {
                Ok(())
            } else {
                Err(format!("want n={want:?}, title {t:?}"))
            },
        );

        // confirm_dialog: a JS confirm shows the app's prompt; Escape answers
        // Cancel and Enter answers OK. The page waits for each answer.
        let res = async {
            let mut got = Vec::new();
            for key in ["escape", "enter"] {
                if let Some(p) = r.pane(cx) {
                    cx.update(|cx| {
                        p.read(cx).page_eval(
                            "setTimeout(()=>{document.title='c='+confirm('selftest?')},0)",
                        )
                    });
                }
                wait(cx, 500).await;
                r.key(cx, key);
                wait_for(cx, 1500, |cx| r.title(cx).starts_with("c=")).await;
                got.push(r.title(cx));
                if let Some(p) = r.pane(cx) {
                    cx.update(|cx| p.read(cx).page_eval("upd()"));
                }
                wait(cx, 200).await;
            }
            if got == ["c=false", "c=true"] {
                Ok(())
            } else {
                Err(format!("titles {got:?}"))
            }
        }
        .await;
        r.check("confirm_dialog", res);

        // prompt_returns_null: a JS prompt is answered as cancelled.
        r.eval(
            cx,
            "setTimeout(()=>{document.title='p='+prompt('selftest?','default')},0)",
        );
        let ok = wait_for(cx, 1500, |cx| r.title(cx).starts_with("p=")).await;
        let t = r.title(cx);
        r.check(
            "prompt_returns_null",
            if ok && t == "p=null" {
                Ok(())
            } else {
                Err(format!("title {t:?}"))
            },
        );
        r.eval(cx, "upd()");
        wait(cx, 200).await;

        // close_with_pending_confirm: close a tab whose page is waiting on a
        // confirm. The app's prompt goes away, the app keeps running, the
        // tab shown next has focus, and the selftest page still draws.
        let res = async {
            let page = r.pane(cx).ok_or("no web tab")?;
            let tabs = cx.update(|cx| r.shell.read(cx).tab_count());
            let _ = cx.update_window(r.window, |_, w, cx| {
                r.shell.update(cx, |s, cx| {
                    s.open_web(
                        WebContent::Html(
                            "<script>setTimeout(()=>{document.title='c='+confirm('pending')},300)</script>"
                                .into(),
                        ),
                        "Confirm",
                        w,
                        cx,
                    )
                })
            });
            let doomed = r.pane(cx).ok_or("no confirm tab")?;
            let pending = wait_for(cx, 5000, |cx| {
                cx.update(|cx| doomed.read(cx).dialog_pending())
                    && cx
                        .update_window(r.window, |_, w, _| w.has_active_prompt())
                        .unwrap_or(false)
            })
            .await;
            if !pending {
                return Err("the confirm never showed".to_string());
            }
            let weak = doomed.downgrade();
            drop(doomed);
            r.dispatch(cx, &CloseTab);
            wait(cx, 500).await;
            let alive = cx.update_window(r.window, |_, w, _| w.refresh()).is_ok();
            let prompt = cx
                .update_window(r.window, |_, w, _| w.has_active_prompt())
                .unwrap_or(true);
            let after = cx.update(|cx| r.shell.read(cx).tab_count());
            // The tab shown now (a web tab) has focus, not the closed page.
            let focused = r.page_focused(cx);
            let dropped = weak.upgrade().is_none();
            for _ in 0..after {
                if r.pane(cx).as_ref() == Some(&page) {
                    break;
                }
                r.dispatch(cx, &PrevTab);
                wait(cx, 100).await;
            }
            let back = r.pane(cx).as_ref() == Some(&page);
            let f0 = r.read(cx, |p| p.page_frames_copied()).unwrap_or(0);
            let drawing = wait_for(cx, 2000, |cx| {
                r.read(cx, |p| p.page_frames_copied()).unwrap_or(0) > f0
            })
            .await;
            if alive && !prompt && after == tabs && focused && dropped && back && drawing {
                Ok(())
            } else {
                Err(format!(
                    "window alive {alive}, prompt still up {prompt}, tabs {tabs} -> {after}, \
                     shown tab focused {focused}, closed pane dropped {dropped}, \
                     back on page {back}, page drawing {drawing}"
                ))
            }
        }
        .await;
        r.check("close_with_pending_confirm", res);

        // A screenshot of the page while it's up, when the runner asks for
        // one (scripts/headless-wayland.sh points this at weston-screenshooter).
        wait(cx, 300).await;
        r.shot("page");

        // scroll: five lines down in the middle of the page.
        if let Some(b) = r.bounds(cx) {
            let p = b.center();
            r.move_to(cx, p);
            r.send(
                cx,
                PlatformInput::Scroll(ScrollEvent {
                    position: p,
                    delta: ScrollDelta::Lines(point(0., -5.)),
                    ..Default::default()
                }),
            );
        }
        let ok = wait_for(cx, 1500, |cx| {
            field(&r.title(cx), "y")
                .and_then(|y| y.parse::<f64>().ok())
                .is_some_and(|y| y > 0.)
        })
        .await;
        let t = r.title(cx);
        r.check(
            "scroll",
            if ok {
                Ok(())
            } else {
                Err(format!("title {t:?}"))
            },
        );

        // resize_tiny: shrink the window to 200x120, then restore it.
        let before = cx.update_window(r.window, |_, w, _| w.viewport_size()).ok();
        let _ = cx.update_window(r.window, |_, w, _| w.resize(size(px(200.), px(120.))));
        wait(cx, 600).await;
        println!("selftest: tiny page bounds {:?}", r.bounds(cx));
        if let Some(sz) = before {
            let _ = cx.update_window(r.window, |_, w, _| w.resize(sz));
        }
        wait(cx, 600).await;
        wait_for(cx, 2000, |cx| r.frame_fits(cx, scale).is_ok()).await;
        let res = r.frame_fits(cx, scale);
        r.check("resize_tiny", res);

        // leak: the animated page stays visible for 30 s; frames must keep
        // coming (else nothing was tested) and resident memory must stay
        // flat (frame buffers or GTK objects leaking).
        wait(cx, 5_000).await;
        let early = (rss_mb(), r.read(cx, |p| p.page_frames_copied()));
        wait(cx, 25_000).await;
        let late = (rss_mb(), r.read(cx, |p| p.page_frames_copied()));
        let res = match (early, late) {
            ((Some(m0), Some(f0)), (Some(m1), Some(f1))) => {
                let (growth, frames) = (m1 - m0, f1.saturating_sub(f0));
                println!(
                    "selftest: leak rss {m0:.1} MB at 5 s, {m1:.1} MB at 30 s, growth {growth:.1} MB, {frames} frames copied"
                );
                if frames < LEAK_MIN_FRAMES {
                    Err(format!("only {frames} frames copied in 25 s"))
                } else if growth > LEAK_MAX_GROWTH_MB {
                    Err(format!("rss grew {growth:.1} MB ({m0:.1} -> {m1:.1})"))
                } else {
                    Ok(())
                }
            }
            _ => Err(format!("can't read rss or frames: {early:?} -> {late:?}")),
        };
        r.check("leak", res);

        // close_while_animating: close the web tab while its animation runs.
        let tabs = cx.update(|cx| r.shell.read(cx).tab_count());
        let weak = r.pane(cx).map(|p| p.downgrade());
        r.dispatch(cx, &CloseTab);
        wait(cx, 500).await;
        let alive = cx.update_window(r.window, |_, w, _| w.refresh()).is_ok();
        wait(cx, 100).await;
        let after = cx.update(|cx| r.shell.read(cx).tab_count());
        let dropped = weak.is_some_and(|w| w.upgrade().is_none());
        r.check(
            "close_while_animating",
            if alive && after + 1 == tabs && dropped {
                Ok(())
            } else {
                Err(format!(
                    "window alive {alive}, tabs {tabs} -> {after}, pane dropped {dropped}"
                ))
            },
        );

        println!("selftest: done {}/{}", r.passed, r.total);
        std::process::exit(if r.passed == r.total { 0 } else { 1 });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::vm_rss_mb;

    #[test]
    fn reads_vm_rss() {
        let status = "Name:\tsai-rs\nVmPeak:\t  9000 kB\nVmRSS:\t  420864 kB\nThreads:\t9\n";
        assert_eq!(vm_rss_mb(status), Some(411.0));
        assert_eq!(vm_rss_mb("VmRSS:\t0 kB\n"), None);
        assert_eq!(vm_rss_mb("Name:\tx\n"), None);
    }
}
