#!/usr/bin/env bash
# Noosync file transfer vs. raw QUIC baseline, several trials each, on
# loopback. Both use release builds and the same runtime shape (2 workers).
#
#   scripts/bench-throughput.sh <work-dir-on-disk> [MiB] [trials]
set -euo pipefail
W=$(realpath -m "$1"); MIB=${2:-1024}; N=${3:-3}
ROOT=$(cd "$(dirname "$0")/.." && pwd); BIN=$ROOT/target/release
QB=$BIN/examples/quic_baseline
[[ -x $QB ]] || { echo "cargo build --release -p noosync-network --example quic_baseline"; exit 1; }
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT
trap "exit 130" INT TERM
now() { date +%s.%N; }
A() { NOOSYNC_HOME=$W/a "$BIN/noosync" "$@"; }
B() { NOOSYNC_HOME=$W/b "$BIN/noosync" "$@"; }
j() { python3 -c "import json,sys; d=json.load(sys.stdin); print($1)"; }
until_ok() { local end=$(( $(date +%s) + 20 )); until "$@" >/dev/null 2>&1; do (( $(date +%s) < end )) || return 1; sleep 0.05; done; }

rm -rf "$W"; mkdir -p "$W/src"
NOOSYNC_HOME=$W/a "$BIN/noosyncd" --port 0 --name alpha >"$W/a.log" 2>&1 & PIDS+=($!)
NOOSYNC_HOME=$W/b "$BIN/noosyncd" --port 0 --name bravo >"$W/b.log" 2>&1 & PIDS+=($!)
until_ok sh -c "NOOSYNC_HOME=$W/a $BIN/noosync devices | grep -q bravo"
P=$(A --json pair bravo --detach); AID=$(echo "$P" | j 'd["pair_id"]')
until_ok sh -c "NOOSYNC_HOME=$W/b $BIN/noosync --json prompts | grep -q pair_id"
Q=$(B --json prompts); BID=$(echo "$Q" | j 'd["pairs"][0]["pair_id"]'); CODE=$(echo "$Q" | j 'd["pairs"][0]["code"]')
B accept "$BID" --code "$(echo "$P" | j 'd["code"]')" >/dev/null; A accept "$AID" --code "$CODE" >/dev/null
until_ok sh -c "NOOSYNC_HOME=$W/a $BIN/noosync devices | grep -q 'paired, '"
B auto-accept alpha on >/dev/null
head -c "$((MIB * 1024 * 1024))" /dev/urandom > "$W/src/big.bin"; sync

"$QB" server 47913 >/dev/null 2>&1 & PIDS+=($!); sleep 0.5
for i in $(seq 1 "$N"); do
  "$QB" client 127.0.0.1:47913 "$MIB" 1 | sed "s/^/trial $i: /"
  rm -f "$W/b/downloads/big.bin"
  t0=$(now); A send bravo "$W/src/big.bin" --wait >/dev/null; t1=$(now)
  cmp -s "$W/src/big.bin" "$W/b/downloads/big.bin" || { echo "MISMATCH"; exit 1; }
  printf 'trial %s: noosync transfer: %s MiB in %.2f s = %.0f MiB/s (verified)\n' "$i" "$MIB" "$(echo "$t1 - $t0" | bc -l)" "$(echo "$MIB / ($t1 - $t0)" | bc -l)"
done
