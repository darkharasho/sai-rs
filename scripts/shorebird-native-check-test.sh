#!/usr/bin/env bash
# Checks scripts/shorebird-native-check.sh in a scratch repo: a release's version bump (Cargo.toml
# version lines, the workspace crates' versions in Cargo.lock, pubspec.yaml's version) isn't native;
# a dependency bump, another Cargo.toml change or a crates/link change is. Run by ci.yml; exits 1
# on any wrong answer.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(mktemp -d)" && trap 'rm -rf "$repo"' EXIT
cd "$repo"
git init -q -b main .
git config user.name test && git config user.email test@example.invalid
mkdir -p scripts .github/workflows crates/link/src mobile
cp "$here/shorebird-native-check.sh" scripts/
printf 'env:\n  FLUTTER_VERSION: "3.47.9"\n' > .github/workflows/release.yml
printf 'pub fn a() {}\n' > crates/link/src/lib.rs
printf 'name: sai_rs\nversion: 0.6.0+1\n' > mobile/pubspec.yaml
cargo_toml() {
  printf '[workspace]\nmembers = ["crates/*"]\n\n[workspace.package]\nversion = "%s"\nedition = "2024"\n\n[workspace.dependencies]\nserde = "%s"\n' "$1" "$2"
}
cargo_lock() {
  printf 'version = 4\n\n[[package]]\nname = "sai-link"\nversion = "%s"\ndependencies = [\n "serde",\n]\n\n' "$1"
  printf '[[package]]\nname = "serde"\nversion = "%s"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "%s"\n' "$2" "$3"
}
cargo_toml 0.6.0 1.0 > Cargo.toml
cargo_lock 0.6.0 1.0.200 aaaa > Cargo.lock
git add -A && git commit -qm release && git tag shorebird/ios/0.6.0+1

fail=0
# expect WANT_EXIT DESCRIPTION: run the check at HEAD, then reset to the release.
expect() {
  git add -A && git commit -qm change
  local got=0 out
  out="$(scripts/shorebird-native-check.sh ios 0.6.0+1 2>&1)" || got=$?
  if [ "$got" != "$1" ]; then
    echo "FAIL: $2: exit $got, wanted $1"
    sed 's/^/  /' <<<"$out"
    fail=1
  else
    echo "ok: $2"
  fi
  git reset -q --hard shorebird/ios/0.6.0+1
}

cargo_toml 0.7.0 1.0 > Cargo.toml
cargo_lock 0.7.0 1.0.200 aaaa > Cargo.lock
sed -i 's/^version: .*/version: 0.7.0+2/' mobile/pubspec.yaml
expect 0 "version bump only"

cargo_lock 0.6.0 1.0.201 bbbb > Cargo.lock
expect 1 "dependency bump in Cargo.lock"

cargo_toml 0.6.0 1.1 > Cargo.toml
expect 1 "dependency change in Cargo.toml"

cargo_toml 0.7.0 1.0 > Cargo.toml
cargo_lock 0.7.0 1.0.201 bbbb > Cargo.lock
expect 1 "version bump with a dependency bump"

printf 'pub fn b() {}\n' > crates/link/src/lib.rs
expect 1 "crates/link change"

exit "$fail"
