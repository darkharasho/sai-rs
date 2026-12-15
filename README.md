# sai-rs

sai-rs is a native Rust rewrite of the sai code editor that runs in its own desktop window on macOS, Linux and Windows. It puts being lightweight, stable and fast first. The UI is utilitarian and dense, taking cues from Zed, delta and the "art craft" style: function over decoration.

## Development

Requires Rust 1.100 or newer.

```sh
cargo run -p sai-app                              # shell with the web pane spike
cargo run -p sai-app -- open <file> [--bench]     # editor pane; --bench auto-scrolls and prints frame times
SAI_RS_X11=1 cargo run -p sai-app                 # Linux: run on XWayland so web panes embed (native Wayland opens them in the browser)
```

Linux needs the WebKitGTK 4.1, GTK 3, xkbcommon-x11, Wayland, Vulkan and fontconfig development packages (see `.github/workflows/ci.yml` for the Debian/Ubuntu list). On immutable Fedora (Bazzite/Silverblue), build inside a toolbox/distrobox that has `webkit2gtk4.1-devel` and `libxkbcommon-x11-devel`.

Crates:
- `crates/app`: the `sai-rs` binary, window shell and panes
- `crates/theme`: colours and bundled fonts (Lilex, IBM Plex Sans; OFL)
- `crates/buffer`: rope-backed text buffer
- `crates/webview`: OS webview panes (wry) placed inside GPUI layout
