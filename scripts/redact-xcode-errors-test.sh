#!/usr/bin/env bash
# Checks scripts/redact-xcode-errors.sh on fixture lines: no fixture name survives, and the
# expected output matches. Run by ci.yml; exits 1 on any difference.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
log="$(mktemp)" && trap 'rm -f "$log"' EXIT
cat > "$log" <<'LOG'
note: Using new build system
error: exportArchive: Couldn't find a match for 'Jane Doe'
error: exportArchive: couldn't find the app's bundle 'Jane Doe'
error: No signing certificate "iOS Distribution" found for Jane Doe
error: Team "Jane Doe" does not have permission
error: Your team (Jane Doe) has no devices
error: Apple Distribution: Jane Doe (ABCDE12345) has expired
error: Provisioning profile doesn't match Jane Doe
error: The operation couldn't be completed. 'Jane Doe
error: Unbalanced “Jane Doe
error: Archive at path [Jane Doe] is invalid
error: Unexpected value <Jane Doe>
2026-12-23 ** EXPORT FAILED ** error: build stopped (Jane Doe)
error: The archive is missing
LOG
expected="$(cat <<'OUT'
error: [signing error — details withheld; reproduce locally]
error: [signing error — details withheld; reproduce locally]
error: [signing error — details withheld; reproduce locally]
error: [signing error — details withheld; reproduce locally]
error: [signing error — details withheld; reproduce locally]
error: [signing error — details withheld; reproduce locally]
error: [signing error — details withheld; reproduce locally]
error: The operation couldn
error: Unbalanced 
error: Archive at path 
error: Unexpected value 
error: build stopped 
error: The archive is missing
OUT
)"
got="$("$here/redact-xcode-errors.sh" "$log")"
if grep -q 'Jane\|Doe\|ABCDE' <<<"$got"; then
  echo "redact-xcode-errors.sh let a name through:"; echo "$got"; exit 1
fi
if [ "$got" != "$expected" ]; then
  echo "redact-xcode-errors.sh output differs:"; diff <(echo "$expected") <(echo "$got") || true; exit 1
fi
# At most 20 lines.
[ "$(yes 'error: plain' | head -50 | "$here/redact-xcode-errors.sh" | wc -l)" -eq 20 ] \
  || { echo "redact-xcode-errors.sh printed more than 20 lines"; exit 1; }
echo "redact-xcode-errors.sh: ok"
