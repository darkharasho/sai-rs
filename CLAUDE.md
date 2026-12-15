## Project Context

sai-rs is a native Rust rewrite of the sai code editor that runs in its own desktop window on macOS, Linux and Windows. It puts being lightweight, stable and fast first. The UI is utilitarian and dense, taking cues from Zed, delta and the "art craft" style: function over decoration.

## Goals

- Native Rust desktop GUI editor that replaces the current sai
- Runs on macOS, Linux and Windows from one codebase
- Small binary, near-instant startup and low memory use
- Stable: no crashes and no lost work
- Smooth editing and scrolling on large files
- Utilitarian, information-dense UI inspired by Zed, delta and the art craft style, with minimal chrome and clear typography

## Out of scope

- Terminal/TUI mode
- Electron or other web-based UI frameworks
- Decorative or animation-heavy UI

## Suggested stack

- **Rust** — Native performance, memory safety and stability, and a single codebase for all three platforms
- **Rope-based text buffer (e.g. ropey)** — Keeps edits fast on large files
- **GPU-accelerated GUI layer (TBD)** — Needed for the speed and crisp, dense UI of Zed-style editors. The candidates are GPUI, egui or a custom wgpu renderer
