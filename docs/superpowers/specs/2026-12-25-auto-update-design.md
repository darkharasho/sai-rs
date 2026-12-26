# Updating with nobody there

**Why:** computers that mostly run on their own (paired machines that take
agent work) stay on an old sai-rs until someone clicks the update chip and then
restarts. Dusk solves the same problem with "Update automatically when idle" and
by letting one machine update another; this does both for sai-rs.

**Not goals:** updating while sai-rs is closed; updating a Flatpak (that's
`flatpak update`); copying builds between computers.

## Approaches

1. **In the app, on the existing updater (picked).** Same download, checksum
   and swap as the update chip; only who starts it is new.
2. A separate updater service. Works with sai-rs closed, but it's one more
   program to install, sign and keep updated on three platforms.

## Behaviour

- `[update] auto = false`: "Update automatically when idle", per computer. While
  on, looks for a release every hour (whatever `check` says).
- **Idle** is all of: no chat working, queued or with background work; no agent
  job being set up for another computer; no unsaved file; no command running in
  the foreground of a terminal; no key, click, scroll or pointer movement in a
  window, nor a request from a paired device, for 10 minutes.
- Looked at every minute: an available update is installed when idle, and
  sai-rs restarts into it at the next idle look, checked again right before.
  It never asks anything; not idle means wait.
- It comes back as it was: in the tray if no window was open, else with the
  same workspaces.
- A failed download or install is logged and shown in the status bar, and
  tried again after 6 hours. A version it already restarted for once isn't
  installed by itself again (so a build that doesn't take can't loop).
- **From another computer:** Settings › Devices shows each paired computer's
  version, and UPDATE when it's older than this one (or than the release this
  one found). Any paired *computer* may ask, not phones; it can only make the
  other install the newest official release. The 10 minutes don't apply, the
  rest of "idle" does, and a refusal says why. Works with `auto` off.

## Protocol

`peer.update {}` → `{"state":"current"}` or `{"state":"installing","version"}`;
errors carry the reason. Feature `peer_update`, sent only by copies that can
update themselves. `peer.info` gains `update_error` (null or text).

## Limits

sai-rs has to be running (launch at login). A background job started with `&` in a terminal isn't seen.
