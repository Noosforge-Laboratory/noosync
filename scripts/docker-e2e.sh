#!/usr/bin/env bash
# Multi-host end-to-end test: two agents in Docker containers on a dedicated
# bridge network plus one agent on the host.
#
#   scripts/docker-e2e.sh <work-dir> [size-MiB]
#
# Checks: mDNS discovery across the bridge, CLI pairing with cross-checked
# codes, a large-file transfer that is interrupted by killing the sender
# container and resumed after restart, a nested-folder transfer from the
# host, and content hashes of everything received.
# Creates only: image noosync-agent:e2e, network noosync-test, containers
# noosync-delta / noosync-echo. All are removed on exit.
set -euo pipefail
W=$(realpath -m "$1"); SIZE_MIB=${2:-2048}
ROOT=$(cd "$(dirname "$0")/.." && pwd); BIN=$ROOT/target/release
BASE=${BASE:-debian:trixie-slim}
IMG=noosync-agent:e2e; NET=noosync-test
log() { printf '[%(%H:%M:%S)T] %s\n' -1 "$*"; }
j() { python3 -c "import json,sys; d=json.load(sys.stdin); print($1)"; }
now() { date +%s.%N; }

cleanup() {
  set +e
  docker rm -f noosync-delta noosync-echo >/dev/null 2>&1
  docker network rm "$NET" >/dev/null 2>&1
  docker image rm "$IMG" >/dev/null 2>&1
  [[ -f $W/host.pid ]] && kill "$(cat "$W/host.pid")" 2>/dev/null
}
trap cleanup EXIT
trap "exit 130" INT TERM

[[ -x $BIN/noosyncd && -x $BIN/noosync ]] || { echo "build release binaries first"; exit 1; }
rm -rf "$W"; mkdir -p "$W/ctx" "$W/delta/data" "$W/delta/src" "$W/echo/data" "$W/echo/src" "$W/host/src"
cp "$BIN/noosyncd" "$BIN/noosync" "$W/ctx/"
docker build -q -t "$IMG" --build-arg BASE="$BASE" -f "$ROOT/deploy/docker/Dockerfile.agent" "$W/ctx" >/dev/null
docker network create "$NET" >/dev/null
log "image $IMG ($BASE) and network $NET created"

log "generating ${SIZE_MIB} MiB test file and nested folder"
head -c "$((SIZE_MIB * 1024 * 1024))" /dev/urandom > "$W/delta/src/big.bin"
mkdir -p "$W/host/src/project/a/b/c" "$W/host/src/project/empty"
for i in $(seq 1 200); do head -c $((RANDOM * 8)) /dev/urandom > "$W/host/src/project/a/f$i.dat"; done
echo deep > "$W/host/src/project/a/b/c/deep.txt"; : > "$W/host/src/project/zero.bin"

run() { # name
  docker run -d --name "noosync-$1" --hostname "$1" --network "$NET" \
    --user "$(id -u):$(id -g)" -v "$W/$1/data:/data" -v "$W/$1/src:/src:ro" \
    "$IMG" --name "$1" >/dev/null
}
D() { docker exec noosync-delta noosync "$@"; }
E() { docker exec noosync-echo noosync "$@"; }
H() { NOOSYNC_HOME=$W/host/home "$BIN/noosync" "$@"; }

t0=$(now)
run delta; run echo
NOOSYNC_HOME=$W/host/home "$BIN/noosyncd" --name hotel > "$W/host.log" 2>&1 & echo $! > "$W/host.pid"
wait_for() { # timeout-s cmd... (cmd may be a shell function)
  local end=$(( $(date +%s) + $1 )); shift
  until "$@" >/dev/null 2>&1; do (( $(date +%s) < end )) || return 1; sleep 0.1; done
}
sees() { "$1" devices | grep -q "$2"; }
paired() { "$1" devices | grep "$2" | grep -q "paired, "; }
has_prompt() { "$1" --json prompts | grep -q pair_id; }
completed() { [[ $(tx status) == completed ]]; }
wait_for 30 sees D echo || { log "FAIL: delta did not discover echo"; exit 1; }
t1=$(now); log "discovery delta->echo: $(echo "$t1 - $t0" | bc) s after container start"
wait_for 30 sees H echo && log "host sees echo via mDNS on the bridge" || { log "FAIL: host did not discover echo"; exit 1; }
wait_for 30 sees E hotel && log "echo sees host" || { log "FAIL: echo did not discover host"; exit 1; }

pair() { # initiatorFn responderFn responderName
  local P ID CODE Q RID RCODE
  P=$($1 --json pair "$3" --detach); ID=$(echo "$P" | j 'd["pair_id"]'); CODE=$(echo "$P" | j 'd["code"]')
  wait_for 10 has_prompt "$2" || { log "FAIL: no pairing prompt on responder"; exit 1; }
  Q=$($2 --json prompts); RID=$(echo "$Q" | j 'd["pairs"][0]["pair_id"]'); RCODE=$(echo "$Q" | j 'd["pairs"][0]["code"]')
  log "pairing codes: initiator $CODE / responder $RCODE"
  [[ $CODE == "$RCODE" ]] || { log "FAIL: codes differ"; exit 1; }
  $2 accept "$RID" --code "$CODE" >/dev/null; $1 accept "$ID" --code "$RCODE" >/dev/null
}
pair D E echo
pair H E echo
wait_for 10 paired D echo && wait_for 10 paired E delta && wait_for 10 paired H echo || { log "FAIL: pairing incomplete"; exit 1; }
log "paired delta<->echo and hotel<->echo"
E auto-accept delta on >/dev/null; E auto-accept hotel on >/dev/null

# Large file, interrupted by killing the sender container.
D set rate-limit "${RATE_KIB:-51200}" >/dev/null
TID=$(D --json send echo /src/big.bin | j 'd["transfer_id"]')
log "transfer $TID started (sender limited to ${RATE_KIB:-51200} KiB/s)"
tx() { E --json transfers | python3 -c "import json,sys; t=[x for x in json.load(sys.stdin)['transfers'] if x['id']=='$TID']; print(t[0]['$1'] if t else '')"; }
target=$((SIZE_MIB * 1024 * 1024 / 3)); deadline=$(( $(date +%s) + 300 ))
while :; do
  done_b=$(tx done_bytes 2>/dev/null || true)
  [[ ${done_b:-0} -ge $target ]] && break
  [[ $(tx status 2>/dev/null || true) == completed ]] && { log "FAIL: finished before it could be interrupted; lower RATE_KIB"; exit 1; }
  (( $(date +%s) < deadline )) || { log "FAIL: no progress"; exit 1; }
  sleep 0.2
done
docker kill noosync-delta >/dev/null
sleep 1
before=$(tx done_bytes); partial=$(stat -c %s "$W/echo/data/downloads/.noosync-partial/$TID/0.part")
log "killed sender; receiver has ${before} bytes recorded, partial file ${partial} bytes; status $(tx status)"
sleep 3
docker start noosync-delta >/dev/null
log "sender restarted"
t2=$(now)
wait_for 600 completed big.bin || { log "FAIL: transfer did not complete"; E transfers; exit 1; }
log "large transfer completed $(echo "$(now) - $t2" | bc) s after restart"
docker logs noosync-delta 2>&1 | grep -iE "resum|offset" | tail -3 || true
src=$(sha256sum "$W/delta/src/big.bin" | cut -d' ' -f1); dst=$(sha256sum "$W/echo/data/downloads/big.bin" | cut -d' ' -f1)
[[ $src == "$dst" ]] && log "big.bin sha256 matches ($src)" || { log "FAIL: hash mismatch"; exit 1; }
[[ ! -e $W/echo/data/downloads/.noosync-partial/$TID ]] && log "partial directory cleaned up"

# Nested folder from the host agent.
H send echo "$W/host/src/project" --wait >/dev/null
(cd "$W/host/src" && find project -type f -exec sha256sum {} + | sort) > "$W/src.sum"
(cd "$W/echo/data/downloads" && find project -type f -exec sha256sum {} + | sort) > "$W/dst.sum"
diff -q "$W/src.sum" "$W/dst.sum" >/dev/null && log "folder: $(wc -l < "$W/src.sum") files match" || { log "FAIL: folder differs"; exit 1; }
[[ -d $W/echo/data/downloads/project/empty ]] && log "empty directory preserved"

# Unpaired device is refused.
if H send delta "$W/host/src/project/zero.bin" >/dev/null 2>&1; then
  sleep 2; H transfers | grep -q "delta.*completed" && { log "FAIL: unpaired transfer succeeded"; exit 1; }
fi
log "transfer to unpaired device refused"
E audit --limit 10
log "ALL CHECKS PASSED"
