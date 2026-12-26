# Auto-update Implementation Plan

**Goal:** idle computers install new releases and restart by themselves, and a paired computer can ask another to.

**Architecture:** `updater.rs` keeps the download/install state; a new `unattended.rs` decides when (idle checks, minute tick, peer requests). Settings › Devices asks over sai link.

**Spec:** docs/superpowers/specs/2026-12-25-auto-update-design.md

## Tasks

- [x] 1. `sai_terminal::Terminal::running() -> bool`; test: an idle shell isn't, `sleep` is.
- [x] 2. `settings.update.auto` (default false), template line, settings row.
- [x] 3. `updater::{look, fetch}` return tasks; `host::quit_if_safe`; `unattended::{init, touch, busy, tick}`; tests: installs and restarts only when idle, off does nothing, a failure waits, an attempted version isn't retried.
- [x] 4. `ops::PEER_UPDATE`, `features::PEER_UPDATE`, `peer.info.update_error`; tests: phone refused, busy refused with the reason, current, installing.
- [x] 5. Settings › Devices: versions, UPDATE, progress and failure.
- [x] 6. Docs (RELEASING, link-protocol), a real update of a scratch copy on the hidden display, Windows check.

## Review Focus

- A chat starts during the download: no restart until it's done.
- Hidden in the tray with no window: saved workspaces aren't lost by the restart.
- The other computer goes offline while asked: a clear failure, never stuck on "updating".
- Two askers at once: the second is told it's already happening.
