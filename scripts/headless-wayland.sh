#!/usr/bin/env bash
# Run the web pane selftest on a private headless weston, so testing never
# touches the real desktop's Wayland session. Runs inside the fedora44-build
# distrobox (needs weston and weston-screenshooter; renders with lavapipe).
#
#   scripts/headless-wayland.sh [scale]   selftest at output scale (default 2)
#
# Builds nothing: run `cargo build` first (uses target/debug/sai-rs).
# Output, logs and screenshots of the page (page.png, select.png) go to /tmp/sai-wl/. Exits with sai-rs's
# exit code (0 when every selftest check passed).
set -uo pipefail
SCALE=${1:-2}
SOCK=${SAI_WL_SOCK:-sai-rs-wl}
OUT=${SAI_WL_OUT:-/tmp/sai-wl}
BIN="$(cd "$(dirname "$0")/.." && pwd)/target/debug/sai-rs"
[ -x "$BIN" ] || { echo "no $BIN; run cargo build first"; exit 2; }
: "${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR must be set}"
[ -e "$XDG_RUNTIME_DIR/$SOCK" ] && { echo "$XDG_RUNTIME_DIR/$SOCK exists; another run is going?"; exit 2; }

rm -rf "$OUT"; mkdir -p "$OUT/config" "$OUT/data"
# --fake-seat is weston 14+ (Ubuntu 24.04 ships 13).
FAKE_SEAT=$(weston --help 2>&1 | grep -q -- --fake-seat && echo --fake-seat || true)
weston --backend=headless --renderer=pixman --socket=$SOCK --width=2000 --height=1400 \
  --scale="$SCALE" $FAKE_SEAT --idle-time=0 --debug >"$OUT/weston.log" 2>&1 &
WP=$!
# Only ever stop the weston this script started.
trap 'kill $WP 2>/dev/null; wait $WP 2>/dev/null' EXIT
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/$SOCK" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/$SOCK" ] || { echo "weston didn't start; see $OUT/weston.log"; exit 2; }

# The selftest runs this before its last checks, while the page shows (it
# closes the web tab and exits at the end, so a shot after that is empty).
# It may also run it with SAI_RS_SHOT_NAME set (e.g. "select", while the
# dropdown is open), which names the file instead of page.png.
SHOT="cd '$OUT' && WAYLAND_DISPLAY=$SOCK weston-screenshooter >/dev/null 2>&1 && mv wayland-screenshot-*.png \${SAI_RS_SHOT_NAME:-page}.png"
env -u DISPLAY -u APPIMAGE -u APPDIR -u ARGV0 \
  WAYLAND_DISPLAY=$SOCK GDK_BACKEND=wayland SAI_RS_WEB_SELFTEST=1 SAI_RS_SKIP_SIGNIN=1 \
  VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
  XDG_CONFIG_HOME="$OUT/config" XDG_DATA_HOME="$OUT/data" \
  SAI_RS_SELFTEST_SHOT="$SHOT" \
  "$BIN" web 2>&1 | tee "$OUT/sai-rs.log"
CODE=${PIPESTATUS[0]}
ls "$OUT"/page.png 2>/dev/null || echo "no screenshot in $OUT"
exit "$CODE"
