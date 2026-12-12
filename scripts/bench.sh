#!/usr/bin/env bash
# Resource and performance measurements for docs/performance/RESULTS.md.
#
#   scripts/bench.sh <work-dir-on-disk> [file-MiB]
#
# Uses release binaries and two local agents (loopback). Prints one
# "metric: value" line per measurement. Keep <work-dir> off tmpfs: test
# files are large.
set -euo pipefail
W=$(realpath -m "$1"); MIB=${2:-1024}
ROOT=$(cd "$(dirname "$0")/.." && pwd); BIN=$ROOT/target/release
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT
trap "exit 130" INT TERM
now() { date +%s.%N; }
sub() { echo "$1 - $2" | bc -l; }
r() { printf '%s: %s\n' "$1" "$2"; }
rss_kib() { awk '/^VmRSS/ {print $2}' "/proc/$1/status"; }
hwm_kib() { awk '/^VmHWM/ {print $2}' "/proc/$1/status"; }
cpu_ticks() { awk '{print $14 + $15}' "/proc/$1/stat"; }
HZ=$(getconf CLK_TCK)
A() { NOOSYNC_HOME=$W/a "$BIN/noosync" "$@"; }
B() { NOOSYNC_HOME=$W/b "$BIN/noosync" "$@"; }
j() { python3 -c "import json,sys; d=json.load(sys.stdin); print($1)"; }
wait_until() { local end=$(( $(date +%s) + $1 )); shift; until "$@" >/dev/null 2>&1; do (( $(date +%s) < end )) || return 1; sleep 0.02; done; }
start_agent() { # dir name -> pid in $AGENT_PID
  NOOSYNC_HOME=$W/$1 "$BIN/noosyncd" --port 0 --name "$2" > "$W/$1.log" 2>&1 &
  AGENT_PID=$!; PIDS+=("$AGENT_PID")
}

rm -rf "$W"; mkdir -p "$W/src"
r "host" "$(uname -sr), $(nproc) cores, $(awk '/MemTotal/ {printf "%.1f GiB", $2/1048576}' /proc/meminfo)"
r "binary size noosyncd / noosync / noosync-desktop" "$(du -h "$BIN/noosyncd" | cut -f1) / $(du -h "$BIN/noosync" | cut -f1) / $(du -h "$BIN/noosync-desktop" | cut -f1)"

# 1. Startup: cold (identity + DB creation) and warm.
for kind in cold warm; do
  t0=$(now); start_agent a alpha
  wait_until 10 A status; t1=$(now)
  r "agent startup to first API answer ($kind)" "$(printf '%.0f ms' "$(echo "($t1 - $t0) * 1000" | bc -l)")"
  if [[ $kind == cold ]]; then kill "$AGENT_PID"; wait "$AGENT_PID" 2>/dev/null || true; fi
done
APID=$AGENT_PID

# 2. Discovery latency: start B, time until A lists it.
t0=$(now); start_agent b bravo; BPID=$AGENT_PID
wait_until 20 sh -c "NOOSYNC_HOME=$W/a $BIN/noosync devices | grep -q bravo"; t1=$(now)
r "discovery latency (B start -> visible on A)" "$(printf '%.0f ms' "$(echo "($t1 - $t0) * 1000" | bc -l)")"

# 3. Idle resource use.
sleep 5
c0=$(cpu_ticks "$APID"); sleep 30; c1=$(cpu_ticks "$APID")
r "agent idle RSS (1 peer discovered)" "$(( $(rss_kib "$APID") / 1024 )) MiB"
r "agent idle CPU (30 s average)" "$(printf '%.2f %%' "$(echo "($c1 - $c0) / $HZ / 30 * 100" | bc -l)")"

# 4. Pairing latency with scripted confirmations (human time excluded).
t0=$(now)
P=$(A --json pair bravo --detach); AID=$(echo "$P" | j 'd["pair_id"]'); ACODE=$(echo "$P" | j 'd["code"]')
wait_until 10 sh -c "NOOSYNC_HOME=$W/b $BIN/noosync --json prompts | grep -q pair_id"
Q=$(B --json prompts); BID=$(echo "$Q" | j 'd["pairs"][0]["pair_id"]'); BCODE=$(echo "$Q" | j 'd["pairs"][0]["code"]')
B accept "$BID" --code "$ACODE" >/dev/null; A accept "$AID" --code "$BCODE" >/dev/null
wait_until 10 sh -c "NOOSYNC_HOME=$W/a $BIN/noosync devices | grep -q 'paired, '"; t1=$(now)
r "pairing latency (request -> both paired, scripted confirmations)" "$(printf '%.0f ms' "$(echo "($t1 - $t0) * 1000" | bc -l)")"
B auto-accept alpha on >/dev/null
r "ping RTT over loopback" "$(A ping bravo | tail -1)"

# 5. Baselines and single large file throughput.
head -c "$((MIB * 1024 * 1024))" /dev/urandom > "$W/src/big.bin"; sync
t0=$(now); cat "$W/src/big.bin" > /dev/null; t1=$(now)
r "baseline: read ${MIB} MiB (page cache)" "$(printf '%.0f MiB/s' "$(echo "$MIB / ($t1 - $t0)" | bc -l)")"
t0=$(now); cp "$W/src/big.bin" "$W/copy.bin"; sync; t1=$(now); rm -f "$W/copy.bin"
r "baseline: cp + sync ${MIB} MiB on same disk" "$(printf '%.0f MiB/s' "$(echo "$MIB / ($t1 - $t0)" | bc -l)")"
t0=$(now); A send bravo "$W/src/big.bin" --wait >/dev/null; t1=$(now)
r "transfer ${MIB} MiB single file, loopback (incl. hashing + fsync)" "$(printf '%.0f MiB/s (%.1f s)' "$(echo "$MIB / ($t1 - $t0)" | bc -l)" "$(sub "$t1" "$t0")")"
cmp -s "$W/src/big.bin" "$W/b/downloads/big.bin" && r "content check" "identical" || r "content check" "MISMATCH"
r "agent peak RSS after transfer (sender / receiver)" "$(( $(hwm_kib "$APID") / 1024 )) MiB / $(( $(hwm_kib "$BPID") / 1024 )) MiB"
rm -f "$W/b/downloads/big.bin"

# 6. Many small files.
mkdir -p "$W/src/small"; for i in $(seq 1 2000); do head -c 4096 /dev/urandom > "$W/src/small/f$i"; done
t0=$(now); A send bravo "$W/src/small" --wait >/dev/null; t1=$(now)
r "transfer 2000 x 4 KiB files" "$(printf '%.2f s (%.0f files/s)' "$(sub "$t1" "$t0")" "$(echo "2000 / ($t1 - $t0)" | bc -l)")"

# 7. Concurrent transfers: 4 x (MIB/4) files as separate transfers.
q=$((MIB / 4)); for i in 1 2 3 4; do head -c "$((q * 1024 * 1024))" /dev/urandom > "$W/src/c$i.bin"; done
t0=$(now)
SENDS=()
for i in 1 2 3 4; do A send bravo "$W/src/c$i.bin" --wait >/dev/null & SENDS+=($!); done
wait "${SENDS[@]}"   # not a bare `wait`: the agents are background jobs too
t1=$(now)
r "4 concurrent transfers of ${q} MiB" "$(printf '%.0f MiB/s aggregate (%.1f s)' "$(echo "$MIB / ($t1 - $t0)" | bc -l)" "$(sub "$t1" "$t0")")"
r "agent peak RSS after all transfers (sender / receiver)" "$(( $(hwm_kib "$APID") / 1024 )) MiB / $(( $(hwm_kib "$BPID") / 1024 )) MiB"

# 8. Desktop app idle (needs a graphical session).
if [[ -n ${WAYLAND_DISPLAY:-}${DISPLAY:-} ]]; then
  t0=$(now)
  NOOSYNC_HOME=$W/a "$BIN/noosync-desktop" > "$W/gui.log" 2>&1 & GPID=$!; PIDS+=("$GPID")
  sleep 10
  g0=$(cpu_ticks "$GPID"); sleep 20; g1=$(cpu_ticks "$GPID")
  r "desktop app RSS after 30 s (idle, connected)" "$(( $(rss_kib "$GPID") / 1024 )) MiB"
  r "desktop app idle CPU (20 s average)" "$(printf '%.2f %%' "$(echo "($g1 - $g0) / $HZ / 20 * 100" | bc -l)")"
  kill "$GPID"
fi
