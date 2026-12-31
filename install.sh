#!/usr/bin/env bash
# Installs crossweave's native `cw` binary and links its commands into a
# directory on your PATH: cw, cx and crossweave.
#
# One-liner (prebuilt binary for Linux and macOS, x86_64 and arm64; clones and
# builds with cargo only when no prebuilt binary can be downloaded):
#   curl -fsSL https://raw.githubusercontent.com/uhuntu/crossweave/master/install.sh | bash
#
# From a clone (builds with cargo; without cargo it downloads the prebuilt
# binary instead):
#   ./install.sh
set -euo pipefail

# On Git-for-Windows/MSYS, `ln -sf` defaults to copying instead of creating a
# real symlink unless told otherwise -- this asks for a real one (still needs
# Developer Mode or admin; the check further down falls back to a launcher
# if even that isn't available). Meaningless outside MSYS, so harmless
# elsewhere.
export MSYS="${MSYS:-}${MSYS:+ }winsymlinks:nativestrict"

REPO_URL="${CROSSWEAVE_REPO_URL:-https://github.com/uhuntu/crossweave.git}"
BIN_DIR="${CROSSWEAVE_BIN_DIR:-$HOME/.local/bin}"

# When piped via `curl | bash`, there's no script file, so BASH_SOURCE[0] is
# unset (not just non-matching) -- guard the lookup instead of dereferencing
# it directly under `set -u`.
SOURCE_PATH="${BASH_SOURCE[0]:-}"

# Prebuilt binaries come from GitHub Releases (see .github/workflows/release.yml).
# CROSSWEAVE_RELEASE_BASE overrides the download base URL (mirror or test
# server); CROSSWEAVE_NO_PREBUILT=1 skips this path entirely. Prints the
# installed path on success; prints nothing and returns 1 on any failure so
# callers can fall back to building from source.
fetch_prebuilt() {
  [[ -z "${CROSSWEAVE_NO_PREBUILT:-}" ]] || return 1
  local os arch target ext="" base dest_dir dest tmp expected actual
  os="$(uname -s)"; arch="$(uname -m)"
  # The Linux assets are static musl binaries named -unknown-linux-gnu.
  case "$os/$arch" in
    Linux/x86_64) target="x86_64-unknown-linux-gnu" ;;
    Linux/aarch64|Linux/arm64) target="aarch64-unknown-linux-gnu" ;;
    Darwin/x86_64) target="x86_64-apple-darwin" ;;
    Darwin/arm64|Darwin/aarch64) target="aarch64-apple-darwin" ;;
    MINGW*/x86_64|MSYS*/x86_64|CYGWIN*/x86_64) target="x86_64-pc-windows-msvc"; ext=".exe" ;;
    MINGW*/aarch64|MSYS*/aarch64|CYGWIN*/aarch64|MINGW*/arm64|MSYS*/arm64|CYGWIN*/arm64)
      target="aarch64-pc-windows-msvc"; ext=".exe" ;;
    *) return 1 ;;
  esac
  base="${CROSSWEAVE_RELEASE_BASE:-https://github.com/uhuntu/crossweave/releases/latest/download}"
  base="${base%/}"
  dest_dir="$HOME/.local/share/crossweave-bin"
  dest="$dest_dir/cw$ext"
  mkdir -p "$dest_dir" || return 1
  tmp="$(mktemp "$dest_dir/.cw.XXXXXXXX")" || return 1
  if command -v curl >/dev/null 2>&1; then
    # --retry alone skips non-"transient" failures like mid-transfer TLS resets
    # (curl 56); --retry-all-errors covers them but needs curl >= 7.71, and
    # older curl rejects the unknown flag, so probe before using it.
    if curl --retry-all-errors --version >/dev/null 2>&1; then
      fetch() { curl -fsSL --retry 3 --retry-delay 2 --retry-all-errors -o "$2" "$1"; }
    else
      fetch() { curl -fsSL --retry 3 --retry-delay 2 -o "$2" "$1"; }
    fi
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
  # A valid checksum does not guarantee the binary runs on this host.
  if ! chmod +x "$tmp" || { [[ "$os" == Linux ]] && ! "$tmp" --version >/dev/null; }; then
    echo "crossweave: downloaded binary cannot run on this host, skipping it." >&2
    rm -f "$tmp"; return 1
  fi
  mv -f "$tmp" "$dest" || return 1
  printf '%s' "$dest"
}

find_cargo() {
  if command -v cargo >/dev/null 2>&1; then
    command -v cargo
  elif [[ -x "$HOME/.cargo/bin/cargo" ]]; then
    printf '%s' "$HOME/.cargo/bin/cargo"
  else
    return 1
  fi
}

no_install() {
  echo "crossweave: could not install cw: no prebuilt binary could be downloaded for" \
    "$(uname -s)/$(uname -m), and cargo is not installed to build it." >&2
  echo "  Install Rust from https://rustup.rs and run ./install.sh in a clone of" \
    "$REPO_URL, or download a binary from https://github.com/uhuntu/crossweave/releases." >&2
  exit 1
}

SCRIPT_DIR=""
if [[ -n "$SOURCE_PATH" && -f "$(dirname "$SOURCE_PATH")/rust/Cargo.toml" ]]; then
  SCRIPT_DIR="$(cd "$(dirname "$SOURCE_PATH")" && pwd)"
fi

RUST_BIN=""
if [[ -n "$SCRIPT_DIR" ]]; then
  # Running from a clone: build it.
  if CARGO_BIN="$(find_cargo)"; then
    echo "Building cw (release)..."
    "$CARGO_BIN" build --manifest-path "$SCRIPT_DIR/rust/Cargo.toml" --release --locked
    target_dir="${CARGO_TARGET_DIR:-$SCRIPT_DIR/rust/target}"
    for cand in "$target_dir/release/cw.exe" "$target_dir/release/cw"; do
      if [[ -x "$cand" ]]; then RUST_BIN="$cand"; break; fi
    done
    [[ -n "$RUST_BIN" ]] || { echo "crossweave: cargo built no cw binary in $target_dir/release" >&2; exit 1; }
  else
    echo "crossweave: cargo not found; downloading the prebuilt cw binary instead." >&2
    RUST_BIN="$(fetch_prebuilt)" || no_install
  fi
elif echo "Downloading prebuilt cw binary..." >&2 && RUST_BIN="$(fetch_prebuilt)"; then
  : # no clone needed
else
  echo "crossweave: no prebuilt binary available; cloning the repo to build it." >&2
  # Not running from inside a clone -- fetch one first, then re-run from there.
  REPO_DIR="${CROSSWEAVE_REPO_DIR:-$HOME/.local/share/crossweave}"
  find_cargo >/dev/null || no_install
  if [[ -d "$REPO_DIR/.git" ]]; then
    git -C "$REPO_DIR" pull --ff-only
  else
    git clone --depth 1 "$REPO_URL" "$REPO_DIR"
  fi
  exec "$REPO_DIR/install.sh"
fi

mkdir -p "$BIN_DIR"

# A path like /c/Users/... means something to MSYS's own tools, but a native
# Windows program sees a leading "/" as "root of the current drive" -- so a
# path we're about to embed in a launcher script needs converting to a real
# Windows path first. `pwd -W` is Git-for-Windows/MSYS only; elsewhere (real
# POSIX) the path is already fine as-is.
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

# Symlinks $dst to the cw binary. Where symlinks are unavailable (Windows
# without Developer Mode, where `ln -s` copies), writes a small launcher
# instead; it names the command in CW_PROG, which cw reads in place of argv[0].
link_cw() {
  local name="$1" dst="$BIN_DIR/$1"
  rm -f "$dst"
  ln -sf "$RUST_BIN" "$dst" || true
  if [[ -L "$dst" ]]; then
    echo "linked $dst -> $RUST_BIN"
    return
  fi
  local escaped
  escaped="$(to_native_path "$RUST_BIN" | sed "s/'/'\\\\''/g")"
  rm -f "$dst"
  printf '#!/usr/bin/env bash\n# crossweave launcher\nCW_PROG=%s exec '\''%s'\'' "$@"\n' \
    "$name" "$escaped" > "$dst"
  chmod +x "$dst"
  echo "linked $dst -> $RUST_BIN (launcher)"
}

# Whether $dst is a crossweave command from an earlier install (a link to a cw
# binary or to the old Python bin/ shims, a dangling link, an old launcher or
# pip console script) rather than another program's file of the same name.
is_ours() {
  local dst="$1" target
  if [[ -L "$dst" ]]; then
    [[ -e "$dst" ]] || return 0
    target="$(readlink "$dst" || true)"
    [[ "$target" == "$RUST_BIN" || "$target" == *crossweave* ]]
    return
  fi
  [[ -f "$dst" ]] && grep -Fqs crossweave "$dst"
}

# cw and cx are short or generic enough that something else may own them --
# leave a foreign file be.
for name in cw cx; do
  dst="$BIN_DIR/$name"
  if [[ -e "$dst" || -L "$dst" ]] && ! is_ours "$dst"; then
    echo "Warning: $dst already exists; leaving it unchanged" >&2
  else
    link_cw "$name"
  fi
done

# crossweave is the self-named command.
link_cw crossweave

# Earlier releases also linked these names. Remove links or launchers this
# installer created; leave anything owned by another tool.
for name in clisweave aim aimux ai ai-sessions; do
  dst="$BIN_DIR/$name"
  if [[ -L "$dst" ]]; then
    target="$(readlink "$dst" || true)"
    if [[ "$target" == *crossweave* ]]; then
      rm -f "$dst"
      echo "removed legacy $dst"
    fi
  elif [[ -f "$dst" ]] && grep -Fqs crossweave "$dst"; then
    rm -f "$dst"
    echo "removed legacy $dst"
  fi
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
  [[ -n "$SCRIPT_DIR" && -d "$src" ]] || return 0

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
