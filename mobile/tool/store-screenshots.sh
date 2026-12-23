#!/usr/bin/env bash
# Render the App Store screenshots into mobile/store/screenshots/
# (iPhone 6.9" 1320x2868, iPad 13" 2064x2752) from the real app widgets
# over fake data. Run on Linux (the fedora44-build distrobox) so the text
# renders like the goldens.
set -euo pipefail
cd "$(dirname "$0")/.."
flutter test test_store/screenshots_test.dart "$@"
for f in store/screenshots/*.png; do
  python3 -c 'import struct,sys
d=open(sys.argv[1],"rb").read(24)
w,h=struct.unpack(">II",d[16:24])
print(f"{sys.argv[1]}: {w}x{h}")' "$f"
done
