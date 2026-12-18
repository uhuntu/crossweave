#!/usr/bin/env bash
# Run from the repository root with the staged release assets in dist/.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home" CROSSWEAVE_BIN_DIR="$tmp/bin"
export PATH="$CROSSWEAVE_BIN_DIR:$PATH" CROSSWEAVE_RELEASE_BASE="file://$tmp"
asset=cw-x86_64-unknown-linux-gnu
cp "dist/$asset" "dist/$asset.sha256" "$tmp/"
bash < install.sh
cw --version
cmp "$CROSSWEAVE_BIN_DIR/cw" "dist/$asset"

# A matching digest alone must not let an incompatible executable replace cw.
printf '#!/bin/sh\nexit 127\n' > "$tmp/$asset"
sha256sum "$tmp/$asset" > "$tmp/$asset.sha256"
if cw update > "$tmp/log" 2>&1; then
  echo 'Unexpectedly accepted a broken binary' >&2
  exit 1
fi
grep -F 'keeping current version' "$tmp/log" || { cat "$tmp/log"; exit 1; }
cmp "$CROSSWEAVE_BIN_DIR/cw" "dist/$asset"
cw --version
