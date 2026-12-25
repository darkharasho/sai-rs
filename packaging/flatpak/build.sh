#!/usr/bin/env bash
# Package a built sai-rs binary as a single-file Flatpak bundle.
#   packaging/flatpak/build.sh <sai-rs binary> <version> <out.flatpak>
# Needs flatpak and the org.gnome.Platform runtime below installed. No SDK
# or flatpak-builder: the binary is already built, this only wraps it.
set -euo pipefail
bin=$1 version=$2 out=$3
id=io.github.darkharasho.SaiRs
runtime=org.gnome.Platform
branch=50
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

flatpak build-init "$work/app" "$id" "$runtime" "$runtime" "$branch"
f=$work/app/files
install -Dm755 "$bin" "$f/bin/sai-rs"
install -Dm644 "$here/$id.desktop" "$f/share/applications/$id.desktop"
for s in 64 128 256 512; do
  install -Dm644 "$root/assets/icons/icon_$s.png" "$f/share/icons/hicolor/${s}x${s}/apps/$id.png"
done
install -Dm644 "$root/assets/logo.svg" "$f/share/icons/hicolor/scalable/apps/$id.svg"
mkdir -p "$f/share/metainfo"
sed -e "s/@VERSION@/$version/" -e "s/@DATE@/$(date -u +%F)/" "$here/$id.metainfo.xml" > "$f/share/metainfo/$id.metainfo.xml"

# The editor works on your files and runs your tools on the host
# (flatpak-spawn --host, via org.freedesktop.Flatpak). The tray icon is a
# StatusNotifierItem (its watcher, and an `org.kde.*` name: Flatpak takes wildcards only after a dot).
flatpak build-finish "$work/app" \
  --command=sai-rs \
  --share=ipc --share=network \
  --socket=wayland --socket=fallback-x11 --device=dri \
  --filesystem=host \
  --talk-name=org.freedesktop.Flatpak \
  --talk-name=org.freedesktop.secrets \
  --talk-name=org.freedesktop.Notifications \
  --talk-name=org.kde.StatusNotifierWatcher \
  --own-name=org.kde.*

flatpak build-export --update-appstream "$work/repo" "$work/app" stable
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo "$work/repo" "$out" "$id" stable
echo "built $out"
