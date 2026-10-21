#!/usr/bin/env bash
# Starts a server (a built SingAlongStudio binary) on a fresh scratch home, runs compare-ui.cjs against it and stops it.
#   e2e/run-compare.sh <binary> <port> <output folder>
set -euo pipefail
bin=$1; port=$2; out=$3
home=$(mktemp -d)
printf 'API_KEYS_FROM_PROXY=1\nSINGALONG_NO_UPDATE_CHECK=1\n' > "$home/.env"
SINGALONG_HOME=$home "$bin" --server --host 127.0.0.1 --port "$port" > "$home/server.log" 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null; rm -rf "$home"' EXIT
for _ in $(seq 50); do curl -sf "http://127.0.0.1:$port/api/songs" > /dev/null && break; sleep 0.2; done
# the sample songs get their tempo from a background job: wait for it, or the page shows "calculating" in some runs only
for _ in $(seq 100); do
  curl -sf "http://127.0.0.1:$port/api/songs" | node -e 'const l=JSON.parse(require("fs").readFileSync(0,"utf8")); process.exit(l.every(s=>"bpm" in s||!s.has_audio)?0:1)' && break
  sleep 0.3
done
node "$(dirname "$0")/compare-ui.cjs" "http://127.0.0.1:$port" "$out"
