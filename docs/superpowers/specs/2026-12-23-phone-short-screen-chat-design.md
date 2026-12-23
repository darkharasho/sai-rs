# Phone chat on short screens, and a working indicator

## Why

On the iPhone Duo's cover screen (5.4", 1398×2034 px, about 466 × 678 pt), the
chat's chrome takes about 30% of the usable height: header, a separate status
row, a queued bar, the composer and a six-tab bottom strip. The transcript is
left with about 340 pt. There's also no sign that a sent message arrived or
that the agent is working, so it's hard to tell whether anything is
happening.

The mock reviewed with darkharasho: "iPhone Duo cover screen mock (466×678 pt)"
(the right-hand phone).

## Goals

1. **Short layout.** When the layout is compact (width < 600 dp) and the window
   is short (height < 720 dp), the chat uses the short layout:
   - The header holds the menu, the project name, a live spinner with elapsed
     time while a turn runs, and the CHAT / FILES / CANVAS switch (inverted
     active chip). There is no bottom strip and no separate status row.
     Disabled views (TERMINAL / GIT / SEARCH) are reachable only from the
     drawer, with the existing "on the computer for now" note.
   - Queued messages show in the transcript, after the last item, as
     "YOU · QUEUED" rows with ×, not in a separate bar.
   - A pending approval card collapses to one row: title and summary on the
     left, ALLOW / DENY on the right. Tapping the text expands the detail.
   - The composer is one row: the field (with a small agent chip on new chats)
     and square icon buttons: Stop (■, red outline, while working) and Send
     (↑, amber). Same side margins as the transcript.
   - Tool rows use tight vertical spacing.
   Taller compact windows keep today's layout apart from the working line and
   instant send, which apply everywhere.
2. **Safe areas.** Everything stays inside the safe area on every edge: the
   status bar and camera cutout at the top in portrait, the cutout on the left
   or right in landscape, the home indicator at the bottom. Use
   `MediaQuery.paddingOf` / `viewPaddingOf` (and `viewInsets` for the
   keyboard); never fixed offsets. Backgrounds may extend under the insets;
   text and controls may not.
3. **Working line** (all layouts, phone and iPad). While the agent works, the
   last line of the transcript is the desktop's status line, ported from
   `crates/app/src/chat_view/footer.rs`:
   - an amber spinner cycling `· ✢ ✳ ✶ ✻ ✽` and back, one step every 120 ms;
   - a verb from the latest item of this turn: the running tool's verb (the
     desktop's `tool_verb` + `summarize_input` behaviour), "Thinking…",
     "Writing…", "Waiting for your approval…", "Waiting for your answer…",
     or an idle word picked the desktop's way;
   - in faint text: elapsed time and the tool count, e.g. "(34s · 3 tools)".
   After the turn: "✻ Worked for 1m 12s" in faint text. In the short layout the
   header also shows the spinner and elapsed time.
   The glyphs must render: Lilex lacks some of them, so give the text a font
   fallback that has them on iOS (or draw the spinner).
4. **Instant send.** A sent message shows at once as a YOU row marked
   "sending…" until the desktop's `user` event for it arrives (or the
   `chat.send` reply confirms it). On failure it shows "not sent · retry";
   retry resends the same text.
5. **Elapsed time after reconnects.** The desktop adds an optional
   `turn_elapsed_ms` (milliseconds since the running turn started, measured on
   the desktop when the snapshot is built) to the `chat/<id>` snapshot. The
   phone starts its timer from it. Without it (older desktops) the phone times
   from when it saw the turn start. Doc and fixture change in the same commit.

## Non-goals

- Changing the iPad or medium layouts beyond the working line and instant send.
- New desktop features beyond `turn_elapsed_ms`.

## Approaches considered

- **Short-screen variant of the compact layout (chosen):** keeps one compact
  code path with a height switch, so phones in landscape benefit too.
- A Duo-specific layout keyed on the device model: rejected, since sizes
  change with orientation, zoom and future devices.

## Left to the builder

Exact spacing values within the sai-rs look; how the header chips collapse if
the project name is long (truncate the name first); the font used for spinner
glyphs.

## Addendum (2026-12-23): the Duo's trailing control column

On the real iPhone Duo cover screen, the app built with the iOS 27.1 SDK fills
the display, but the camera, Dynamic Island and status bar run down the
trailing (right) edge, and Apple's HIG puts toolbars and tab bars in that same
column below them: "toolbars, tab bars, and navigation controls that are
typically at the top and bottom of the display move to the side", in the order
Dynamic Island, status bar, toolbar, tab bar from top to bottom. iOS reports the
column to Flutter as a plain right inset, so our layout left the whole column
empty. Apple publishes no point sizes, so the app measures at runtime.

- **Rail.** When the window's trailing inset is clearly larger than the leading
  one (or the leading one when it's larger, mirrored), the app draws a rail in
  that column: empty down to the bottom of the status bar (iOS's
  `statusBarFrame` via a small method channel, falling back to the top safe
  inset), then a toolbar part (menu, live spinner with elapsed time), a spacer,
  and the CHAT / FILES / CANVAS tab bar at the bottom, vertically stacked. The
  header drops its tabs; content uses the full width to the rail.
- **Screen info.** The Machines screen shows a one-line "Screen info": window
  size, padding, viewPadding and the status bar frame, so the owner can read the
  real numbers off the device.
- Everything else from this design stays.
