#!/usr/bin/env bash
# Builds the container image and checks it the way an operator would use it:
# starts, answers its health check, the admin is created with the setup code
# from the logs, and the data survives the container being replaced.
set -euo pipefail
cd "$(dirname "$0")/.."
IMG=keelson-ci; NAME=keelson-ci; VOL=keelson-ci-data; PORT=8098
cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; docker volume rm "$VOL" >/dev/null 2>&1 || true; }
trap cleanup EXIT; cleanup
docker build -q -t "$IMG" . >/dev/null && echo "ok   image builds ($(docker image inspect "$IMG" --format '{{.Size}}' | awk '{printf "%.0f MB", $1/1048576}'))"
run() { docker run -d --name "$NAME" -p "127.0.0.1:$PORT:8080" -v "$VOL:/data" -e KEELSON_PUBLIC_URL=https://keelson.example.com "$IMG" >/dev/null; }
wait_up() { for _ in $(seq 1 30); do curl -fsS -m 2 "http://127.0.0.1:$PORT/healthz" >/dev/null 2>&1 && return 0; sleep 1; done; docker logs "$NAME"; echo "FAIL: container did not come up"; return 1; }
A="http://127.0.0.1:$PORT/api/v1"; J="Content-Type: application/json"
run; wait_up && echo "ok   container answers its health check"
[ "$(docker exec "$NAME" id -u)" != 0 ] && echo "ok   runs as a non-root user"
CODE=$(docker logs "$NAME" 2>&1 | grep -o 'setup code: .*' | awk '{print $3}')
[ -n "$CODE" ] && echo "ok   setup code is in the container logs"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$A/auth/setup" -H "$J" -d '{"name":"owner","password":"container owner pw"}')" = 403 ] && echo "ok   admin cannot be created without the setup code"
curl -fsS -c /tmp/keelson-ci.cookie -X POST "$A/auth/setup" -H "$J" -d "{\"name\":\"owner\",\"password\":\"container owner pw\",\"setup_code\":\"$CODE\"}" >/dev/null && echo "ok   admin created with the setup code"
curl -fsS -b /tmp/keelson-ci.cookie -X POST "$A/workspace" -H "$J" -d '{"template":"crm"}' >/dev/null
curl -fsS -b /tmp/keelson-ci.cookie -X POST "$A/records/Company" -H "$J" -d '{"name":"Persisted Sdn Bhd"}' >/dev/null
docker exec "$NAME" keelson backup --out /data/backup-test >/dev/null && docker exec "$NAME" test -s /data/backup-test/keelson.db && echo "ok   backup command works inside the container"
docker rm -f "$NAME" >/dev/null; run; wait_up
curl -fsS -c /tmp/keelson-ci.cookie -X POST "$A/auth/login" -H "$J" -d '{"name":"owner","password":"container owner pw"}' >/dev/null
curl -fsS -b /tmp/keelson-ci.cookie "$A/records/Company" | grep -q "Persisted Sdn Bhd" && echo "ok   data and accounts survive replacing the container"
echo "docker test passed"
