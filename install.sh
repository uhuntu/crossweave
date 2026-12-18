#!/usr/bin/env bash
# Symlinks Crossweave's commands (cw, cx, plus compatibility aliases)
# into a directory on your PATH.
#
# Run after cloning:
#   ./install.sh
#
# Or as a one-liner, which clones the repo first:
#   curl -fsSL https://raw.githubusercontent.com/uhuntu/crossweave/master/install.sh | bash
set -euo pipefail

# On Git-for-Windows/MSYS, `ln -sf` defaults to copying instead of creating a
# real symlink unless told otherwise -- this asks for a real one (still needs
# Developer Mode or admin; the check further down falls back to a launcher
# if even that isn't available). Meaningless outside MSYS, so harmless
# elsewhere.
export MSYS="${MSYS:-}${MSYS:+ }winsymlinks:nativestrict"

REPO_URL="${CROSSWEAVE_REPO_URL:-https://github.com/uhuntu/crossweave.git}"
BIN_DIR="${CROSSWEAVE_BIN_DIR:-${CLISWEAVE_BIN_DIR:-${AIMUX_BIN_DIR:-$HOME/.local/bin}}}"

# When piped via `curl | bash`, there's no script file, so BASH_SOURCE[0] is
# unset (not just non-matching) -- guard the lookup instead of dereferencing
# it directly under `set -u`.
SOURCE_PATH="${BASH_SOURCE[0]:-}"

# Prebuilt binaries come from GitHub Releases (see .github/workflows/release.yml).
# CROSSWEAVE_RELEASE_BASE overrides the download base URL (mirror or test
# server); CROSSWEAVE_NO_PREBUILT=1 skips this path entirely. Prints the
# installed path on success; prints nothing and returns 1 on any failure so
# callers can fall back to cloning and building.
fetch_prebuilt() {
  [[ -z "${CROSSWEAVE_NO_PREBUILT:-}" ]] || return 1
  local os arch target ext="" base dest_dir dest tmp expected actual
  os="$(uname -s)"; arch="$(uname -m)"
  case "$os/$arch" in
    Linux/x86_64) target="x86_64-unknown-linux-gnu" ;;
    Darwin/x86_64) target="x86_64-apple-darwin" ;;
    Darwin/arm64|Darwin/aarch64) target="aarch64-apple-darwin" ;;
    MINGW*/x86_64|MSYS*/x86_64|CYGWIN*/x86_64) target="x86_64-pc-windows-msvc"; ext=".exe" ;;
    *) return 1 ;;
  esac
  base="${CROSSWEAVE_RELEASE_BASE:-https://github.com/uhuntu/crossweave/releases/latest/download}"
  base="${base%/}"
  dest_dir="$HOME/.local/share/crossweave-bin"
  dest="$dest_dir/cw$ext"
  mkdir -p "$dest_dir" || return 1
  tmp="$(mktemp "$dest_dir/.cw.XXXXXXXX")" || return 1
  if command -v curl >/dev/null 2>&1; then
    fetch() { curl -fsSL --retry 3 --retry-delay 2 -o "$2" "$1"; }
  elif command -v wget >/dev/null 2>&1; then
    fetch() { wget -q -t 3 -O "$2" "$1"; }
  else
    rm -f "$tmp"; return 1
  fi
  if ! fetch "$base/cw-$target$ext.sha256" "$tmp.sha" >&2 || ! fetch "$base/cw-$target$ext" "$tmp" >&2; then
    rm -f "$tmp" "$tmp.sha"; return 1
  fi
  expected="$(tr -d '[:space:]' < "$tmp.sha" | cut -c1-64 | tr 'A-F' 'a-f')"
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$tmp" | cut -d' ' -f1)"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$tmp" | cut -d' ' -f1)"
  else
    rm -f "$tmp" "$tmp.sha"; return 1
  fi
  rm -f "$tmp.sha"
  if [[ -z "$expected" || "$actual" != "$expected" ]]; then
    echo "crossweave: checksum mismatch for the downloaded binary; ignoring it." >&2
    rm -f "$tmp"; return 1
  fi
  # A valid checksum does not guarantee compatibility with the host libc.
  if ! chmod +x "$tmp" || { [[ "$os" == Linux ]] && ! "$tmp" --version >/dev/null; }; then
    echo "crossweave: downloaded binary cannot run on this host, skipping it." >&2
    rm -f "$tmp"; return 1
  fi
  mv -f "$tmp" "$dest" || return 1
  printf '%s' "$dest"
}

PREBUILT_BIN=""
SCRIPT_DIR=""
if [[ -n "$SOURCE_PATH" && -f "$(dirname "$SOURCE_PATH")/bin/cw" ]]; then
  SCRIPT_DIR="$(cd "$(dirname "$SOURCE_PATH")" && pwd)"
elif echo "Downloading prebuilt cw binary..." >&2 && PREBUILT_BIN="$(fetch_prebuilt)"; then
  : # no clone needed; SCRIPT_DIR stays empty
else
  echo "crossweave: no prebuilt binary available; falling back to cloning the repo." >&2
  # Not running from inside a clone -- fetch one first, then re-run from there.
  REPO_DIR="${CROSSWEAVE_REPO_DIR:-${CLISWEAVE_REPO_DIR:-${AIMUX_REPO_DIR:-$HOME/.local/share/crossweave}}}"
  if [[ -d "$REPO_DIR/.git" ]]; then
    git -C "$REPO_DIR" pull --ff-only
  else
    git clone --depth 1 "$REPO_URL" "$REPO_DIR"
  fi
  exec "$REPO_DIR/install.sh"
fi

mkdir -p "$BIN_DIR"

# A path like /c/Users/... means something to MSYS's own tools, but native
# Windows Python sees a leading "/" as "root of the current drive" and
# mangles it -- so a path we're about to embed in a launcher script (as
# opposed to passing as argv, which MSYS translates automatically) needs
# converting to a real Windows path first. `pwd -W` is Git-for-Windows/MSYS
# only; elsewhere (real POSIX) the path is already fine as-is.
to_native_path() {
  local p="$1" dir base winpath
  dir="$(dirname "$p")"
  base="$(basename "$p")"
  if winpath="$(cd "$dir" 2>/dev/null && pwd -W 2>/dev/null)"; then
    printf '%s/%s' "$winpath" "$base"
  else
    printf '%s' "$p"
  fi
}

link_or_launcher() {
  local src="$1" dst="$2"
  ln -sf "$src" "$dst" || true
  if [[ -n "$RUST_BIN" && "$src" == "$RUST_BIN" ]]; then
    if [[ -L "$dst" ]]; then
      echo "linked $dst -> $src"
      return
    fi
    local native escaped
    native="$(to_native_path "$src")"
    escaped="$(printf '%s' "$native" | sed "s/'/'\\\\''/g")"
    rm -f "$dst"
    printf '#!/usr/bin/env bash\nexec '\''%s'\'' "$@"\n' "$escaped" > "$dst"
    chmod +x "$dst"
    echo "linked $dst -> $src (launcher)"
    return
  fi
  if [[ -L "$dst" && -z "$PY_LAUNCHER" ]]; then
    echo "linked $dst -> $src"
    return
  fi
  # Fallback: either ln -sf didn't produce a real symlink (e.g. no Windows
  # symlink privilege) or the plain `python3` shebang isn't usable. Either
  # way, replace $dst with a launcher that runs $src fresh every time (so
  # the clone stays the source of truth, same as a symlink would).
  local py="${PY_LAUNCHER:-python3}"
  local native escaped
  native="$(to_native_path "$src")"
  escaped="$(printf '%s' "$native" | sed "s/\\\\/\\\\\\\\/g; s/'/\\\\'/g")"
  rm -f "$dst"
  printf '#!%s\nimport runpy\nrunpy.run_path(%s, run_name="__main__")\n' \
    "$py" "'$escaped'" > "$dst"
  chmod +x "$dst"
  echo "linked $dst -> $src (launcher)"
}

RUST_BIN="$PREBUILT_BIN"
CARGO_BIN=""
if [[ -z "$RUST_BIN" && -z "${CROSSWEAVE_NO_RUST:-}" && -n "$SCRIPT_DIR" && -f "$SCRIPT_DIR/rust/Cargo.toml" ]]; then
  if command -v cargo >/dev/null 2>&1; then
    CARGO_BIN="$(command -v cargo)"
  elif [[ -x "$HOME/.cargo/bin/cargo" ]]; then
    CARGO_BIN="$HOME/.cargo/bin/cargo"
  fi
fi
if [[ -n "$CARGO_BIN" ]]; then
  echo "Building native Rust binary (release)..."
  "$CARGO_BIN" build --manifest-path "$SCRIPT_DIR/rust/Cargo.toml" --release --locked
  if [[ -x "$SCRIPT_DIR/rust/target/release/cw.exe" ]]; then
    RUST_BIN="$SCRIPT_DIR/rust/target/release/cw.exe"
  elif [[ -x "$SCRIPT_DIR/rust/target/release/cw" ]]; then
    RUST_BIN="$SCRIPT_DIR/rust/target/release/cw"
  fi
fi

# Running from a clone without a usable cargo build: a prebuilt binary still
# beats requiring Python.
if [[ -z "$RUST_BIN" && -z "${CROSSWEAVE_NO_RUST:-}" ]]; then
  RUST_BIN="$(fetch_prebuilt || true)"
fi

# On Windows, `ln -sf` needs symlink privilege (Developer Mode) or it silently
# falls back to *copying* the file -- which breaks the shims, since they
# locate their package by resolving their own realpath. And the `python3`
# name on PATH is sometimes a no-op Microsoft Store stub even when a real
# interpreter is installed as `python`. Detect both and fall back to a tiny
# launcher that hardcodes a working interpreter and the real script's path,
# instead of depending on symlink support or the `python3` name resolving.
PY_LAUNCHER=""
usable_python() {
  "$1" -c 'import sys; sys.exit(sys.version_info < (3, 9))' >/dev/null 2>&1
}
if [[ -z "$RUST_BIN" ]] && ! usable_python python3; then
  for cand in python python3.14 python3.13 python3.12 python3.11 python3.10 python3.9; do
    if command -v "$cand" >/dev/null 2>&1 && usable_python "$cand"; then
      PY_LAUNCHER="$(command -v "$cand")"
      break
    fi
  done
fi
if [[ -z "$RUST_BIN" && -z "$PY_LAUNCHER" ]] && ! usable_python python3; then
  echo "crossweave: source installation requires Python 3.9+ or Cargo." >&2
  exit 1
fi
CW_TARGET="${RUST_BIN:-$SCRIPT_DIR/bin/cw}"
CX_TARGET="${RUST_BIN:-$SCRIPT_DIR/bin/cx}"

is_own_or_dangling_link() {
  local dst="$1"
  [[ -L "$dst" ]] || return 1
  if [[ ! -e "$dst" ]]; then
    return 0
  fi
  local target
  target="$(readlink "$dst" || true)"
  [[ "$target" == *crossweave* ]]
}

# `cw` is short enough that something else may already own it -- leave it be
if [[ ( -e "$BIN_DIR/cw" || -L "$BIN_DIR/cw" ) ]] && ! is_own_or_dangling_link "$BIN_DIR/cw"; then
  echo "Warning: $BIN_DIR/cw already exists; leaving it unchanged" >&2
else
  link_or_launcher "$CW_TARGET" "$BIN_DIR/cw"
fi

# cx is the mark's own name (X is cross); same takeover guard as cw
if [[ ( -e "$BIN_DIR/cx" || -L "$BIN_DIR/cx" ) ]] && ! is_own_or_dangling_link "$BIN_DIR/cx"; then
  echo "Warning: $BIN_DIR/cx already exists; leaving it unchanged" >&2
else
  link_or_launcher "$CX_TARGET" "$BIN_DIR/cx"
fi

# crossweave is the self-named command; clisweave/aim/aimux are compatibility
# aliases from the earlier names. ai-sessions is deliberately NOT linked
# anymore: an active PyPI package of the same name owns that word, and
# `cw sessions` / `cw resume` is the same surface.
for alias_name in crossweave clisweave aim aimux; do
  link_or_launcher "$CW_TARGET" "$BIN_DIR/$alias_name"
done

add_to_path_rc() {
  local bin_dir="$1"
  local rc_file="" line=""
  case "${SHELL:-}" in
    */zsh)
      rc_file="$HOME/.zshrc"
      line="export PATH=\"$bin_dir:\$PATH\""
      ;;
    */bash)
      if [[ -f "$HOME/.bash_profile" && ! -f "$HOME/.bashrc" ]]; then
        rc_file="$HOME/.bash_profile"
      else
        rc_file="$HOME/.bashrc"
      fi
      line="export PATH=\"$bin_dir:\$PATH\""
      ;;
    */fish)
      rc_file="$HOME/.config/fish/config.fish"
      line="fish_add_path \"$bin_dir\""
      ;;
    *)
      rc_file="$HOME/.profile"
      line="export PATH=\"$bin_dir:\$PATH\""
      ;;
  esac

  mkdir -p "$(dirname "$rc_file")"
  if [[ -f "$rc_file" ]] && grep -Fq "$bin_dir" "$rc_file"; then
    echo "Note: $bin_dir is already referenced in $rc_file (restart your shell or run: source $rc_file)"
    return
  fi

  printf '\n# Added by crossweave installer\n%s\n' "$line" >> "$rc_file"
  echo "Added $bin_dir to PATH in $rc_file"
  echo "Restart your shell or run: source $rc_file"
}

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) add_to_path_rc "$BIN_DIR" ;;
esac

install_omarchy_plugin() {
  local src="$SCRIPT_DIR/packaging/omarchy-plugin/hunt.crossweave"
  local dst="$HOME/.config/omarchy/plugins/hunt.crossweave"
  command -v omarchy >/dev/null 2>&1 || return 0
  [[ -d "$src" ]] || return 0

  mkdir -p "$HOME/.config/omarchy/plugins"
  # Omarchy's plugin validator rejects symlinks, so copy the plugin folder.
  rm -rf "$dst"
  cp -a "$src" "$dst"
  echo "installed $dst"
  omarchy plugin enable hunt.crossweave >/dev/null 2>&1 || true
  omarchy bar put hunt.crossweave --section right >/dev/null 2>&1 || true
}

install_omarchy_plugin

echo "Done. Try: cw --help"
