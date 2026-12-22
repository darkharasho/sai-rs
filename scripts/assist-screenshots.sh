#!/usr/bin/env bash
# Screenshot the four sai-assist screens on a private headless weston (never
# the real desktop). Run inside the fedora44-build distrobox after
# `cargo build -p sai-assist`:
#
#   scripts/assist-screenshots.sh [scale]     writes docs/screenshots/assist-<screen>.png
set -uo pipefail
SCALE=${1:-2}
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/target/debug/sai-assist"
OUT=${SAI_WL_OUT:-/tmp/sai-assist-wl}
SOCK=sai-assist-wl
: "${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR must be set}"
[ -x "$BIN" ] || { echo "no $BIN; run cargo build -p sai-assist first"; exit 2; }
mkdir -p "$OUT" "$ROOT/docs/screenshots"
rm -f "$XDG_RUNTIME_DIR/$SOCK" "$XDG_RUNTIME_DIR/$SOCK.lock"
weston --backend=headless --renderer=pixman --socket=$SOCK --width=700 --height=800 \
  --scale="$SCALE" --fake-seat --idle-time=0 --debug >"$OUT/weston.log" 2>&1 &
WP=$!
trap 'kill $WP 2>/dev/null; wait $WP 2>/dev/null' EXIT
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/$SOCK" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/$SOCK" ] || { echo "weston didn't start; see $OUT/weston.log"; exit 2; }
for screen in ${SAI_SCREENS:-code consent connected ended}; do
  env -u DISPLAY WAYLAND_DISPLAY=$SOCK \
    VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
    "$BIN" --demo $screen >"$OUT/$screen.log" 2>&1 &
  AP=$!
  sleep ${SAI_WAIT:-6}
  (cd "$OUT" && rm -f wayland-screenshot-*.png && WAYLAND_DISPLAY=$SOCK weston-screenshooter >/dev/null 2>&1 \
    && mv wayland-screenshot-*.png "$screen-full.png")
  kill $AP 2>/dev/null; wait $AP 2>/dev/null
  # Crop to the window: weston places it anywhere, and it is the only big
  # near-black area (the wallpaper and panel are lighter).
  BOX=$(magick "$OUT/$screen-full.png" -colorspace gray -threshold 9% -negate \
    -morphology Open Square:9 -format '%@' info:)
  magick "$OUT/$screen-full.png" -crop "$BOX" +repage "$ROOT/docs/screenshots/assist-$screen.png"
  echo "$screen: docs/screenshots/assist-$screen.png"
done
