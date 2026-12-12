# Modules

| Crate | Kind | Responsibility | Key types |
|-------|------|----------------|-----------|
| `noosync-core` | lib | Paths (`NOOSYNC_HOME` or platform dirs), TOML config, SQLite handle, logging init, small utils | `Paths`, `Config`, `TransferConfig`, `Db` |
| `noosync-identity` | lib | Ed25519 key + self-signed cert generation/persistence, `DeviceId` (BLAKE3 of cert, base32), pairing code formatting | `Identity`, `DeviceId`, `pairing_code` |
| `noosync-protocol` | lib | Protobuf schema (`proto/noosync.proto`, compiled by `protox` + `prost-build`), length-prefixed framing with size/version checks | `pb::*`, `read_envelope`, `write_envelope` |
| `noosync-permissions` | lib | Capability set (`INPUT`…`AUTOMATION`), trusted-device registry, audit log, the single `authorize()` entry point | `Capability`, `CapabilitySet`, `TrustStore` |
| `noosync-network` | lib | QUIC endpoint (quinn), mutual-TLS config (rustls, aws-lc-rs), custom pinning verifiers, peer identity extraction, TLS-exporter SAS | `Endpoint`, `PeerConnection` |
| `noosync-discovery` | lib | mDNS advertise/browse (mdns-sd), address filtering | `Discovery`, `Announcement` |
| `noosync-transfer` | lib | Manifest building, untrusted path validation, receive planning (conflicts, symlink-safe dirs, disk space), streaming sender/receiver with BLAKE3, rate limiter, transfer history store | `ReceivePlan`, `send_file`, `TransferStore` |
| `noosync-ipc` | lib | Local API types, Unix-socket/named-pipe server with token + UID checks, multiplexed client with event subscription | `Request`, `Event`, `Client`, `Listener` |
| `noosync-agent` | lib + `noosyncd` | Orchestration: connections, pairing state machine, transfer sessions/retries/resume, progress & events, IPC handler | `Agent`, `AgentOptions` |
| `noosync-cli` | `noosync` | Command-line client | — |
| `noosync-desktop` | `noosync-desktop` | egui/eframe desktop client | — |

## Contracts between modules

* **Authorization**: feature handlers in the agent call
  `TrustStore::authorize(peer, Capability::X)` before doing anything for a
  peer. The network layer never makes authorization decisions.
* **Paths from peers**: only `noosync_transfer::path::sanitize` /
  `ReceivePlan::new` turn wire paths into filesystem paths.
* **UI ↔ agent**: the only interface is `noosync_ipc::{Request, ResponseData, Event}`.
  Adding a feature to the UI means adding an API request first.
* **Wire compatibility**: protobuf field numbers are never reused; the
  envelope `version` is checked on every message.

## Tests by module

| Crate | Unit tests | Integration |
|-------|-----------|-------------|
| core | config defaults/clamping/errors, private files | — |
| identity | persistence, ID encoding round-trip/rejection, SAS format | — |
| protocol | framing round-trip, size limit, version, EOF, garbage | — |
| permissions | default capabilities, masking, revocation + audit | — |
| network | mTLS both directions, SAS equality/difference, pinned-peer rejection, timeout | — |
| discovery | address filtering, real mDNS discovery (`--ignored`, needs multicast) | — |
| transfer | path rules (incl. Windows), symlink refusal, conflicts, full/empty/resumed/corrupt/interrupted transfers, source change, malicious offers, disk space, history | — |
| ipc | auth, events, errors, socket mode, single instance | — |
| agent | name sanitising | `tests/e2e.rs`: two agents over loopback QUIC — pairing accept/reject/withdraw, folder transfer with consent, decline, unpaired/revoked refusal, resume after sender restart, pause/resume/cancel, receive policy, revocation during a transfer, transfer queue |
