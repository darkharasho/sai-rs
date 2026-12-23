#!/usr/bin/env bash
# Checks that nothing a Shorebird patch can't carry changed since a native iOS release of the phone
# app (mobile/), so a patch built from HEAD can reach it. Native here means:
#   - the Rust core: crates/link* (sai-link, sai-link-mobile), Cargo.toml apart from version
#     lines, Cargo.lock apart from the workspace crates' versions, and rust-toolchain.toml (CI
#     builds the Rust lib with that toolchain);
#   - mobile/rust_builder (cargokit), mobile/ios;
#   - plugins and other dependencies: mobile/pubspec.lock, and mobile/pubspec.yaml apart from its
#     version line;
#   - mobile/assets and mobile/shorebird.yaml (Shorebird refuses asset diffs);
#   - the Flutter version release.yml builds with.
# Exits 0 when nothing did, 1 (listing what) otherwise, 2 when the release has no tag.
# patch.yml runs it before patching; scripts/review-required.sh uses it to tell whether a version
# has to be App Store reviewed.
#
# Usage: shorebird-native-check.sh ios <NAME+NUMBER>
# Compares HEAD with the tag shorebird/ios/<NAME+NUMBER>; needs it locally or on origin.
set -euo pipefail
platform="${1:?ios}" release="${2:?NAME+NUMBER}"
[ "$platform" = ios ] || { echo "::error::Only iOS releases exist for the phone app." >&2; exit 2; }
cd "$(git rev-parse --show-toplevel)"
tag="shorebird/$platform/$release"
git rev-parse -q --verify "refs/tags/$tag" >/dev/null \
  || git fetch -q origin "refs/tags/$tag:refs/tags/$tag" 2>/dev/null \
  || { echo "::error::No tag $tag: $release isn't a shipped native release." >&2; exit 2; }

# A release bumps the workspace version, which the phone's lib doesn't use (the app passes its
# own version in), so version-only changes don't count: in Cargo.toml every hunk made only of
# `version = ` lines, in Cargo.lock the versions of packages without a `source` (the workspace's
# own crates). Anything else in them counts, including a dependency bump for the desktop alone
# (unsure counts as native; patch.yml can skip this check and leave the decision to Shorebird's
# own native diff).
paths=(':(glob)crates/link*/**' ':(exclude,glob)crates/link*/fixtures/**' ':(exclude,glob)crates/link*/tests/**'
  rust-toolchain.toml
  mobile/rust_builder mobile/ios mobile/assets mobile/pubspec.lock mobile/shorebird.yaml)
changed="$(git diff --name-only "$tag" HEAD -- "${paths[@]}")"
changed+=$'\n'"$(git diff --name-only -I'^version = ' "$tag" HEAD -- Cargo.toml)"
# Cargo.lock at REV with each source-less package's version blanked.
lock() {
  git show "$1:Cargo.lock" 2>/dev/null | awk '
    function flush() { if (n) { for (i = 1; i <= n; i++) { l = buf[i]; if (!src && l ~ /^version = /) l = "version = (workspace)"; print l } } n = 0; src = 0 }
    /^\[\[package\]\]$/ { flush() }
    { buf[++n] = $0; if ($0 ~ /^source = /) src = 1 }
    END { flush() }'
}
[ "$(lock "$tag")" = "$(lock HEAD)" ] || changed+=$'\n'"Cargo.lock"
# pubspec.yaml: everything but the version line (the release sets the version from the tag).
changed+=$'\n'"$(git diff --name-only -I'^version:' "$tag" HEAD -- mobile/pubspec.yaml)"
flutter() { git show "$1:.github/workflows/release.yml" | sed -nE 's/^ *FLUTTER_VERSION: *"?([^"]*)"?.*/\1/p' | head -1; }
[ "$(flutter "$tag")" = "$(flutter HEAD)" ] || changed+=$'\n'"Flutter $(flutter "$tag") -> $(flutter HEAD)"
changed="$(sed '/^$/d' <<<"$changed")"
if [ -n "$changed" ]; then
  echo "Changed since $tag, which a patch can't carry:"
  sed 's/^/  /' <<<"$changed" | head -20
  exit 1
fi
echo "Nothing native changed since $tag."
