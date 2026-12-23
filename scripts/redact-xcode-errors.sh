#!/usr/bin/env bash
# Prints the `error:` lines of an Xcode log (at most 20) with nothing that could carry a name:
# certificate subjects and team names are a personal name for an individual Apple account, and
# that must never reach a public CI log.
#   - A line about signing (team, account, certificate, identity, profile, signing,
#     provisioning) or with a further `:` after the error prefix (as in
#     `Apple Distribution: <name>`) is replaced whole.
#   - Any other line is cut at its first quote or bracket ("  “  '  (  [  <), where names go.
#   - Whatever precedes `error:` (paths, timestamps) is dropped.
# Unquoted names elsewhere can't be told apart; reproduce locally for the full message.
#
# Usage: redact-xcode-errors.sh <log file>   (or the log on stdin)
# Tested by scripts/redact-xcode-errors-test.sh (ci.yml).
set -euo pipefail
withheld='error: [signing error — details withheld; reproduce locally]'
n=0
while IFS= read -r line || [ -n "$line" ]; do
  case "$line" in *error:*) ;; *) continue ;; esac
  n=$((n + 1))
  [ "$n" -le 20 ] || break
  rest="${line#*error:}"
  if grep -qiE 'team|account|certificate|identity|profile|signing|provisioning' <<<"$rest" \
    || [[ "$rest" == *:* ]]; then
    echo "$withheld"
  else
    echo "error:$(sed -E 's/["“'\''(\[<].*$//' <<<"$rest")"
  fi
done < "${1:-/dev/stdin}"
