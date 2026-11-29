#!/bin/sh
# Keelson installer for Linux and macOS.
#   curl -fsSL https://raw.githubusercontent.com/ossmalaysia/keelson/main/install.sh | sh
# Options (environment): KEELSON_VERSION=v0.0.1  KEELSON_INSTALL_DIR=/path
set -eu

REPO="ossmalaysia/keelson"
os=$(uname -s)
arch=$(uname -m)
case "$os-$arch" in
  Linux-x86_64 | Linux-amd64) target="x86_64-unknown-linux-musl" ;;
  Darwin-arm64) target="aarch64-apple-darwin" ;;
  Darwin-x86_64) target="x86_64-apple-darwin" ;;
  *) echo "keelson: no prebuilt program for $os $arch. Build from source: https://github.com/$REPO#build-from-source" >&2; exit 1 ;;
esac

if [ -n "${KEELSON_DOWNLOAD_BASE:-}" ]; then
  base="$KEELSON_DOWNLOAD_BASE"
elif [ -n "${KEELSON_VERSION:-}" ]; then
  base="https://github.com/$REPO/releases/download/$KEELSON_VERSION"
else
  base="https://github.com/$REPO/releases/latest/download"
fi

if [ -n "${KEELSON_INSTALL_DIR:-}" ]; then
  dir="$KEELSON_INSTALL_DIR"
elif [ "$(id -u)" = 0 ]; then
  dir="/usr/local/bin"
else
  dir="$HOME/.local/bin"
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
echo "keelson: downloading keelson-$target"
curl -fsSL "$base/keelson-$target" -o "$tmp/keelson"
curl -fsSL "$base/keelson-$target.sha256" -o "$tmp/keelson.sha256"

expected=$(cut -d' ' -f1 < "$tmp/keelson.sha256" | tr 'A-F' 'a-f')
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$tmp/keelson" | cut -d' ' -f1)
else
  actual=$(shasum -a 256 "$tmp/keelson" | cut -d' ' -f1)
fi
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
  echo "keelson: checksum mismatch, not installing" >&2
  exit 1
fi

mkdir -p "$dir"
chmod +x "$tmp/keelson"
mv "$tmp/keelson" "$dir/keelson"
echo "keelson: installed $("$dir/keelson" --version) to $dir/keelson"
case ":$PATH:" in
  *":$dir:"*)
    echo "keelson: next, in an empty folder:  keelson serve"
    ;;
  *)
    # Not on PATH yet. Save it in the shell's startup file so new terminals
    # find keelson, and give a command that works in this terminal right now.
    case "${SHELL:-}" in
      */zsh) profile="$HOME/.zshrc" ;;
      */bash) if [ "$(uname -s)" = "Darwin" ]; then profile="$HOME/.bash_profile"; else profile="$HOME/.bashrc"; fi ;;
      *) profile="$HOME/.profile" ;;
    esac
    line="export PATH=\"$dir:\$PATH\""
    if ! grep -qsF "$line" "$profile"; then
      printf '\n# Added by the Keelson installer\n%s\n' "$line" >> "$profile"
      echo "keelson: added $dir to your PATH in $profile (new terminals)"
    fi
    echo "keelson: next, in an empty folder:  keelson serve"
    echo "keelson: in this terminal, run it as:  \"$dir/keelson\" serve   (or open a new terminal)"
    ;;
esac
