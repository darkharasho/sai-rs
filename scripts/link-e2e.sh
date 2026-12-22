#!/usr/bin/env bash
# End-to-end tests of sai-link against a local relay (`wrangler dev`).
# Runs the #[ignore]d relay tests with SAI_LINK_RELAY pointed at it.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
port="${LINK_E2E_PORT:-8799}"
log="$(mktemp -t link-e2e-wrangler.XXXXXX.log)"
# Fresh state each run: the rate limiter (30 connects/min) persists otherwise.
state="$(mktemp -d -t link-e2e-state.XXXXXX)"

cd "$root/relay"
[ -d node_modules ] || npm ci

# Own process group, so the trap takes down wrangler and its workerd child.
setsid npx wrangler dev --port "$port" --ip 127.0.0.1 --persist-to "$state" >"$log" 2>&1 &
pid=$!
cleanup() {
    kill -TERM -- "-$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    rm -rf "$log" "$state"
}
trap cleanup EXIT INT TERM

for _ in $(seq 1 120); do
    if curl -fsS "http://127.0.0.1:$port/" >/dev/null 2>&1; then
        break
    fi
    if ! kill -0 "$pid" 2>/dev/null; then
        echo "wrangler dev exited:" >&2
        cat "$log" >&2
        exit 1
    fi
    sleep 0.5
done
if ! curl -fsS "http://127.0.0.1:$port/" >/dev/null 2>&1; then
    echo "relay did not answer on :$port" >&2
    cat "$log" >&2
    exit 1
fi

cd "$root"
SAI_LINK_RELAY="ws://127.0.0.1:$port" cargo test -j 4 -p sai-link -- --ignored "$@"
