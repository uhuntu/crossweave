#!/usr/bin/env bash
# Smoke-test a core-only cw build (--no-default-features): the five core
# capabilities work, and optional extension commands fail with a clear message.
# Usage: ci/core-smoke.sh [path-to-cw]
set -euo pipefail
bin="${1:-rust/target/debug/cw}"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp" NO_COLOR=1 TERM=dumb CW_AUTO=off CW_CONTEXT=off

"$bin" --help > "$tmp/help"
grep -F 'Optional extensions in this build: none.' "$tmp/help" >/dev/null

"$bin" doctor > "$tmp/doctor"
grep -F 'claude     missing 0 sessions' "$tmp/doctor" >/dev/null
grep -F 'kiro       missing 0 sessions' "$tmp/doctor" >/dev/null

check_missing() {
  local expected="$1"
  shift
  if "$bin" "$@" > "$tmp/out" 2> "$tmp/err"; then
    echo "cw $* unexpectedly succeeded in a core-only build" >&2
    exit 1
  fi
  grep -F "$expected" "$tmp/err" >/dev/null || {
    echo "cw $* did not mention: $expected" >&2
    cat "$tmp/err" >&2
    exit 1
  }
}

check_missing "requires the 'vault' extension" note 1
check_missing "requires the 'mail' extension" mail status
check_missing "requires the 'web' extension" web
check_missing "requires a build with the 'machines' feature" sessions --machines
