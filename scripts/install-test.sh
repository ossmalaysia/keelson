#!/usr/bin/env bash
# Tests the installers and the npm launcher against a local copy of a release.
# Usage: scripts/install-test.sh path/to/keelson-binary <target-triple>
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$1"; TARGET="$2"
WORK="$(mktemp -d)"; PORT=8096
EXT=""; WIN=0
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) EXT=".exe"; WIN=1 ;; esac
PY=python3; command -v python3 >/dev/null 2>&1 || PY=python

mkdir -p "$WORK/release"
cp "$BIN" "$WORK/release/keelson-$TARGET$EXT"
( cd "$WORK/release" && $PY - "keelson-$TARGET$EXT" <<'P'
import hashlib, sys
n = sys.argv[1]
open(n + ".sha256", "w").write(hashlib.sha256(open(n, "rb").read()).hexdigest() + "  " + n + "\n")
P
)
( cd "$WORK/release" && exec $PY -m http.server "$PORT" --bind 127.0.0.1 >/dev/null 2>&1 ) &
SERVER=$!
trap 'kill $SERVER 2>/dev/null || true' EXIT
for _ in $(seq 1 30); do curl -fsS "http://127.0.0.1:$PORT/" >/dev/null 2>&1 && break; sleep 0.3; done
export KEELSON_DOWNLOAD_BASE="http://127.0.0.1:$PORT"

# --- install script
if [ "$WIN" = 1 ]; then
  export KEELSON_INSTALL_DIR="$(cygpath -w "$WORK/bin")"
  powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$ROOT/install.ps1")"
else
  export KEELSON_INSTALL_DIR="$WORK/bin"
  sh "$ROOT/install.sh"
fi
"$WORK/bin/keelson$EXT" --version | grep -q '^keelson ' && echo "ok   install script"

# --- npm package: pack, install into a clean project, run through npx
( cd "$ROOT/npm" && npm pack --silent --pack-destination "$WORK" >/dev/null )
mkdir "$WORK/proj" && cd "$WORK/proj" && npm init -y >/dev/null
HOME="$WORK/home" USERPROFILE="$WORK/home" npm install --silent "$WORK"/*keelson-*.tgz
npx --no-install keelson --version | grep -q '^keelson ' && echo "ok   npm install + npx keelson"
npx --no-install keelson validate nope.yaml >/dev/null 2>&1 && { echo "FAIL: exit code not passed through"; exit 1; } || echo "ok   exit code passed through"

# --- keelson update replaces the installed program (from the local release)
"$WORK/bin/keelson$EXT" update --version v0.0.0-test > "$WORK/update.log" 2>&1 || { cat "$WORK/update.log"; echo "FAIL: keelson update"; exit 1; }
grep -q 'updated keelson' "$WORK/update.log" && "$WORK/bin/keelson$EXT" --version | grep -q '^keelson ' && echo "ok   keelson update"

# --- a tampered download must be refused
echo "0000000000000000000000000000000000000000000000000000000000000000  x" > "$WORK/release/keelson-$TARGET$EXT.sha256"
rm -rf node_modules/@ossmalaysia/keelson/vendor "$WORK/home/.keelson"
if HOME="$WORK/home" USERPROFILE="$WORK/home" npx --no-install keelson --version >/dev/null 2>&1; then echo "FAIL: npm launcher accepted a bad checksum"; exit 1; fi
echo "ok   npm launcher refuses a bad checksum"
if "$WORK/bin/keelson$EXT" update --version v0.0.0-test >/dev/null 2>&1; then echo "FAIL: keelson update accepted a bad checksum"; exit 1; fi
"$WORK/bin/keelson$EXT" --version | grep -q '^keelson ' && echo "ok   keelson update refuses a bad checksum and keeps the old program"
if [ "$WIN" = 0 ]; then
  if KEELSON_INSTALL_DIR="$WORK/bin2" sh "$ROOT/install.sh" >/dev/null 2>&1; then echo "FAIL: install.sh accepted a bad checksum"; exit 1; fi
  [ ! -e "$WORK/bin2/keelson" ] && echo "ok   install.sh refuses a bad checksum"
else
  if KEELSON_INSTALL_DIR="$(cygpath -w "$WORK/bin2")" powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$ROOT/install.ps1")" >/dev/null 2>&1; then echo "FAIL: install.ps1 accepted a bad checksum"; exit 1; fi
  [ ! -e "$WORK/bin2/keelson.exe" ] && echo "ok   install.ps1 refuses a bad checksum"
fi
echo "install test passed"
