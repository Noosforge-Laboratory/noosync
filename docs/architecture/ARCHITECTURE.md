# Noosync architecture

Status: **v0.1 — first vertical slice** (device identity, discovery, pairing,
authenticated QUIC sessions, file/folder transfer with resume and integrity
verification, desktop app and CLI). Everything described as *implemented*
below exists in this repository and is exercised by tests; everything else is
explicitly marked *planned*.

## Process model

```text
 ┌──────────────────┐   ┌──────────────┐
 │ noosync-desktop  │   │  noosync CLI │        local clients (no networking,
 │ (egui + eframe)  │   │  (clap)      │        no OS integrations)
 └────────┬─────────┘   └──────┬───────┘
          │ local IPC: Unix socket 0600 / Windows named pipe,
          │ token auth, length-prefixed JSON (crates/ipc)
 ┌────────┴────────────────────┴───────────────────────────────┐
 │ noosyncd  (crates/agent)                                    │
 │                                                             │
 │  identity ── permissions/trust store ── audit log (SQLite)  │
 │      │                 │                                    │
 │  network (QUIC + mTLS) ┼── pairing (SAS)                    │
 │      │                 ├── transfers (crates/transfer)      │
 │  discovery (mDNS)      └── progress / events → IPC          │
 └─────────────────────────────────────────────────────────────┘
          │  QUIC (UDP), TLS 1.3, ALPN "noosync/1"
          ▼
   other Noosync devices
```

* The **agent** (`noosyncd`) is the only process that talks to the network
  and holds secrets. It keeps working when no window is open.
* The **desktop app** and **CLI** are thin clients of the local API. They
  render agent state and send requests; they never fake state.
* Feature work is started on demand: discovery is a single mDNS thread;
  transfer tasks exist only while a transfer runs.

## Crates and dependency direction

```text
core ◄── identity ◄── network ◄──┐
  ▲          ▲                    │
  │          └── discovery ◄──────┤
  │   protocol ◄── network        │
  │      ▲     ◄── transfer ◄─────┤
  ├── permissions ◄───────────────┤
  └── ipc ◄──────────────────── agent (lib + noosyncd)
         ▲
         └── apps/cli, apps/desktop   (depend on ipc + core only)
```

There are no cycles. The UI crates cannot reach networking or storage code
because they do not depend on it. See [MODULES.md](MODULES.md) for each
crate's responsibilities and public API.

## Key flows

### Discovery
Each agent registers `_noosync._udp.local.` with its device ID as the
instance name and browses for others. Records are *unauthenticated hints*.
When connecting to a discovered device the agent passes the advertised ID as
the **expected** peer identity; a spoofed record therefore fails TLS
identity checks. Manual `host:port` connections are always available.

### Sessions
One `quinn::Endpoint` per agent acts as client and server on a single UDP
socket (dual-stack when possible). Both sides present self-signed
certificates (mutual TLS 1.3). The peer's identity is
`DeviceId = BLAKE3(certificate DER)`. Every stream the peer opens is
dispatched on its first message:

| First message   | Allowed from      | Handler                     |
|-----------------|-------------------|-----------------------------|
| `PairRequest`   | anyone (rate-limited) | `agent::pairing::respond` |
| `TransferOffer` | trusted + `TRANSFER`  | `agent::transfers::handle_offer` |
| `FileHeader`    | trusted + `TRANSFER`, owner of the transfer | `agent::transfers::handle_file` |
| `Ping`          | trusted + `TRANSFER`  | inline                     |

Authorization is checked by `TrustStore::authorize` on **every** stream,
so revocation takes effect immediately (the agent also closes the revoked
peer's live connection).

### Pairing
See [PROTOCOL.md](../protocol/PROTOCOL.md#pairing) and
[THREAT_MODEL.md](../security/THREAT_MODEL.md). Both users compare a 6-digit
code derived from the TLS exporter of the session; trust is stored only if
both confirm.

### File transfer
1. Sender builds a manifest (recursive, symlinks skipped), stores a
   transfer record and opens a control stream with `TransferOffer`.
   At most `max_active_transfers` (default 3) outgoing transfers connect at
   a time; the others wait as `queued`.
2. Receiver validates every path, applies its receive policy (per-file and
   per-transfer size limits, refused extensions), resolves name conflicts,
   checks disk space,
   asks the user (unless auto-accept is enabled for that device) and answers
   with per-file resume offsets.
3. Sender streams up to `parallel_files` files concurrently, one QUIC stream
   per file, each followed by a BLAKE3 trailer of the *whole* file.
4. Receiver writes to `.noosync-partial/<id>/<n>.part`, verifies, fsyncs and
   renames into place without overwriting existing files.
5. On network loss the sender retries with exponential backoff (1–30 s). On
   reconnect it re-sends the same offer; the receiver recognises the transfer
   and answers with the bytes already on disk. Agent restarts resume the same
   way because transfer state is persisted in SQLite.

## State and storage

| Data | Location | Notes |
|------|----------|-------|
| Config | `config.toml` (TOML) | created with defaults on first run |
| Identity | `identity/device.{cert,key}.der` | key file mode 0600 |
| Trusted devices, audit log, transfer history/resume state | `noosync.sqlite3` | WAL mode, 0600 |
| IPC socket + token | runtime dir (`$XDG_RUNTIME_DIR/noosync` on Linux) | 0700 dir, 0600 files |
| Partial downloads | `<download dir>/.noosync-partial/` | removed on completion/cancel |

`NOOSYNC_HOME=<dir>` relocates *all* of the above under one directory, which
is how several agents run side by side in tests.

## Error handling and logging

Library crates expose `thiserror` enums; binaries use `anyhow`. Peer-visible
failures are mapped to protocol `ErrorCode`s. Errors are classified as
retryable (network, timeout, integrity) or final (unauthorized, declined,
invalid request). Logging uses `tracing` to stderr (`RUST_LOG` overrides the
default `info`); security-relevant events are also written to the audit log.

## Concurrency and resource bounds

* Two Tokio worker threads in the agent; blocking file walks use
  `spawn_blocking`.
* Channels are bounded (events 1024, IPC 256 per client); slow subscribers
  receive a `Lagged` event instead of growing memory.
* Per-stream buffers are `chunk_size` (default 256 KiB); at most
  `parallel_files` (default 4) streams per transfer.
* Limits: 64 concurrent bidirectional QUIC streams per connection, 8
  connections from unpaired devices, 3 pending pairing prompts, 10 pairing
  requests/min, 32 local IPC clients, 16 in-flight requests per client,
  16 MiB per protocol/IPC message, 200 000 entries per transfer.

## Planned (not implemented)

Input sharing, clipboard, display layout, remote desktop, WAN relay,
automation and plugins. They will be separate crates gated by their own
capability (`INPUT`, `CLIPBOARD`, …) and must not become dependencies of the
discovery/transfer path. See [PLATFORM_COMPATIBILITY.md](../platform/PLATFORM_COMPATIBILITY.md)
for the platform research behind them.
