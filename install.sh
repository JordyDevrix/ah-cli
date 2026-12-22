#!/usr/bin/env bash
# Installs `ah` with everything it needs: build tools, Rust, the binary, PATH and shell completion.
#
#   ./install.sh          from a clone of the repository
#   bash install.sh       from anywhere else: the repository is cloned to a temporary directory
#
# Works on macOS and Linux. Written for bash 3.2 (the version macOS ships).
#
# ah-cli is an unofficial solo project: not made, maintained or sponsored by Albert Heijn.
# Licensed under the AGPL-3.0-or-later; see LICENSE and NOTICE.

set -euo pipefail

REPO="ssh://git@git.clovercloud.cc:443/JordyDevrix/ah-cli.git"

if [ -t 1 ]; then
  BLUE=$'\033[1;38;5;38m' GREEN=$'\033[1;32m' YELLOW=$'\033[1;33m' RED=$'\033[1;31m' DIM=$'\033[2m' RESET=$'\033[0m'
else
  BLUE="" GREEN="" YELLOW="" RED="" DIM="" RESET=""
fi
step() { printf '%s==>%s %s\n' "$BLUE" "$RESET" "$*"; }
ok() { printf '%s ✓%s %s\n' "$GREEN" "$RESET" "$*"; }
note() { printf '%s !%s %s\n' "$YELLOW" "$RESET" "$*"; }
die() { printf '%s ✗%s %s\n' "$RED" "$RESET" "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

OS="$(uname -s)"
case "$OS" in
  Darwin | Linux) ;;
  *) die "Unsupported system: $OS (macOS and Linux are supported)." ;;
esac

# Run as root when needed, without asking for sudo when we already are root.
as_root() {
  if [ "$(id -u)" -eq 0 ]; then "$@"; else sudo "$@"; fi
}

# ----------------------------------------------------------------------------- source

SRC=""
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd || true)"
if [ -n "$SCRIPT_DIR" ] && [ -f "$SCRIPT_DIR/Cargo.toml" ] && grep -q '^name = "ah-cli"' "$SCRIPT_DIR/Cargo.toml"; then
  SRC="$SCRIPT_DIR"
else
  have git || die "git is needed to download ah-cli."
  SRC="$(mktemp -d)/ah-cli"
  step "Downloading ah-cli"
  git clone --quiet --depth 1 "$REPO" "$SRC"
  ok "Downloaded to $SRC"
fi

# Minimum Rust version, from Cargo.toml's rust-version (e.g. "1.88" -> 88)
MIN_RUST_MINOR="$(sed -nE 's/^rust-version = "1\.([0-9]+).*/\1/p' "$SRC/Cargo.toml" | head -n 1)"
MIN_RUST_MINOR="${MIN_RUST_MINOR:-88}"

# ----------------------------------------------------------------------------- C toolchain
# Rust needs the system linker, and the TLS library compiles a little C.

ensure_macos_tools() {
  if xcrun --find clang >/dev/null 2>&1; then
    ok "Xcode command line tools"
    return
  fi
  step "Installing the Xcode command line tools (you may be asked for your password)"
  # Same approach as Homebrew's installer: ask softwareupdate for the CLT package directly.
  local marker="/tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress"
  touch "$marker"
  local label
  label="$(softwareupdate -l 2>/dev/null | grep -E '^[[:space:]]*\* .*Command Line Tools' | sed -E 's/^[[:space:]]*\* (Label: )?//' | tail -n 1 || true)"
  if [ -n "$label" ]; then
    as_root softwareupdate -i "$label" --verbose || true
  fi
  rm -f "$marker"
  if ! xcrun --find clang >/dev/null 2>&1; then
    # Fall back to Apple's installer window and wait for it to finish.
    xcode-select --install >/dev/null 2>&1 || true
    note "Finish the installation in the window that opened; this script continues by itself."
    local waited=0
    until xcrun --find clang >/dev/null 2>&1; do
      sleep 5
      waited=$((waited + 5))
      [ "$waited" -lt 3600 ] || die "Timed out waiting for the Xcode command line tools."
    done
  fi
  ok "Xcode command line tools installed"
}

ensure_linux_tools() {
  if have cc || have gcc || have clang; then
    ok "C compiler"
    return
  fi
  step "Installing a C compiler (you may be asked for your password)"
  if have apt-get; then
    as_root apt-get update -qq >/dev/null && as_root apt-get install -y -qq build-essential curl >/dev/null
  elif have dnf; then
    as_root dnf install -y -q gcc curl
  elif have pacman; then
    as_root pacman -S --noconfirm --needed base-devel curl
  elif have zypper; then
    as_root zypper --non-interactive install gcc curl
  elif have apk; then
    as_root apk add --no-cache build-base curl
  else
    die "No supported package manager found; install a C compiler (gcc or clang) and rerun."
  fi
  ok "C compiler installed"
}

step "Checking build tools"
if [ "$OS" = Darwin ]; then ensure_macos_tools; else ensure_linux_tools; fi

# ----------------------------------------------------------------------------- Rust

# shellcheck disable=SC1091
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"

rust_minor() {
  rustc --version 2>/dev/null | sed -E 's/^rustc 1\.([0-9]+).*/\1/' | grep -E '^[0-9]+$' || echo 0
}

step "Checking Rust"
if have rustup; then
  if [ "$(rust_minor)" -lt "$MIN_RUST_MINOR" ]; then
    step "Updating Rust"
    rustup update stable --no-self-update >/dev/null
    rustup default stable >/dev/null
  fi
elif ! have cargo || [ "$(rust_minor)" -lt "$MIN_RUST_MINOR" ]; then
  # No Rust, or an old one (e.g. from a package manager): install rustup's stable toolchain,
  # which takes precedence via ~/.cargo/bin.
  step "Installing Rust"
  have curl || die "curl is needed to install Rust."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | RUSTUP_INIT_SKIP_PATH_CHECK=yes sh -s -- -y --profile minimal --default-toolchain stable >/dev/null
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi
[ "$(rust_minor)" -ge "$MIN_RUST_MINOR" ] || die "Rust 1.$MIN_RUST_MINOR or newer is needed; found: $(rustc --version 2>/dev/null || echo none)."
ok "$(rustc --version)"

# ----------------------------------------------------------------------------- build

step "Building ah (takes a minute the first time)"
cargo install --path "$SRC" --locked --force --quiet
BIN_DIR="$HOME/.cargo/bin"
[ -x "$BIN_DIR/ah" ] || die "Build finished but $BIN_DIR/ah is missing."
ok "Installed $BIN_DIR/ah"

# ----------------------------------------------------------------------------- PATH

LOGIN_SHELL="$(basename "${SHELL:-}")"
if [ -z "$LOGIN_SHELL" ] || ! have "$LOGIN_SHELL"; then
  LOGIN_SHELL="$( [ "$OS" = Darwin ] && echo zsh || echo bash )"
fi

# The file each shell reads for interactive sessions (macOS terminals start login shells).
case "$LOGIN_SHELL" in
  zsh) RC="$HOME/.zshrc"; PATH_FILES="$HOME/.zshenv $HOME/.zprofile $HOME/.zshrc" ;;
  bash)
    if [ "$OS" = Darwin ]; then RC="$HOME/.bash_profile"; else RC="$HOME/.bashrc"; fi
    PATH_FILES="$HOME/.profile $HOME/.bash_profile $HOME/.bashrc" ;;
  fish) RC=""; PATH_FILES="" ;;
  *) RC="$HOME/.profile"; PATH_FILES="$HOME/.profile" ;;
esac

step "Adding $BIN_DIR to your PATH"
if [ "$LOGIN_SHELL" = fish ]; then
  fish -c "fish_add_path -U '$BIN_DIR'" && ok "PATH set for fish"
else
  already=""
  for f in $PATH_FILES; do
    if [ -f "$f" ] && grep -qE '\.cargo/(bin|env)' "$f"; then already="$f"; fi
  done
  if [ -n "$already" ]; then
    ok "Already in $already"
  else
    printf '\n# Added by the ah-cli installer\nexport PATH="$HOME/.cargo/bin:$PATH"\n' >>"$RC"
    ok "Added to $RC"
  fi
fi
export PATH="$BIN_DIR:$PATH"

# ----------------------------------------------------------------------------- completion

step "Installing shell completion"
case "$LOGIN_SHELL" in
  bash | zsh | fish)
    SHELL="$(command -v "$LOGIN_SHELL")" "$BIN_DIR/ah" completion "$LOGIN_SHELL" --install >/dev/null
    ok "Tab completion for $LOGIN_SHELL" ;;
  *) note "No completion for $LOGIN_SHELL (supported: bash, zsh, fish)." ;;
esac

# ----------------------------------------------------------------------------- done

printf '\n%sah is installed.%s Try: %sah search hagelslag%s, %sah bonus%s, or just %sah%s\n' \
  "$GREEN" "$RESET" "$BLUE" "$RESET" "$BLUE" "$RESET" "$BLUE" "$RESET"
printf '%sah-cli is an unofficial solo project: not made, maintained or sponsored by Albert Heijn.%s\n' "$DIM" "$RESET"

# Start a fresh shell so the PATH and completion work right away, without opening a new terminal.
if [ -t 0 ] && [ -t 1 ] && [ -z "${AH_INSTALL_NO_EXEC:-}" ] && have "$LOGIN_SHELL"; then
  printf '%sStarting a new %s session so it works right away…%s\n' "$DIM" "$LOGIN_SHELL" "$RESET"
  exec "$(command -v "$LOGIN_SHELL")" -l
fi
