# sai-rs spike: manual checks

Each check starts with a command. Paste it into a terminal on the host, not inside the distrobox. The binary is already built.

```bash
cd ~/Documents/GitHub/sai-rs
```

Close the sai-rs window between checks.

```stats
Progress: progress
Passed: passed
Failed: failed
```

## 1. Browser fallback on native Wayland
```bash
./target/release/sai-rs web
```

- [x] A window opens with a web pane. Instead of a page, the pane says native Wayland can't embed it.
- [x] Click the **OPEN IN BROWSER** button in that pane.
- [x] Your default browser opens a page titled like the spike page, served from a `file:///tmp/sai-rs-pane-….html` address.

## 2. Typing and clicking inside an embedded page (XWayland)
```bash
SAI_RS_X11=1 ./target/release/sai-rs web
```

- [x] This time the page shows up *inside* the window.
- [x] Click the counter button on the page. The number goes up with each click.
- [x] Click the text box on the page and type something. The letters appear.
- [x] Resize the window. The page follows the new size.

## 3. Scroll speed on native Wayland
```bash
./target/release/sai-rs open /tmp/big.rs --bench
```
The window scrolls through a 100 MB file by itself for about 10 seconds, then closes. **Keep the window in front and don't click away while it runs.** When it closes, the terminal prints one line like:

`bench: 1190 frames in 9.9s, frame ms p50 8.33 p95 … p99 … max …`

- [x] Paste that line into the note below. p50 near 8.3 ms means 120 fps.

> bench result: `open: 100 MiB, 2908977 lines in 94 ms (rss 318 MiB)` · `bench: 1190 frames in 10.61s, frame ms p50 8.34 p95 8.71 p99 24.92 max 41.86`
