#!/usr/bin/env bash
# Drive sai-rs on a hidden X display, so testing never takes over the real
# desktop's focus or keyboard. Runs inside the fedora44-build distrobox
# (needs Xvfb, xdotool and ImageMagick; renders with lavapipe).
#
#   scripts/headless.sh start [sai-rs args]   launch (restarts if running)
#   scripts/headless.sh key ctrl+shift+o      send keys
#   scripts/headless.sh type "some text"      type text
#   scripts/headless.sh click X Y             click at window coordinates
#   scripts/headless.sh move X Y              hover at window coordinates
#   scripts/headless.sh drag X1 Y1 X2 Y2      press, move, release (selection)
#   scripts/headless.sh rclick X Y            right-click at window coordinates
#   scripts/headless.sh shot out.png          screenshot the window
#   scripts/headless.sh title | stop
set -euo pipefail
D=${SAI_HEADLESS_DISPLAY:-:77}
# Parallel sessions: give each its own display, config, data and log.
LOG=${SAI_HEADLESS_LOG:-/tmp/sai-headless.log}
export DISPLAY=$D
unset WAYLAND_DISPLAY
BIN="$(cd "$(dirname "$0")/.." && pwd)/target/debug/sai-rs"
win() { xdotool search --name 'sai-rs' | tail -1; }
# Only ever stop the dev build this script runs, never an installed sai-rs
# (matching by process name once killed the user's real session).
mine() { pkill -f "^$BIN( |\$)" 2>/dev/null || true; }
case "${1:-}" in
  start)
    shift
    pgrep -f "Xvfb $D" >/dev/null || { setsid Xvfb "$D" -screen 0 1600x1000x24 >/dev/null 2>&1 & sleep 1; }
    mine; sleep 0.5
    env -u APPIMAGE -u APPDIR -u ARGV0 SAI_RS_SKIP_SIGNIN=1 SAI_RS_X11=1 \
      VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
      XDG_CONFIG_HOME=${SAI_HEADLESS_CONFIG:-/tmp/sai-cfg2} XDG_DATA_HOME=${SAI_HEADLESS_DATA:-/tmp/sai-data2} \
      setsid "$BIN" "$@" >"$LOG" 2>&1 &
    for _ in $(seq 40); do [ -n "$(win)" ] && break; sleep 0.25; done
    w=$(win); [ -n "$w" ] || { echo "no window; see $LOG"; exit 1; }
    xdotool windowsize "$w" 1360 820 windowmove "$w" 0 0 windowfocus "$w" 2>/dev/null || true
    echo "started $(xdotool getwindowname "$w")" ;;
  # No window manager here: focus the window, then send real (XTEST) input.
  key) shift; xdotool windowfocus "$(win)"; xdotool key --delay 30 "$@" ;;
  type) shift; xdotool windowfocus "$(win)"; xdotool type --delay 20 "$*" ;;
  # GPUI tracks the pointer from when it enters the window and hit-tests on
  # the next frame: come in from outside the window, then pause.
  click) xdotool windowfocus "$(win)"; xdotool mousemove 1550 980; sleep 0.1; xdotool mousemove "$2" "$3"; sleep 0.2; xdotool mousedown 1; sleep 0.05; xdotool mouseup 1 ;;
  drag) xdotool windowfocus "$(win)"; xdotool mousemove 1550 980; sleep 0.1; xdotool mousemove "$2" "$3"; sleep 0.2; xdotool mousedown 1; sleep 0.1
    for i in 1 2 3 4 5; do xdotool mousemove $(( $2 + ($4 - $2) * i / 5 )) $(( $3 + ($5 - $3) * i / 5 )); sleep 0.05; done
    sleep 0.1; xdotool mouseup 1 ;;
  rclick) xdotool windowfocus "$(win)"; xdotool mousemove 1550 980; sleep 0.1; xdotool mousemove "$2" "$3"; sleep 0.2; xdotool click 3 ;;
  # Hover without clicking (enters from outside the window, like click).
  move) xdotool mousemove 1550 980; sleep 0.1; xdotool mousemove "$2" "$3"; sleep 0.2 ;;
  shot) sleep 0.3; import -window "$(win)" "${2:-/tmp/sai-shot.png}"; import -window "$(win)" "${2:-/tmp/sai-shot.png}" ;;
  title) xdotool getwindowname "$(win)" ;;
  stop) mine; pkill -f "Xvfb $D" || true ;;
  *) sed -n '2,16p' "$0"; exit 2 ;;
esac
