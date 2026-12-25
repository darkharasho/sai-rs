# Tray and start at login

## Why

Venus and TITAN run sai-rs as swarm workers. darkharasho wants them running
but out of sight, and back after a reboot without anyone opening them.
Asked for on 2026-12-24; the calls below are mine.

## What

- `ui.tray` (Settings › Appearance › Keep running in the tray, off by
  default): an icon in the system tray. Closing the last window leaves
  sai-rs running (GPUI quit mode `Explicit`): chats keep working (they're
  handed to the background holder in `resume`), paired devices stay
  connected. Clicking the icon or **Show sai-rs** reopens the saved windows;
  **Quit sai-rs** quits (asking about unsaved files, and the running chats
  resume next start).
- GPUI can't hide a window on Linux or Windows, so "to the tray" closes the
  windows and reopens them from `open-workspaces.json`. That also frees
  their GPU memory.
- `ui.launch_at_login` (Start when you log in): a login entry that runs
  `sai-rs --background`. With the tray on, that start opens no window.
  Linux: `~/.config/autostart/sai-rs.desktop` (AppImage file, binary, or
  `flatpak run`); Windows: `HKCU\…\Run` value `sai-rs`; macOS: a
  LaunchAgent. Rewritten at each start, so it follows a moved AppImage.
- While the icon is up, launching sai-rs again shows the running copy (or
  opens the paths it was given) instead of starting a second one
  (`instance.rs`: loopback port + token in `<data>/instance.json`). It stops
  before quitting, so an update restart never hands itself to the old copy.
- The tray uses tray-icon's `ksni` backend on Linux: StatusNotifierItem over
  D-Bus, so no GTK loop and no second GTK next to WebKitGTK's. KDE shows it;
  GNOME needs the AppIndicator extension (Ubuntu has it on). The Flatpak
  gets `--talk-name=org.kde.StatusNotifierWatcher` and
  `--own-name=org.kde.*` (Flatpak takes wildcards only after a dot).

## Limits

- On a desktop with no tray host the icon can't show, but sai-rs still
  keeps running when its windows close; launching it again brings them
  back.
- The Windows Apps list and the tray tooltip don't show what's running.
