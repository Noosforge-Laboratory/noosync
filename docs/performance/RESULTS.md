# Performance results

All numbers below were **measured** on one machine with release builds;
nothing is extrapolated. They describe loopback and Docker-bridge transfers
on a single host, **not** a physical LAN: the Ubuntu ↔ Windows 11 runs the
PRD asks for have not been done yet.

## Test machine and method
* Ubuntu 26.04.1, Linux 7.0, GNOME Wayland, x86_64, 8 cores, 7 GiB RAM
  (memory-constrained: 6–7 GiB of swap was in use during the runs, with
  other desktop applications open), NVMe SSD (ext4).
* Rust 1.100.0, `cargo build --release` (thin LTO, 1 codegen unit).
* Scripts: [`scripts/bench.sh`](../../scripts/bench.sh) (resources, latency,
  throughput), [`scripts/bench-throughput.sh`](../../scripts/bench-throughput.sh)
  (Noosync vs. raw-QUIC baseline), [`scripts/docker-e2e.sh`](../../scripts/docker-e2e.sh)
  (multi-host test in containers).
* Transfer times are measured end to end with `noosync send --wait`: they
  include the consent round trip (auto-accept), BLAKE3 hashing on both
  sides, `fsync` and the final rename. Received content is compared with
  `cmp`/`sha256sum` after every run.

## Resources and latency (`scripts/bench.sh`, 2 runs on 12 Dec 2026)

| Metric | Run 1 | Run 2 | PRD target |
|---|---|---|---|
| Binary size noosyncd / noosync / noosync-desktop | 13 / 2.0 / 16 MB | same | — |
| Agent startup to first API answer, cold (new identity + DB) | 92 ms | 89 ms | — |
| Agent startup, warm | 38 ms | 35 ms | — |
| Discovery latency (agent B start → visible on A) | 822 ms | 858 ms | < 5 s ✅ |
| Pairing protocol time (scripted confirmations, human time excluded) | 147 ms | 154 ms | < 60 s ✅ |
| Ping RTT, loopback | 0.31 ms | 0.21 ms | — |
| Agent idle RSS (one peer discovered) | 11 MiB | 11 MiB | — |
| Agent idle CPU (30 s average) | 0.03 % | 0.07 % | < 2 % ✅ |
| Desktop app RSS, idle and connected, after 30 s | — | 70 MiB | — |
| Desktop app idle CPU (20 s average) | — | 0.00 % | < 2 % ✅ |
| **Agent + desktop idle memory** | | **81 MiB** | < 150 MB ✅ |
| 1 GiB single file, loopback | 473 MiB/s (2.2 s) | 435 MiB/s (2.4 s) | see below |
| Agent peak RSS after the 1 GiB transfer (sender / receiver) | 14 / 12 MiB | 21 / 17 MiB | — |
| 2000 × 4 KiB files | 1.74 s (1149 files/s) | 1.73 s (1157 files/s) | — |
| 4 concurrent transfers × 256 MiB | not recorded¹ | 288 MiB/s aggregate (3.5 s) | — |
| Agent peak RSS after the concurrent transfers (sender / receiver) | — | 48 / 17 MiB | — |
| Baseline: read 1 GiB from page cache | 2421 MiB/s | 1655 MiB/s | — |
| Baseline: `cp` + `sync` 1 GiB, same disk | 862 MiB/s | 1005 MiB/s | — |

¹ Run 1 hung in the script (a bare `wait` also waited for the agents); the
transfers themselves completed. Fixed before run 2.

Memory stays bounded with file size: peak agent RSS was 21 MiB after a
1 GiB file, because files are streamed in 256 KiB chunks. With 4 transfers
× 4 parallel streams, the sender peaked at 48 MiB.

## Throughput vs. network baseline (`scripts/bench-throughput.sh`)
The baseline is `crates/network/examples/quic_baseline`: memory-to-memory
QUIC streams with Noosync's exact transport configuration (mutual TLS 1.3,
same flow-control windows, same 2-thread runtime), without disk I/O,
hashing or the transfer protocol. Loopback, 1 GiB, 3 trials run
back-to-back:

| Trial | QUIC baseline | Noosync transfer | Ratio |
|---|---|---|---|
| 1 | 237 MiB/s | 167 MiB/s | 70 % |
| 2 | 248 MiB/s | 219 MiB/s | 88 % |
| 3 | 246 MiB/s | 189 MiB/s | 77 % |
| **Median** | **246 MiB/s** | **189 MiB/s** | **77 %** (PRD target ≥ 70 % ✅ on loopback) |

Observations:
* Absolute throughput on this machine varies by more than 2× between
  sessions (435–473 MiB/s in the `bench.sh` runs, 167–219 MiB/s here an hour
  later, with the same binaries). Compare ratios within one session, not
  absolute numbers across sessions.
* On loopback, the raw QUIC baseline got **slower with more Tokio worker
  threads**: 424 MiB/s with 1 worker, 281 with 2, 211 with 8 (single runs).
  The agent uses 2 workers. Whether 1 worker is better on a real network is
  an open question for the LAN tests.
* Loopback QUIC is CPU-bound (encryption plus user-space packet handling),
  so these numbers say little about the limit on a 1 Gbit/s LAN, where the
  wire (~112 MiB/s) is expected to be the bottleneck. Not yet measured.

## Multi-host test in Docker (`scripts/docker-e2e.sh`, 12 Dec 2026)
Two agents in `debian:trixie-slim` containers on a dedicated bridge
network, plus one agent on the host:

| Check | Result |
|---|---|
| mDNS discovery container → container | 1.7 s after container start |
| mDNS discovery host ↔ container (both directions) | ✅ |
| Pairing codes equal on both sides (2 pairings) | ✅ |
| 2 GiB file, sender limited to 50 MiB/s, sender container **SIGKILLed** at 706 MiB | receiver kept the 739,770,368-byte partial file; after `docker start` the transfer resumed from it and finished in 29 s (≈ the remaining 1.3 GiB at 50 MiB/s) |
| sha256 of the 2 GiB file after resume | identical |
| Partial-file directory after completion | removed |
| Nested folder from the host (202 files, empty dir, 0-byte file) | all hashes identical, empty dir preserved |

## Not yet measured
* Physical LAN (Wi-Fi/Ethernet) throughput and baseline; Windows 11 on either end.
* Sleep/wake and link-down fault injection.
* Input latency (no input feature yet).
