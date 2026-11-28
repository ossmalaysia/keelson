#!/usr/bin/env bash
# Installs Keelson as a real OS service, checks it answers, then removes it.
# Needs administrator rights. Usage: scripts/service-test.sh path/to/keelson
set -euo pipefail
BIN="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
PORT=8097
NAME=keelson-ci
DIR="${RUNNER_TEMP:-/tmp}/keelson-service-test"
SUDO=""
case "$(uname -s)" in Linux|Darwin) SUDO="sudo" ;; esac
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) DIR="$(cygpath -w "$DIR")" ;; esac

up() { curl -fsS -m 3 "http://127.0.0.1:$PORT/api/v1/auth/state" 2>/dev/null; }
wait_for() { # wait_for up|down
  for _ in $(seq 1 30); do
    if up >/dev/null; then [ "$1" = up ] && return 0; else [ "$1" = down ] && return 0; fi
    sleep 1
  done
  echo "FAIL: service did not go $1"
  $SUDO "$BIN" service status --name "$NAME" || true
  case "$(uname -s)" in
    Linux) $SUDO systemctl status "$NAME" --no-pager -l | tail -20 || true; $SUDO journalctl -u "$NAME" --no-pager | tail -20 || true ;;
    Darwin) $SUDO launchctl print "system/com.keelson.$NAME" | head -40 || true; $SUDO tail -20 "$DIR/keelson.log" || true ;;
  esac
  return 1
}
cleanup() { $SUDO "$BIN" service uninstall --name "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT

$SUDO "$BIN" service install --name "$NAME" --dir "$DIR" --port "$PORT"
wait_for up
up | grep -q '"claimed":false' && echo "ok   service answers after install"
$SUDO "$BIN" service status --name "$NAME" | grep -q running && echo "ok   status says running"
$SUDO test -s "$DIR/keelson-setup-code.txt" && echo "ok   setup code written beside the database"
$SUDO "$BIN" service stop --name "$NAME"
wait_for down && echo "ok   stop"
$SUDO "$BIN" service start --name "$NAME"
wait_for up && echo "ok   start"
$SUDO "$BIN" service uninstall --name "$NAME"
wait_for down && echo "ok   uninstall"
trap - EXIT
if $SUDO "$BIN" service status --name "$NAME" >/dev/null 2>&1; then echo "FAIL: service still registered"; exit 1; fi
echo "ok   service is gone"
$SUDO test -f "$DIR/keelson.db" && echo "ok   data folder kept"
echo "service test passed"
